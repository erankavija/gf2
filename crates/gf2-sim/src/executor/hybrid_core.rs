//! The hybrid CPU/GPU double-buffer core shared by the uncheckpointed scheduler
//! loop ([`Scheduler::run`](crate::Scheduler::run)) and the checkpointed drain
//! loop ([`run_sweep_checkpointed`](crate::Scheduler::run_sweep_checkpointed)):
//! each worker owns one HIP stream and double-buffers the CPU preparation of
//! batch `N+1` against the stream-ordered GPU LDPC decode of batch `N`.
//! [`run_hybrid_double_buffer`] also emits the `pipeline_stage` spans, so both
//! callers instrument identically. Checkpointed runs also drain the streams before writing.

use std::time::Instant;

use gf2_kernels_hip::host::HipStream;

use crate::error::StageError;
use crate::executor::scheduler::{ActivityKind, OverlapTimeline};
use crate::frame_sim::{DvbT2BicmFrameSim, FramePrep};
use crate::parallel::{WorkerCounters, WorkerCtx};

/// One GPU decode batch's result: the per-frame hard codewords and BP iteration
/// counts (or a [`StageError`](crate::error::StageError) on a device fault).
pub(crate) type GpuBatchResult =
    Result<(Vec<gf2_core::BitVec>, Vec<u32>), crate::error::StageError>;

/// The per-worker GPU decode state [`run_hybrid_double_buffer`] mutates per
/// batch: the device LDPC decoder sized for one batch and the pinned stream
/// scratch. Held separately from the read-only `sim` clone so the
/// double-buffer's CPU-prep helper thread can borrow `&sim` while the worker
/// thread borrows `&mut` this device state — the two never alias.
///
/// `Send`-only, owned per worker, never shared by `&` (the HIP host
/// concurrency model). The checkpointed loop persists the bundle across
/// heartbeat rounds; the uncheckpointed loop builds it once per point.
pub(crate) struct WorkerDevice<'a> {
    /// The per-worker device LDPC decoder, sized for one `BATCH_FRAMES` batch.
    pub(crate) device: &'a gf2_kernels_hip::GpuLdpcBp,
    /// The per-worker pinned host staging the stream-ordered transfers use.
    pub(crate) scratch: &'a mut gf2_kernels_hip::launch_ldpc_bp::LdpcStreamScratch,
}

/// The fixed identifiers + sinks the core threads through every instrumented
/// interval for one worker's run.
pub(crate) struct HybridRunCtx<'a> {
    /// The rayon worker index (appears in spans + intervals).
    pub(crate) worker_idx: usize,
    /// The HIP stream id the worker owns (`worker_idx % n_streams`).
    pub(crate) stream_id: usize,
    /// The SNR-point index in the sweep, a label of spans and faults.
    pub(crate) snr_idx: usize,
    pub(crate) seed: u64,
    /// The overlap-attestation timeline sink. `Some` on the uncheckpointed
    /// scheduler (its overlap attestation reads the intervals); `None` on the
    /// checkpointed drain path, which never reads intervals — the
    /// `pipeline_stage` spans (always emitted) are its observable parity.
    /// A `None` sink avoids unbounded interval accumulation over a long
    /// checkpointed campaign point.
    pub(crate) timeline: Option<&'a std::sync::Mutex<OverlapTimeline>>,
    /// The run-start instant the interval microsecond stamps are relative to.
    pub(crate) run_start: Instant,
}

/// The LDPC batch policy shared by both hybrid executors. A checkpoint
/// writer tracks completed batches and observes interrupts at their boundaries.
pub(crate) struct HybridDecode<'a> {
    pub(super) gpu_stage: &'a crate::gpu::ldpc_bp::GpuLdpcBp,
    pub(super) policy: crate::executor::failure::FailurePolicy<'a>,
    pub(super) tally: Option<&'a crate::executor::StreamInFlight>,
    /// The campaign's interrupt token, read after each batch.
    pub(super) interrupt: Option<&'a std::sync::atomic::AtomicBool>,
}

impl HybridDecode<'_> {
    fn decode_batch(
        &self,
        device: &mut WorkerDevice<'_>,
        stream: &HipStream,
        ctx: &HybridRunCtx<'_>,
        first_global_frame: u64,
        preps: &[FramePrep],
    ) -> GpuBatchResult {
        use crate::executor::failure::{dispatch_with_fallback, FaultContext};
        use crate::stage::Stage as _;

        let llr_batch_for_fallback =
            crate::batch::LlrBatch::new(preps.iter().map(|p| p.llrs.clone()).collect());
        let fault_ctx = FaultContext {
            batch_id: first_global_frame,
            snr_idx: ctx.snr_idx,
            device_id: 0,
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
                    device_id: 0,
                    bytes_requested: 1024 * 1024 * 1024,
                },
            ))
        } else {
            self.gpu_stage
                .decode_batch_with_iters_on_stream(
                    &llr_batch_for_fallback,
                    device.device,
                    stream,
                    device.scratch,
                )
                .map(|(hard, iters)| (hard.frames, iters))
        };
        let result = dispatch_with_fallback(
            raw,
            || {
                // CPU fallback: run the registered CpuLdpcBp on the same LLR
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
/// `pipeline_stage` `tracing` span and appended to the
/// [`OverlapTimeline`](crate::executor::OverlapTimeline).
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
    device: &mut WorkerDevice<'_>,
    stream: &HipStream,
    run_ctx: &HybridRunCtx<'_>,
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
    // span + timeline interval. The per-frame RNG seek is keyed on the GLOBAL
    // frame index, so a throwaway `ctx` seeked per frame is byte-identical
    // regardless of which thread runs the prep. Captures only `&sim` /
    // `&observe_frame` (both `Sync`), never the `&mut` decode state — so the
    // helper thread's prep never aliases the worker thread's decode.
    let prep_batch = |batch_idx: usize, frames: &[usize]| -> Vec<FramePrep> {
        traced_interval(run_ctx, batch_idx, "CpuPrep", ActivityKind::CpuPrep, || {
            let mut ctx = WorkerCtx::new(run_ctx.seed, sim.es_n0_db().into());
            frames
                .iter()
                .map(|&g| {
                    ctx.reseek_to_frame(g);
                    let prep = sim.prepare_frame(g, &mut ctx);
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

            let gpu_res =
                traced_interval(run_ctx, bi, "GpuLdpcBp", ActivityKind::GpuDecode, || {
                    decode.decode_batch(device, stream, run_ctx, first_global_frame, &cur_preps)
                });

            let next_preps = cpu_handle.join().expect("CPU prep helper thread");
            (gpu_res, next_preps)
        });

        let (codewords, iters) = gpu_res?;
        prepared = next_preps;

        traced_interval(run_ctx, bi, "CpuDecodeTail", ActivityKind::CpuPrep, || {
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

fn elapsed_us(run_start: Instant) -> u128 {
    run_start.elapsed().as_micros()
}

/// Runs `f` as one instrumented stage interval: a `tracing`
/// span named `pipeline_stage` carrying
/// `(worker_idx, snr_idx, batch_id, stream_id, stage_name, wall_us)` — entered
/// for the duration of `f`, with the measured `wall_us` recorded on the span
/// just before close — plus the matching
/// [`ActivityInterval`](crate::executor::ActivityInterval) appended to the
/// [`OverlapTimeline`](crate::executor::OverlapTimeline) when the run context
/// carries a sink (the span and the interval mark the same boundaries; the
/// checkpointed path passes `None` and gets spans only).
///
/// The `GpuLdpcBp` interval brackets the
/// batch decode, including host-side staging of the fallback LLRs — the GPU-active time in
/// the overlap attestation is therefore a slight over-count of device time.
fn traced_interval<T>(
    run_ctx: &HybridRunCtx<'_>,
    batch_id: usize,
    stage_name: &'static str,
    kind: ActivityKind,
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
    let start_us = elapsed_us(run_ctx.run_start);
    let out = f();
    let end_us = elapsed_us(run_ctx.run_start);
    span.record("wall_us", (end_us - start_us) as u64);
    drop(entered);
    if let Some(timeline) = run_ctx.timeline {
        timeline
            .lock()
            .expect("overlap timeline mutex")
            .intervals
            .push(crate::executor::ActivityInterval {
                worker_idx,
                stream_id,
                kind,
                start_us,
                end_us,
            });
    }
    out
}
