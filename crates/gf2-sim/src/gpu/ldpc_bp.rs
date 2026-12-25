//! GPU LDPC belief-propagation decode stage (`feature = "hip"`): `GpuLdpcBp`
//! runs the flooding belief-propagation schedule of the CPU
//! [`LdpcDecoder`](gf2_coding::ldpc::LdpcDecoder) on the `gf2-kernels-hip` LDPC
//! BP kernel and emits the `n`-bit hard-decision codeword per frame.
//!
//! # Edge layout
//!
//! The device layout is the canonical
//! [`EdgeLayout`](gf2_coding::ldpc::EdgeLayout) of an expanded
//! [`LdpcCode`](gf2_coding::ldpc::LdpcCode) parity-check matrix, the edge
//! indexing the CPU decoder passes messages over, so both sides gather
//! check-node messages in CSR order and sum variable-node beliefs in CSC
//! order. The kernel decodes any such layout; DVB-T2 and 5G NR codes are
//! expanded on the host. Per-frame iteration counts are excluded from the
//! CPU-vs-GPU byte-identity contract.

#[cfg(feature = "hip")]
mod imp {
    use gf2_coding::ldpc::{
        DecodedWord, DecoderAlgorithm, DecoderConfig, EdgeLayout, LdpcBatchDecoder, LdpcCode,
        LdpcDecoder,
    };
    use gf2_coding::tuning::{self, DecodeSelectors};
    use gf2_coding::Llr;
    use gf2_core::BitVec;
    use gf2_kernels_hip::host::HipStream;
    use gf2_kernels_hip::launch_ldpc_bp::{GpuBpAlgorithm, LdpcGraphLayout, LdpcStreamScratch};
    use gf2_kernels_hip::GpuLdpcBp as KernelGpuLdpcBp;
    use std::sync::Mutex;

    use crate::batch::{HardDecisionBatch, LlrBatch};
    use crate::error::StageError;
    use crate::gpu::map_hip_error;
    use crate::stage::{ExecutionClass, Stage};
    use crate::stages::batch_decode::{BatchDecode, BatchDecodeScratch};

    /// Builds the device CSR/CSC [`LdpcGraphLayout`] from the code's canonical
    /// [`EdgeLayout`], widened to the `i32` the kernel consumes.
    fn build_layout(code: &LdpcCode) -> LdpcGraphLayout {
        let layout = EdgeLayout::from_parity_check(code.tanner_matrix());
        let widen = |values: &[u32]| values.iter().map(|&value| value as i32).collect();
        LdpcGraphLayout {
            n: layout.n(),
            m: layout.m(),
            check_row_ptr: widen(layout.check_offsets()),
            check_edge_var: widen(layout.check_edge_var()),
            check_edge_to_var_edge: widen(layout.check_edge_to_var_edge()),
            var_col_ptr: widen(layout.var_offsets()),
            var_edge_to_check_edge: widen(layout.var_edge_to_check_edge()),
        }
    }

    type DecoderFactory = Box<dyn Fn() -> LdpcBatchDecoder + Send + Sync>;

    /// CPU LDPC BP decode stage: the [`Stage::CpuFallback`](crate::Stage) of
    /// [`GpuLdpcBp`].
    ///
    /// A [`BatchDecode`] stage over an [`LdpcBatchDecoder`] that writes
    /// codewords, so each output frame is the `n`-bit hard-decision codeword
    /// of [`LdpcDecoder::decode_to_codeword`] on the same LLRs.
    ///
    /// The erased fallback scratch is `()`. Each overlapping non-empty call
    /// takes a workspace from the stage or builds one if all are busy.
    /// Completed calls return their workspaces for later batches.
    pub struct CpuLdpcBp {
        code: LdpcCode,
        config: DecoderConfig,
        max_iterations: usize,
        selectors: DecodeSelectors,
        stage: BatchDecode<DecoderFactory>,
        idle_workspaces: Mutex<Vec<BatchDecodeScratch>>,
    }

    impl std::fmt::Debug for CpuLdpcBp {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("CpuLdpcBp")
                .field("config", &self.config)
                .field("max_iterations", &self.max_iterations)
                .finish_non_exhaustive()
        }
    }

    impl CpuLdpcBp {
        /// Builds a CPU LDPC BP stage whose decoders take the decode selectors
        /// of the process-wide coding tuning section, read once here. A cap of
        /// zero behaves as in [`LdpcDecoder::decode_codeword_into`].
        ///
        /// # Panics
        ///
        /// As [`tuning::active`].
        #[must_use]
        pub fn new(code: LdpcCode, config: DecoderConfig, max_iterations: usize) -> Self {
            let selectors = tuning::active().section.decode().clone();
            Self::with_selectors(code, config, max_iterations, selectors)
        }

        /// Builds a CPU LDPC BP stage whose decoders take the given decode
        /// selectors, as [`LdpcBatchDecoder::with_selectors`] does.
        ///
        /// The builder selects a route for equivalence tests and benchmarks; decoded
        /// results and per-frame outcomes are identical on every route
        /// (`docs/reference/ldpc-decoder-numerical-contract.md`).
        #[must_use]
        pub fn with_selectors(
            code: LdpcCode,
            config: DecoderConfig,
            max_iterations: usize,
            selectors: DecodeSelectors,
        ) -> Self {
            Self::build(code, config, max_iterations, selectors, false)
        }

        /// Holds the lane route of every decoder on the portable backend, as
        /// [`LdpcBatchDecoder::with_portable_lanes`] does.
        ///
        /// The builder selects a route for equivalence tests and benchmarks; decoded
        /// results and per-frame outcomes are identical on every route
        /// (`docs/reference/ldpc-decoder-numerical-contract.md`).
        #[must_use]
        pub fn with_portable_lanes(self) -> Self {
            Self::build(
                self.code,
                self.config,
                self.max_iterations,
                self.selectors,
                true,
            )
        }

        fn build(
            code: LdpcCode,
            config: DecoderConfig,
            max_iterations: usize,
            selectors: DecodeSelectors,
            portable: bool,
        ) -> Self {
            let (shared, chosen) = (code.clone(), selectors.clone());
            let factory: DecoderFactory = Box::new(move || {
                let decoder = LdpcBatchDecoder::with_selectors(
                    shared.clone(),
                    config,
                    max_iterations,
                    DecodedWord::Codeword,
                    chosen.clone(),
                );
                if portable {
                    decoder.with_portable_lanes()
                } else {
                    decoder
                }
            });
            Self {
                code,
                config,
                max_iterations,
                selectors,
                stage: BatchDecode::new(factory),
                idle_workspaces: Mutex::new(Vec::new()),
            }
        }

        /// The codeword length `n`.
        #[inline]
        #[must_use]
        pub fn n(&self) -> usize {
            self.code.n()
        }

        /// The BP iteration cap.
        #[inline]
        #[must_use]
        pub fn max_iterations(&self) -> usize {
            self.max_iterations
        }

        /// The decoder configuration.
        #[inline]
        #[must_use]
        pub fn config(&self) -> DecoderConfig {
            self.config
        }
    }

    impl Stage<LlrBatch, HardDecisionBatch> for CpuLdpcBp {
        type Scratch = ();
        type CpuFallback = Self;

        /// # Panics
        ///
        /// Panics as [`BatchDecode`]'s `process` does, and as
        /// [`LdpcBatchDecoder::with_selectors`].
        fn process(
            &self,
            input: &LlrBatch,
            _scratch: &mut (),
        ) -> Result<HardDecisionBatch, StageError> {
            if input.frames.is_empty() {
                return Ok(HardDecisionBatch::new(Vec::new()));
            }
            // Decoding can run inside a Rayon worker. Release the lock before
            // any work that could re-enter this stage on the same worker.
            let mut workspace = self
                .idle_workspaces
                .lock()
                .unwrap()
                .pop()
                .unwrap_or_default();
            let output = self.stage.process(input, &mut workspace)?;
            self.idle_workspaces.lock().unwrap().push(workspace);
            Ok(output)
        }

        fn execution_class(&self) -> ExecutionClass {
            ExecutionClass::CpuOnly
        }

        fn cpu_fallback(&self) -> Option<&Self> {
            Some(self)
        }
    }

    fn map_algorithm(alg: DecoderAlgorithm) -> GpuBpAlgorithm {
        match alg {
            DecoderAlgorithm::MinSum => GpuBpAlgorithm::MinSum,
            DecoderAlgorithm::NormalizedMinSum(a) => GpuBpAlgorithm::NormalizedMinSum(a),
            DecoderAlgorithm::OffsetMinSum(b) => GpuBpAlgorithm::OffsetMinSum(b),
            DecoderAlgorithm::SumProduct => GpuBpAlgorithm::SumProduct,
        }
    }

    /// GPU LDPC belief-propagation decode stage: [`LlrBatch`] →
    /// [`HardDecisionBatch`] (full `n`-bit hard-decision codeword per frame).
    ///
    /// Construction touches no device: [`process`](Stage::process) builds a
    /// device decoder per call, and [`decode_batch`](Self::decode_batch) reuses
    /// one from [`build_decoder`](Self::build_decoder).
    pub struct GpuLdpcBp {
        code: LdpcCode,
        config: DecoderConfig,
        max_iterations: usize,
        device_id: i32,
        fallback: CpuLdpcBp,
    }

    impl std::fmt::Debug for GpuLdpcBp {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("GpuLdpcBp")
                .field("config", &self.config)
                .field("max_iterations", &self.max_iterations)
                .field("device_id", &self.device_id)
                .finish_non_exhaustive()
        }
    }

    impl GpuLdpcBp {
        /// Constructs a GPU LDPC BP decode stage on device 0.
        ///
        /// # Panics
        ///
        /// Panics if `max_iterations == 0`.
        #[must_use]
        pub fn new(code: LdpcCode, config: DecoderConfig, max_iterations: usize) -> Self {
            assert!(max_iterations >= 1, "max_iterations must be >= 1");
            let fallback = CpuLdpcBp::new(code.clone(), config, max_iterations);
            Self {
                code,
                config,
                max_iterations,
                device_id: 0,
                fallback,
            }
        }

        /// Targets a non-default HIP device for the device decoder.
        #[must_use]
        pub fn on_device(mut self, device_id: i32) -> Self {
            self.device_id = device_id;
            self
        }

        /// The codeword length `n`.
        #[inline]
        #[must_use]
        pub fn n(&self) -> usize {
            self.code.n()
        }

        /// The BP iteration cap.
        #[inline]
        #[must_use]
        pub fn max_iterations(&self) -> usize {
            self.max_iterations
        }

        /// The HIP device the decoder targets.
        #[inline]
        #[must_use]
        pub fn device_id(&self) -> i32 {
            self.device_id
        }

        /// The decoder configuration (algorithm + early termination).
        #[inline]
        #[must_use]
        pub fn config(&self) -> DecoderConfig {
            self.config
        }

        /// Builds a per-worker device decoder sized for up to `max_batch` frames.
        ///
        /// # Errors
        ///
        /// Returns a [`StageError`] (via [`map_hip_error`](crate::gpu::map_hip_error))
        /// if the device allocation or graph upload fails.
        pub fn build_decoder(&self, max_batch: usize) -> Result<KernelGpuLdpcBp, StageError> {
            let layout = build_layout(&self.code);
            KernelGpuLdpcBp::new(&layout, max_batch, self.device_id)
                .map_err(|e| map_hip_error(e, "GpuLdpcBp::new"))
        }

        /// Allocates the pinned host staging the stream-ordered decode variants
        /// ([`decode_batch_on_stream`](Self::decode_batch_on_stream) /
        /// [`decode_batch_with_iters_on_stream`](Self::decode_batch_with_iters_on_stream))
        /// require, sized for `decoder`.
        ///
        /// # Errors
        ///
        /// Returns a [`StageError`] (via [`map_hip_error`](crate::gpu::map_hip_error))
        /// if a pinned allocation fails (an OOM is recoverable).
        pub fn build_stream_scratch(
            &self,
            decoder: &KernelGpuLdpcBp,
        ) -> Result<LdpcStreamScratch, StageError> {
            decoder
                .new_stream_scratch()
                .map_err(|e| map_hip_error(e, "GpuLdpcBp::new_stream_scratch"))
        }

        /// Decodes an [`LlrBatch`] to a [`HardDecisionBatch`] using the
        /// caller-owned device decoder `decoder`.
        ///
        /// `decoder` must come from [`build_decoder`](Self::build_decoder) with
        /// `max_batch >= input.frames.len()`.
        ///
        /// # Errors
        ///
        /// Returns a [`StageError`] on a device fault (recoverable for OOM /
        /// unsupported arch; fatal otherwise).
        ///
        /// # Panics
        ///
        /// Panics if any frame's LLR length != `n`.
        ///
        /// # Complexity
        ///
        /// O(`max_iterations * batch * edges`) device work plus the per-call
        /// H2D / D2H transfers.
        pub fn decode_batch(
            &self,
            input: &LlrBatch,
            decoder: &KernelGpuLdpcBp,
        ) -> Result<HardDecisionBatch, StageError> {
            let (hard, _iters) = self.decode_batch_with_iters(input, decoder)?;
            Ok(hard)
        }

        /// Like [`decode_batch`](Self::decode_batch), but also returns the
        /// per-frame BP iteration count (`iters[f]` for frame `f`).
        ///
        /// The counts follow the convention of
        /// [`KernelGpuLdpcBp::decode_batch_with_iters`](gf2_kernels_hip::GpuLdpcBp::decode_batch_with_iters)
        /// and are excluded from the CPU-vs-GPU byte-identity contract.
        ///
        /// # Errors
        ///
        /// Returns a [`StageError`] on a device fault (recoverable for OOM /
        /// unsupported arch; fatal otherwise).
        ///
        /// # Panics
        ///
        /// Panics if any frame's LLR length != `n`.
        ///
        /// # Complexity
        ///
        /// Identical to [`decode_batch`](Self::decode_batch).
        pub fn decode_batch_with_iters(
            &self,
            input: &LlrBatch,
            decoder: &KernelGpuLdpcBp,
        ) -> Result<(HardDecisionBatch, Vec<u32>), StageError> {
            let llr_blocks = self.flatten_llrs(input);
            let algorithm = map_algorithm(self.config.algorithm());
            let early = self.config.early_termination();
            let (hard, iters) = decoder
                .decode_batch_with_iters(&llr_blocks, algorithm, self.max_iterations, early)
                .map_err(|e| map_hip_error(e, "GpuLdpcBp::decode_batch_with_iters"))?;
            Ok((self.to_hard_batch(hard), iters))
        }

        /// Like [`decode_batch`](Self::decode_batch), but with every kernel
        /// launch and H2D / D2H transfer enqueued on the caller-owned `stream`
        /// and awaited per stream ([`HipStream::synchronize`]). The output is
        /// byte-identical to [`decode_batch`](Self::decode_batch). `scratch`
        /// comes from [`build_stream_scratch`](Self::build_stream_scratch).
        ///
        /// # Errors
        ///
        /// Returns a [`StageError`] on a device fault (recoverable for OOM /
        /// unsupported arch; fatal otherwise).
        ///
        /// # Panics
        ///
        /// Panics if any frame's LLR length != `n`, or if `scratch` was sized
        /// for a different decoder.
        ///
        /// # Complexity
        ///
        /// Identical to [`decode_batch`](Self::decode_batch).
        pub fn decode_batch_on_stream(
            &self,
            input: &LlrBatch,
            decoder: &KernelGpuLdpcBp,
            stream: &HipStream,
            scratch: &mut LdpcStreamScratch,
        ) -> Result<HardDecisionBatch, StageError> {
            let (hard, _iters) =
                self.decode_batch_with_iters_on_stream(input, decoder, stream, scratch)?;
            Ok(hard)
        }

        /// Like [`decode_batch_with_iters`](Self::decode_batch_with_iters), but
        /// stream-ordered as in
        /// [`decode_batch_on_stream`](Self::decode_batch_on_stream). The hard
        /// decisions and per-frame iteration counts are byte-identical to the
        /// default-stream variant.
        ///
        /// # Errors
        ///
        /// Returns a [`StageError`] on a device fault (recoverable for OOM /
        /// unsupported arch; fatal otherwise).
        ///
        /// # Panics
        ///
        /// Same as [`decode_batch_on_stream`](Self::decode_batch_on_stream).
        ///
        /// # Complexity
        ///
        /// Identical to [`decode_batch`](Self::decode_batch).
        pub fn decode_batch_with_iters_on_stream(
            &self,
            input: &LlrBatch,
            decoder: &KernelGpuLdpcBp,
            stream: &HipStream,
            scratch: &mut LdpcStreamScratch,
        ) -> Result<(HardDecisionBatch, Vec<u32>), StageError> {
            let llr_blocks = self.flatten_llrs(input);
            let algorithm = map_algorithm(self.config.algorithm());
            let early = self.config.early_termination();
            let (hard, iters) = decoder
                .decode_batch_with_iters_on_stream(
                    &llr_blocks,
                    algorithm,
                    self.max_iterations,
                    early,
                    stream,
                    scratch,
                )
                .map_err(|e| map_hip_error(e, "GpuLdpcBp::decode_batch_with_iters_on_stream"))?;
            Ok((self.to_hard_batch(hard), iters))
        }

        /// Flattens an [`LlrBatch`] into the per-frame `f32` blocks the kernel
        /// decoder consumes, asserting every frame has length `n`.
        fn flatten_llrs(&self, input: &LlrBatch) -> Vec<Vec<f32>> {
            let n = self.code.n();
            input
                .frames
                .iter()
                .map(|frame| {
                    assert_eq!(
                        frame.len(),
                        n,
                        "GpuLdpcBp::decode_batch: LLR frame length {} != n {}",
                        frame.len(),
                        n
                    );
                    frame.iter().map(|l| l.value()).collect()
                })
                .collect()
        }

        fn to_hard_batch(&self, hard: Vec<Vec<bool>>) -> HardDecisionBatch {
            let n = self.code.n();
            let frames: Vec<BitVec> = hard
                .into_iter()
                .map(|bits| {
                    let mut bv = BitVec::with_capacity(n);
                    for b in bits {
                        bv.push_bit(b);
                    }
                    bv
                })
                .collect();
            HardDecisionBatch::new(frames)
        }

        /// The CPU reference codeword for one frame's LLRs, via
        /// [`LdpcDecoder::decode_to_codeword`] on a fresh decoder.
        ///
        /// # Panics
        ///
        /// Panics if `llrs.len() != n`.
        #[must_use]
        pub fn cpu_reference_codeword(&self, llrs: &[Llr]) -> BitVec {
            let mut dec = LdpcDecoder::with_config(self.code.clone(), self.config);
            dec.decode_to_codeword(llrs, self.max_iterations)
                .decoded_bits
        }
    }

    impl Stage<LlrBatch, HardDecisionBatch> for GpuLdpcBp {
        type Scratch = ();
        type CpuFallback = CpuLdpcBp;

        /// Decodes `input` with a device decoder built per call and sized for
        /// the batch. An empty batch builds no device decoder.
        ///
        /// # Errors
        ///
        /// Returns a [`StageError`] on a device fault (recoverable for OOM /
        /// unsupported arch; fatal otherwise).
        fn process(
            &self,
            input: &LlrBatch,
            _scratch: &mut (),
        ) -> Result<HardDecisionBatch, StageError> {
            if input.frames.is_empty() {
                return Ok(HardDecisionBatch::new(Vec::new()));
            }
            let decoder = self.build_decoder(input.frames.len())?;
            self.decode_batch(input, &decoder)
        }

        fn execution_class(&self) -> ExecutionClass {
            ExecutionClass::GpuOnly
        }

        /// The paired [`CpuLdpcBp`] built from the same code and
        /// [`DecoderConfig`].
        fn cpu_fallback(&self) -> Option<&CpuLdpcBp> {
            Some(&self.fallback)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use gf2_coding::ldpc::{BatchRoute, DecoderAlgorithm, LdpcEncoder};
        use gf2_coding::test_support::ldpc_batch_code;
        use gf2_coding::traits::block::BlockEncoder;
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        /// An n=6, m=3 LDPC code given as (check, var) edges.
        fn small_code() -> LdpcCode {
            let edges = vec![
                (0, 0),
                (0, 1),
                (0, 3),
                (1, 1),
                (1, 2),
                (1, 4),
                (2, 2),
                (2, 0),
                (2, 5),
            ];
            LdpcCode::from_edges(3, 6, &edges)
        }

        #[test]
        fn test_build_layout_shapes_and_crossmaps() {
            let code = small_code();
            let layout = build_layout(&code);
            assert_eq!(layout.n, 6);
            assert_eq!(layout.m, 3);
            let edges = layout.edges();
            assert_eq!(edges, 9);
            assert_eq!(layout.check_row_ptr.len(), 4);
            assert_eq!(layout.var_col_ptr.len(), 7);
            assert_eq!(layout.check_edge_to_var_edge.len(), edges);
            assert_eq!(layout.var_edge_to_check_edge.len(), edges);

            for e in 0..edges {
                let f = layout.check_edge_to_var_edge[e] as usize;
                assert_eq!(
                    layout.var_edge_to_check_edge[f] as usize, e,
                    "cross-maps must be inverse at check-edge {e}"
                );
            }

            for c in 0..layout.m {
                let cs = layout.check_row_ptr[c] as usize;
                let ce = layout.check_row_ptr[c + 1] as usize;
                for e in cs..ce {
                    let v = layout.check_edge_var[e] as usize;
                    let f = layout.check_edge_to_var_edge[e] as usize;
                    let vs = layout.var_col_ptr[v] as usize;
                    let ve = layout.var_col_ptr[v + 1] as usize;
                    assert!(
                        f >= vs && f < ve,
                        "var-edge {f} must lie in variable {v}'s column [{vs}, {ve})"
                    );
                    let e_back = layout.var_edge_to_check_edge[f] as usize;
                    assert_eq!(
                        layout.check_edge_var[e_back] as usize, v,
                        "inverse cross-map for var-edge {f} must land on a \
                         check-edge of variable {v}"
                    );
                }
            }
        }

        #[test]
        fn test_map_algorithm_covers_all_variants() {
            assert_eq!(
                map_algorithm(DecoderAlgorithm::MinSum),
                GpuBpAlgorithm::MinSum
            );
            assert_eq!(
                map_algorithm(DecoderAlgorithm::NormalizedMinSum(0.75)),
                GpuBpAlgorithm::NormalizedMinSum(0.75)
            );
            assert_eq!(
                map_algorithm(DecoderAlgorithm::OffsetMinSum(0.5)),
                GpuBpAlgorithm::OffsetMinSum(0.5)
            );
            assert_eq!(
                map_algorithm(DecoderAlgorithm::SumProduct),
                GpuBpAlgorithm::SumProduct
            );
        }

        #[test]
        fn test_cpu_fallback_has_same_code_dimensions() {
            let code = small_code();
            let stage = GpuLdpcBp::new(code, DecoderConfig::default(), 50);
            let fb = stage.cpu_fallback().expect("GPU stage has a CPU fallback");
            assert_eq!(fb.n(), 6);
            assert_eq!(fb.max_iterations(), 50);
        }

        /// Frame `f` is a codeword with every `(f % 6 + 3)`-th LLR weakly
        /// wrong, so the frames differ in how hard they are to decode.
        fn noisy_frames(code: &LdpcCode, count: usize) -> Vec<Vec<Llr>> {
            let encoder = LdpcEncoder::new(code.clone());
            (0..count)
                .map(|f| {
                    let codeword = encoder
                        .encode(&BitVec::random_seeded(
                            gf2_coding::traits::block::BlockCode::k(&encoder),
                            f as u64,
                        ))
                        .unwrap();
                    (0..codeword.len())
                        .map(|i| {
                            let sent = if codeword.get(i) { -2.0 } else { 2.0 };
                            Llr::new(if (i + f) % (f % 6 + 3) == 0 {
                                -0.75 * sent
                            } else {
                                sent
                            })
                        })
                        .collect()
                })
                .collect()
        }

        /// Asserts `stage` output equal to per-frame `decode_to_codeword` for
        /// an empty batch, one frame, and batches below, at and above one
        /// wave, the last two with an incomplete final wave.
        fn assert_matches_per_frame_decoding(
            stage: &CpuLdpcBp,
            code: &LdpcCode,
            config: DecoderConfig,
            cap: usize,
        ) {
            const WAVE: usize = 8;
            let mut reference = LdpcDecoder::with_config(code.clone(), config);
            for count in [0, 1, WAVE - 1, WAVE, WAVE + 1, 2 * WAVE + 3] {
                let frames = noisy_frames(code, count);
                let results: Vec<_> = frames
                    .iter()
                    .map(|llrs| reference.decode_to_codeword(llrs, cap))
                    .collect();
                if count > WAVE {
                    let converged = results.iter().filter(|r| r.converged).count();
                    assert!(
                        converged > 0 && converged < count,
                        "{count} frames must mix convergence, {converged} converged"
                    );
                }

                let out = stage.process(&LlrBatch::new(frames), &mut ()).unwrap();

                if count > 0 {
                    let workspaces = stage.idle_workspaces.lock().unwrap();
                    let outcomes = workspaces[0].outcomes();
                    assert!(outcomes
                        .iter()
                        .copied()
                        .eq(results.iter().map(|r| r.outcome())));
                }
                let expected: Vec<BitVec> = results.into_iter().map(|r| r.decoded_bits).collect();
                assert_eq!(out.frames, expected, "{count} frames");
            }
        }

        fn observe_construction(
            stage: &mut CpuLdpcBp,
            on_build: impl Fn(usize) + Send + Sync + 'static,
        ) -> Arc<AtomicUsize> {
            let builds = Arc::new(AtomicUsize::new(0));
            let count = builds.clone();
            let code = stage.code.clone();
            let config = stage.config;
            let cap = stage.max_iterations;
            stage.stage = BatchDecode::new(Box::new(move || {
                on_build(count.fetch_add(1, Ordering::Relaxed));
                LdpcBatchDecoder::new(code.clone(), config, cap, DecodedWord::Codeword)
            }));
            builds
        }

        #[test]
        fn erased_fallback_reuses_the_decoder_across_batches() {
            use crate::stage::erase;

            let code = ldpc_batch_code();
            let config = DecoderConfig::default();
            let mut gpu = GpuLdpcBp::new(code.clone(), config, 20);
            let builds = observe_construction(&mut gpu.fallback, |_| {});
            let stage = erase(gpu);
            let mut scratch = stage.default_scratch();
            let mut reference = LdpcDecoder::with_config(code.clone(), config);
            for (size, expected_builds) in [(0, 0), (1, 1), (17, 1), (0, 1), (2, 1)] {
                let input = LlrBatch::new(noisy_frames(&code, size));
                let result = stage
                    .cpu_fallback_process_any(&input, scratch.as_mut())
                    .unwrap()
                    .unwrap();
                let frames = &result
                    .as_any()
                    .downcast_ref::<HardDecisionBatch>()
                    .unwrap()
                    .frames;
                let expected: Vec<_> = input
                    .frames
                    .iter()
                    .map(|frame| reference.decode_to_codeword(frame, 20).decoded_bits)
                    .collect();
                assert_eq!(frames, &expected);
                assert_eq!(builds.load(Ordering::Relaxed), expected_builds);
            }
        }

        #[test]
        fn overlapping_fallback_calls_reuse_independent_workspaces() {
            use std::sync::mpsc::channel;
            let code = small_code();
            let mut stage = CpuLdpcBp::new(code.clone(), DecoderConfig::default(), 20);
            let (entered, first_entered) = channel();
            let (release, first_release) = channel::<()>();
            let first_release = Mutex::new(first_release);
            let builds = observe_construction(&mut stage, move |index| {
                if index == 0 {
                    entered.send(()).unwrap();
                    let _ = first_release.lock().unwrap().recv();
                }
            });
            let first = LlrBatch::new(noisy_frames(&code, 3));
            let second = LlrBatch::new(noisy_frames(&code, 7));
            std::thread::scope(|scope| {
                let unblock_first = release;
                let active = scope.spawn(|| stage.process(&first, &mut ()).unwrap());
                first_entered.recv().unwrap();
                // Fail immediately if the active call holds the lock. Dropping
                // the sender releases the constructor even on assertion failure.
                assert!(stage.idle_workspaces.try_lock().is_ok());
                let second_word = stage.process(&second, &mut ()).unwrap();
                drop(unblock_first);
                let first_word = active.join().unwrap();
                assert_eq!(stage.process(&first, &mut ()).unwrap(), first_word);
                assert_eq!(stage.process(&second, &mut ()).unwrap(), second_word);
            });
            assert_eq!(builds.load(Ordering::Relaxed), 2);
        }

        #[test]
        fn panicking_fallback_discards_its_workspace() {
            use std::panic::{catch_unwind, AssertUnwindSafe};
            let code = small_code();
            let mut stage = CpuLdpcBp::new(code.clone(), DecoderConfig::default(), 20);
            let builds = observe_construction(&mut stage, |_| {});
            let good = LlrBatch::new(noisy_frames(&code, 2));
            let expected = stage.process(&good, &mut ()).unwrap();
            let wrong_size = LlrBatch::new(vec![Vec::new()]);
            assert!(
                catch_unwind(AssertUnwindSafe(|| stage.process(&wrong_size, &mut ()))).is_err()
            );
            assert_eq!(stage.process(&good, &mut ()).unwrap(), expected);
            assert_eq!(builds.load(Ordering::Relaxed), 2);
        }

        #[test]
        fn cpu_stage_matches_per_frame_decode_to_codeword() {
            let code = ldpc_batch_code();
            let cap = 20;
            for algorithm in [
                DecoderAlgorithm::NormalizedMinSum(0.75),
                DecoderAlgorithm::SumProduct,
            ] {
                let config = DecoderConfig::new(algorithm, true);
                let stage = CpuLdpcBp::new(code.clone(), config, cap);
                assert_matches_per_frame_decoding(&stage, &code, config, cap);
            }
        }

        #[test]
        fn cpu_stage_matches_per_frame_decode_on_the_lane_route() {
            let code = ldpc_batch_code();
            let cap = 20;
            let config = DecoderConfig::new(DecoderAlgorithm::NormalizedMinSum(0.75), true);
            let every_wave = DecodeSelectors::try_new(1, usize::MAX, 1, 1)
                .unwrap()
                .with_qc_route(gf2_coding::ldpc::QcRouteBounds::CLOSED);
            for portable in [false, true] {
                let decoder = LdpcBatchDecoder::with_selectors(
                    code.clone(),
                    config,
                    cap,
                    DecodedWord::Codeword,
                    every_wave.clone(),
                );
                let decoder = if portable {
                    decoder.with_portable_lanes()
                } else {
                    decoder
                };
                assert!(matches!(decoder.batch_route(1), BatchRoute::Lane(_)));
                let stage =
                    CpuLdpcBp::with_selectors(code.clone(), config, cap, every_wave.clone());
                let stage = if portable {
                    stage.with_portable_lanes()
                } else {
                    stage
                };
                assert_matches_per_frame_decoding(&stage, &code, config, cap);
            }
        }

        #[test]
        fn test_execution_class_is_gpu_only() {
            let stage = GpuLdpcBp::new(small_code(), DecoderConfig::default(), 50);
            assert_eq!(stage.execution_class(), ExecutionClass::GpuOnly);
        }

        #[test]
        fn test_stage_is_send() {
            fn assert_send<T: Send>() {}
            assert_send::<GpuLdpcBp>();
        }
    }
}

#[cfg(feature = "hip")]
pub use imp::{CpuLdpcBp, GpuLdpcBp};
