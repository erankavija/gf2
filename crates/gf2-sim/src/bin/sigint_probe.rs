//! Test-only subprocess harness for `tests/sigint_both_crates.rs`: one SIGINT
//! handler sets the interrupt token shared by a running gf2-sim checkpointed
//! point and a running gf2-coding sweep. The probe prints `ready` once both
//! campaigns run, then `gf2-sim interrupted: <bool>` when the gf2-sim campaign
//! returns. The probe exits with status 1 when the gf2-coding sweep reports
//! interruption. `gf2-coding finished` marks a sweep that ignored the token.
//! The one argument is the checkpoint directory.

use std::io::Write as _;
use std::num::NonZeroUsize;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;

use gf2_coding::simulation::{
    LinkIdentity, SimulationConfig, SimulationError, SimulationResult, SimulationRunner,
};
use gf2_coding::EbN0Db;
use gf2_sim::parallel::FrameOutcome;
use gf2_sim::snr_checkpoint::{kernel_config_hash, run_snr_point_checkpointed, CheckpointWriter};
use gf2_sim::{EsN0Db, PipelineConfig};

fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{line}").expect("write stdout");
    out.flush().expect("flush stdout");
}

fn main() -> ExitCode {
    let dir = std::env::args_os()
        .nth(1)
        .expect("usage: sigint_probe <checkpoint_dir>");
    let interrupt = Arc::new(AtomicBool::new(false));
    let handler_token = Arc::clone(&interrupt);
    ctrlc::set_handler(move || handler_token.store(true, Ordering::SeqCst))
        .expect("install the SIGINT handler");

    let (running_tx, running_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let sim_config = PipelineConfig {
        seed: 1,
        es_n0_points_db: vec![EsN0Db(6.0)],
        target_errors: 0,
        max_frames: 1 << 40,
        heartbeat_every_frames: 4096,
        checkpoint_dir: None,
        tracing_log_path: None,
        parallelism: NonZeroUsize::MIN,
        gpu_enabled: false,
        strict_gpu: false,
        diagnostic_dump_dir: None,
        inject_gpu_oom_modulus: None,
        interrupt: Arc::clone(&interrupt),
    };
    std::thread::spawn(move || {
        let link = LinkIdentity::uncoded("none".parse().expect("a valid identity part"));
        let hash = kernel_config_hash(&sim_config, &link);
        let writer = CheckpointWriter::new(&dir, link).expect("open the checkpoint directory");
        let mut first = true;
        let run = run_snr_point_checkpointed(
            &sim_config,
            0,
            EsN0Db(6.0),
            &writer,
            hash,
            None,
            || (),
            |_, _, _| FrameOutcome {
                errored: false,
                iterations: 1,
                info_bits: 1,
                bit_errors: 0,
                extra: (),
            },
            |_, _| {
                if std::mem::take(&mut first) {
                    running_tx.send(()).expect("signal the running campaign");
                }
            },
        )
        .expect("checkpointed point");
        say(&format!("gf2-sim interrupted: {}", run.interrupted));
        done_tx.send(()).expect("signal the returned campaign");
    });
    running_rx.recv().expect("the gf2-sim campaign starts");

    let coding_config = SimulationConfig {
        eb_n0_points_db: vec![EbN0Db(0.0), EbN0Db(1.0)],
        min_errors: 1,
        max_frames: 1,
        max_decoder_iterations: 1,
        link: None,
        rng_seed: Some(1),
        output_path: None,
        checkpoint_dir: None,
        tracing_log_path: None,
        heartbeat_every_frames: None,
        interrupt,
    };
    let result = SimulationRunner::run_points(&coding_config, |index, eb_n0_db, _| {
        if index == 0 {
            say("ready");
            done_rx.recv().expect("the gf2-sim campaign returns");
        }
        SimulationResult::from_coded_counts(eb_n0_db, 1, 0, 1, 0, 1, None)
    });
    match result {
        Err(SimulationError::Interrupted) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
        Ok(_) => {
            say("gf2-coding finished");
            ExitCode::SUCCESS
        }
    }
}
