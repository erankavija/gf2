//! GPU Gray-QAM soft-demap stage (`feature = "hip"`): `GpuGrayQamDemapper`
//! wraps the `gf2-kernels-hip` max-log demap kernel as a
//! [`Stage<SymbolBatch, LlrBatch>`](crate::Stage).
//!
//! # LLR layout
//!
//! The GPU kernel and the CPU
//! [`FastGrayQamDemapper`](gf2_coding::modem::FastGrayQamDemapper) emit LLRs in
//! the same symbol-major, MSB-first layout: per symbol, the `m/2` I-axis
//! Gray-PAM label LLRs (MSB = coarsest level), then the `m/2` Q-axis values.
//! Both use the CPU demapper's post-normalization
//! [`pam_levels`](gf2_coding::modem::FastGrayQamDemapper::pam_levels) table.
//! LLR sign follows [`Llr`](gf2_coding::Llr): positive LLR = bit 0 more likely.

#[cfg(feature = "hip")]
mod imp {
    use gf2_coding::ldpc::dvb_t2::bit_interleaver::DvbT2Modulation;
    use gf2_coding::modem::{DemapMethod, FastGrayQamDemapper};
    use gf2_coding::Llr;
    use gf2_core::compute::DeviceId;
    use gf2_kernels_hip::host::HipStream;
    use gf2_kernels_hip::{GpuGrayQamDemapper as KernelGpuDemapper, GpuGrayQamError, HipError};

    use crate::batch::{LlrBatch, SymbolBatch};
    use crate::error::{BuildError, StageError};
    use crate::gpu::map_hip_error;
    use crate::stage::{ExecutionClass, Stage};
    use crate::stages::GrayQamDemapCore;

    fn bits_per_symbol(modulation: DvbT2Modulation) -> usize {
        modulation.bits_per_cell()
    }

    /// CPU Gray-QAM soft-demap stage wrapping [`FastGrayQamDemapper`]: the
    /// [`Stage::CpuFallback`](crate::Stage) of [`GpuGrayQamDemapper`].
    ///
    /// The orphan rule forbids implementing [`Stage`] on the `gf2-coding`
    /// `FastGrayQamDemapper`, so this type carries the impl over the shared
    /// `GrayQamDemapCore`. It emits the GPU stage's LLR layout and serves the
    /// `ExactLogMap` method.
    ///
    /// It implements the generic Gray square-QAM layout of
    /// [`ModemSpec::gray_square_qam`](gf2_coding::modem::ModemSpec::gray_square_qam),
    /// not the DVB-T2 cell mapping of
    /// [`DvbT2CellMapper`](gf2_coding::ldpc::dvb_t2::DvbT2CellMapper).
    pub struct CpuGrayQamDemapper {
        core: GrayQamDemapCore,
    }

    impl std::fmt::Debug for CpuGrayQamDemapper {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("CpuGrayQamDemapper")
                .field("core", &self.core)
                .finish_non_exhaustive()
        }
    }

    impl CpuGrayQamDemapper {
        /// Builds a CPU Gray-QAM demap stage. `noise_var` is the per-symbol
        /// total complex AWGN noise variance (`N0 = 2 sigma^2`).
        ///
        /// # Panics
        ///
        /// Panics if `noise_var` is not finite and strictly positive.
        #[must_use]
        pub fn new(modulation: DvbT2Modulation, method: DemapMethod, noise_var: f32) -> Self {
            Self {
                core: GrayQamDemapCore::new(
                    bits_per_symbol(modulation),
                    method,
                    noise_var,
                    "CpuGrayQamDemapper",
                )
                .expect("every DVB-T2 modulation has a Gray square-QAM preset"),
            }
        }

        /// The bits-per-symbol (`m`) this stage demaps.
        #[inline]
        #[must_use]
        pub fn bits_per_symbol(&self) -> usize {
            self.core.bits_per_symbol()
        }

        /// The demap method (exact log-MAP or max-log).
        #[inline]
        #[must_use]
        pub fn method(&self) -> DemapMethod {
            self.core.method()
        }

        /// The per-symbol total complex AWGN noise variance (`N0 = 2 sigma^2`).
        #[inline]
        #[must_use]
        pub fn noise_var(&self) -> f32 {
            self.core.noise_var()
        }

        /// The underlying [`FastGrayQamDemapper`].
        #[inline]
        #[must_use]
        pub fn demapper(&self) -> &FastGrayQamDemapper<f32> {
            self.core.demapper()
        }
    }

    impl Stage<SymbolBatch, LlrBatch> for CpuGrayQamDemapper {
        type Scratch = ();
        type CpuFallback = Self;

        fn process(&self, input: &SymbolBatch, _scratch: &mut ()) -> Result<LlrBatch, StageError> {
            Ok(self.core.demap_batch(input))
        }

        fn execution_class(&self) -> ExecutionClass {
            ExecutionClass::CpuOnly
        }

        fn cpu_fallback(&self) -> Option<&Self> {
            Some(self)
        }
    }

    /// GPU Gray-QAM soft-demap stage: [`SymbolBatch`] → [`LlrBatch`] (max-log
    /// LLRs in the canonical symbol-major, MSB-first layout).
    ///
    /// Construction touches no device: [`process`](Stage::process) builds a
    /// device demapper per call.
    ///
    /// The GPU kernel computes max-log LLRs only. A stage constructed for
    /// [`DemapMethod::ExactLogMap`] reports [`ExecutionClass::CpuOnly`] and is
    /// served by its [`cpu_fallback`](Self::cpu_fallback); one constructed for
    /// [`DemapMethod::MaxLog`] reports [`ExecutionClass::GpuOnly`].
    ///
    /// It implements the generic Gray square-QAM layout of
    /// [`ModemSpec::gray_square_qam`](gf2_coding::modem::ModemSpec::gray_square_qam),
    /// not the DVB-T2 cell mapping of
    /// [`DvbT2CellMapper`](gf2_coding::ldpc::dvb_t2::DvbT2CellMapper).
    pub struct GpuGrayQamDemapper {
        modulation: DvbT2Modulation,
        method: DemapMethod,
        m: u8,
        /// Post-normalization Gray-PAM levels, cast to f32 from the CPU
        /// demapper's `f64` table.
        pam_levels: Vec<f32>,
        noise_var: f32,
        device_id: DeviceId,
        fallback: CpuGrayQamDemapper,
    }

    impl std::fmt::Debug for GpuGrayQamDemapper {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("GpuGrayQamDemapper")
                .field("modulation", &self.modulation)
                .field("method", &self.method)
                .field("noise_var", &self.noise_var)
                .field("device_id", &self.device_id)
                .finish_non_exhaustive()
        }
    }

    impl GpuGrayQamDemapper {
        /// Constructs a GPU Gray-QAM demap stage on device 0. `noise_var` is
        /// the per-symbol total complex AWGN noise variance (`N0 = 2 sigma^2`).
        ///
        /// # Errors
        ///
        /// Returns [`BuildError::UnsupportedModulation`] if `modulation` is not
        /// 16-QAM or 64-QAM.
        ///
        /// # Panics
        ///
        /// Panics if `noise_var` is not finite and strictly positive.
        pub fn new(
            modulation: DvbT2Modulation,
            method: DemapMethod,
            noise_var: f32,
        ) -> Result<Self, BuildError> {
            if !matches!(modulation, DvbT2Modulation::Qam16 | DvbT2Modulation::Qam64) {
                return Err(BuildError::UnsupportedModulation { modulation });
            }
            let m = bits_per_symbol(modulation);
            assert!(
                noise_var.is_finite() && noise_var > 0.0,
                "GpuGrayQamDemapper: noise_var must be finite and > 0, got {noise_var}"
            );
            let fallback = CpuGrayQamDemapper::new(modulation, method, noise_var);
            let pam_levels: Vec<f32> = fallback
                .demapper()
                .pam_levels()
                .iter()
                .map(|&l| l as f32)
                .collect();
            Ok(Self {
                modulation,
                method,
                m: m as u8,
                pam_levels,
                noise_var,
                device_id: DeviceId::default(),
                fallback,
            })
        }

        /// Targets a non-default HIP device for the device demapper.
        #[must_use]
        pub fn on_device(mut self, device_id: DeviceId) -> Self {
            self.device_id = device_id;
            self
        }

        /// The bits-per-symbol (`m`): 4 for 16-QAM, 6 for 64-QAM.
        #[inline]
        #[must_use]
        pub fn m(&self) -> u8 {
            self.m
        }

        /// The DVB-T2 modulation order.
        #[inline]
        #[must_use]
        pub fn modulation(&self) -> DvbT2Modulation {
            self.modulation
        }

        /// The demap method (exact log-MAP or max-log).
        #[inline]
        #[must_use]
        pub fn method(&self) -> DemapMethod {
            self.method
        }

        /// The per-symbol total complex AWGN noise variance (`N0 = 2 sigma^2`).
        #[inline]
        #[must_use]
        pub fn noise_var(&self) -> f32 {
            self.noise_var
        }

        /// The HIP device the demapper targets.
        #[inline]
        #[must_use]
        pub fn device_id(&self) -> DeviceId {
            self.device_id
        }

        /// The post-normalization Gray-PAM level table (f32), shared with the
        /// device demapper. Length `1 << (m / 2)`.
        #[inline]
        #[must_use]
        pub fn pam_levels(&self) -> &[f32] {
            &self.pam_levels
        }

        /// Builds a per-worker demapper on [`device_id`](Self::device_id) sized for up to `max_batch`
        /// symbols, pre-uploading the shared Gray-PAM level table.
        ///
        /// # Errors
        ///
        /// Returns a [`StageError`] (via [`map_hip_error`](crate::gpu::map_hip_error))
        /// if the device allocation or level-table upload fails.
        pub fn build_demapper(&self, max_batch: usize) -> Result<KernelGpuDemapper, StageError> {
            KernelGpuDemapper::new(&self.pam_levels, self.m, max_batch, self.device_id).map_err(
                |e| match e {
                    GpuGrayQamError::Device(e) => map_hip_error(e, "GpuGrayQamDemapper::new"),
                    GpuGrayQamError::BitsPerSymbol { m } => unreachable!("m = {m} is not 4 or 6"),
                },
            )
        }

        /// Demaps each frame with one call of `demap`, given the frame's I and Q
        /// lanes and noise variances.
        fn demap_frames(
            &self,
            input: &SymbolBatch,
            mut demap: impl FnMut(&[f32], &[f32], &[f32]) -> Result<Vec<f32>, HipError>,
        ) -> Result<LlrBatch, StageError> {
            let mut frames = Vec::with_capacity(input.i.len());
            for (rx_i, rx_q) in input.i.iter().zip(input.q.iter()) {
                let raw = demap(rx_i, rx_q, &vec![self.noise_var; rx_i.len()])
                    .map_err(|e| map_hip_error(e, "GpuGrayQamDemapper demap"))?;
                debug_assert_eq!(raw.len(), rx_i.len() * self.m as usize);
                frames.push(raw.into_iter().map(Llr::new).collect());
            }
            Ok(LlrBatch::new(frames))
        }
    }

    impl Stage<SymbolBatch, LlrBatch> for GpuGrayQamDemapper {
        type Scratch = ();
        type CpuFallback = CpuGrayQamDemapper;

        /// Demaps `input` with a device demapper built per call and sized for
        /// the largest frame; [`cpu_fallback`](Self::cpu_fallback) serves
        /// [`DemapMethod::ExactLogMap`]. An empty batch builds no device
        /// demapper.
        ///
        /// # Errors
        ///
        /// Returns a [`StageError`] on a device fault (recoverable for OOM /
        /// unsupported arch; fatal otherwise).
        fn process(&self, input: &SymbolBatch, scratch: &mut ()) -> Result<LlrBatch, StageError> {
            if self.method == DemapMethod::ExactLogMap {
                return self.fallback.process(input, scratch);
            }
            let max_symbols = input.i.iter().map(Vec::len).max().unwrap_or(0);
            if max_symbols == 0 {
                return Ok(LlrBatch::new(vec![Vec::new(); input.i.len()]));
            }
            let demapper = self.build_demapper(max_symbols)?;
            self.demap_frames(input, |i, q, noise_var| {
                demapper.demap_batch(i, q, None, None, noise_var)
            })
        }

        fn process_on_stream(
            &self,
            input: &SymbolBatch,
            stream: &HipStream,
        ) -> Result<LlrBatch, StageError> {
            let max_symbols = input.i.iter().map(Vec::len).max().unwrap_or(0);
            if max_symbols == 0 {
                return Ok(LlrBatch::new(vec![Vec::new(); input.i.len()]));
            }
            let demapper = self.build_demapper(max_symbols)?;
            let mut staging = demapper
                .new_stream_scratch()
                .map_err(|e| map_hip_error(e, "GpuGrayQamDemapper::new_stream_scratch"))?;
            self.demap_frames(input, |i, q, noise_var| {
                demapper.demap_batch_on_stream(i, q, None, None, noise_var, stream, &mut staging)
            })
        }

        fn execution_class(&self) -> ExecutionClass {
            match self.method {
                DemapMethod::MaxLog => ExecutionClass::GpuOnly,
                DemapMethod::ExactLogMap => ExecutionClass::CpuOnly,
            }
        }

        /// The paired [`CpuGrayQamDemapper`] with the same modulation, method
        /// and `noise_var`.
        fn cpu_fallback(&self) -> Option<&CpuGrayQamDemapper> {
            Some(&self.fallback)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn test_new_qam16_m_and_pam_levels() {
            let stage =
                GpuGrayQamDemapper::new(DvbT2Modulation::Qam16, DemapMethod::MaxLog, 0.25).unwrap();
            assert_eq!(stage.m(), 4);
            // 16-QAM has 2 bits/axis → 4 PAM levels.
            assert_eq!(stage.pam_levels().len(), 4);
        }

        #[test]
        fn test_new_qam64_m_and_pam_levels() {
            let stage =
                GpuGrayQamDemapper::new(DvbT2Modulation::Qam64, DemapMethod::MaxLog, 0.5).unwrap();
            assert_eq!(stage.m(), 6);
            // 64-QAM has 3 bits/axis → 8 PAM levels.
            assert_eq!(stage.pam_levels().len(), 8);
        }

        #[test]
        fn test_new_rejects_qpsk_and_qam256() {
            for refused in [DvbT2Modulation::Qpsk, DvbT2Modulation::Qam256] {
                let stage = GpuGrayQamDemapper::new(refused, DemapMethod::MaxLog, 0.25);
                assert!(matches!(
                    stage.err(),
                    Some(BuildError::UnsupportedModulation { modulation }) if modulation == refused
                ));
            }
        }

        #[test]
        #[should_panic(expected = "noise_var must be finite and > 0")]
        fn test_new_rejects_nonpositive_noise_var() {
            let _ =
                GpuGrayQamDemapper::new(DvbT2Modulation::Qam16, DemapMethod::MaxLog, 0.0).unwrap();
        }

        #[test]
        fn test_max_log_is_gpu_only() {
            let stage =
                GpuGrayQamDemapper::new(DvbT2Modulation::Qam16, DemapMethod::MaxLog, 0.25).unwrap();
            assert_eq!(stage.execution_class(), ExecutionClass::GpuOnly);
        }

        #[test]
        fn test_exact_log_map_is_cpu_only() {
            let stage =
                GpuGrayQamDemapper::new(DvbT2Modulation::Qam16, DemapMethod::ExactLogMap, 0.25)
                    .unwrap();
            assert_eq!(stage.execution_class(), ExecutionClass::CpuOnly);
        }

        #[test]
        fn test_cpu_fallback_has_same_parameters() {
            let stage =
                GpuGrayQamDemapper::new(DvbT2Modulation::Qam64, DemapMethod::MaxLog, 0.7).unwrap();
            let fb = stage.cpu_fallback().expect("GPU stage has a CPU fallback");
            assert_eq!(fb.bits_per_symbol(), 6);
            assert_eq!(fb.method(), DemapMethod::MaxLog);
            assert_eq!(fb.noise_var(), 0.7);
        }

        #[test]
        fn test_exact_log_map_process_matches_cpu_fallback_no_gpu() {
            let stage =
                GpuGrayQamDemapper::new(DvbT2Modulation::Qam16, DemapMethod::ExactLogMap, 0.3)
                    .unwrap();
            let i = vec![vec![0.4_f32, -0.7, 0.1, 0.9]];
            let q = vec![vec![-0.2_f32, 0.6, -0.5, 0.3]];
            let input = SymbolBatch::new(i, q);

            let via_stage = stage.process(&input, &mut ()).expect("process");
            let via_fallback = stage
                .cpu_fallback()
                .unwrap()
                .process(&input, &mut ())
                .expect("fallback process");
            assert_eq!(via_stage, via_fallback);
        }

        #[test]
        fn test_stage_and_fallback_are_send() {
            fn assert_send<T: Send>() {}
            assert_send::<GpuGrayQamDemapper>();
            assert_send::<CpuGrayQamDemapper>();
        }

        /// A missing device shows on one GPU that the setting reaches the kernel.
        #[test]
        fn test_build_demapper_targets_the_configured_device() {
            let stage =
                GpuGrayQamDemapper::new(DvbT2Modulation::Qam16, DemapMethod::MaxLog, 0.25).unwrap();
            assert!(stage.build_demapper(1).is_ok());
            assert!(stage
                .on_device(DeviceId::new(i32::MAX))
                .build_demapper(1)
                .is_err());
        }

        #[test]
        fn test_process_on_stream_matches_process() {
            let stage =
                GpuGrayQamDemapper::new(DvbT2Modulation::Qam16, DemapMethod::MaxLog, 0.25).unwrap();
            let n = 48usize;
            let i: Vec<f32> = (0..n).map(|k| 0.09 * k as f32 - 2.0).collect();
            let q: Vec<f32> = (0..n).map(|k| 1.7 - 0.06 * k as f32).collect();
            // Two frames so the per-frame loop indexes 0 and 1 distinctly.
            let input = SymbolBatch::new(vec![i.clone(), i], vec![q.clone(), q]);

            let default = stage
                .process(&input, &mut ())
                .expect("default-stream process");
            let stream = HipStream::new().expect("create stream");
            let streamed = stage
                .process_on_stream(&input, &stream)
                .expect("stream-ordered process");

            assert_eq!(default.frames.len(), streamed.frames.len());
            for (f, (df, sf)) in default
                .frames
                .iter()
                .zip(streamed.frames.iter())
                .enumerate()
            {
                assert_eq!(df.len(), sf.len(), "frame {f} LLR count");
                for (b, (d, s)) in df.iter().zip(sf.iter()).enumerate() {
                    // Bit-level comparison (f32 `==` would conflate -0.0 / 0.0).
                    assert_eq!(
                        d.value().to_bits(),
                        s.value().to_bits(),
                        "frame={f} LLR[{b}] differs: default={} stream={}",
                        d.value(),
                        s.value()
                    );
                }
            }
        }
    }
}

#[cfg(feature = "hip")]
pub use imp::{CpuGrayQamDemapper, GpuGrayQamDemapper};
