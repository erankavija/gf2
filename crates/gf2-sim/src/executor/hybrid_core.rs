//! The hybrid CPU/GPU double-buffer core shared by the uncheckpointed scheduler
//! loop ([`Scheduler::run`](crate::Scheduler::run)) and the checkpointed drain
//! loop ([`run_sweep_checkpointed`](crate::Scheduler::run_sweep_checkpointed)):
//! each worker owns one HIP stream and double-buffers the CPU preparation of
//! batch `N+1` against the stream-ordered GPU LDPC decode of batch `N`.
//! [`run_hybrid_double_buffer`] also emits the `pipeline_stage` spans, so both
//! callers instrument identically. Checkpointed runs also drain the streams before writing.

use std::time::Instant;

use gf2_core::compute::DeviceId;
use gf2_kernels_hip::host::HipStream;
use gf2_kernels_hip::launch_ldpc_bp::LdpcStreamScratch;

use crate::batch::{HardDecisionBatch, LlrBatch};
use crate::error::StageError;
use crate::frame_sim::{DvbT2BicmFrameSim, FramePrep};
use crate::gpu::ldpc_bp::GpuLdpcBp;
use crate::parallel::{WorkerCounters, WorkerCtx};

/// One GPU decode batch's result: the per-frame hard codewords and BP iteration
/// counts (or a [`StageError`](crate::error::StageError) on a device fault).
pub(crate) type GpuBatchResult =
    Result<(Vec<gf2_core::BitVec>, Vec<u32>), crate::error::StageError>;

/// A worker's device LDPC decoder and pinned staging, built at the first
/// decode. A failed build is that decode's error, so the dispatch falls back to
/// the CPU, and the next decode tries the build again.
///
/// `Send`-only, owned per worker, never shared by `&` (the HIP host
/// concurrency model).
pub(super) struct LdpcWorkerState {
    max_batch: usize,
    device: Option<(gf2_kernels_hip::GpuLdpcBp, LdpcStreamScratch)>,
}

impl LdpcWorkerState {
    /// A state whose decoder takes up to `max_batch` frames.
    pub(super) fn new(max_batch: usize) -> Self {
        Self {
            max_batch,
            device: None,
        }
    }

    pub(super) fn decode(
        &mut self,
        stage: &GpuLdpcBp,
        llrs: &LlrBatch,
        stream: &HipStream,
    ) -> Result<(HardDecisionBatch, Vec<u32>), StageError> {
        if self.device.is_none() {
            let decoder = stage.build_decoder(self.max_batch)?;
            let scratch = stage.build_stream_scratch(&decoder)?;
            self.device = Some((decoder, scratch));
        }
        let (decoder, scratch) = self.device.as_mut().expect("built above");
        stage.decode_batch_with_iters_on_stream(llrs, decoder, stream, scratch)
    }
}

/// The fixed identifiers of one worker's run, which label its spans and faults.
pub(crate) struct HybridRunCtx {
    /// The rayon worker index.
    pub(crate) worker_idx: usize,
    /// The HIP stream id the worker owns (`worker_idx % n_streams`).
    pub(crate) stream_id: usize,
    /// The SNR-point index in the sweep, a label of spans and faults.
    pub(crate) snr_idx: usize,
    pub(crate) seed: u64,
}

/// The LDPC batch policy shared by both hybrid executors. A checkpoint
/// writer tracks completed batches and observes interrupts at their boundaries.
pub(crate) struct HybridDecode<'a> {
    pub(super) gpu_stage: &'a GpuLdpcBp,
    pub(super) policy: crate::executor::failure::FailurePolicy<'a>,
    pub(super) tally: Option<&'a crate::executor::StreamInFlight>,
    /// The campaign's interrupt token, read after each batch.
    pub(super) interrupt: Option<&'a std::sync::atomic::AtomicBool>,
}

impl HybridDecode<'_> {
    fn decode_batch(
        &self,
        ldpc: &mut LdpcWorkerState,
        stream: &HipStream,
        ctx: &HybridRunCtx,
        first_global_frame: u64,
        preps: &[FramePrep],
    ) -> GpuBatchResult {
        use crate::executor::failure::{dispatch_with_fallback, FaultContext};
        use crate::stage::Stage as _;

        let llr_batch_for_fallback = LlrBatch::new(preps.iter().map(|p| p.llrs.clone()).collect());
        let fault_ctx = FaultContext {
            batch_id: first_global_frame,
            snr_idx: ctx.snr_idx,
            device_id: DeviceId::default(),
            worker_idx: ctx.worker_idx,
        };
        // Test-only OOM injection: the batch's first global frame index
        // keys the modulus and the whole batch is injected (or not) as one
        // unit, driving the production `dispatch_with_fallback` path as a
        // genuine device OOM would.
        if let Some(tally) = self.tally {
            tally.enqueued(ctx.stream_id);
        }
        let raw: GpuBatchResult = if self.policy.injects_oom_at(first_global_frame) {
            Err(StageError::Recoverable(
                crate::error::RecoverableError::OutOfMemory {
                    device_id: DeviceId::default(),
                    bytes_requested: 1024 * 1024 * 1024,
                },
            ))
        } else {
            ldpc.decode(self.gpu_stage, &llr_batch_for_fallback, stream)
                .map(|(hard, iters)| (hard.frames, iters))
        };
        let result = dispatch_with_fallback(
            raw,
            || {
                // CPU fallback: run the CpuLdpcBp on the same LLR
                // batch. The per-frame iteration count is recorded as
                // `max_iterations` (the stage's cap), the convention shared
                // with the topology executor's `gpu_ldpc_max_iters`;
                // `mean_iters` is excluded from the CPU-vs-GPU
                // byte-identity contract.
                let max_iters = self.gpu_stage.max_iterations() as u32;
                let fb = self.gpu_stage.cpu_fallback().ok_or_else(|| {
                    StageError::Fatal(crate::error::FatalError::CpuFallbackAlsoFailed {
                        original: Box::new(crate::error::RecoverableError::Transient(
                            "no CPU fallback on GpuLdpcBp".into(),
                        )),
                    })
                })?;
                let hard = fb.process(&llr_batch_for_fallback, &mut ())?;
                let n = hard.frames.len();
                Ok((hard.frames, vec![max_iters; n]))
            },
            fault_ctx,
            self.policy.strict_gpu,
            self.policy.dump_dir,
        );
        if result.is_ok() {
            if let Some(tally) = self.tally {
                tally.completed(ctx.stream_id);
            }
        }
        result
    }
}

/// Runs one worker's strided frame partition through the shared double-buffer
/// overlap protocol.
///
/// `my_frames` is the worker's global-frame partition (already filtered to the
/// round / point range). The core: (1) chunks it into [`BATCH_FRAMES`] batches;
/// (2) CPU-preps batch 0; (3) for each batch overlaps its GPU decode (on the
/// worker thread, via [`HybridDecode::decode_batch`]) against the CPU prep of the
/// next batch (on a scoped helper thread); (4) runs the SSOT BCH decode-tail +
/// error count for the just-decoded batch and records the per-frame counters;
/// (5) stops after a batch on a checkpoint interrupt.
/// Every CPU-prep, GPU-decode, and decode-tail interval is wrapped in a
/// `pipeline_stage` `tracing` span.
///
/// Per-frame randomness is keyed on the GLOBAL frame index via
/// [`WorkerCtx::reseek_to_frame`] (the logical-worker-0 convention), so the
/// per-frame outcome is a pure function of the global index regardless of which
/// physical worker — or helper thread — prepped it: the byte-identity rule the
/// whole hybrid path rests on.
///
/// `observe_frame` fires once per CPU-prepped frame after its prep (on whichever
/// thread prepped it — the main worker thread for batch 0, the double-buffer
/// helper thread for batches `N+1`). The checkpointed loop fires the campaign
/// frame observer here; the uncheckpointed scheduler passes a no-op. It must be
/// `Sync` because the helper thread also calls it.
///
/// # Returns
///
/// The worker's `(WorkerCounters, frames_completed)`. `frames_completed` is a
/// whole number of batches except the partition tail (or fewer on an interrupt
/// stop) — the checkpointed loop advances its per-worker progress by it.
///
/// # Errors
///
/// Returns a stage error if a fatal GPU fault occurs or the CPU fallback fails.
pub(crate) fn run_hybrid_double_buffer<O>(
    sim: &DvbT2BicmFrameSim,
    ldpc: &mut LdpcWorkerState,
    stream: &HipStream,
    run_ctx: &HybridRunCtx,
    my_frames: &[usize],
    decode: &HybridDecode<'_>,
    observe_frame: &O,
) -> Result<(WorkerCounters, u64), crate::error::StageError>
where
    O: Fn(usize) + Sync,
{
    if my_frames.is_empty() {
        return Ok((WorkerCounters::default(), 0));
    }
    let batches: Vec<&[usize]> = my_frames.chunks(BATCH_FRAMES).collect();

    let mut counters = WorkerCounters::default();
    let mut frames_done: u64 = 0;

    // CPU-prep one batch of frames into FramePrep, inside the stage's tracing
    // span. The per-frame RNG seek is keyed on the GLOBAL
    // frame index, so a throwaway `ctx` seeked per frame is byte-identical
    // regardless of which thread runs the prep. Captures only `&sim` /
    // `&observe_frame` (both `Sync`), never the `&mut` decode state — so the
    // helper thread's prep never aliases the worker thread's decode.
    let prep_batch = |batch_idx: usize, frames: &[usize]| -> Vec<FramePrep> {
        traced_stage(run_ctx, batch_idx, "CpuPrep", || {
            let mut ctx = WorkerCtx::new(run_ctx.seed, sim.es_n0_db().into());
            frames
                .iter()
                .map(|&g| {
                    ctx.reseek_to_frame(g);
                    let prep = sim.prepare_frame(&mut ctx);
                    observe_frame(g);
                    prep
                })
                .collect()
        })
    };

    let mut prepared = prep_batch(0, batches[0]);

    for bi in 0..batches.len() {
        let cur_preps = std::mem::take(&mut prepared);
        let next_idx = bi + 1;
        let first_global_frame = batches[bi].first().copied().unwrap_or(0) as u64;

        // The owned device decoder is `!Sync` (it owns device buffers), so the
        // GPU-blocking call stays on THIS worker thread while a scoped helper
        // preps batch N+1 (capturing only `Sync` state). `std::thread::scope`
        // keeps the borrows safe with no `'static` requirement.
        let (gpu_res, next_preps): (GpuBatchResult, Vec<FramePrep>) = std::thread::scope(|scope| {
            let prep_batch_ref = &prep_batch;
            let batches_ref = &batches;
            let cpu_handle = scope.spawn(move || {
                if next_idx < batches_ref.len() {
                    prep_batch_ref(next_idx, batches_ref[next_idx])
                } else {
                    Vec::new()
                }
            });

            let gpu_res = traced_stage(run_ctx, bi, "GpuLdpcBp", || {
                decode.decode_batch(ldpc, stream, run_ctx, first_global_frame, &cur_preps)
            });

            let next_preps = cpu_handle.join().expect("CPU prep helper thread");
            (gpu_res, next_preps)
        });

        let (codewords, iters) = gpu_res?;
        prepared = next_preps;

        traced_stage(run_ctx, bi, "CpuDecodeTail", || {
            for (i, prep) in cur_preps.iter().enumerate() {
                let outcome =
                    sim.decode_codeword_to_outcome(&prep.message, &codewords[i], iters[i] as u64);
                counters.record_frame(
                    outcome.errored,
                    outcome.iterations,
                    outcome.info_bits,
                    outcome.bit_errors,
                );
            }
        });
        frames_done += cur_preps.len() as u64;

        if decode
            .interrupt
            .is_some_and(|interrupt| interrupt.load(std::sync::atomic::Ordering::SeqCst))
        {
            break;
        }
    }

    Ok((counters, frames_done))
}

/// Frames per GPU decode batch (the double-buffer unit).
///
/// SSOT for BOTH hybrid callers: the uncheckpointed scheduler and the
/// checkpointed drain runner chunk their partitions by this exact unit, so
/// their batch composition — and therefore the per-frame GPU decode results —
/// match exactly (the checkpointed `mean_iters` byte-identity rests on it).
pub(crate) const BATCH_FRAMES: usize = 16;

/// Number of frames below `end` in a worker's global strided partition.
pub(super) fn worker_prefix_len(end: usize, worker: usize, workers: usize) -> usize {
    end.saturating_sub(worker).div_ceil(workers)
}

/// Runs `f` in a `tracing` span named `pipeline_stage` carrying
/// `(worker_idx, snr_idx, batch_id, stream_id, stage_name, wall_us)`, with the
/// measured `wall_us` recorded just before the span closes.
///
/// The `GpuLdpcBp` span brackets the batch decode, including host-side staging
/// of the fallback LLRs.
fn traced_stage<T>(
    run_ctx: &HybridRunCtx,
    batch_id: usize,
    stage_name: &'static str,
    f: impl FnOnce() -> T,
) -> T {
    let worker_idx = run_ctx.worker_idx;
    let snr_idx = run_ctx.snr_idx;
    let stream_id = run_ctx.stream_id;
    let span = tracing::info_span!(
        "pipeline_stage",
        worker_idx,
        snr_idx,
        batch_id,
        stream_id,
        stage_name,
        wall_us = tracing::field::Empty
    );
    let entered = span.enter();
    let start = Instant::now();
    let out = f();
    span.record("wall_us", start.elapsed().as_micros() as u64);
    drop(entered);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    mod gpu {
        use super::*;
        use crate::error::FatalError;
        use crate::stage::Stage as _;
        use gf2_coding::ldpc::{DecoderAlgorithm, DecoderConfig};
        use gf2_coding::test_support::{ldpc_batch_code, ldpc_batch_frames, LDPC_BATCH_CAP};

        /// A decoder for `i32::MAX` frames exceeds the memory of any device.
        #[test]
        fn decoder_build_out_of_memory_falls_back_unless_strict() {
            let config = DecoderConfig::new(DecoderAlgorithm::MinSum, true);
            let stage = GpuLdpcBp::new(ldpc_batch_code(), config, LDPC_BATCH_CAP);
            let llrs = LlrBatch::new(ldpc_batch_frames());
            let preps: Vec<_> = llrs
                .frames
                .iter()
                .map(|frame| FramePrep {
                    message: gf2_core::BitVec::new(),
                    llrs: frame.clone(),
                })
                .collect();
            let dumps = gf2_core::test_scratch::scratch("gf2sim-build-oom");
            let stream = HipStream::new().expect("create stream");
            let ctx = HybridRunCtx {
                worker_idx: 0,
                stream_id: 0,
                snr_idx: 0,
                seed: 0,
            };
            let decode = |strict_gpu, worker: &mut LdpcWorkerState| {
                HybridDecode {
                    gpu_stage: &stage,
                    policy: crate::executor::failure::FailurePolicy {
                        strict_gpu,
                        dump_dir: dumps.path(),
                        inject_gpu_oom_modulus: None,
                    },
                    tally: None,
                    interrupt: None,
                }
                .decode_batch(worker, &stream, &ctx, 0, &preps)
            };

            let cap = LDPC_BATCH_CAP as u32;
            let cpu = stage.cpu_fallback().unwrap().process(&llrs, &mut ());
            let cpu = cpu.unwrap().frames;
            let mut worker = LdpcWorkerState::new(i32::MAX as usize);
            let (words, iters) = decode(false, &mut worker).expect("CPU fallback");
            assert_eq!(words, cpu);
            assert_eq!(iters, vec![cap; preps.len()]);

            // The same worker returns to the device once its build fits.
            worker.max_batch = preps.len();
            let (words, iters) = decode(false, &mut worker).expect("device decode");
            assert_eq!(words, cpu);
            assert!(iters.iter().any(|&count| count < cap));

            let strict = decode(true, &mut LdpcWorkerState::new(i32::MAX as usize));
            assert!(matches!(
                strict,
                Err(StageError::Fatal(FatalError::OutOfMemory { .. }))
            ));
        }
    }
}
