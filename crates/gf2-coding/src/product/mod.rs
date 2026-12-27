//! Product code construction and iterative block turbo decoder
//! (`@/citation/Pyndiah1998`): a component (n, k) code encodes the rows and
//! then the columns of a k x k information matrix, giving an (n^2, k^2)
//! product code.

pub mod chase_pyndiah;

pub use chase_pyndiah::{ChasePyndiahConfig, ChasePyndiahDecoder, ChasePyndiahError};

use crate::bch::spec::{BchSpec, BinaryBchCode, DesignedDistance};
use crate::bcjr::BcjrDecoder;
use crate::grand::{OneLineIntercept, OrbGrand, OrbGrandConfig, SisoResult, SoGrand};
use crate::llr::Llr;
use crate::traits::block::{
    validate_length, BinaryParityCheckMatrixAccess, BlockCode as CanonicalBlockCode,
    BlockEncoder as CanonicalBlockEncoder, ParityCheckMatrixAccess,
};
use crate::traits::{DecoderResult, SoftDecoder};
use crate::transform::Extended;
use crate::CodeError;
use gf2_core::field::extension::BinaryPrimeExt;
use gf2_core::field::resources::ResourcePolicy;
use gf2_core::gf2m::Gf2mField;
use gf2_core::gfp::Fp;
use gf2_core::{BitMatrix, BitVec};

#[cfg(feature = "hip")]
type FallbackObserver = std::sync::Arc<dyn Fn() + Send + Sync + std::panic::RefUnwindSafe>;

enum SisoEngine {
    SoGrand(SoGrand),
    Bcjr(BcjrDecoder),
    /// The device batch decoder with the CPU trellis that answers its
    /// recoverable failures.
    #[cfg(feature = "hip")]
    GpuBcjr {
        gpu: gf2_kernels_hip::GpuBcjrBatch,
        cpu: BcjrDecoder,
        on_fallback: Option<FallbackObserver>,
    },
}

/// Why a [`TurboDecoder`] cannot be built or cannot finish a decode.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TurboDecoderError {
    /// The component code has no parity-check matrix, or one with more rows
    /// than the selected trellis decoder accepts.
    Component(CodeError),
    /// The device reported a failure that
    /// [`is_recoverable`](gf2_kernels_hip::HipError::is_recoverable) rejects.
    #[cfg(feature = "hip")]
    Device(gf2_kernels_hip::HipError),
}

impl std::fmt::Display for TurboDecoderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Component(error) => write!(f, "component code: {error}"),
            #[cfg(feature = "hip")]
            Self::Device(error) => write!(f, "GPU BCJR: {error}"),
        }
    }
}

impl std::error::Error for TurboDecoderError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Component(error) => Some(error),
            #[cfg(feature = "hip")]
            Self::Device(error) => Some(error),
        }
    }
}

impl From<CodeError> for TurboDecoderError {
    fn from(error: CodeError) -> Self {
        Self::Component(error)
    }
}

#[cfg(feature = "hip")]
impl From<gf2_kernels_hip::HipError> for TurboDecoderError {
    fn from(error: gf2_kernels_hip::HipError) -> Self {
        Self::Device(error)
    }
}

#[cfg(feature = "hip")]
impl From<gf2_kernels_hip::GpuBcjrError> for TurboDecoderError {
    fn from(error: gf2_kernels_hip::GpuBcjrError) -> Self {
        match error {
            gf2_kernels_hip::GpuBcjrError::TooManyStates { checks } => {
                Self::Component(CodeError::TooManyParityChecks {
                    checks,
                    limit: gf2_kernels_hip::MAX_GPU_STATES.ilog2() as usize,
                })
            }
            gf2_kernels_hip::GpuBcjrError::Device(error) => Self::Device(error),
        }
    }
}

/// The GPU BCJR engine over `device` with `cpu` as its fallback, or `cpu` when `device` is
/// a failure [`is_recoverable`](gf2_kernels_hip::HipError::is_recoverable)
/// accepts, the safe fallback of `@/inv/accelerator-safe-fallback`. Any other
/// failure is returned.
#[cfg(feature = "hip")]
fn gpu_bcjr_engine(
    device: Result<gf2_kernels_hip::GpuBcjrBatch, gf2_kernels_hip::GpuBcjrError>,
    cpu: BcjrDecoder,
) -> Result<SisoEngine, TurboDecoderError> {
    use gf2_kernels_hip::GpuBcjrError;
    match device {
        Ok(gpu) => Ok(SisoEngine::GpuBcjr {
            gpu,
            cpu,
            on_fallback: None,
        }),
        Err(GpuBcjrError::Device(error)) if error.is_recoverable() => Ok(SisoEngine::Bcjr(cpu)),
        Err(error) => Err(error.into()),
    }
}

/// The `(app, extrinsic)` rows or the failure of
/// [`GpuBcjrBatch::decode_batch`](gf2_kernels_hip::GpuBcjrBatch::decode_batch).
#[cfg(feature = "hip")]
type DeviceBatch = Result<(Vec<Vec<f32>>, Vec<Vec<f32>>), gf2_kernels_hip::HipError>;

/// Adds the queries of one component decode to a decode's total.
fn add_queries(total: &mut Option<usize>, component: Option<usize>) {
    if let (Some(total), Some(count)) = (total, component) {
        *total += count;
    }
}

/// SISO results of one device batch decode of `inputs`, decoded again on
/// `cpu` when the device failed recoverably. Any other failure is returned.
#[cfg(feature = "hip")]
fn gpu_batch_or_cpu(
    device: DeviceBatch,
    cpu: &BcjrDecoder,
    inputs: &[Vec<f32>],
    on_fallback: impl FnOnce(),
) -> Result<Vec<SisoResult>, gf2_kernels_hip::HipError> {
    match device {
        Ok((app_batch, ext_batch)) => Ok(app_batch
            .into_iter()
            .zip(ext_batch)
            .map(|(app, ext)| SisoResult {
                app_llrs: app.into_iter().map(Llr::new).collect(),
                extrinsic_llrs: ext.into_iter().map(Llr::new).collect(),
                list_bler_prediction: None,
                query_count: None,
            })
            .collect()),
        Err(error) if error.is_recoverable() => {
            on_fallback();
            Ok(inputs
                .iter()
                .map(|llrs| {
                    let input: Vec<Llr> = llrs.iter().map(|&v| Llr::new(v)).collect();
                    cpu.decode_siso(&input)
                })
                .collect())
        }
        Err(error) => Err(error),
    }
}

/// Product-code component adapter for an extended canonical binary BCH code.
///
/// Each [`ParityCheckMatrixAccess`] request materializes the matrix again
/// through [`Extended`].
#[derive(Clone)]
pub struct ExtendedBchComponent {
    code: Extended<BinaryBchCode>,
}

impl std::fmt::Debug for ExtendedBchComponent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtendedBchComponent")
            .field("code", &self.code)
            .finish_non_exhaustive()
    }
}

impl ExtendedBchComponent {
    fn from_parameters(degree: usize, primitive_polynomial: u64, designed_distance: u64) -> Self {
        let extension = BinaryPrimeExt::new(
            Gf2mField::new(degree, primitive_polynomial).with_resources(ResourcePolicy::Prepare),
        )
        .expect("a valid binary BCH extension");
        let base = BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension,
            designed_distance: DesignedDistance::try_from(designed_distance)
                .expect("a positive BCH designed distance"),
        })
        .expect("a valid binary BCH construction");

        let code = Extended::new(base).expect("an extended BCH code fits in memory");
        Self { code }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn into_code_for_test(self) -> Extended<BinaryBchCode> {
        self.code
    }

    /// Creates the canonical eBCH(16,11) product component.
    pub fn ebch_16_11() -> Self {
        Self::from_parameters(4, 0b10011, 3)
    }

    /// Creates the canonical eBCH(16,7) product component.
    pub fn ebch_16_7() -> Self {
        Self::from_parameters(4, 0b10011, 5)
    }

    /// Creates the canonical eBCH(32,26) product component.
    pub fn ebch_32_26() -> Self {
        Self::from_parameters(5, 0b100101, 3)
    }

    /// Creates the canonical eBCH(64,57) product component.
    pub fn ebch_64_57() -> Self {
        Self::from_parameters(6, 0b1000011, 3)
    }

    /// Returns the code rate k/n.
    #[must_use]
    pub fn rate(&self) -> f64 {
        self.k() as f64 / self.n() as f64
    }
}

impl CanonicalBlockCode for ExtendedBchComponent {
    type Symbol = <Extended<BinaryBchCode> as CanonicalBlockCode>::Symbol;
    type Symbols = <Extended<BinaryBchCode> as CanonicalBlockCode>::Symbols;

    fn symbol_zero(&self) -> Self::Symbol {
        CanonicalBlockCode::symbol_zero(&self.code)
    }

    fn k(&self) -> usize {
        CanonicalBlockCode::k(&self.code)
    }

    fn n(&self) -> usize {
        CanonicalBlockCode::n(&self.code)
    }
}

impl CanonicalBlockEncoder for ExtendedBchComponent {
    fn encode_into(
        &self,
        message: &Self::Symbols,
        codeword: &mut Self::Symbols,
    ) -> Result<(), crate::CodeError> {
        CanonicalBlockEncoder::encode_into(&self.code, message, codeword)
    }
}

impl SisoEngine {
    fn decode_siso(&self, input: &[Llr]) -> SisoResult {
        match self {
            SisoEngine::SoGrand(s) => s.decode_siso(input),
            SisoEngine::Bcjr(b) => b.decode_siso(input),
            // The turbo loop sends GPU work through `decode_siso_batch`.
            #[cfg(feature = "hip")]
            SisoEngine::GpuBcjr { cpu, .. } => cpu.decode_siso(input),
        }
    }

    /// Batch-decodes `inputs` in one GPU launch, or serially through
    /// `decode_siso` for CPU engines.
    fn decode_siso_batch(&self, inputs: &[Vec<f32>]) -> Result<Vec<SisoResult>, TurboDecoderError> {
        match self {
            #[cfg(feature = "hip")]
            SisoEngine::GpuBcjr {
                gpu,
                cpu,
                on_fallback,
            } => Ok(gpu_batch_or_cpu(
                gpu.decode_batch(inputs),
                cpu,
                inputs,
                || {
                    if let Some(notify) = on_fallback {
                        notify();
                    }
                },
            )?),
            _ => Ok(inputs
                .iter()
                .map(|llrs| {
                    let input: Vec<Llr> = llrs.iter().map(|&v| Llr::new(v)).collect();
                    self.decode_siso(&input)
                })
                .collect()),
        }
    }

    /// The query count before the first component decode, `None` for an engine
    /// that issues no queries.
    fn initial_queries(&self) -> Option<usize> {
        match self {
            SisoEngine::SoGrand(_) => Some(0),
            SisoEngine::Bcjr(_) => None,
            #[cfg(feature = "hip")]
            SisoEngine::GpuBcjr { .. } => None,
        }
    }

    fn is_gpu(&self) -> bool {
        #[cfg(feature = "hip")]
        {
            matches!(self, SisoEngine::GpuBcjr { .. })
        }
        #[cfg(not(feature = "hip"))]
        {
            false
        }
    }
}

impl ParityCheckMatrixAccess for ExtendedBchComponent {
    type ParityCheckMatrix = BitMatrix;

    fn parity_check_columns_into(
        &self,
        columns: &crate::transform::CoordinateMap,
        out: &mut BitMatrix,
    ) -> Result<(), crate::CodeError> {
        crate::traits::block::validate_check_columns(self, columns, out)?;
        self.code.parity_check_columns_into(columns, out)
    }

    fn parity_check_matrix_into(&self, out: &mut BitMatrix) -> Result<(), crate::CodeError> {
        self.code.parity_check_matrix_into(out)
    }
}

/// A packed binary component of a product code.
///
/// Every component must materialize its parity-check matrix.
pub trait ProductComponent: CanonicalBlockEncoder + BinaryParityCheckMatrixAccess {
    /// Returns `true` if all codewords have even Hamming weight.
    ///
    /// This flag enables ORBGRAND's even-code optimization, which skips
    /// parity-mismatched noise patterns.
    fn comp_is_even(&self) -> bool;
}

impl ProductComponent for ExtendedBchComponent {
    fn comp_is_even(&self) -> bool {
        true
    }
}

impl ProductComponent for crate::crc::CrcCode {
    fn comp_is_even(&self) -> bool {
        self.is_even()
    }
}

impl ProductComponent for crate::drm::DrmCode {
    fn comp_is_even(&self) -> bool {
        self.is_even()
    }
}

/// A product code constructed from a component (n, k) linear block code.
///
/// The product code has parameters (n^2, k^2) and is formed by encoding rows
/// and columns of a k x k information matrix with the component code.
#[derive(Debug, Clone)]
pub struct ProductCode<C: ProductComponent> {
    component: C,
    comp_n: usize,
    comp_k: usize,
}

impl<C: ProductComponent> ProductCode<C> {
    /// Creates a product code from the given component code.
    pub fn new(component: C) -> Self {
        let comp_n = component.n();
        let comp_k = component.k();
        Self {
            component,
            comp_n,
            comp_k,
        }
    }

    /// Returns the product code codeword length (n^2).
    pub fn n(&self) -> usize {
        self.comp_n * self.comp_n
    }

    /// Returns the product code message length (k^2).
    pub fn k(&self) -> usize {
        self.comp_k * self.comp_k
    }

    /// Returns the code rate k/n.
    #[must_use]
    pub fn rate(&self) -> f64 {
        self.k() as f64 / self.n() as f64
    }

    /// Returns a reference to the component code.
    pub fn component(&self) -> &C {
        &self.component
    }

    /// Encodes k^2 row-major message bits into the row-major n x n product
    /// codeword: each row of the k x k message matrix is encoded, then each
    /// column of the resulting k x n matrix.
    ///
    /// # Panics
    ///
    /// Panics if `message.len() != k^2`.
    ///
    /// # Complexity
    ///
    /// k row encodings plus n column encodings of the component code, two
    /// packed transposes, and O(n^2 / 64) word copies.
    pub fn encode_product(&self, message: &BitVec) -> BitVec {
        self.encode(message).expect("product code encoding failed")
    }

    /// Checks whether a given n x n bit matrix is a valid product codeword.
    ///
    /// Verifies that every row and every column has zero syndrome under the
    /// component code's parity-check matrix.
    ///
    /// # Panics
    ///
    /// Panics if `matrix` dimensions are not n x n.
    ///
    /// # Complexity
    ///
    /// O(n^2 * r) where r = n - k is the number of parity checks per component.
    pub fn is_valid_codeword(&self, matrix: &BitMatrix) -> bool {
        let n = self.comp_n;
        assert_eq!(matrix.rows(), n);
        assert_eq!(matrix.cols(), n);
        let h = self
            .component
            .parity_check_matrix()
            .expect("component parity matrix");
        let mut line = BitVec::zeros(n);
        let mut lines_valid = |lines: &BitMatrix| {
            (0..n).all(|i| {
                line.write_bits(0, lines.row_words(i), n);
                h.matvec(&line).count_ones() == 0
            })
        };
        // Columns are the rows of the transpose, built only once rows pass.
        lines_valid(matrix) && lines_valid(&matrix.transpose())
    }

    /// Converts a row-major flat codeword vector to an n x n matrix.
    ///
    /// # Panics
    ///
    /// Panics if `flat.len() != n^2`.
    pub fn flat_to_matrix(&self, flat: &BitVec) -> BitMatrix {
        let n = self.comp_n;
        assert_eq!(
            flat.len(),
            n * n,
            "Flat vector length {} must equal n^2 = {}",
            flat.len(),
            n * n
        );
        let mut matrix = BitMatrix::zeros(n, n);
        let mut row = BitVec::zeros(n);
        for i in 0..n {
            row.copy_bits(0, flat, i * n, n);
            matrix.row_words_mut(i).copy_from_slice(row.words());
        }
        matrix
    }

    /// Converts an n x n matrix to a flat codeword vector (row-major).
    ///
    /// # Panics
    ///
    /// Panics if `matrix` dimensions are not n x n.
    pub fn matrix_to_flat(&self, matrix: &BitMatrix) -> BitVec {
        let n = self.comp_n;
        assert_eq!(matrix.rows(), n);
        assert_eq!(matrix.cols(), n);
        let mut result = BitVec::zeros(n * n);
        for i in 0..n {
            result.write_bits(i * n, matrix.row_words(i), n);
        }
        result
    }

    /// Returns the hard decisions of an n x n LLR matrix.
    ///
    /// # Panics
    ///
    /// Panics if `llrs` dimensions are not n x n.
    pub fn hard_decisions(&self, llrs: &[Vec<f32>]) -> BitMatrix {
        let n = self.comp_n;
        assert_eq!(llrs.len(), n);
        let mut matrix = BitMatrix::zeros(n, n);
        for (i, row) in llrs.iter().enumerate() {
            assert_eq!(row.len(), n);
            for (j, &llr) in row.iter().enumerate() {
                matrix.set(i, j, Llr::new(llr).hard_decision());
            }
        }
        matrix
    }

    /// The [`SoftDecoder`] report of a turbo decode. `hard` holds the final
    /// hard decisions of a decode that accepted no codeword.
    fn soft_result(&self, result: TurboDecoderResult, hard: Option<BitMatrix>) -> DecoderResult {
        let valid = hard.map_or(result.converged, |hard| self.is_valid_codeword(&hard));
        DecoderResult {
            converged: valid,
            syndrome_check_passed: valid,
            ..result.into()
        }
    }

    /// Extracts message bits from a valid product codeword matrix.
    ///
    /// For a systematic code, the message bits occupy the top-left k x k submatrix.
    ///
    /// # Panics
    ///
    /// Panics if `matrix` dimensions are not n x n.
    pub fn extract_message(&self, matrix: &BitMatrix) -> BitVec {
        let n = self.comp_n;
        let k = self.comp_k;
        assert_eq!(matrix.rows(), n);
        assert_eq!(matrix.cols(), n);
        let mut msg = BitVec::zeros(k * k);
        for i in 0..k {
            msg.write_bits(i * k, matrix.row_words(i), k);
        }
        msg
    }
}

impl<C: ProductComponent> CanonicalBlockEncoder for ProductCode<C> {
    fn encode_into(&self, message: &BitVec, codeword: &mut BitVec) -> Result<(), crate::CodeError> {
        validate_length(self.k(), message.len())?;
        validate_length(self.n(), codeword.len())?;
        let (k, n) = (self.comp_k, self.comp_n);
        let mut row_encoded = BitMatrix::zeros(k, n);
        let mut input = BitVec::zeros(k);
        let mut output = BitVec::zeros(n);

        for row in 0..k {
            input.copy_bits(0, message, row * k, k);
            self.component.encode_into(&input, &mut output)?;
            row_encoded
                .row_words_mut(row)
                .copy_from_slice(output.words());
        }

        // Row j of each transpose is column j of the row-major matrix.
        let columns = row_encoded.transpose();
        let mut encoded = BitMatrix::zeros(n, n);
        for col in 0..n {
            input.write_bits(0, columns.row_words(col), k);
            self.component.encode_into(&input, &mut output)?;
            encoded.row_words_mut(col).copy_from_slice(output.words());
        }
        let rows = encoded.transpose();
        for row in 0..n {
            codeword.write_bits(row * n, rows.row_words(row), n);
        }
        Ok(())
    }
}

impl<C: ProductComponent> CanonicalBlockCode for ProductCode<C> {
    type Symbol = Fp<2>;
    type Symbols = BitVec;

    fn symbol_zero(&self) -> Self::Symbol {
        Fp::<2>::new(0)
    }

    fn k(&self) -> usize {
        ProductCode::k(self)
    }

    fn n(&self) -> usize {
        ProductCode::n(self)
    }
}

/// The SISO decoder of the component code in a [`TurboDecoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentEngine {
    /// SOGRAND list decoding (`@/citation/Yuan2025`).
    #[default]
    Sogrand,

    /// Forward-backward (BCJR) decoding on the code trellis, for exact APP
    /// LLRs.
    Bcjr,

    /// BCJR on an AMD GPU through HIP/ROCm, one kernel launch for all rows or
    /// all columns.
    ///
    /// The CPU BCJR decoder, which decodes to the same output, takes over in a
    /// build without the `hip` feature, with one `tracing` warning per process
    /// under `sim-observability`, and after a recoverable HIP failure.
    /// [`TurboDecoder::with_config`] and [`TurboDecoder::try_decode`] return
    /// the other HIP failures.
    GpuBcjr,
}

impl ComponentEngine {
    /// The serialized spelling.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Sogrand => "sogrand",
            Self::Bcjr => "bcjr",
            Self::GpuBcjr => "gpu_bcjr",
        }
    }
}

/// Configuration for the iterative block turbo decoder.
#[derive(Debug, Clone)]
pub struct TurboDecoderConfig {
    /// Maximum number of row-column iteration pairs.
    pub max_iterations: usize,

    /// Extrinsic information scaling factor.
    ///
    /// The scaled extrinsic LLRs `alpha * L_E` are fed as a-priori
    /// information to the next decoder step.
    pub alpha: f32,

    /// Component SISO decoder.
    pub engine: ComponentEngine,

    /// ORBGRAND list size. Only [`ComponentEngine::Sogrand`] reads it.
    pub list_size: usize,

    /// Maximum ORBGRAND queries per component decode. Only
    /// [`ComponentEngine::Sogrand`] reads it.
    pub max_queries: usize,

    /// Per-component list-BLER early-stop threshold for SOGRAND
    /// (`@/citation/Yuan2025`).
    ///
    /// Each SOGRAND component decode receives this value as
    /// [`crate::grand::OrbGrandConfig::list_bler_stop_threshold`].  The
    /// turbo loop itself terminates only when all rows and columns are
    /// valid codewords (`@/citation/Yuan2025` § V, step 1).
    ///
    /// Only [`ComponentEngine::Sogrand`] reads it.
    pub list_bler_threshold: Option<f64>,

    /// Final alpha value for iteration-dependent scaling schedule.
    ///
    /// When set, alpha moves linearly from `alpha` (initial) to
    /// `alpha_final` over `max_iterations`.  When `None`, a fixed `alpha`
    /// is used for all iterations.
    pub alpha_final: Option<f32>,

    /// Maximum absolute extrinsic LLR value `beta`.
    ///
    /// Bounds the extrinsic information to `[-beta, +beta]`. When `None`,
    /// extrinsic is unbounded.
    pub extrinsic_clamp: Option<f32>,

    /// Disable early termination on valid product codeword.
    ///
    /// When `true`, the decoder always runs all `max_iterations` regardless
    /// of whether a valid product codeword is found.
    pub no_early_termination: bool,

    /// Use Pyndiah-style extrinsic extraction.
    ///
    /// When `true`, the extrinsic is computed as `L_E = L_APP - L_Ch` (subtracting
    /// only the channel LLR, not the a-priori), the formula of
    /// `@/citation/Pyndiah1998`.
    ///
    /// When `false` (default), `L_E = L_APP - L_Ch - L_A`.
    pub pyndiah_extrinsic: bool,
}

impl Default for TurboDecoderConfig {
    fn default() -> Self {
        Self {
            max_iterations: 20,
            alpha: 0.5,
            engine: ComponentEngine::default(),
            list_size: 4,
            max_queries: 1_000_000,
            list_bler_threshold: None,
            alpha_final: None,
            extrinsic_clamp: None,
            no_early_termination: false,
            pyndiah_extrinsic: false,
        }
    }
}

/// Result of a turbo decoding operation.
#[derive(Clone)]
pub struct TurboDecoderResult {
    /// The decoded message bits (length k^2).
    pub decoded_bits: BitVec,

    /// Number of row-column iteration pairs performed.
    pub iterations: usize,

    /// Whether early termination accepted a product codeword. It is `false`
    /// when the iterations ran out, whatever the final word is.
    pub converged: bool,

    /// Total number of ORBGRAND queries across all component decodes. `None`
    /// if the component decoder issues none, as BCJR and Chase-Pyndiah do.
    pub total_queries: Option<usize>,

    /// Average number of ORBGRAND queries per information bit:
    /// `total_queries / k^2` for component message length k.
    pub queries_per_bit: Option<f64>,
}

impl std::fmt::Debug for TurboDecoderResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurboDecoderResult")
            .field("decoded_bits_len", &self.decoded_bits.len())
            .field("iterations", &self.iterations)
            .field("converged", &self.converged)
            .field("total_queries", &self.total_queries)
            .field("queries_per_bit", &self.queries_per_bit)
            .finish()
    }
}

/// Carries the statistics of the inherent decode over: `converged` and
/// `syndrome_check_passed` state that early termination accepted a codeword.
/// [`SoftDecoder::decode_soft_with_result`] instead tests the final word, also
/// when the iterations ran out.
impl From<TurboDecoderResult> for DecoderResult {
    fn from(t: TurboDecoderResult) -> Self {
        DecoderResult {
            decoded_bits: t.decoded_bits,
            iterations: t.iterations,
            converged: t.converged,
            syndrome_check_passed: t.converged,
            queries: t.total_queries,
        }
    }
}

/// Iterative block turbo decoder using SOGRAND or BCJR as the component SISO decoder.
///
/// The turbo decoder alternates between row-wise and column-wise SISO decoding
/// of `L_Ch + L_A`, feeding `L_A = alpha * L_E` to the next step.  It
/// stops early when the hard-decision matrix forms a valid product codeword;
/// [`TurboDecoderConfig::list_bler_threshold`] acts only inside each component
/// ORBGRAND decode.
pub struct TurboDecoder<C: ProductComponent> {
    component: C,
    config: TurboDecoderConfig,
    siso: SisoEngine,
    product_code: ProductCode<C>,
}

impl<C: ProductComponent> std::fmt::Debug for TurboDecoder<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurboDecoder")
            .field("component_n", &self.product_code.comp_n)
            .field("component_k", &self.product_code.comp_k)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl<C: ProductComponent + Clone> SoftDecoder for TurboDecoder<C> {
    /// Message bits of the product code, the square of the component's.
    fn k(&self) -> usize {
        self.product_code.k()
    }

    /// Codeword bits of the product code, the square of the component's.
    fn n(&self) -> usize {
        self.product_code.n()
    }

    /// Returns the message bits of [`Self::decode`].
    ///
    /// # Panics
    ///
    /// Panics as [`Self::decode`] does.
    fn decode_soft(&self, llrs: &[Llr]) -> BitVec {
        self.decode(llrs).decoded_bits
    }

    /// Reports the decode of [`Self::decode`]. `converged` and
    /// `syndrome_check_passed` state whether the final hard decisions form a
    /// product codeword, also when the iterations ran out.
    /// `queries` counts ORBGRAND queries and is `None` under BCJR.
    ///
    /// # Panics
    ///
    /// Panics as [`Self::decode`] does.
    fn decode_soft_with_result(&self, llrs: &[Llr]) -> DecoderResult {
        let (result, hard) = self.run(llrs).unwrap_or_else(|error| panic!("{error}"));
        self.product_code.soft_result(result, hard)
    }
}

impl<C: ProductComponent + Clone> TurboDecoder<C> {
    /// Creates a turbo decoder with the default [`TurboDecoderConfig`].
    ///
    /// # Errors
    ///
    /// As [`Self::with_config`].
    pub fn new(component: C) -> Result<Self, TurboDecoderError> {
        Self::with_config(component, TurboDecoderConfig::default())
    }

    /// Creates a turbo decoder for the given component code, with the SISO
    /// engine selected by [`TurboDecoderConfig::engine`].
    ///
    /// # Errors
    ///
    /// Returns [`TurboDecoderError::Component`] if the component has no
    /// parity-check matrix, or for BCJR one with more than 20 rows, and for
    /// GPU BCJR under the `hip` feature more than 11
    /// (`gf2_kernels_hip::MAX_GPU_STATES` trellis states). Any other device
    /// failure, a missing device included, is `TurboDecoderError::Device`.
    ///
    /// # Panics
    ///
    /// Panics for SOGRAND with a zero list size.
    pub fn with_config(
        component: C,
        config: TurboDecoderConfig,
    ) -> Result<Self, TurboDecoderError> {
        let h = component.parity_check_matrix()?;
        let siso = match config.engine {
            ComponentEngine::Sogrand => {
                let orb_config = OrbGrandConfig {
                    list_size: config.list_size,
                    max_queries: config.max_queries,
                    even_code: component.comp_is_even(),
                    systematic: true,
                    list_bler_stop_threshold: config.list_bler_threshold,
                    one_line_intercept: OneLineIntercept::Auto,
                };
                let orbgrand = OrbGrand::with_config(&h, orb_config);
                SisoEngine::SoGrand(SoGrand::new(orbgrand))
            }
            #[cfg(feature = "hip")]
            ComponentEngine::GpuBcjr => {
                let n = component.n();
                // Ahead of the CPU decoder and the column masks, whose limits are
                // larger.
                if h.rows() > gf2_kernels_hip::MAX_GPU_STATES.ilog2() as usize {
                    let checks = h.rows();
                    return Err(gf2_kernels_hip::GpuBcjrError::TooManyStates { checks }.into());
                }
                let cpu = BcjrDecoder::new(&h)?;
                let device = gf2_kernels_hip::GpuBcjrBatch::new(
                    &gf2_kernels_hip::extract_h_cols(&h),
                    n,
                    component.k(),
                    n,
                    gf2_kernels_hip::host::DeviceId::default(),
                );
                gpu_bcjr_engine(device, cpu)?
            }
            #[cfg(not(feature = "hip"))]
            ComponentEngine::GpuBcjr => {
                #[cfg(feature = "sim-observability")]
                {
                    static WARNED: std::sync::Once = std::sync::Once::new();
                    WARNED.call_once(|| {
                        tracing::warn!(
                            "gpu_bcjr selected but the crate was built without the `hip` \
                             feature; decoding with the CPU BCJR decoder"
                        );
                    });
                }
                SisoEngine::Bcjr(BcjrDecoder::new(&h)?)
            }
            ComponentEngine::Bcjr => SisoEngine::Bcjr(BcjrDecoder::new(&h)?),
        };
        Ok(Self::with_engine(component, config, siso))
    }

    /// Observes CPU fallback from [`ComponentEngine::GpuBcjr`].
    ///
    /// Calls `notify` immediately if construction selected CPU BCJR instead,
    /// including builds without `hip`. Otherwise it replaces any previous
    /// observer and calls `notify` before each batch retried on the CPU after
    /// a recoverable device error. Explicit CPU engines never call it.
    ///
    /// # Panics
    ///
    /// A panic in `notify` propagates to the caller.
    #[must_use]
    pub fn on_gpu_fallback(
        mut self,
        notify: impl Fn() + Send + Sync + std::panic::RefUnwindSafe + 'static,
    ) -> Self {
        match &mut self.siso {
            SisoEngine::Bcjr(_) if self.config.engine == ComponentEngine::GpuBcjr => notify(),
            #[cfg(feature = "hip")]
            SisoEngine::GpuBcjr { on_fallback, .. } => {
                *on_fallback = Some(std::sync::Arc::new(notify));
            }
            _ => {}
        }
        self
    }

    fn with_engine(component: C, config: TurboDecoderConfig, siso: SisoEngine) -> Self {
        let product_code = ProductCode::new(component.clone());
        Self {
            component,
            config,
            siso,
            product_code,
        }
    }

    /// Decodes a received product codeword from `n^2` row-major channel LLRs,
    /// where a positive LLR favours bit 0.
    ///
    /// # Panics
    ///
    /// Panics if `channel_llrs.len() != n^2`.
    /// Panics if any LLR has a NaN magnitude and at least one iteration runs.
    /// Panics on a fatal GPU decode error, which [`Self::try_decode`] returns
    /// to the caller.
    ///
    /// # Complexity
    ///
    /// O(I * n * S) where I is the number of iteration pairs, n is the
    /// component code length, and S is the per-component SISO cost.
    pub fn decode(&self, channel_llrs: &[Llr]) -> TurboDecoderResult {
        self.try_decode(channel_llrs)
            .unwrap_or_else(|error| panic!("{error}"))
    }

    /// Decodes as [`decode`](Self::decode) does, returning a fatal failure of
    /// a GPU BCJR batch as a value.
    ///
    /// A batch whose device decode fails recoverably is decoded on the CPU
    /// BCJR decoder, which yields the same output.
    ///
    /// # Errors
    ///
    /// Returns `TurboDecoderError::Device` for a failure that is not
    /// recoverable. The CPU engines return no error.
    ///
    /// # Panics
    ///
    /// Panics under the other conditions of [`decode`](Self::decode).
    pub fn try_decode(
        &self,
        channel_llrs: &[Llr],
    ) -> Result<TurboDecoderResult, TurboDecoderError> {
        self.run(channel_llrs).map(|(result, _)| result)
    }

    /// Decodes, and returns the final hard decisions with a result that no
    /// accepted codeword ended.
    fn run(
        &self,
        channel_llrs: &[Llr],
    ) -> Result<(TurboDecoderResult, Option<BitMatrix>), TurboDecoderError> {
        let n = self.component.n();
        let k = self.component.k();
        let n_sq = n * n;
        assert_eq!(
            channel_llrs.len(),
            n_sq,
            "Channel LLR length {} must equal n^2 = {}",
            channel_llrs.len(),
            n_sq
        );

        let l_ch: Vec<Vec<f32>> = (0..n)
            .map(|i| (0..n).map(|j| channel_llrs[i * n + j].value()).collect())
            .collect();

        let mut l_a: Vec<Vec<f32>> = vec![vec![0.0; n]; n];
        let mut total_queries = self.siso.initial_queries();
        let per_bit = |queries: Option<usize>| queries.map(|q| q as f64 / (k * k) as f64);

        let accepted = |l_app: &[Vec<f32>]| {
            if self.config.no_early_termination {
                return None;
            }
            let hard = self.product_code.hard_decisions(l_app);
            self.product_code
                .is_valid_codeword(&hard)
                .then(|| self.product_code.extract_message(&hard))
        };

        for iteration in 0..self.config.max_iterations {
            let mut l_app_row: Vec<Vec<f32>> = vec![vec![0.0; n]; n];
            if self.siso.is_gpu() {
                let row_inputs: Vec<Vec<f32>> = (0..n)
                    .map(|i| (0..n).map(|j| l_ch[i][j] + l_a[i][j]).collect())
                    .collect();
                let results = self.siso.decode_siso_batch(&row_inputs)?;
                for (i, siso_result) in results.into_iter().enumerate() {
                    add_queries(&mut total_queries, siso_result.query_count);
                    for (j, app_llr) in siso_result.app_llrs.iter().enumerate() {
                        l_app_row[i][j] = app_llr.value();
                    }
                }
            } else {
                for i in 0..n {
                    let input: Vec<Llr> =
                        (0..n).map(|j| Llr::new(l_ch[i][j] + l_a[i][j])).collect();
                    let siso_result = self.siso.decode_siso(&input);
                    add_queries(&mut total_queries, siso_result.query_count);
                    for (j, app_llr) in siso_result.app_llrs.iter().enumerate() {
                        l_app_row[i][j] = app_llr.value();
                    }
                }
            }

            let mut l_e: Vec<Vec<f32>> = vec![vec![0.0; n]; n];
            for i in 0..n {
                for j in 0..n {
                    let mut ext = if self.config.pyndiah_extrinsic {
                        l_app_row[i][j] - l_ch[i][j]
                    } else {
                        l_app_row[i][j] - l_a[i][j] - l_ch[i][j]
                    };
                    if let Some(beta) = self.config.extrinsic_clamp {
                        ext = ext.clamp(-beta, beta);
                    }
                    l_e[i][j] = ext;
                }
            }

            if let Some(decoded_bits) = accepted(&l_app_row) {
                let result = TurboDecoderResult {
                    decoded_bits,
                    iterations: iteration + 1,
                    converged: true,
                    total_queries,
                    queries_per_bit: per_bit(total_queries),
                };
                return Ok((result, None));
            }

            let alpha = if let Some(a_final) = self.config.alpha_final {
                let t = iteration as f32 / (self.config.max_iterations - 1).max(1) as f32;
                self.config.alpha + t * (a_final - self.config.alpha)
            } else {
                self.config.alpha
            };
            for i in 0..n {
                for j in 0..n {
                    l_a[i][j] = alpha * l_e[i][j];
                }
            }

            let mut l_app_col: Vec<Vec<f32>> = vec![vec![0.0; n]; n];
            if self.siso.is_gpu() {
                let col_inputs: Vec<Vec<f32>> = (0..n)
                    .map(|j| (0..n).map(|i| l_ch[i][j] + l_a[i][j]).collect())
                    .collect();
                let results = self.siso.decode_siso_batch(&col_inputs)?;
                for (j, siso_result) in results.into_iter().enumerate() {
                    add_queries(&mut total_queries, siso_result.query_count);
                    for (i, app_llr) in siso_result.app_llrs.iter().enumerate() {
                        l_app_col[i][j] = app_llr.value();
                    }
                }
            } else {
                for j in 0..n {
                    let input: Vec<Llr> =
                        (0..n).map(|i| Llr::new(l_ch[i][j] + l_a[i][j])).collect();
                    let siso_result = self.siso.decode_siso(&input);
                    add_queries(&mut total_queries, siso_result.query_count);
                    for (i, app_llr) in siso_result.app_llrs.iter().enumerate() {
                        l_app_col[i][j] = app_llr.value();
                    }
                }
            }

            for i in 0..n {
                for j in 0..n {
                    let mut ext = if self.config.pyndiah_extrinsic {
                        l_app_col[i][j] - l_ch[i][j]
                    } else {
                        l_app_col[i][j] - l_a[i][j] - l_ch[i][j]
                    };
                    if let Some(beta) = self.config.extrinsic_clamp {
                        ext = ext.clamp(-beta, beta);
                    }
                    l_e[i][j] = ext;
                }
            }

            if let Some(decoded_bits) = accepted(&l_app_col) {
                let result = TurboDecoderResult {
                    decoded_bits,
                    iterations: iteration + 1,
                    converged: true,
                    total_queries,
                    queries_per_bit: per_bit(total_queries),
                };
                return Ok((result, None));
            }

            for i in 0..n {
                for j in 0..n {
                    l_a[i][j] = alpha * l_e[i][j];
                }
            }
        }

        let final_llrs: Vec<Vec<f32>> = (0..n)
            .map(|i| (0..n).map(|j| l_ch[i][j] + l_a[i][j]).collect())
            .collect();
        let hard = self.product_code.hard_decisions(&final_llrs);

        let result = TurboDecoderResult {
            decoded_bits: self.product_code.extract_message(&hard),
            iterations: self.config.max_iterations,
            converged: false,
            total_queries,
            queries_per_bit: per_bit(total_queries),
        };
        Ok((result, Some(hard)))
    }

    /// Returns a reference to the underlying SOGRAND decoder.
    ///
    /// # Panics
    ///
    /// Panics unless the SISO engine is SOGRAND.
    pub fn sogrand(&self) -> &SoGrand {
        match &self.siso {
            SisoEngine::SoGrand(s) => s,
            _ => panic!("decoder not configured with SOGRAND"),
        }
    }

    /// Returns a reference to the underlying BCJR decoder.
    ///
    /// # Panics
    ///
    /// Panics unless the SISO engine is the CPU BCJR decoder.
    pub fn bcjr(&self) -> &BcjrDecoder {
        match &self.siso {
            SisoEngine::Bcjr(b) => b,
            _ => panic!("decoder not configured with BCJR"),
        }
    }

    /// Returns the turbo decoder configuration.
    pub fn config(&self) -> &TurboDecoderConfig {
        &self.config
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crc::CrcCode;
    use crate::product::ExtendedBchComponent;
    use crate::traits::block::BlockEncoder;

    /// Whether some `size` columns of `columns`, starting at `from`, sum with
    /// `partial` to zero.
    fn has_zero_sum(columns: &[u64], from: usize, size: usize, partial: u64) -> bool {
        if size == 0 {
            return partial == 0;
        }
        (from..columns.len())
            .any(|index| has_zero_sum(columns, index + 1, size - 1, partial ^ columns[index]))
    }

    /// The minimum distance of the code `parity_check` defines, searched up
    /// to `limit`: the fewest columns summing to zero.
    fn minimum_distance(parity_check: &BitMatrix, limit: usize) -> Option<usize> {
        assert!(parity_check.rows() <= 64, "a column fits one word");
        let columns: Vec<u64> = (0..parity_check.cols())
            .map(|column| {
                (0..parity_check.rows())
                    .filter(|&row| parity_check.get(row, column))
                    .fold(0u64, |mask, row| mask | (1 << row))
            })
            .collect();
        (1..=limit).find(|&size| has_zero_sum(&columns, 0, size, 0))
    }

    #[test]
    fn extended_bch_check_columns_preserve_the_extension_coordinate() {
        let code = ExtendedBchComponent::ebch_64_57();
        let positions = [code.n() - 1, 0, code.k(), code.k() - 1];
        let columns =
            crate::transform::CoordinateMap::from_permutation(code.n(), positions).unwrap();
        let expected = code.parity_check_matrix().unwrap();
        let mut selected = BitMatrix::ones(expected.rows(), positions.len());
        code.parity_check_columns_into(&columns, &mut selected)
            .unwrap();
        for (target, source) in positions.into_iter().enumerate() {
            for row in 0..expected.rows() {
                assert_eq!(selected.get(row, target), expected.get(row, source));
            }
        }
    }

    #[test]
    fn every_extended_bch_component_has_its_designed_distance_plus_one() {
        for (name, component, distance) in [
            ("eBCH(16,11)", ExtendedBchComponent::ebch_16_11(), 4),
            ("eBCH(16,7)", ExtendedBchComponent::ebch_16_7(), 6),
            ("eBCH(32,26)", ExtendedBchComponent::ebch_32_26(), 4),
            ("eBCH(64,57)", ExtendedBchComponent::ebch_64_57(), 4),
        ] {
            assert_eq!(
                minimum_distance(&component.parity_check_matrix().unwrap(), distance),
                Some(distance),
                "{name}"
            );
        }
    }

    #[test]
    fn test_product_code_parameters_16_11() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component);
        assert_eq!(product.n(), 256);
        assert_eq!(product.k(), 121);
        assert_eq!(product.component().n(), 16);
        assert_eq!(product.component().k(), 11);
    }

    #[test]
    fn test_product_code_parameters_16_7() {
        let component = ExtendedBchComponent::ebch_16_7();
        let product = ProductCode::new(component);
        assert_eq!(product.n(), 256);
        assert_eq!(product.k(), 49);
    }

    #[test]
    fn test_product_code_parameters_crc_25_15() {
        let component = CrcCode::crc_25_15();
        let product = ProductCode::new(component);
        assert_eq!(product.n(), 625);
        assert_eq!(product.k(), 225);
        assert_eq!(product.component().n(), 25);
        assert_eq!(product.component().k(), 15);
    }

    #[test]
    fn test_product_code_block_encoder_trait() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component);
        use crate::traits::{ErasedBlockEncoder, ErasedSymbols};

        let message = BitVec::random_seeded(product.k(), 42);
        let input = ErasedSymbols::new(&product, message.clone());
        let encoder = ErasedBlockEncoder::new(product.clone());
        assert_eq!(encoder.code().k(), 121);
        assert_eq!(encoder.code().n(), 256);
        let output = encoder.encode(&input).unwrap();
        assert_eq!(
            output.downcast_ref(&product).unwrap(),
            &product.encode(&message).unwrap()
        );
    }

    #[test]
    fn test_encode_all_zeros() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component);
        let msg = BitVec::zeros(product.k());
        let cw = product.encode(&msg).unwrap();
        assert_eq!(cw.len(), product.n());
        assert_eq!(cw.count_ones(), 0);
    }

    #[test]
    fn test_encode_produces_valid_codeword() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component);
        let mut msg = BitVec::zeros(product.k());
        msg.set(0, true);
        msg.set(5, true);
        msg.set(10, true);

        let cw = product.encode(&msg).unwrap();
        assert_eq!(cw.len(), product.n());

        let matrix = product.flat_to_matrix(&cw);
        assert!(
            product.is_valid_codeword(&matrix),
            "Encoded product codeword must be valid"
        );
    }

    #[test]
    fn test_encode_systematic_message_recovery() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component);

        let mut msg = BitVec::zeros(product.k());
        for i in (0..product.k()).step_by(3) {
            msg.set(i, true);
        }

        let cw = product.encode(&msg).unwrap();
        let matrix = product.flat_to_matrix(&cw);
        let recovered = product.extract_message(&matrix);
        assert_eq!(
            recovered, msg,
            "Extracted message must match original for systematic code"
        );
    }

    #[test]
    fn test_encode_all_ones_message() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component);
        let msg = BitVec::ones(product.k());
        let cw = product.encode(&msg).unwrap();
        let matrix = product.flat_to_matrix(&cw);
        assert!(
            product.is_valid_codeword(&matrix),
            "All-ones message should produce a valid product codeword"
        );
    }

    #[test]
    fn test_encode_rejects_wrong_message_length() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component);
        let msg = BitVec::zeros(100);
        assert!(product.encode(&msg).is_err());
    }

    #[test]
    fn test_encode_ebch_16_7_all_zeros() {
        let component = ExtendedBchComponent::ebch_16_7();
        let product = ProductCode::new(component);
        let msg = BitVec::zeros(product.k());
        let cw = product.encode(&msg).unwrap();
        assert_eq!(cw.len(), product.n());
        assert_eq!(cw.count_ones(), 0);
    }

    #[test]
    fn test_encode_ebch_16_7_produces_valid_codeword() {
        let component = ExtendedBchComponent::ebch_16_7();
        let product = ProductCode::new(component);
        let mut msg = BitVec::zeros(product.k());
        msg.set(0, true);
        msg.set(3, true);
        let cw = product.encode(&msg).unwrap();
        let matrix = product.flat_to_matrix(&cw);
        assert!(
            product.is_valid_codeword(&matrix),
            "eBCH(16,7) product codeword must be valid"
        );
    }

    #[test]
    fn test_encode_ebch_16_7_systematic_roundtrip() {
        let component = ExtendedBchComponent::ebch_16_7();
        let product = ProductCode::new(component);
        let mut msg = BitVec::zeros(product.k());
        for i in (0..product.k()).step_by(2) {
            msg.set(i, true);
        }
        let cw = product.encode(&msg).unwrap();
        let matrix = product.flat_to_matrix(&cw);
        let recovered = product.extract_message(&matrix);
        assert_eq!(recovered, msg, "eBCH(16,7) systematic roundtrip must match");
    }

    #[test]
    fn test_encode_crc_25_15_all_zeros() {
        let component = CrcCode::crc_25_15();
        let product = ProductCode::new(component);
        let msg = BitVec::zeros(product.k());
        let cw = product.encode(&msg).unwrap();
        assert_eq!(cw.len(), product.n());
        assert_eq!(cw.count_ones(), 0);
    }

    #[test]
    fn test_encode_crc_25_15_produces_valid_codeword() {
        let component = CrcCode::crc_25_15();
        let product = ProductCode::new(component);
        let mut msg = BitVec::zeros(product.k());
        msg.set(0, true);
        msg.set(7, true);
        msg.set(14, true);
        let cw = product.encode(&msg).unwrap();
        let matrix = product.flat_to_matrix(&cw);
        assert!(
            product.is_valid_codeword(&matrix),
            "CRC(25,15) product codeword must be valid"
        );
    }

    #[test]
    fn test_encode_crc_25_15_systematic_roundtrip() {
        let component = CrcCode::crc_25_15();
        let product = ProductCode::new(component);
        let mut msg = BitVec::zeros(product.k());
        for i in (0..product.k()).step_by(3) {
            msg.set(i, true);
        }
        let cw = product.encode(&msg).unwrap();
        let matrix = product.flat_to_matrix(&cw);
        let recovered = product.extract_message(&matrix);
        assert_eq!(recovered, msg, "CRC(25,15) systematic roundtrip must match");
    }

    #[test]
    fn test_is_valid_codeword_all_zeros() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component);
        let matrix = BitMatrix::zeros(16, 16);
        assert!(product.is_valid_codeword(&matrix));
    }

    #[test]
    fn test_is_valid_codeword_invalid() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component);
        let mut matrix = BitMatrix::zeros(16, 16);
        matrix.set(0, 0, true); // single bit flip invalidates both row 0 and col 0
        assert!(!product.is_valid_codeword(&matrix));
    }

    #[test]
    fn test_flat_to_matrix_roundtrip() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component);

        let mut flat = BitVec::zeros(256);
        flat.set(0, true);
        flat.set(17, true); // row 1, col 1
        flat.set(255, true);

        let matrix = product.flat_to_matrix(&flat);
        assert!(matrix.get(0, 0));
        assert!(matrix.get(1, 1));
        assert!(matrix.get(15, 15));

        let recovered = product.matrix_to_flat(&matrix);
        assert_eq!(recovered, flat);
    }

    #[test]
    #[should_panic(expected = "Flat vector length")]
    fn test_flat_to_matrix_wrong_length_panics() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component);
        let flat = BitVec::zeros(100);
        product.flat_to_matrix(&flat);
    }

    /// The packed conversions and the codeword check agree with a bit-serial
    /// oracle, word for word, on the fixture components and on synthetic
    /// components with rows 0, 1, 2, 63, 64, 65, 66 and 129 bits wide, so rows
    /// and columns start on and across word joins and span several words.
    /// The check also sees single and multiple flips in the first and last
    /// words, row-preserving flips that break two columns, and corner flips
    /// that keep a parity-check product valid.
    #[test]
    fn packed_product_conversions_match_bit_serial_form() {
        fn check<C: ProductComponent>(product: &ProductCode<C>) {
            let (k, n) = (product.comp_k, product.comp_n);
            let messages = [
                BitVec::zeros(k * k),
                BitVec::ones(k * k),
                BitVec::from_bools(&(0..k * k).map(|i| i % 2 == 1).collect::<Vec<_>>()),
                BitVec::random_seeded(k * k, 0x44a5_591b),
            ];
            for message in &messages {
                let mut rows = BitMatrix::zeros(k, n);
                for i in 0..k {
                    let row: Vec<bool> = (0..k).map(|j| message.get(i * k + j)).collect();
                    let row = BitVec::from_bools(&row);
                    let codeword = product.component.encode(&row).unwrap();
                    (0..n).for_each(|j| rows.set(i, j, codeword.get(j)));
                }
                let mut matrix = BitMatrix::zeros(n, n);
                for j in 0..n {
                    let column: Vec<bool> = (0..k).map(|i| rows.get(i, j)).collect();
                    let column = BitVec::from_bools(&column);
                    let codeword = product.component.encode(&column).unwrap();
                    (0..n).for_each(|i| matrix.set(i, j, codeword.get(i)));
                }
                let expected: Vec<bool> = (0..n * n).map(|i| matrix.get(i / n, i % n)).collect();
                let expected = BitVec::from_bools(&expected);
                let flat = product.encode_product(message);
                assert_eq!(flat.len(), n * n);
                assert_eq!(flat.words(), expected.words(), "n = {n}, k = {k}");
                assert_eq!(product.matrix_to_flat(&matrix).words(), expected.words());
                let unflattened = product.flat_to_matrix(&expected);
                for i in 0..n {
                    assert_eq!(unflattened.row_words(i), matrix.row_words(i), "n = {n}");
                }
                let top_left: Vec<bool> = (0..k * k).map(|i| matrix.get(i / k, i % k)).collect();
                assert_eq!(
                    product.extract_message(&matrix).words(),
                    BitVec::from_bools(&top_left).words()
                );

                let h = product.component.parity_check_matrix().unwrap();
                let zero_syndrome =
                    |bits: Vec<bool>| h.matvec(&BitVec::from_bools(&bits)).count_ones() == 0;
                let bit_serial_valid = |m: &BitMatrix| {
                    (0..n).all(|i| zero_syndrome((0..n).map(|j| m.get(i, j)).collect()))
                        && (0..n).all(|j| zero_syndrome((0..n).map(|i| m.get(i, j)).collect()))
                };
                let last = n.saturating_sub(1);
                let corners = vec![(0, 0), (0, last), (last, 0), (last, last)];
                let flip_sets = [
                    vec![],
                    vec![(last, last)],
                    vec![(last / 2, last)],
                    vec![(0, 0), (last, last)],
                    vec![(0, 0), (0, last)],
                    vec![
                        (1 % n.max(1), last),
                        (last, 1 % n.max(1)),
                        (last / 3, last / 2),
                    ],
                    corners,
                ];
                for flips in flip_sets.iter().filter(|_| n > 0) {
                    let mut flipped = matrix.clone();
                    for &(i, j) in flips {
                        flipped.set(i, j, !flipped.get(i, j));
                    }
                    assert_eq!(
                        product.is_valid_codeword(&flipped),
                        bit_serial_valid(&flipped),
                        "n = {n}, flips {flips:?}"
                    );
                }
                assert!(product.is_valid_codeword(&matrix), "n = {n}");
            }
            let flat = product.matrix_to_flat(&BitMatrix::ones(n, n));
            assert_eq!(flat.words(), BitVec::ones(n * n).words(), "n = {n}");
            let ones = product.flat_to_matrix(&BitVec::ones(n * n));
            for i in 0..n {
                assert_eq!(ones.row_words(i), BitMatrix::ones(n, n).row_words(i));
            }
        }

        check(&ProductCode::new(ExtendedBchComponent::ebch_16_11()));
        check(&ProductCode::new(ExtendedBchComponent::ebch_16_7()));
        check(&ProductCode::new(ExtendedBchComponent::ebch_32_26()));
        check(&ProductCode::new(ExtendedBchComponent::ebch_64_57()));
        check(&ProductCode::new(CrcCode::crc_25_15()));
        check(&ProductCode::new(crate::drm::DrmCode::drm_32_21()));
        for n in [1, 2, 63, 64] {
            check(&ProductCode::new(CrcCode::new(n, n - 1, 0b11).unwrap()));
        }

        /// The identity code when `n == k`, otherwise the single parity
        /// check code with `n == k + 1`: widths past one word.
        struct Parity {
            k: usize,
            n: usize,
            h: BitMatrix,
        }
        impl CanonicalBlockCode for Parity {
            type Symbol = Fp<2>;
            type Symbols = BitVec;
            fn symbol_zero(&self) -> Fp<2> {
                Fp::<2>::new(0)
            }
            fn k(&self) -> usize {
                self.k
            }
            fn n(&self) -> usize {
                self.n
            }
        }
        impl BlockEncoder for Parity {
            fn encode_into(
                &self,
                message: &BitVec,
                codeword: &mut BitVec,
            ) -> Result<(), crate::CodeError> {
                assert_eq!(message.len(), self.k);
                *codeword = message.clone();
                if self.n > self.k {
                    codeword.push_bit(message.count_ones() % 2 == 1);
                }
                Ok(())
            }
        }
        impl ParityCheckMatrixAccess for Parity {
            type ParityCheckMatrix = BitMatrix;
            fn parity_check_columns_into(
                &self,
                columns: &crate::transform::CoordinateMap,
                out: &mut BitMatrix,
            ) -> Result<(), crate::CodeError> {
                crate::traits::block::validate_check_columns(self, columns, out)?;
                crate::traits::block::copy_check_columns(&self.h, columns, out)
            }
            fn parity_check_matrix_into(
                &self,
                out: &mut BitMatrix,
            ) -> Result<(), crate::CodeError> {
                out.clone_from(&self.h);
                Ok(())
            }
        }
        impl ProductComponent for Parity {
            fn comp_is_even(&self) -> bool {
                self.n > self.k
            }
        }
        for (k, n) in [(0, 0), (65, 65), (64, 65), (65, 66), (128, 129)] {
            let h = BitMatrix::ones(n - k, n);
            check(&ProductCode::new(Parity { k, n, h }));
        }
    }

    #[test]
    fn test_turbo_config_default() {
        let config = TurboDecoderConfig::default();
        assert_eq!(config.max_iterations, 20);
        assert!((config.alpha - 0.5).abs() < 1e-10);
        assert_eq!(config.list_size, 4);
        assert_eq!(config.max_queries, 1_000_000);
        assert!(config.list_bler_threshold.is_none());
        assert_eq!(config.engine, ComponentEngine::Sogrand);
    }

    #[test]
    fn every_engine_spelling_parses_to_the_engine_that_it_names() {
        use serde::de::{value::Error, IntoDeserializer};
        use serde::Deserialize;

        for (name, engine) in [
            ("sogrand", ComponentEngine::Sogrand),
            ("bcjr", ComponentEngine::Bcjr),
            ("gpu_bcjr", ComponentEngine::GpuBcjr),
        ] {
            let parsed: Result<_, Error> = ComponentEngine::deserialize(name.into_deserializer());
            assert_eq!(parsed.unwrap(), engine);
            assert_eq!(engine.name(), name);
        }
    }

    #[test]
    fn test_turbo_config_list_bler_threshold() {
        let config = TurboDecoderConfig {
            list_bler_threshold: Some(1e-6),
            ..TurboDecoderConfig::default()
        };
        assert_eq!(config.list_bler_threshold, Some(1e-6));
    }

    #[test]
    fn test_turbo_decoder_construction() {
        let component = ExtendedBchComponent::ebch_16_11();
        let config = TurboDecoderConfig {
            max_iterations: 5,
            list_size: 2,
            max_queries: 10_000,
            ..TurboDecoderConfig::default()
        };
        let decoder = TurboDecoder::with_config(component, config).unwrap();
        assert_eq!(decoder.sogrand().n(), 16);
        assert_eq!(decoder.config().max_iterations, 5);
    }

    #[test]
    fn test_turbo_decoder_bcjr_construction() {
        let component = ExtendedBchComponent::ebch_16_11();
        let config = TurboDecoderConfig {
            max_iterations: 5,
            engine: ComponentEngine::Bcjr,
            ..TurboDecoderConfig::default()
        };
        let decoder = TurboDecoder::with_config(component, config).unwrap();
        assert_eq!(decoder.bcjr().n(), 16);
        assert_eq!(decoder.bcjr().k(), 11);
    }

    #[test]
    fn test_decode_bcjr_all_zeros_high_snr() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component.clone());
        let config = TurboDecoderConfig {
            max_iterations: 5,
            engine: ComponentEngine::Bcjr,
            ..TurboDecoderConfig::default()
        };
        let decoder = TurboDecoder::with_config(component, config).unwrap();

        let llrs: Vec<Llr> = vec![Llr::new(5.0); product.n()];
        let result = decoder.decode(&llrs);

        assert!(
            result.converged,
            "BCJR should converge for high-SNR all-zeros"
        );
        assert_eq!(result.decoded_bits.len(), product.k());
        assert_eq!(
            result.decoded_bits.count_ones(),
            0,
            "Decoded message should be all zeros"
        );
        assert_eq!(result.total_queries, None);
        assert_eq!(result.queries_per_bit, None);
    }

    #[test]
    fn test_decode_bcjr_nonzero_message_high_snr() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component.clone());
        let config = TurboDecoderConfig {
            max_iterations: 5,
            engine: ComponentEngine::Bcjr,
            ..TurboDecoderConfig::default()
        };
        let decoder = TurboDecoder::with_config(component, config).unwrap();

        let mut msg = BitVec::zeros(product.k());
        msg.set(0, true);
        msg.set(1, true);
        msg.set(10, true);
        let cw = product.encode(&msg).unwrap();

        let llrs: Vec<Llr> = (0..cw.len())
            .map(|i| {
                if cw.get(i) {
                    Llr::new(-5.0)
                } else {
                    Llr::new(5.0)
                }
            })
            .collect();
        let result = decoder.decode(&llrs);

        assert!(
            result.converged,
            "BCJR should converge for high-SNR nonzero message"
        );
        assert_eq!(
            result.decoded_bits, msg,
            "BCJR decoded message should match input"
        );
    }

    #[test]
    fn test_decode_bcjr_drm_32_21_high_snr() {
        use crate::drm::DrmCode;

        let component = DrmCode::drm_32_21();
        let product = ProductCode::new(component.clone());
        assert_eq!((product.n(), product.k()), (32 * 32, 21 * 21));
        let config = TurboDecoderConfig {
            max_iterations: 10,
            engine: ComponentEngine::Bcjr,
            ..TurboDecoderConfig::default()
        };
        let decoder = TurboDecoder::with_config(component, config).unwrap();

        let llrs: Vec<Llr> = vec![Llr::new(5.0); product.n()];
        let result = decoder.decode(&llrs);

        assert!(
            result.converged,
            "BCJR+dRM should converge for high-SNR all-zeros"
        );
        assert_eq!(result.decoded_bits.len(), product.k());
        assert_eq!(
            result.decoded_bits.count_ones(),
            0,
            "dRM decoded message should be all zeros"
        );
    }

    #[test]
    fn test_decode_all_zeros_high_snr() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component.clone());
        let config = TurboDecoderConfig {
            max_iterations: 5,
            list_size: 2,
            max_queries: 10_000,
            ..TurboDecoderConfig::default()
        };
        let decoder = TurboDecoder::with_config(component, config).unwrap();

        let llrs: Vec<Llr> = vec![Llr::new(5.0); product.n()];
        let result = decoder.decode(&llrs);

        assert!(result.converged, "Should converge for high-SNR all-zeros");
        assert_eq!(result.decoded_bits.len(), product.k());
        assert_eq!(
            result.decoded_bits.count_ones(),
            0,
            "Decoded message should be all zeros"
        );
        assert!(
            result.total_queries.unwrap() > 0,
            "Should have performed queries"
        );
        assert!(
            result.queries_per_bit.unwrap() > 0.0,
            "queries_per_bit should be positive"
        );
    }

    #[test]
    fn test_decode_nonzero_message_high_snr() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component.clone());
        let config = TurboDecoderConfig {
            max_iterations: 5,
            list_size: 2,
            max_queries: 10_000,
            ..TurboDecoderConfig::default()
        };
        let decoder = TurboDecoder::with_config(component, config).unwrap();

        let mut msg = BitVec::zeros(product.k());
        msg.set(0, true);
        msg.set(1, true);
        msg.set(10, true);
        let cw = product.encode(&msg).unwrap();

        let llrs: Vec<Llr> = (0..cw.len())
            .map(|i| {
                if cw.get(i) {
                    Llr::new(-5.0)
                } else {
                    Llr::new(5.0)
                }
            })
            .collect();

        let result = decoder.decode(&llrs);
        assert!(
            result.converged,
            "Should converge for high-SNR encoded message"
        );
        assert_eq!(
            result.decoded_bits, msg,
            "Decoded message must match original"
        );
    }

    #[test]
    fn test_decode_tracks_iteration_count() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component.clone());
        let config = TurboDecoderConfig {
            max_iterations: 3,
            list_size: 2,
            max_queries: 10_000,
            ..TurboDecoderConfig::default()
        };
        let decoder = TurboDecoder::with_config(component, config).unwrap();

        let llrs: Vec<Llr> = vec![Llr::new(5.0); product.n()];
        let result = decoder.decode(&llrs);

        assert!(result.iterations >= 1);
        assert!(result.iterations <= 3);
    }

    #[test]
    fn test_decode_early_termination() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component.clone());

        let config = TurboDecoderConfig {
            max_iterations: 20,
            list_size: 2,
            max_queries: 10_000,
            ..TurboDecoderConfig::default()
        };
        let decoder = TurboDecoder::with_config(component, config).unwrap();

        let llrs: Vec<Llr> = vec![Llr::new(5.0); product.n()];
        let result = decoder.decode(&llrs);

        assert!(result.converged);
        assert!(
            result.iterations < 20,
            "Should terminate early for strong signal, used {} iterations",
            result.iterations
        );
    }

    #[test]
    fn no_early_termination_runs_every_iteration_on_a_valid_word() {
        let component = ExtendedBchComponent::ebch_16_11();
        let llrs = vec![Llr::new(5.0); ProductCode::new(component.clone()).n()];
        let decode = |no_early_termination| {
            let config = TurboDecoderConfig {
                max_iterations: 3,
                engine: ComponentEngine::Bcjr,
                no_early_termination,
                ..TurboDecoderConfig::default()
            };
            TurboDecoder::with_config(component.clone(), config)
                .unwrap()
                .decode(&llrs)
        };
        let (stopped, full) = (decode(false), decode(true));
        assert_eq!((stopped.iterations, stopped.converged), (1, true));
        assert_eq!((full.iterations, full.converged), (3, false));
        assert_eq!(full.decoded_bits, stopped.decoded_bits);
    }

    #[test]
    #[should_panic(expected = "Channel LLR length")]
    fn test_decode_wrong_llr_length_panics() {
        let component = ExtendedBchComponent::ebch_16_11();
        let config = TurboDecoderConfig::default();
        let decoder = TurboDecoder::with_config(component, config).unwrap();
        let llrs: Vec<Llr> = vec![Llr::new(1.0); 100];
        decoder.decode(&llrs);
    }

    #[test]
    fn test_decode_queries_increase_with_noise() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component.clone());
        let config = TurboDecoderConfig {
            max_iterations: 3,
            list_size: 2,
            max_queries: 10_000,
            ..TurboDecoderConfig::default()
        };
        let decoder = TurboDecoder::with_config(component, config).unwrap();

        let llrs_high: Vec<Llr> = vec![Llr::new(10.0); product.n()];
        let result_high = decoder.decode(&llrs_high);

        let llrs_low: Vec<Llr> = vec![Llr::new(2.0); product.n()];
        let result_low = decoder.decode(&llrs_low);

        let (high, low) = (
            result_high.total_queries.unwrap(),
            result_low.total_queries.unwrap(),
        );
        assert!(
            low >= high,
            "Lower SNR should require at least as many queries: high={high}, low={low}"
        );
    }

    #[test]
    fn test_queries_per_bit_computed_correctly() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component.clone());
        let config = TurboDecoderConfig {
            max_iterations: 3,
            list_size: 2,
            max_queries: 10_000,
            ..TurboDecoderConfig::default()
        };
        let decoder = TurboDecoder::with_config(component, config).unwrap();

        let llrs: Vec<Llr> = vec![Llr::new(5.0); product.n()];
        let result = decoder.decode(&llrs);

        let expected = result.total_queries.unwrap() as f64 / product.k() as f64;
        let queries_per_bit = result.queries_per_bit.unwrap();
        assert!(
            (queries_per_bit - expected).abs() < 1e-10,
            "queries_per_bit should equal total_queries / k^2: got {}, expected {}",
            queries_per_bit,
            expected
        );
    }

    #[test]
    fn test_list_bler_threshold_early_termination() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component.clone());

        let config_no_thresh = TurboDecoderConfig {
            max_iterations: 20,
            list_size: 2,
            max_queries: 10_000,
            list_bler_threshold: None,
            ..TurboDecoderConfig::default()
        };
        let decoder_no_thresh =
            TurboDecoder::with_config(component.clone(), config_no_thresh).unwrap();

        let config_with_thresh = TurboDecoderConfig {
            max_iterations: 20,
            list_size: 2,
            max_queries: 10_000,
            list_bler_threshold: Some(0.5),
            ..TurboDecoderConfig::default()
        };
        let decoder_with_thresh = TurboDecoder::with_config(component, config_with_thresh).unwrap();

        let llrs: Vec<Llr> = vec![Llr::new(5.0); product.n()];

        let result_no = decoder_no_thresh.decode(&llrs);
        let result_with = decoder_with_thresh.decode(&llrs);

        assert!(result_no.converged);
        assert!(result_with.converged);

        assert!(
            result_with.iterations <= result_no.iterations,
            "BLER threshold should enable equal or earlier termination: \
             with={}, without={}",
            result_with.iterations,
            result_no.iterations,
        );
    }

    #[test]
    fn test_bcjr_ignores_list_bler_threshold() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component.clone());

        let config = TurboDecoderConfig {
            max_iterations: 5,
            list_size: 2,
            max_queries: 10_000,
            list_bler_threshold: Some(0.5),
            engine: ComponentEngine::Bcjr,
            ..TurboDecoderConfig::default()
        };
        let decoder = TurboDecoder::with_config(component, config).unwrap();

        let llrs: Vec<Llr> = vec![Llr::new(3.0); product.n()];
        let result = decoder.decode(&llrs);

        assert!(result.converged, "BCJR should converge at moderate SNR");
    }

    #[test]
    fn test_decode_ebch_16_7_all_zeros_high_snr() {
        let component = ExtendedBchComponent::ebch_16_7();
        let product = ProductCode::new(component.clone());
        let config = TurboDecoderConfig {
            max_iterations: 5,
            list_size: 2,
            max_queries: 10_000,
            ..TurboDecoderConfig::default()
        };
        let decoder = TurboDecoder::with_config(component, config).unwrap();

        let llrs: Vec<Llr> = vec![Llr::new(5.0); product.n()];
        let result = decoder.decode(&llrs);

        assert!(
            result.converged,
            "eBCH(16,7) should converge for high-SNR all-zeros"
        );
        assert_eq!(result.decoded_bits.len(), product.k());
        assert_eq!(result.decoded_bits.count_ones(), 0);
        assert!(result.queries_per_bit.unwrap() > 0.0);
    }

    #[test]
    fn test_decode_ebch_16_7_nonzero_message() {
        let component = ExtendedBchComponent::ebch_16_7();
        let product = ProductCode::new(component.clone());
        let config = TurboDecoderConfig {
            max_iterations: 5,
            list_size: 2,
            max_queries: 10_000,
            ..TurboDecoderConfig::default()
        };
        let decoder = TurboDecoder::with_config(component, config).unwrap();

        let mut msg = BitVec::zeros(product.k());
        msg.set(0, true);
        msg.set(3, true);
        let cw = product.encode(&msg).unwrap();

        let llrs: Vec<Llr> = (0..cw.len())
            .map(|i| {
                if cw.get(i) {
                    Llr::new(-5.0)
                } else {
                    Llr::new(5.0)
                }
            })
            .collect();

        let result = decoder.decode(&llrs);
        assert!(
            result.converged,
            "eBCH(16,7) should converge for high-SNR message"
        );
        assert_eq!(
            result.decoded_bits, msg,
            "eBCH(16,7) decoded must match original"
        );
    }

    #[test]
    fn test_decode_crc_25_15_all_zeros_high_snr() {
        let component = CrcCode::crc_25_15();
        let product = ProductCode::new(component.clone());
        let config = TurboDecoderConfig {
            max_iterations: 5,
            list_size: 2,
            max_queries: 10_000,
            ..TurboDecoderConfig::default()
        };
        let decoder = TurboDecoder::with_config(component, config).unwrap();

        let llrs: Vec<Llr> = vec![Llr::new(5.0); product.n()];
        let result = decoder.decode(&llrs);

        assert!(
            result.converged,
            "CRC(25,15) should converge for high-SNR all-zeros"
        );
        assert_eq!(result.decoded_bits.len(), product.k());
        assert_eq!(result.decoded_bits.count_ones(), 0);
        assert!(result.queries_per_bit.unwrap() > 0.0);
    }

    #[test]
    fn test_decode_crc_25_15_nonzero_message() {
        let component = CrcCode::crc_25_15();
        let product = ProductCode::new(component.clone());
        let config = TurboDecoderConfig {
            max_iterations: 5,
            list_size: 2,
            max_queries: 10_000,
            ..TurboDecoderConfig::default()
        };
        let decoder = TurboDecoder::with_config(component, config).unwrap();

        let mut msg = BitVec::zeros(product.k());
        msg.set(0, true);
        msg.set(7, true);
        msg.set(14, true);
        let cw = product.encode(&msg).unwrap();

        let llrs: Vec<Llr> = (0..cw.len())
            .map(|i| {
                if cw.get(i) {
                    Llr::new(-5.0)
                } else {
                    Llr::new(5.0)
                }
            })
            .collect();

        let result = decoder.decode(&llrs);
        assert!(
            result.converged,
            "CRC(25,15) should converge for high-SNR message"
        );
        assert_eq!(
            result.decoded_bits, msg,
            "CRC(25,15) decoded must match original"
        );
    }

    #[test]
    fn test_ber_improves_over_iterations() {
        let component = ExtendedBchComponent::ebch_16_11();
        let product = ProductCode::new(component.clone());

        let mut msg = BitVec::zeros(product.k());
        for i in (0..product.k()).step_by(5) {
            msg.set(i, true);
        }
        let cw = product.encode(&msg).unwrap();

        let llrs: Vec<Llr> = (0..cw.len())
            .map(|i| {
                let base = if cw.get(i) { -2.0_f32 } else { 2.0 };
                // Add systematic perturbation (not random, for reproducibility)
                let perturbation = if (i * 7 + 3) % 11 < 3 { -0.5 } else { 0.0 };
                Llr::new(base + perturbation)
            })
            .collect();

        let mut prev_ber = f64::MAX;
        for max_iter in 1..=5 {
            let config = TurboDecoderConfig {
                max_iterations: max_iter,
                list_size: 2,
                max_queries: 10_000,
                ..TurboDecoderConfig::default()
            };
            let decoder = TurboDecoder::with_config(component.clone(), config).unwrap();
            let result = decoder.decode(&llrs);

            let mut bit_errors = 0;
            for i in 0..product.k() {
                if result.decoded_bits.get(i) != msg.get(i) {
                    bit_errors += 1;
                }
            }
            let ber = bit_errors as f64 / product.k() as f64;

            assert!(
                ber <= prev_ber + 1e-10,
                "BER should not increase with more iterations: \
                 iter={}, BER={}, prev_BER={}",
                max_iter,
                ber,
                prev_ber
            );
            prev_ber = ber;
        }
    }
}

#[cfg(test)]
mod proptests {
    use super::*;
    use crate::crc::CrcCode;
    use crate::product::ExtendedBchComponent;
    use crate::traits::block::BlockEncoder;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn prop_encode_produces_valid_codeword_and_roundtrips(
            msg_bits in prop::collection::vec(any::<bool>(), 121)
        ) {
            let component = ExtendedBchComponent::ebch_16_11();
            let product = ProductCode::new(component);
            let mut msg = BitVec::new();
            for bit in msg_bits {
                msg.push_bit(bit);
            }
            let cw = product.encode(&msg).unwrap();
            let matrix = product.flat_to_matrix(&cw);
            prop_assert!(product.is_valid_codeword(&matrix), "Encoded codeword must be valid");
            let extracted = product.extract_message(&matrix);
            prop_assert_eq!(extracted, msg, "Extracted message must match original");
        }

        #[test]
        fn prop_ebch_16_7_encode_roundtrip(
            msg_bits in prop::collection::vec(any::<bool>(), 49)
        ) {
            let component = ExtendedBchComponent::ebch_16_7();
            let product = ProductCode::new(component);
            let mut msg = BitVec::new();
            for bit in msg_bits {
                msg.push_bit(bit);
            }
            let cw = product.encode(&msg).unwrap();
            let matrix = product.flat_to_matrix(&cw);
            prop_assert!(product.is_valid_codeword(&matrix), "eBCH(16,7) codeword must be valid");
            let extracted = product.extract_message(&matrix);
            prop_assert_eq!(extracted, msg, "eBCH(16,7) message must roundtrip");
        }

        #[test]
        fn prop_crc_25_15_encode_roundtrip(
            msg_bits in prop::collection::vec(any::<bool>(), 225)
        ) {
            let component = CrcCode::crc_25_15();
            let product = ProductCode::new(component);
            let mut msg = BitVec::new();
            for bit in msg_bits {
                msg.push_bit(bit);
            }
            let cw = product.encode(&msg).unwrap();
            let matrix = product.flat_to_matrix(&cw);
            prop_assert!(product.is_valid_codeword(&matrix), "CRC(25,15) codeword must be valid");
            let extracted = product.extract_message(&matrix);
            prop_assert_eq!(extracted, msg, "CRC(25,15) message must roundtrip");
        }
    }
}

#[cfg(test)]
mod additional_component_tests {
    use super::*;
    use crate::product::ExtendedBchComponent;
    use crate::traits::block::BlockEncoder;

    #[test]
    fn test_product_code_parameters_ebch_32_26() {
        let comp = ExtendedBchComponent::ebch_32_26();
        let product = ProductCode::new(comp);
        assert_eq!(product.n(), 32 * 32);
        assert_eq!(product.k(), 26 * 26);
    }

    #[test]
    fn test_encode_ebch_32_26_all_zeros() {
        let comp = ExtendedBchComponent::ebch_32_26();
        let product = ProductCode::new(comp);
        let msg = BitVec::zeros(26 * 26);
        let cw = product.encode(&msg).unwrap();
        assert_eq!(cw.len(), 32 * 32);
        assert_eq!(cw.count_ones(), 0);
    }

    #[test]
    fn test_product_code_parameters_ebch_64_57() {
        let comp = ExtendedBchComponent::ebch_64_57();
        let product = ProductCode::new(comp);
        assert_eq!(product.n(), 64 * 64);
        assert_eq!(product.k(), 57 * 57);
    }

    #[test]
    fn test_encode_ebch_64_57_all_zeros() {
        let comp = ExtendedBchComponent::ebch_64_57();
        let product = ProductCode::new(comp);
        let msg = BitVec::zeros(57 * 57);
        let cw = product.encode(&msg).unwrap();
        assert_eq!(cw.len(), 64 * 64);
        assert_eq!(cw.count_ones(), 0);
    }

    #[test]
    fn a_component_beyond_the_trellis_limit_is_refused() {
        let refused = |checks, limit| {
            Some(TurboDecoderError::Component(
                CodeError::TooManyParityChecks { checks, limit },
            ))
        };
        let cpu = TurboDecoderConfig {
            engine: ComponentEngine::Bcjr,
            ..TurboDecoderConfig::default()
        };
        let component = |checks: usize| crate::drm::DrmCode::new(6, 64 - checks);
        assert_eq!(
            TurboDecoder::with_config(component(21), cpu).err(),
            refused(21, 20)
        );
        #[cfg(feature = "hip")]
        {
            let gpu = TurboDecoderConfig {
                engine: ComponentEngine::GpuBcjr,
                ..TurboDecoderConfig::default()
            };
            assert_eq!(
                TurboDecoder::with_config(component(12), gpu).err(),
                refused(12, 11)
            );
        }
    }

    /// The only test of this binary that selects GPU BCJR without `hip`, since
    /// the warning is logged once per process.
    #[cfg(all(not(feature = "hip"), feature = "sim-observability"))]
    #[test]
    fn a_build_without_hip_warns_once_and_decodes_gpu_bcjr_on_the_cpu() {
        let decoder = |engine| {
            let config = TurboDecoderConfig {
                engine,
                ..TurboDecoderConfig::default()
            };
            TurboDecoder::with_config(ExtendedBchComponent::ebch_16_11(), config).unwrap()
        };
        let log = tempfile::NamedTempFile::new().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(std::sync::Mutex::new(log.reopen().unwrap()))
            .finish();
        let (gpu, cpu) = tracing::subscriber::with_default(subscriber, || {
            decoder(ComponentEngine::GpuBcjr);
            (
                decoder(ComponentEngine::GpuBcjr),
                decoder(ComponentEngine::Bcjr),
            )
        });
        let logged = std::fs::read_to_string(log.path()).unwrap();
        assert_eq!(logged.matches("gpu_bcjr").count(), 1, "{logged}");
        assert_eq!(gpu.bcjr().n(), 16);
        let llrs: Vec<Llr> = (0..256)
            .map(|i| Llr::new(if i % 31 == 0 { -0.5 } else { 1.5 }))
            .collect();
        let (gpu, cpu) = (gpu.decode(&llrs), cpu.decode(&llrs));
        assert_eq!(gpu.decoded_bits, cpu.decoded_bits);
        assert_eq!(gpu.iterations, cpu.iterations);
        assert_eq!(gpu.total_queries, None);
    }

    /// The GPU BCJR engine's answer to a HIP failure, at initialization and
    /// per batch, driven by a synthesized `HipError`. These need no device.
    #[cfg(feature = "hip")]
    mod gpu_bcjr_failure {
        use super::*;
        use gf2_kernels_hip::HipError;

        fn cpu_bcjr(component: &ExtendedBchComponent) -> BcjrDecoder {
            BcjrDecoder::new(&component.parity_check_matrix().unwrap()).unwrap()
        }

        fn recoverable_failures() -> [HipError; 2] {
            [
                HipError::OutOfMemory {
                    device_id: gf2_kernels_hip::host::DeviceId::default(),
                    bytes_requested: 1 << 40,
                },
                HipError::UnsupportedArch {
                    gcn_arch_name: "gfx908".to_owned(),
                },
            ]
        }

        fn fatal_failures() -> [HipError; 3] {
            [
                HipError::Hip {
                    code: 700,
                    context: "hipDeviceSynchronize",
                },
                HipError::NoDevice,
                HipError::Gf7LutsUnregistered,
            ]
        }

        /// A nonzero codeword's LLRs with varied confidence and four weak
        /// sign errors, so the turbo loop runs several half-iterations.
        fn noisy_llrs(product: &ProductCode<ExtendedBchComponent>) -> Vec<Llr> {
            let mut msg = BitVec::zeros(product.k());
            for bit in [0, 1, 10, 57, 99] {
                msg.set(bit, true);
            }
            let cw = product.encode(&msg).unwrap();
            (0..cw.len())
                .map(|i| {
                    let magnitude = 1.0 + (i % 5) as f32 * 0.5;
                    let sign = if cw.get(i) { -1.0 } else { 1.0 };
                    if [3, 40, 77, 130].contains(&i) {
                        Llr::new(-0.5 * sign)
                    } else {
                        Llr::new(magnitude * sign)
                    }
                })
                .collect()
        }

        #[test]
        fn a_recoverable_initialization_failure_decodes_like_the_cpu_decoder() {
            let component = ExtendedBchComponent::ebch_16_11();
            let product = ProductCode::new(component.clone());
            let gpu_config = TurboDecoderConfig {
                max_iterations: 8,
                engine: ComponentEngine::GpuBcjr,
                ..TurboDecoderConfig::default()
            };
            let cpu = TurboDecoder::with_config(
                component.clone(),
                TurboDecoderConfig {
                    engine: ComponentEngine::Bcjr,
                    ..gpu_config.clone()
                },
            )
            .unwrap();
            let llrs = noisy_llrs(&product);
            let expected = cpu.decode(&llrs);

            for failure in recoverable_failures() {
                let siso = gpu_bcjr_engine(Err(failure.into()), cpu_bcjr(&component))
                    .expect("a recoverable failure selects the CPU path");
                let observed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let decoder =
                    TurboDecoder::with_engine(component.clone(), gpu_config.clone(), siso)
                        .on_gpu_fallback({
                            let observed = std::sync::Arc::clone(&observed);
                            move || observed.store(true, std::sync::atomic::Ordering::Relaxed)
                        });
                assert!(observed.load(std::sync::atomic::Ordering::Relaxed));
                let result = decoder
                    .try_decode(&llrs)
                    .expect("the CPU path reports no device failure");

                assert_eq!(result.decoded_bits, expected.decoded_bits);
                assert_eq!(result.iterations, expected.iterations);
                assert_eq!(result.converged, expected.converged);
            }
        }

        #[test]
        fn a_fatal_initialization_failure_is_returned() {
            let component = ExtendedBchComponent::ebch_16_11();
            for failure in fatal_failures() {
                let code = failure.code();
                let result = gpu_bcjr_engine(Err(failure.into()), cpu_bcjr(&component));
                assert!(
                    matches!(&result, Err(TurboDecoderError::Device(error)) if error.code() == code),
                    "HIP error {code} stays explicit"
                );
            }
        }

        fn row_inputs() -> Vec<Vec<f32>> {
            (0..16)
                .map(|row| {
                    (0..16)
                        .map(|col| if (row + col) % 7 == 0 { -1.5 } else { 2.0 })
                        .collect()
                })
                .collect()
        }

        #[test]
        fn a_recoverable_batch_failure_decodes_the_batch_on_the_cpu() {
            let component = ExtendedBchComponent::ebch_16_11();
            let cpu = cpu_bcjr(&component);
            let inputs = row_inputs();

            for failure in recoverable_failures() {
                let mut observed = false;
                let results = gpu_batch_or_cpu(Err(failure), &cpu, &inputs, || observed = true)
                    .expect("a recoverable failure selects the CPU path");
                assert!(observed);

                assert_eq!(results.len(), inputs.len());
                for (result, input) in results.iter().zip(&inputs) {
                    let llrs: Vec<Llr> = input.iter().map(|&v| Llr::new(v)).collect();
                    let expected = cpu.decode_siso(&llrs);
                    assert_eq!(result.app_llrs, expected.app_llrs);
                    assert_eq!(result.extrinsic_llrs, expected.extrinsic_llrs);
                }
            }
        }

        #[test]
        fn successful_device_batch_does_not_report_cpu_fallback() {
            let cpu = cpu_bcjr(&ExtendedBchComponent::ebch_16_11());
            let output = (vec![vec![1.0; 16]], vec![vec![0.5; 16]]);
            let results = gpu_batch_or_cpu(Ok(output), &cpu, &[vec![1.0; 16]], || {
                panic!("unexpected fallback")
            })
            .unwrap();
            assert_eq!(results.len(), 1);
        }

        #[test]
        fn a_fatal_batch_failure_is_returned() {
            let component = ExtendedBchComponent::ebch_16_11();
            let cpu = cpu_bcjr(&component);
            for failure in fatal_failures() {
                let code = failure.code();
                let result = gpu_batch_or_cpu(Err(failure), &cpu, &row_inputs(), || {
                    panic!("unexpected fallback")
                });
                assert!(
                    matches!(&result, Err(error) if error.code() == code),
                    "HIP error {code} stays explicit"
                );
            }
        }
    }
}
