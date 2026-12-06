use gf2_sim::EsN0Db;
use std::error::Error;
use std::num::NonZeroUsize;

use gf2_coding::ldpc::dvb_t2::bit_interleaver::DvbT2Modulation;
use gf2_coding::CodeRate;
use gf2_sim::presets::{dvb_t2, nr_5g};
use gf2_sim::{Pipeline, Scheduler, SimulationResults};
use std::sync::atomic::Ordering;

#[path = "../examples/dvb_t2_quickstart.rs"]
mod dvb_t2_quickstart;

#[test]
fn readme_dvb_t2_sweep_matches_compiled_example() -> Result<(), Box<dyn Error>> {
    let readme = include_str!("../../../README.md");
    let source = include_str!("../examples/dvb_t2_quickstart.rs");
    let snippet = readme
        .split_once("<!-- DVB-T2 quickstart -->\n\n```rust\n")
        .unwrap()
        .1
        .split_once("\n```")
        .unwrap()
        .0;
    let compiled = source
        .split_once("    // README snippet start\n")
        .unwrap()
        .1
        .split_once("\n    // README snippet end")
        .unwrap()
        .0;
    let compiled = compiled
        .lines()
        .map(|line| line.strip_prefix("    ").unwrap());
    assert!(snippet.lines().count() <= 6);
    assert_eq!(snippet, compiled.collect::<Vec<_>>().join("\n"));
    dvb_t2_quickstart::main()
}

fn assert_sweep_stops_at_error_target_or_frame_cap(results: &SimulationResults) {
    let [noisy, clean] = results.per_point.as_slice() else {
        panic!("expected two sweep points");
    };
    assert_eq!(
        (noisy.es_n0_db, noisy.frames, noisy.errors),
        (EsN0Db(-8.0), 1, 1)
    );
    assert_eq!(
        (clean.es_n0_db, clean.frames, clean.errors),
        (EsN0Db(20.0), 3, 0)
    );
}

fn assert_default_workers_are_deterministic(
    default: Pipeline,
    one: Pipeline,
) -> Result<(), Box<dyn Error>> {
    assert_eq!(
        default.config().parallelism,
        std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN)
    );
    assert_eq!(one.config().parallelism, NonZeroUsize::MIN);
    let results = default.run()?;
    assert_sweep_stops_at_error_target_or_frame_cap(&results);
    assert_eq!(results, one.run()?);
    Ok(())
}

#[test]
fn dvb_t2_sweep_with_default_decoder_demap_and_workers() -> Result<(), Box<dyn Error>> {
    let builder = || {
        Pipeline::dvb_t2()
            .modcod(dvb_t2::Modcod::normal(
                CodeRate::Rate1_2,
                DvbT2Modulation::Qam16,
            ))
            .channel(dvb_t2::Channel::awgn(EsN0Db(6.0)))
            .es_n0_points_db([EsN0Db(-8.0), EsN0Db(20.0)])
            .target_errors(1)
            .max_frames(3)
            .seed(42)
    };
    assert_default_workers_are_deterministic(
        builder().build()?,
        builder().parallelism(NonZeroUsize::MIN).build()?,
    )
}

#[test]
fn checkpointed_preset_sweep_stops_at_the_same_boundary() -> Result<(), Box<dyn Error>> {
    let dir = gf2_core::test_scratch::scratch("preset-sweep");
    let pipeline = Pipeline::dvb_t2()
        .modcod(dvb_t2::Modcod::normal(
            CodeRate::Rate1_2,
            DvbT2Modulation::Qam16,
        ))
        .channel(dvb_t2::Channel::awgn(EsN0Db(6.0)))
        .es_n0_points_db([EsN0Db(-8.0), EsN0Db(20.0)])
        .target_errors(1)
        .max_frames(3)
        .parallelism(NonZeroUsize::MIN)
        .checkpoint_dir(Some(dir.path().to_path_buf()))
        .seed(42)
        .build()?;
    let ordinary = pipeline.run()?;
    assert_sweep_stops_at_error_target_or_frame_cap(&ordinary);
    let checkpointed = pipeline.run_checkpointed(false)?;
    assert!(!checkpointed.interrupted);
    assert_eq!(ordinary, checkpointed.results);

    let interrupt = std::sync::Arc::clone(&pipeline.config().interrupt);
    let partial = Scheduler::from_pipeline(&pipeline).run_sweep_checkpointed(
        &pipeline,
        false,
        &|point, frame| {
            if (point, frame) == (1, 0) {
                interrupt.store(true, Ordering::SeqCst);
            }
        },
    );
    interrupt.store(false, Ordering::SeqCst);
    let partial = partial?;
    assert!(partial.interrupted);
    assert_eq!(partial.results.per_point[1].frames, 1);
    let resumed = pipeline.run_checkpointed(true)?;
    assert!(!resumed.interrupted);
    assert_eq!(ordinary, resumed.results);
    Ok(())
}

#[test]
fn nr_5g_sweep_with_default_decoder_demap_and_workers() -> Result<(), Box<dyn Error>> {
    let builder = || {
        Pipeline::nr_5g()
            .base_graph(nr_5g::BaseGraph::Bg2)
            .lifting_size(2)
            .rate(nr_5g::Nr5gRate::R1_2)
            .channel(nr_5g::Channel::awgn(EsN0Db(6.0)))
            .es_n0_points_db([EsN0Db(-8.0), EsN0Db(20.0)])
            .target_errors(1)
            .max_frames(3)
            .seed(42)
    };
    assert_default_workers_are_deterministic(
        builder().build()?,
        builder().parallelism(NonZeroUsize::MIN).build()?,
    )
}
