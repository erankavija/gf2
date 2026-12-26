//! GPU kernels of the gf2 workspace, built with HIP on ROCm: batch kernels for
//! BCJR decoding, Gray-QAM soft demapping, LDPC belief propagation, ChaCha20
//! AWGN generation, and, under the `hip` feature, BCH syndrome evaluation and
//! F_3/F_5/F_7 permanents.
//!
//! # Requirements
//!
//! - ROCm with `hipcc`; the tests run against ROCm 7.2.4 (HIP 7.2.53211).
//! - An AMD GPU with the gfx1030 ISA for the linked kernels, which `build.rs`
//!   compiles for gfx1030 only. [`host::GfxTarget::detect`] returns
//!   [`HipError::UnsupportedArch`] for other device architectures.

pub(crate) mod ffi;

pub mod host;

pub mod launch_chacha20_awgn;

#[doc(inline)]
pub use launch_chacha20_awgn::{AwgnStreamScratch, GpuChaChaAwgn};

pub mod launch_ldpc_bp;

#[doc(inline)]
pub use launch_ldpc_bp::{GpuBpAlgorithm, GpuLdpcBp, LdpcGraphLayout, LdpcStreamScratch};

#[cfg(feature = "hip")]
pub mod launch_bch_syndrome;

#[cfg(feature = "hip")]
#[doc(inline)]
pub use launch_bch_syndrome::{BchFieldTables, GpuBchSyndrome};

#[cfg(feature = "hip")]
pub mod permanent;

use std::ffi::{c_int, c_void};
use std::ptr;

use host::{DeviceBuffer, DeviceId, HipStream, PinnedHostBuffer};

/// Error type for HIP operations.
///
/// If a fatal enqueue error is followed by a failed cleanup wait, the call
/// returns the enqueue error. The failed wait retains the allocations pending on
/// that stream or device, and later safe calls using them return that wait error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HipError {
    /// A HIP API call failed with a non-zero `hipError_t` code.
    Hip {
        /// HIP error code (0 = hipSuccess; never stored here).
        code: i32,
        /// Name of the HIP API call that failed.
        context: &'static str,
    },
    /// A device allocation failed because the device is out of memory.
    OutOfMemory {
        /// The HIP device that ran out of memory.
        device_id: DeviceId,
        /// The allocation size, in bytes, that failed.
        bytes_requested: usize,
    },
    /// No HIP device is visible to the runtime (`hipGetDeviceCount() == 0`).
    NoDevice,
    /// The linked kernels target a different gfx architecture.
    UnsupportedArch {
        /// The device's GCN arch name as reported by `gcnArchName` (e.g.
        /// `"gfx942:sramecc+:xnack-"`).
        gcn_arch_name: String,
    },
    /// An F_7 permanent was launched before
    /// `permanent::init_permanent_gf7_from_slices` registered its tables.
    Gf7LutsUnregistered,
}

impl HipError {
    /// Returns the underlying `hipError_t` code for a [`HipError::Hip`], or the
    /// canonical sentinel for each typed variant: `hipErrorOutOfMemory` (2),
    /// `hipErrorNoDevice` (100), `hipErrorInvalidDevice` (101), or
    /// `hipErrorNotInitialized` (3) for [`HipError::Gf7LutsUnregistered`]. Never
    /// returns `0` (which means `hipSuccess`).
    pub fn code(&self) -> i32 {
        match self {
            HipError::Hip { code, .. } => *code,
            HipError::OutOfMemory { .. } => 2,
            HipError::NoDevice => 100,
            HipError::UnsupportedArch { .. } => 101,
            HipError::Gf7LutsUnregistered => 3,
        }
    }

    /// Reports whether a caller may answer this failure with a safe fallback
    /// (`@/inv/accelerator-safe-fallback`): [`HipError::OutOfMemory`] and
    /// [`HipError::UnsupportedArch`] are recoverable; [`HipError::NoDevice`] and
    /// [`HipError::Hip`] are fatal, and so is [`HipError::Gf7LutsUnregistered`],
    /// a caller mistake that a fallback would hide.
    pub fn is_recoverable(&self) -> bool {
        match self {
            HipError::OutOfMemory { .. } | HipError::UnsupportedArch { .. } => true,
            HipError::Hip { .. } | HipError::NoDevice | HipError::Gf7LutsUnregistered => false,
        }
    }
}

impl std::fmt::Display for HipError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HipError::Hip { code, context } => {
                write!(f, "HIP error {code} in {context}")
            }
            HipError::OutOfMemory {
                device_id,
                bytes_requested,
            } => write!(
                f,
                "HIP out of memory on device {device_id}: {bytes_requested} bytes requested"
            ),
            HipError::NoDevice => write!(f, "no HIP device visible to the runtime"),
            HipError::UnsupportedArch { gcn_arch_name } => write!(
                f,
                "unsupported gfx arch '{gcn_arch_name}': no linked kernels for this architecture"
            ),
            HipError::Gf7LutsUnregistered => {
                write!(
                    f,
                    "F_7 permanent launched before its tables were registered"
                )
            }
        }
    }
}

impl std::error::Error for HipError {}

/// `hipError_t` code for `hipErrorOutOfMemory` (== `hipErrorMemoryAllocation`).
pub(crate) const HIP_ERROR_OUT_OF_MEMORY: i32 = 2;

/// `hipError_t` code for `hipErrorNotReady` (async work still pending).
pub(crate) const HIP_ERROR_NOT_READY: i32 = 600;

pub(crate) fn check_hip(code: i32, context: &'static str) -> Result<(), HipError> {
    if code == 0 {
        #[cfg(all(test, feature = "hip"))]
        host::completion::seam::after_hip_call(context)?;
        Ok(())
    } else {
        Err(HipError::Hip { code, context })
    }
}

/// Panics unless every size fits the `c_int` of a kernel argument. A launcher
/// checks its sizes once, so each launch within them narrows without loss.
pub(crate) fn check_kernel_sizes(sizes: &[usize]) {
    for &size in sizes {
        c_int::try_from(size).expect("kernel size exceeds c_int");
    }
}

/// Maximum trellis states supported by the GPU kernel's shared memory arrays.
/// The kernel statically allocates `__shared__ float alpha[MAX_STATES]`.
pub const MAX_GPU_STATES: usize = 2048;

/// Extracts parity-check matrix columns as u32 bitmasks: element `j` has bit
/// `i` set iff `H[i][j] == 1`.
///
/// # Panics
///
/// Panics if the matrix has more than 32 rows.
pub fn extract_h_cols(h: &gf2_core::BitMatrix) -> Vec<u32> {
    h.cols_as_u32_masks()
}

/// Why a [`GpuBcjrBatch`] cannot be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuBcjrError {
    /// The syndrome trellis has more than [`MAX_GPU_STATES`] states.
    TooManyStates {
        /// Parity checks `n - k` of the code, whose trellis has `2^(n-k)`
        /// states.
        checks: usize,
    },
    /// The device is missing or unsupported, or an allocation or upload failed.
    Device(HipError),
}

impl std::fmt::Display for GpuBcjrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooManyStates { checks } => write!(
                f,
                "a trellis of 2^{checks} states exceeds the {MAX_GPU_STATES} of the GPU kernel"
            ),
            Self::Device(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for GpuBcjrError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::TooManyStates { .. } => None,
            Self::Device(error) => Some(error),
        }
    }
}

impl From<HipError> for GpuBcjrError {
    fn from(error: HipError) -> Self {
        Self::Device(error)
    }
}

/// Why a [`GpuGrayQamDemapper`] cannot be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuGrayQamError {
    /// The kernel serves 1, 2, 4, 6 or 8 bits per symbol.
    BitsPerSymbol {
        /// Requested bits per symbol.
        m: u8,
    },
    /// The device is missing or unsupported, or an allocation or upload failed.
    Device(HipError),
}

impl std::fmt::Display for GpuGrayQamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BitsPerSymbol { m } => write!(
                f,
                "the GPU demapper serves 1, 2, 4, 6 or 8 bits per symbol, not {m}"
            ),
            Self::Device(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for GpuGrayQamError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::BitsPerSymbol { .. } => None,
            Self::Device(error) => Some(error),
        }
    }
}

impl From<HipError> for GpuGrayQamError {
    fn from(error: HipError) -> Self {
        Self::Device(error)
    }
}

/// GPU-accelerated batch BCJR decoder.
///
/// Holds persistent device allocations for the trellis columns and workspace
/// buffers. Reusable across multiple `decode_batch` calls.
pub struct GpuBcjrBatch {
    d_h_cols: DeviceBuffer<u32>,
    d_llrs: DeviceBuffer<f32>,
    d_app: DeviceBuffer<f32>,
    d_alpha_ws: DeviceBuffer<f32>,
    n: usize,
    k: usize,
    num_states: usize,
    max_batch: usize,
    device_id: DeviceId,
}

impl std::fmt::Debug for GpuBcjrBatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GpuBcjrBatch")
            .field("n", &self.n)
            .field("k", &self.k)
            .field("num_states", &self.num_states)
            .field("max_batch", &self.max_batch)
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

impl GpuBcjrBatch {
    /// Pre-allocates memory on `device_id` for up to `max_batch` simultaneous BCJR
    /// decodes and uploads the trellis columns.
    ///
    /// `h_cols` holds the `n` parity-check matrix columns as u32 bitmasks
    /// (see [`extract_h_cols`]); `k` is the message length.
    ///
    /// # Errors
    ///
    /// Returns [`GpuBcjrError::TooManyStates`] if `2^(n-k) > MAX_GPU_STATES`,
    /// and [`GpuBcjrError::Device`] with the error from
    /// [`host::GfxTarget::detect_device`], a device allocation or the trellis
    /// upload.
    ///
    /// # Panics
    ///
    /// Panics if `h_cols.len() != n`, if `k > n`, or if `n` or `max_batch`
    /// exceeds `i32::MAX`.
    ///
    /// # Complexity
    ///
    /// O(max_batch * n * 2^(n-k)) device memory.
    pub fn new(
        h_cols: &[u32],
        n: usize,
        k: usize,
        max_batch: usize,
        device_id: DeviceId,
    ) -> Result<Self, GpuBcjrError> {
        assert_eq!(h_cols.len(), n);
        assert!(k <= n, "message length {k} exceeds codeword length {n}");
        let checks = n - k;
        if checks > MAX_GPU_STATES.ilog2() as usize {
            return Err(GpuBcjrError::TooManyStates { checks });
        }
        let num_states = 1usize << checks;
        check_kernel_sizes(&[n, max_batch]);

        host::GfxTarget::detect_device(device_id)?;
        let d_h_cols = DeviceBuffer::new(n, device_id)?;
        let d_llrs = DeviceBuffer::new(max_batch * n, device_id)?;
        let d_app = DeviceBuffer::new(max_batch * n, device_id)?;
        let d_alpha_ws = DeviceBuffer::new(max_batch * (n + 1) * num_states, device_id)?;

        d_h_cols.copy_from_host(h_cols)?;

        Ok(Self {
            d_h_cols,
            d_llrs,
            d_app,
            d_alpha_ws,
            n,
            k,
            num_states,
            max_batch,
            device_id,
        })
    }

    /// Returns the codeword length.
    pub fn n(&self) -> usize {
        self.n
    }

    /// Returns the message length.
    pub fn k(&self) -> usize {
        self.k
    }

    /// Returns the maximum batch size.
    pub fn max_batch(&self) -> usize {
        self.max_batch
    }

    /// Decodes a batch of SISO inputs, each a combined LLR vector of length
    /// `n`, and returns `(app_llrs, extrinsic_llrs)` with one length-`n`
    /// vector per input.
    ///
    /// # Errors
    ///
    /// Returns `HipError` on device communication failure.
    /// A failed device wait retains pending default-stream storage for the life of the
    /// process. Later default-stream submissions and device waits on that device return
    /// the saved cause.
    ///
    /// # Panics
    ///
    /// Panics if `inputs.len() > max_batch` or any input length != n.
    ///
    /// # Complexity
    ///
    /// O(batch_size * n * num_states) GPU work.
    #[allow(clippy::type_complexity)]
    pub fn decode_batch(
        &self,
        inputs: &[Vec<f32>],
    ) -> Result<(Vec<Vec<f32>>, Vec<Vec<f32>>), HipError> {
        let batch_size = inputs.len();
        assert!(
            batch_size <= self.max_batch,
            "batch size {} exceeds max {}",
            batch_size,
            self.max_batch
        );

        if batch_size == 0 {
            return Ok((vec![], vec![]));
        }

        let n = self.n;
        for (i, inp) in inputs.iter().enumerate() {
            assert_eq!(
                inp.len(),
                n,
                "input {} has length {}, expected {}",
                i,
                inp.len(),
                n
            );
        }

        let mut flat_llrs: Vec<f32> = Vec::with_capacity(batch_size * n);
        for inp in inputs {
            flat_llrs.extend_from_slice(inp);
        }
        let device = host::DefaultStream::select(self.device_id)?;
        let operands = [
            self.d_llrs.owner(),
            self.d_h_cols.owner(),
            self.d_app.owner(),
            self.d_alpha_ws.owner(),
        ];
        device.run(operands, || {
            self.d_llrs.copy_from_host(&flat_llrs)?;

            // SAFETY: All device pointers were allocated in `new()` with sufficient
            // size for `max_batch` decodes. `batch_size <= max_batch` is asserted above.
            // The kernel reads from d_llrs/d_h_cols and writes to d_app/d_alpha_ws.
            check_hip(
                unsafe {
                    ffi::launch_bcjr_batch(
                        self.d_llrs.as_ptr() as *const f32,
                        self.d_h_cols.as_ptr() as *const u32,
                        self.d_app.as_mut_ptr() as *mut f32,
                        self.d_alpha_ws.as_mut_ptr() as *mut f32,
                        batch_size as i32,
                        n as i32,
                        self.num_states as i32,
                        ptr::null_mut(), // default stream
                    )
                },
                "launch_bcjr_batch",
            )
        })?;

        let mut flat_app = vec![0.0f32; batch_size * n];
        self.d_app.copy_to_host(&mut flat_app)?;

        let mut app_out = Vec::with_capacity(batch_size);
        let mut ext_out = Vec::with_capacity(batch_size);
        for i in 0..batch_size {
            let app_slice = &flat_app[i * n..(i + 1) * n];
            let inp_slice = &inputs[i];
            let app_vec: Vec<f32> = app_slice.to_vec();
            let ext_vec: Vec<f32> = app_slice
                .iter()
                .zip(inp_slice.iter())
                .map(|(&a, &l)| a - l)
                .collect();
            app_out.push(app_vec);
            ext_out.push(ext_vec);
        }

        Ok((app_out, ext_out))
    }
}

/// GPU batch Gray square-QAM / BPSK soft demapper (max-log).
///
/// Under AWGN with independent I/Q noise the per-symbol 2D max-log decomposes
/// into two 1D Gray-PAM max-log LLRs of size `sqrt(M)` each, so the cost is
/// `O(num_symbols * sqrt(M) * m)`. The kernel implements the max-log variant
/// for Gray square-QAM and BPSK only.
///
/// The device-side `pam_levels` table and the input / output buffers are
/// allocated once at construction for up to `max_batch` symbols.
/// [`demap_batch`](GpuGrayQamDemapper::demap_batch) runs on the default stream
/// with synchronous transfers;
/// [`demap_batch_on_stream`](GpuGrayQamDemapper::demap_batch_on_stream) orders
/// the launch and every transfer on a caller-owned [`host::HipStream`].
/// `test_demap_on_stream_matches_default_stream` checks on a 16-QAM batch that
/// both return bit-identical LLRs.
pub struct GpuGrayQamDemapper {
    d_rx_i: DeviceBuffer<f32>,
    d_rx_q: DeviceBuffer<f32>,
    d_gain_i: DeviceBuffer<f32>,
    d_gain_q: DeviceBuffer<f32>,
    d_noise_var: DeviceBuffer<f32>,
    d_pam_levels: DeviceBuffer<f32>,
    d_out_llrs: DeviceBuffer<f32>,
    axis_len: usize,
    m: u8,
    m_half: u8,
    is_bpsk: bool,
    max_batch: usize,
    device_id: DeviceId,
}

impl std::fmt::Debug for GpuGrayQamDemapper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GpuGrayQamDemapper")
            .field("m", &self.m)
            .field("max_batch", &self.max_batch)
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

/// Pinned host staging for [`GpuGrayQamDemapper::demap_batch_on_stream`].
///
/// A synchronous `hipMemcpy` executes on the NULL stream and serializes
/// against every other blocking stream on the device, so the stream path
/// stages all transfers through these page-locked buffers with
/// `hipMemcpyAsync`. A scratch is sized for one demapper's `max_batch` / `m`
/// and is `Send`-only: one per worker thread.
///
/// A call whose stream wait fails keeps the staging allocated for the life of
/// the process; every later call with this scratch returns that failure.
pub struct DemapStreamScratch {
    rx_i: PinnedHostBuffer<f32>,
    rx_q: PinnedHostBuffer<f32>,
    gain_i: PinnedHostBuffer<f32>,
    gain_q: PinnedHostBuffer<f32>,
    noise_var: PinnedHostBuffer<f32>,
    out_llrs: PinnedHostBuffer<f32>,
    max_batch: usize,
    m: u8,
}

impl std::fmt::Debug for DemapStreamScratch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DemapStreamScratch")
            .field("m", &self.m)
            .field("max_batch", &self.max_batch)
            .finish_non_exhaustive()
    }
}

impl DemapStreamScratch {
    /// The `max_batch` of the [`GpuGrayQamDemapper`] this scratch was sized for.
    #[must_use]
    pub fn max_batch(&self) -> usize {
        self.max_batch
    }

    /// The bits-per-symbol `m` of the [`GpuGrayQamDemapper`] this scratch was
    /// sized for.
    #[must_use]
    pub fn m(&self) -> u8 {
        self.m
    }

    fn owners(&self) -> [Option<&host::alloc::Owner>; 6] {
        [
            self.rx_i.owner(),
            self.rx_q.owner(),
            self.gain_i.owner(),
            self.gain_q.owner(),
            self.noise_var.owner(),
            self.out_llrs.owner(),
        ]
    }
}

impl GpuGrayQamDemapper {
    /// Constructs a demapper on `device_id` for a fixed Gray square-QAM / BPSK
    /// preset and uploads the PAM level table.
    ///
    /// `pam_levels` holds the post-normalization Gray-PAM levels shared by the
    /// I and Q axes: `1 << (m / 2)` entries for QAM, `2` for BPSK. `max_batch`
    /// is the maximum number of symbols per `demap_batch` call.
    ///
    /// # Errors
    ///
    /// Returns [`GpuGrayQamError::BitsPerSymbol`] if `m` is not one of 1, 2, 4,
    /// 6 and 8, and [`GpuGrayQamError::Device`] if device allocation or the
    /// `pam_levels` upload fails.
    ///
    /// # Panics
    ///
    /// Panics if `pam_levels` has the wrong length for `m`, or if `max_batch`
    /// exceeds `i32::MAX`.
    ///
    /// # Complexity
    ///
    /// O(`max_batch * m`) device memory.
    pub fn new(
        pam_levels: &[f32],
        m: u8,
        max_batch: usize,
        device_id: DeviceId,
    ) -> Result<Self, GpuGrayQamError> {
        if !matches!(m, 1 | 2 | 4 | 6 | 8) {
            return Err(GpuGrayQamError::BitsPerSymbol { m });
        }
        let is_bpsk = m == 1;
        let (m_half, axis_len) = if is_bpsk {
            (0u8, 2usize)
        } else {
            (m / 2, 1usize << (m / 2))
        };
        assert_eq!(
            pam_levels.len(),
            axis_len,
            "GpuGrayQamDemapper::new: pam_levels.len() = {} != expected axis_len = {axis_len}",
            pam_levels.len()
        );
        check_kernel_sizes(&[max_batch]);

        let d_rx_i = DeviceBuffer::new(max_batch, device_id)?;
        let d_rx_q = DeviceBuffer::new(max_batch, device_id)?;
        let d_gain_i = DeviceBuffer::new(max_batch, device_id)?;
        let d_gain_q = DeviceBuffer::new(max_batch, device_id)?;
        let d_noise_var = DeviceBuffer::new(max_batch, device_id)?;
        let d_pam_levels = DeviceBuffer::new(axis_len, device_id)?;
        let d_out_llrs = DeviceBuffer::new(max_batch * m as usize, device_id)?;

        d_pam_levels.copy_from_host(pam_levels)?;

        Ok(Self {
            d_rx_i,
            d_rx_q,
            d_gain_i,
            d_gain_q,
            d_noise_var,
            d_pam_levels,
            d_out_llrs,
            axis_len,
            m,
            m_half,
            is_bpsk,
            max_batch,
            device_id,
        })
    }

    /// Returns the bits-per-symbol `m` this demapper was constructed for.
    pub fn m(&self) -> u8 {
        self.m
    }

    /// Returns the maximum batch size.
    pub fn max_batch(&self) -> usize {
        self.max_batch
    }

    /// Demaps a batch of received symbols into max-log LLRs on the GPU.
    ///
    /// Returns `num_symbols * m` LLRs in symbol-major, MSB-first layout: for
    /// QAM the first `m/2` bits of each symbol are the I-axis Gray-PAM label
    /// (MSB = coarsest level), followed by `m/2` Q-axis bits. `rx_i` / `rx_q`
    /// define `num_symbols`; `gain_i` / `gain_q` are the per-symbol complex
    /// channel gain (both `None` for AWGN); `noise_var` is the per-symbol
    /// `N0 = 2 sigma^2`.
    ///
    /// # Errors
    ///
    /// Returns [`HipError`] on device memcpy, kernel launch, or
    /// synchronization failures.
    /// A failed device wait retains pending default-stream storage for the life of the
    /// process. Later default-stream submissions and device waits on that device return
    /// the saved cause.
    ///
    /// # Panics
    ///
    /// Panics if `num_symbols > max_batch`, if `rx_i` / `rx_q` / `noise_var`
    /// or a supplied gain have mismatched lengths, or if exactly one of
    /// `gain_i` / `gain_q` is `Some`.
    ///
    /// # Complexity
    ///
    /// O(`num_symbols * axis_len * m`) GPU work.
    pub fn demap_batch(
        &self,
        rx_i: &[f32],
        rx_q: &[f32],
        gain_i: Option<&[f32]>,
        gain_q: Option<&[f32]>,
        noise_var: &[f32],
    ) -> Result<Vec<f32>, HipError> {
        self.demap_inner(rx_i, rx_q, gain_i, gain_q, noise_var, None)
    }

    /// Allocates the pinned host staging
    /// [`demap_batch_on_stream`](Self::demap_batch_on_stream) requires.
    ///
    /// # Errors
    ///
    /// Returns [`HipError`] if a pinned allocation fails (an OOM is
    /// [`HipError::OutOfMemory`]).
    ///
    /// # Complexity
    ///
    /// O(`max_batch * m`) pinned host memory.
    pub fn new_stream_scratch(&self) -> Result<DemapStreamScratch, HipError> {
        Ok(DemapStreamScratch {
            rx_i: PinnedHostBuffer::new(self.max_batch, self.device_id)?,
            rx_q: PinnedHostBuffer::new(self.max_batch, self.device_id)?,
            gain_i: PinnedHostBuffer::new(self.max_batch, self.device_id)?,
            gain_q: PinnedHostBuffer::new(self.max_batch, self.device_id)?,
            noise_var: PinnedHostBuffer::new(self.max_batch, self.device_id)?,
            out_llrs: PinnedHostBuffer::new(self.max_batch * self.m as usize, self.device_id)?,
            max_batch: self.max_batch,
            m: self.m,
        })
    }

    /// Like [`demap_batch`](Self::demap_batch), with the kernel launch and
    /// every transfer enqueued on the caller-owned `stream` and completion
    /// awaited with [`host::HipStream::synchronize`] before it returns.
    /// `scratch` comes from [`new_stream_scratch`](Self::new_stream_scratch).
    ///
    /// # Errors
    ///
    /// Returns [`HipError`] on device memcpy, kernel launch, or stream
    /// synchronization failure. If a prior wait on `stream` failed, this call
    /// returns its saved cause without calling HIP.
    ///
    /// # Panics
    ///
    /// Same as [`demap_batch`](Self::demap_batch), plus if `scratch` was sized
    /// for a different demapper (`max_batch` / `m` mismatch).
    #[allow(clippy::too_many_arguments)]
    pub fn demap_batch_on_stream(
        &self,
        rx_i: &[f32],
        rx_q: &[f32],
        gain_i: Option<&[f32]>,
        gain_q: Option<&[f32]>,
        noise_var: &[f32],
        stream: &HipStream,
        scratch: &mut DemapStreamScratch,
    ) -> Result<Vec<f32>, HipError> {
        self.demap_inner(
            rx_i,
            rx_q,
            gain_i,
            gain_q,
            noise_var,
            Some((stream, scratch)),
        )
    }

    fn operands<'a>(
        &'a self,
        scratch: Option<&'a DemapStreamScratch>,
    ) -> impl Iterator<Item = Option<&'a host::alloc::Owner>> + Clone {
        [
            self.d_rx_i.owner(),
            self.d_rx_q.owner(),
            self.d_gain_i.owner(),
            self.d_gain_q.owner(),
            self.d_noise_var.owner(),
            self.d_out_llrs.owner(),
            self.d_pam_levels.owner(),
        ]
        .into_iter()
        .chain(scratch.map(DemapStreamScratch::owners).unwrap_or([None; 6]))
    }

    /// `io == None` is the default-stream path; `io == Some((stream, scratch))`
    /// orders the launch and every pinned-staged transfer on `stream`.
    fn demap_inner(
        &self,
        rx_i: &[f32],
        rx_q: &[f32],
        gain_i: Option<&[f32]>,
        gain_q: Option<&[f32]>,
        noise_var: &[f32],
        io: Option<(&HipStream, &mut DemapStreamScratch)>,
    ) -> Result<Vec<f32>, HipError> {
        // Split the optional stream context once: `stream` is a copied shared
        // borrow (used for the launch handle and synchronize), `staging` keeps
        // the unique borrow over the pinned buffers.
        let (stream, mut staging): (Option<&HipStream>, Option<&mut DemapStreamScratch>) = match io
        {
            Some((s, sc)) => (Some(s), Some(sc)),
            None => (None, None),
        };
        let default;
        let target = match stream {
            Some(stream) => host::completion::CompletionTarget::Explicit(stream),
            None => {
                default = host::DefaultStream::select(self.device_id)?;
                default.target()
            }
        };
        let pending;
        let mut submission = target.state().admit()?;
        let operands = self.operands(staging.as_deref());
        host::completion::check_owners(operands)?;
        if let Some(scratch) = staging.as_deref() {
            assert_eq!(
                scratch.max_batch, self.max_batch,
                "DemapStreamScratch max_batch {} does not match demapper max_batch {}",
                scratch.max_batch, self.max_batch
            );
            assert_eq!(
                scratch.m, self.m,
                "DemapStreamScratch m {} does not match demapper m {}",
                scratch.m, self.m
            );
        }
        let stream_raw: *mut c_void = stream.map_or(ptr::null_mut(), HipStream::as_raw);

        let num_symbols = rx_i.len();
        assert_eq!(
            rx_q.len(),
            num_symbols,
            "GpuGrayQamDemapper::demap_batch: rx_i.len() ({}) != rx_q.len() ({})",
            num_symbols,
            rx_q.len()
        );
        assert_eq!(
            noise_var.len(),
            num_symbols,
            "GpuGrayQamDemapper::demap_batch: rx_i.len() ({}) != noise_var.len() ({})",
            num_symbols,
            noise_var.len()
        );
        assert!(
            num_symbols <= self.max_batch,
            "GpuGrayQamDemapper::demap_batch: num_symbols {num_symbols} > max_batch {}",
            self.max_batch
        );
        let gains_present = match (gain_i, gain_q) {
            (Some(gi), Some(gq)) => {
                assert_eq!(
                    gi.len(),
                    num_symbols,
                    "GpuGrayQamDemapper::demap_batch: gain_i.len() ({}) != num_symbols ({})",
                    gi.len(),
                    num_symbols
                );
                assert_eq!(
                    gq.len(),
                    num_symbols,
                    "GpuGrayQamDemapper::demap_batch: gain_q.len() ({}) != num_symbols ({})",
                    gq.len(),
                    num_symbols
                );
                true
            }
            (None, None) => false,
            _ => panic!(
                "GpuGrayQamDemapper::demap_batch: gain_i and gain_q must both be Some or both be None"
            ),
        };

        if num_symbols == 0 {
            return Ok(Vec::new());
        }

        let out_len = num_symbols * self.m as usize;
        let mut out = vec![0.0f32; out_len];
        // The stream owns every kernel operand and copy endpoint. Input staging
        // is filled before enqueue, and host readback follows the guard's wait.
        submission.register(self.operands(staging.as_deref()));
        pending = target.completion();
        let enqueued = (|| -> Result<(), HipError> {
            let upload = |device: &DeviceBuffer<f32>,
                          staged: Option<&mut PinnedHostBuffer<f32>>,
                          payload: &[f32]| match (stream, staged) {
                (Some(stream), Some(staged)) => {
                    staged.as_mut_slice()[..payload.len()].copy_from_slice(payload);
                    // SAFETY: the stream owns both endpoints, and each staging
                    // buffer is written once per call, before its copy.
                    unsafe { device.copy_from_pinned_async(staged, stream) }
                }
                _ => device.copy_from_host(payload),
            };
            let mut staged = staging.as_deref_mut();
            upload(&self.d_rx_i, staged.as_mut().map(|s| &mut s.rx_i), rx_i)?;
            upload(&self.d_rx_q, staged.as_mut().map(|s| &mut s.rx_q), rx_q)?;
            upload(
                &self.d_noise_var,
                staged.as_mut().map(|s| &mut s.noise_var),
                noise_var,
            )?;
            if let (Some(gi), Some(gq)) = (gain_i, gain_q) {
                upload(&self.d_gain_i, staged.as_mut().map(|s| &mut s.gain_i), gi)?;
                upload(&self.d_gain_q, staged.as_mut().map(|s| &mut s.gain_q), gq)?;
            }

            // SAFETY: all device pointers originate from `DeviceBuffer::new`
            // and are sized for `max_batch` symbols; `num_symbols <= max_batch`
            // is asserted above. The gain pointers are null when
            // `gains_present == 0`, in which case the kernel does not
            // dereference them (see hip/gray_qam_demapper.hip). `stream_raw` is
            // either null (default stream) or the caller's live stream handle.
            let (gain_i_ptr, gain_q_ptr) = if gains_present {
                (
                    self.d_gain_i.as_ptr() as *const f32,
                    self.d_gain_q.as_ptr() as *const f32,
                )
            } else {
                (ptr::null::<f32>(), ptr::null::<f32>())
            };
            #[cfg(all(test, feature = "hip"))]
            if let Some(stream) = stream {
                host::completion::seam::kernel(
                    stream,
                    [
                        self.d_rx_i.allocation(),
                        self.d_rx_q.allocation(),
                        self.d_gain_i.allocation().filter(|_| gains_present),
                        self.d_gain_q.allocation().filter(|_| gains_present),
                        self.d_noise_var.allocation(),
                        self.d_pam_levels.allocation(),
                        self.d_out_llrs.allocation(),
                    ],
                );
            }
            check_hip(
                unsafe {
                    ffi::launch_gray_qam_demap(
                        self.d_rx_i.as_ptr() as *const f32,
                        self.d_rx_q.as_ptr() as *const f32,
                        gain_i_ptr,
                        gain_q_ptr,
                        self.d_noise_var.as_ptr() as *const f32,
                        self.d_pam_levels.as_ptr() as *const f32,
                        self.d_out_llrs.as_mut_ptr() as *mut f32,
                        num_symbols as i32,
                        self.axis_len as i32,
                        self.m as i32,
                        self.m_half as i32,
                        if self.is_bpsk { 1 } else { 0 },
                        if gains_present { 1 } else { 0 },
                        stream_raw,
                    )
                },
                "launch_gray_qam_demap",
            )?;

            match (stream, staging.as_deref_mut()) {
                (Some(stream), Some(scratch)) => {
                    // SAFETY: the stream owns both endpoints; the host reads the
                    // staging after the guard's wait.
                    unsafe {
                        self.d_out_llrs
                            .copy_to_pinned_async(&mut scratch.out_llrs, stream)
                    }
                }
                _ => Ok(()),
            }
        })();
        drop(submission);
        pending.finish(enqueued)?;
        if let Some(scratch) = staging {
            out.copy_from_slice(&scratch.out_llrs.as_slice()[..out_len]);
        } else {
            self.d_out_llrs.copy_to_host(&mut out)?;
        }
        Ok(out)
    }
}

// `GpuGrayQamDemapper` is `Send` by auto-derive; this assertion keeps it so.
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<GpuGrayQamDemapper>();
};

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "hip")]
    fn device_error(error: GpuBcjrError) -> HipError {
        match error {
            GpuBcjrError::Device(error) => error,
            GpuBcjrError::TooManyStates { .. } => panic!("{error}"),
        }
    }

    /// The limit is checked ahead of any device call.
    #[test]
    fn bcjr_refuses_a_trellis_above_the_kernel_limit() {
        for checks in [12, 64] {
            let columns = vec![1; checks + 4];
            assert_eq!(
                GpuBcjrBatch::new(&columns, checks + 4, 4, 1, DeviceId::default()).err(),
                Some(GpuBcjrError::TooManyStates { checks })
            );
        }
    }

    #[cfg(feature = "hip")]
    #[test]
    fn default_bcjr_waits_on_every_exit() {
        crate::host::completion::seam::check_device_launch("launch_bcjr_batch", 4, 0, || {
            GpuBcjrBatch::new(&hamming74_h_cols(), 7, 4, 1, DeviceId::default())
                .map_err(device_error)?
                .decode_batch(&[vec![2.0; 7]])
        });
    }

    #[cfg(feature = "hip")]
    #[test]
    fn default_demapper_waits_on_every_exit() {
        crate::host::completion::seam::check_device_launch("launch_gray_qam_demap", 7, 0, || {
            qam16_demapper().demap_batch(&[0.5], &[0.5], Some(&[1.0]), Some(&[0.0]), &[0.25])
        });
    }

    fn hamming74_h_cols() -> Vec<u32> {
        // H = [1 1 0 1 1 0 0]
        //     [1 0 1 1 0 1 0]
        //     [0 1 1 1 0 0 1]
        // Column j: read bits row 0..2
        vec![
            0b011, // col 0: rows 0,1
            0b101, // col 1: rows 0,2
            0b110, // col 2: rows 1,2
            0b111, // col 3: rows 0,1,2
            0b001, // col 4: row 0
            0b010, // col 5: row 1
            0b100, // col 6: row 2
        ]
    }

    #[cfg(feature = "hip")]
    fn single_check_layout() -> launch_ldpc_bp::LdpcGraphLayout {
        launch_ldpc_bp::LdpcGraphLayout {
            n: 3,
            m: 1,
            check_row_ptr: vec![0, 3],
            check_edge_var: vec![0, 1, 2],
            check_edge_to_var_edge: vec![0, 1, 2],
            var_col_ptr: vec![0, 1, 2, 3],
            var_edge_to_check_edge: vec![0, 1, 2],
        }
    }

    /// Every launcher selects the device it is given, reports the selection
    /// error of a missing one, and leaves the current device unchanged.
    #[cfg(feature = "hip")]
    #[test]
    fn launchers_report_a_missing_device_and_keep_the_current_one() {
        use launch_bch_syndrome::{BchFieldTables, GpuBchSyndrome};

        /// `hipErrorInvalidDevice`.
        const HIP_ERROR_INVALID_DEVICE: i32 = 101;

        let count = host::test_device_count();
        assert!(count > 0, "a visible HIP device is required");
        let missing = DeviceId::new(count);
        let current = host::current_device().unwrap();
        let tables = BchFieldTables::new(1, vec![1], vec![0, 0]);
        let outcomes = [
            GpuBcjrBatch::new(&hamming74_h_cols(), 7, 4, 1, missing)
                .err()
                .map(device_error),
            match GpuGrayQamDemapper::new(&[-1.0, 1.0], 1, 1, missing) {
                Err(GpuGrayQamError::Device(error)) => Some(error),
                _ => None,
            },
            launch_ldpc_bp::GpuLdpcBp::new(&single_check_layout(), 1, missing).err(),
            launch_chacha20_awgn::GpuChaChaAwgn::new([0; 32], missing, 1).err(),
            GpuBchSyndrome::new(&tables, &[1], 1, 1, missing).err(),
            permanent::permanent_gf3_batch_dispatch(&[1], 1, 1, missing).err(),
            permanent::permanent_gf5_batch_dispatch(&[1], 1, 1, missing).err(),
            permanent::permanent_gf7_batch_dispatch(&[1], 1, 1, missing).err(),
            host::HipStreamPool::new(missing, 1).err(),
        ];
        for (launcher, outcome) in outcomes.into_iter().enumerate() {
            assert_eq!(
                outcome.map(|error| error.code()),
                Some(HIP_ERROR_INVALID_DEVICE),
                "launcher {launcher}"
            );
            assert_eq!(host::current_device(), Ok(current), "launcher {launcher}");
        }
    }

    #[test]
    fn a_demapper_for_an_unserved_symbol_width_is_an_error() {
        for (m, levels) in [(0, 1), (3, 2), (10, 32)] {
            assert_eq!(
                GpuGrayQamDemapper::new(&vec![0.0; levels], m, 1, DeviceId::default()).err(),
                Some(GpuGrayQamError::BitsPerSymbol { m })
            );
        }
    }

    /// A size above `c_int` is refused before any device call.
    #[cfg(feature = "hip")]
    #[test]
    fn launchers_refuse_sizes_above_c_int_at_construction() {
        use launch_bch_syndrome::{BchFieldTables, GpuBchSyndrome};

        type Refusal = (&'static str, fn(usize));
        let refusals: [Refusal; 6] = [
            ("bcjr", |over| {
                drop(GpuBcjrBatch::new(
                    &hamming74_h_cols(),
                    7,
                    4,
                    over,
                    DeviceId::default(),
                ));
            }),
            ("demapper", |over| {
                drop(GpuGrayQamDemapper::new(
                    &[-1.0, 1.0],
                    1,
                    over,
                    DeviceId::default(),
                ));
            }),
            ("ldpc", |over| {
                let layout = single_check_layout();
                drop(launch_ldpc_bp::GpuLdpcBp::new(
                    &layout,
                    over,
                    DeviceId::default(),
                ));
            }),
            ("awgn", |over| {
                drop(launch_chacha20_awgn::GpuChaChaAwgn::new(
                    [0; 32],
                    DeviceId::default(),
                    over,
                ));
            }),
            ("bch length", |over| {
                let tables = BchFieldTables::new(1, vec![1], vec![0, 0]);
                drop(GpuBchSyndrome::new(
                    &tables,
                    &[1],
                    over,
                    1,
                    DeviceId::default(),
                ));
            }),
            ("permanent batch", |over| {
                drop(permanent::permanent_gf3_batch_dispatch(
                    &[],
                    1,
                    over,
                    DeviceId::default(),
                ));
            }),
        ];
        for (launcher, refusal) in refusals {
            let payload =
                std::panic::catch_unwind(|| refusal(c_int::MAX as usize + 1)).expect_err(launcher);
            let message = payload.downcast_ref::<String>().expect("a panic message");
            assert!(
                message.starts_with("kernel size exceeds c_int"),
                "{launcher}: {message}"
            );
        }
    }

    #[test]
    fn test_gpu_bcjr_hamming74_noiseless() {
        let h_cols = hamming74_h_cols();
        let gpu = GpuBcjrBatch::new(&h_cols, 7, 4, 8, DeviceId::default()).unwrap();

        // All-zero codeword, high-confidence LLRs
        let input = vec![5.0f32; 7];
        let (app, ext) = gpu.decode_batch(std::slice::from_ref(&input)).unwrap();

        assert_eq!(app.len(), 1);
        assert_eq!(app[0].len(), 7);
        for (j, &val) in app[0].iter().enumerate() {
            assert!(
                val > 0.0,
                "APP LLR at bit {} should be positive, got {}",
                j,
                val
            );
        }
        for j in 0..7 {
            let expected = app[0][j] - input[j];
            assert!(
                (ext[0][j] - expected).abs() < 1e-4,
                "extrinsic mismatch at bit {}",
                j
            );
        }
    }

    #[test]
    fn test_gpu_bcjr_batch_multiple() {
        let h_cols = hamming74_h_cols();
        let gpu = GpuBcjrBatch::new(&h_cols, 7, 4, 8, DeviceId::default()).unwrap();

        let inputs = vec![
            vec![5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0],
            vec![-5.0, -5.0, -5.0, -5.0, -5.0, -5.0, -5.0],
            vec![2.0, -1.5, 3.0, 0.5, -2.0, 1.0, -0.5],
            vec![-3.0, 2.0, 1.0, -1.0, 0.5, -2.5, 3.0],
        ];

        let (app, _ext) = gpu.decode_batch(&inputs).unwrap();
        assert_eq!(app.len(), 4);

        assert!(app[0].iter().all(|&v| v > 0.0));
        assert!(app[1].iter().all(|&v| v < 0.0));
    }

    #[test]
    fn test_gpu_bcjr_empty_batch() {
        let h_cols = hamming74_h_cols();
        let gpu = GpuBcjrBatch::new(&h_cols, 7, 4, 8, DeviceId::default()).unwrap();

        let (app, ext) = gpu.decode_batch(&[]).unwrap();
        assert!(app.is_empty());
        assert!(ext.is_empty());
    }

    #[cfg(feature = "hip")]
    #[test]
    fn test_demap_on_stream_matches_default_stream() {
        let demapper = qam16_demapper();
        let n = 32usize;
        let rx_i: Vec<f32> = (0..n).map(|k| 0.11 * k as f32 - 1.5).collect();
        let rx_q: Vec<f32> = (0..n).map(|k| 1.3 - 0.07 * k as f32).collect();
        let nv = vec![0.25f32; n];

        let default = demapper
            .demap_batch(&rx_i, &rx_q, None, None, &nv)
            .expect("default-stream demap");

        let stream = HipStream::new().expect("create stream");
        let mut scratch = demapper.new_stream_scratch().expect("pinned staging");
        assert_eq!(scratch.max_batch(), 64);
        assert_eq!(scratch.m(), 4);
        let streamed = demapper
            .demap_batch_on_stream(&rx_i, &rx_q, None, None, &nv, &stream, &mut scratch)
            .expect("stream-ordered demap");

        assert_eq!(default.len(), streamed.len());
        for (i, (d, s)) in default.iter().zip(streamed.iter()).enumerate() {
            assert_eq!(
                d.to_bits(),
                s.to_bits(),
                "LLR {i} differs: default={d} stream={s}"
            );
        }
    }

    #[cfg(feature = "hip")]
    fn qam16_demapper() -> GpuGrayQamDemapper {
        let pam_levels: Vec<f32> = [-3.0f32, -1.0, 1.0, 3.0]
            .iter()
            .map(|v| v / 10.0f32.sqrt())
            .collect();
        GpuGrayQamDemapper::new(&pam_levels, 4, 64, DeviceId::default()).expect("build demapper")
    }

    #[cfg(feature = "hip")]
    #[test]
    fn test_demap_on_stream_returns_after_its_work_completes() {
        let demapper = qam16_demapper();
        let stream = host::HipStream::new().expect("create stream");
        let mut scratch = demapper.new_stream_scratch().expect("pinned staging");
        let rx = vec![0.5f32; 64];
        let nv = vec![0.25f32; 64];
        demapper
            .demap_batch_on_stream(&rx, &rx, Some(&rx), Some(&rx), &nv, &stream, &mut scratch)
            .expect("stream-ordered demap");
        crate::host::completion::seam::assert_waited_on(&stream);
    }

    #[cfg(feature = "hip")]
    #[test]
    fn test_demap_on_stream_failed_wait_retains_buffers() {
        use crate::host::completion::seam;

        let _guard = seam::lock_retention_tests();
        let demapper = qam16_demapper();
        let stream = host::HipStream::new().expect("create stream");
        let mut scratch = demapper.new_stream_scratch().expect("pinned staging");
        let allocations: Vec<_> = [
            demapper.d_rx_i.allocation(),
            demapper.d_rx_q.allocation(),
            demapper.d_gain_i.allocation(),
            demapper.d_gain_q.allocation(),
            demapper.d_noise_var.allocation(),
            demapper.d_out_llrs.allocation(),
        ]
        .into_iter()
        .chain(scratch.owners().map(|owner| owner.map(|o| o.id())))
        .flatten()
        .collect();
        let rx = vec![0.5f32; 64];
        let nv = vec![0.25f32; 64];

        seam::fail_next_wait(seam::injected_failure());
        let first = demapper.demap_batch_on_stream(
            &rx,
            &rx,
            Some(&rx),
            Some(&rx),
            &nv,
            &stream,
            &mut scratch,
        );
        assert_eq!(first, Err(seam::injected_failure()));
        let reuse =
            demapper.demap_batch_on_stream(&rx, &rx, None, None, &nv, &stream, &mut scratch);
        assert_eq!(reuse, Err(seam::injected_failure()));

        let fresh_stream = host::HipStream::new().unwrap();
        let other = GpuGrayQamDemapper::new(&[-1.0, 1.0], 1, 1, DeviceId::default()).unwrap();
        assert_eq!(
            other.demap_batch_on_stream(&rx, &rx, None, None, &nv, &fresh_stream, &mut scratch),
            Err(seam::injected_failure())
        );

        let mut fresh = demapper.new_stream_scratch().unwrap();
        assert_eq!(
            demapper.demap_batch_on_stream(&rx, &rx, None, None, &nv, &fresh_stream, &mut fresh),
            Err(seam::injected_failure())
        );
        assert_eq!(
            demapper.demap_batch(&rx, &rx, None, None, &nv),
            Err(seam::injected_failure())
        );
        drop((demapper, scratch));
        seam::assert_operands_retained();
        for allocation in allocations {
            assert!(
                !seam::freed(allocation),
                "{allocation:?} must stay allocated"
            );
        }
    }
}
