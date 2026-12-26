//! Run-level OOM fallback: a hybrid DVB-T2 run with a recoverable OOM forced
//! into the GPU LDPC stage through `PipelineConfig::inject_gpu_oom_modulus`
//! yields `frames`, `errors` and `fer` byte-identical to a CPU-only run at the
//! same seed, and emits the `dispatch_with_fallback` WARN event.

#![cfg(feature = "hip")]

use gf2_sim::EsN0Db;
use std::collections::HashMap;
use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::{Arc, Mutex, OnceLock};

use gf2_coding::ldpc::dvb_t2::bit_interleaver::DvbT2Modulation;
use gf2_coding::ldpc::{DecoderAlgorithm, DecoderConfig};
use gf2_coding::modem::DemapMethod;
use gf2_coding::CodeRate;

use gf2_core::test_scratch::scratch;
use gf2_sim::frame_sim::DvbT2BicmFrameSim;
use gf2_sim::parallel::{run_snr_point, StopRule, WorkerCounters};
use gf2_sim::presets::{dvb_t2::Modcod, Channel};
use gf2_sim::{Pipeline, Scheduler, TopologyExecutor};

mod common;
use common::{assert_three_columns_byte_identical_log_mean_iters, snr_point_to_counters};

/// At [`ES_N0`] frame 0, which falls back to the CPU, decodes and frame 1
/// fails.
const SEED: u64 = 8;
const ES_N0: EsN0Db = EsN0Db(5.9_f32 as f64);
const FRAMES: u64 = 2;
const WORKERS: NonZeroUsize = NonZeroUsize::new(2).unwrap();

fn decoder_config() -> DecoderConfig {
    DecoderConfig::new(DecoderAlgorithm::SumProduct, true)
}

/// The CPU-only reference arm.
fn cpu_only() -> WorkerCounters {
    let template = DvbT2BicmFrameSim::new(
        CodeRate::Rate1_2,
        DvbT2Modulation::Qam16,
        ES_N0,
        decoder_config(),
        DemapMethod::ExactLogMap,
    )
    .unwrap();
    run_snr_point(
        SEED,
        ES_N0.into(),
        StopRule::frames(FRAMES),
        WORKERS,
        || template.clone(),
        |_, ctx, sim| sim.simulate_frame(ctx),
    )
}

struct CapturedEvent {
    fields: HashMap<String, String>,
}

struct WarnCapture {
    events: Arc<Mutex<Vec<CapturedEvent>>>,
}

struct Visitor<'a>(&'a mut HashMap<String, String>);
impl tracing::field::Visit for Visitor<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0
            .insert(field.name().to_string(), format!("{value:?}"));
    }
}

impl tracing::Subscriber for WarnCapture {
    fn enabled(&self, meta: &tracing::Metadata<'_>) -> bool {
        *meta.level() == tracing::Level::WARN
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() != tracing::Level::WARN {
            return;
        }
        let mut fields = HashMap::new();
        event.record(&mut Visitor(&mut fields));
        self.events.lock().unwrap().push(CapturedEvent { fields });
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// `tracing::subscriber::set_global_default` installs at most one subscriber
/// per process, so every test in this binary shares this sink.
static CAPTURED_WARNS: OnceLock<Arc<Mutex<Vec<CapturedEvent>>>> = OnceLock::new();

/// Serializes every test in this binary that runs the pipeline while the
/// shared sink is asserted on, so one test's events cannot leak into another's
/// assertion window under multi-threaded bare `cargo test`.
static CAPTURE_GUARD: Mutex<()> = Mutex::new(());

/// Installs on first call and returns the shared sink, cleared. Callers hold
/// [`struct@CAPTURE_GUARD`] across their run and assertions.
fn shared_warn_capture() -> Arc<Mutex<Vec<CapturedEvent>>> {
    let events = CAPTURED_WARNS
        .get_or_init(|| {
            let events = Arc::new(Mutex::new(Vec::new()));
            tracing::subscriber::set_global_default(WarnCapture {
                events: events.clone(),
            })
            .expect("the shared sink is the first and only global subscriber");
            events
        })
        .clone();
    events.lock().unwrap().clear();
    events
}

fn build_gpu_pipeline_with_oom_injection(
    oom_modulus: u64,
    dump_dir: &std::path::Path,
) -> (Pipeline, Scheduler) {
    let mut pipeline = Pipeline::dvb_t2()
        .modcod(Modcod::Normal {
            rate: CodeRate::Rate1_2,
            modulation: DvbT2Modulation::Qam16,
        })
        .decoder(decoder_config())
        .demap(DemapMethod::ExactLogMap)
        .channel(Channel::awgn(ES_N0))
        .es_n0_points_db([ES_N0])
        .target_errors(0)
        .max_frames(FRAMES)
        .parallelism(WORKERS)
        .seed(SEED)
        .with_gpu(true)
        .build()
        .expect("in-scope MODCOD builds");
    let cfg = pipeline.config_mut();
    cfg.inject_gpu_oom_modulus = NonZeroU64::new(oom_modulus);
    cfg.diagnostic_dump_dir = Some(dump_dir.to_path_buf());
    let scheduler = Scheduler::from_pipeline(&pipeline).unwrap();
    assert!(scheduler.gpu_active());
    (pipeline, scheduler)
}

/// Runs both frames through `run` with OOM forced into the batches whose first
/// global frame is even: frame 0 decodes on the CPU and frame 1 on the device.
fn assert_oom_fallback(label: &str, run: impl FnOnce(&Pipeline, &Scheduler) -> WorkerCounters) {
    // The fallback warn fires on rayon worker threads, which a thread-local
    // subscriber misses.
    let _capture_serial = CAPTURE_GUARD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let events = shared_warn_capture();

    let scratch = scratch("gf2sim-oom-fallback-run");
    let (pipeline, scheduler) = build_gpu_pipeline_with_oom_injection(2, scratch.path());
    let mixed = run(&pipeline, &scheduler);
    assert_eq!((mixed.frames, mixed.errors), (FRAMES, 1), "{label}");
    assert_three_columns_byte_identical_log_mean_iters(&mixed, &cpu_only(), label);

    let captured = events.lock().unwrap();
    let fallbacks: Vec<_> = captured
        .iter()
        .filter(|e| {
            ["batch_id", "snr_idx", "device_id"]
                .iter()
                .all(|field| e.fields.contains_key(*field))
        })
        .map(|e| e.fields["batch_id"].as_str())
        .collect();
    assert_eq!(fallbacks, ["0"], "{label}: one fallback event, for batch 0");
}

#[test]
fn test_scheduler_oom_injection_matches_cpu_only_3_columns() {
    assert_oom_fallback("scheduler", |pipeline, scheduler| {
        let results = scheduler.run(pipeline).expect("OOM falls back");
        snr_point_to_counters(&results.per_point[0])
    });
}

#[test]
fn test_oom_fallback_run_matches_cpu_only_3_columns() {
    assert_oom_fallback("stage-driven", |pipeline, scheduler| {
        TopologyExecutor::run_dvb_t2_snr_point(pipeline, scheduler, FRAMES as usize)
            .expect("OOM falls back")
    });
}

#[test]
fn test_strict_gpu_config_promotes_oom_to_fatal_via_topology() {
    use gf2_sim::error::{FatalError, StageError};

    // The run emits dispatch events; the guard keeps them out of a sibling test's
    // capture.
    let _capture_serial = CAPTURE_GUARD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let scratch = scratch("gf2sim-sc4-strict");
    let dump_dir = scratch.path().to_path_buf();

    // Modulus 1 injects on every frame.
    let (mut pipeline, scheduler) = build_gpu_pipeline_with_oom_injection(1, &dump_dir);
    pipeline.config_mut().strict_gpu = true;

    let result = TopologyExecutor::run_dvb_t2_snr_point(&pipeline, &scheduler, 4);
    match result {
        Err(StageError::Fatal(FatalError::OutOfMemory { .. })) => {}
        Ok(c) => panic!(
            "SC4: expected Fatal::OutOfMemory from config-driven strict_gpu + modulus=1, \
             got Ok (frames={} errors={})",
            c.frames, c.errors
        ),
        Err(other) => panic!(
            "SC4: expected Fatal::OutOfMemory from config-driven strict_gpu + modulus=1, \
             got {other:?}"
        ),
    }

    let entries: Vec<_> = std::fs::read_dir(&dump_dir)
        .expect("dump dir must exist after strict OOM promotion")
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().map(|x| x == "json").unwrap_or(false))
        .collect();
    assert!(
        !entries.is_empty(),
        "SC4: at least one JSON dump file must be written on strict_gpu OOM promotion"
    );
}
