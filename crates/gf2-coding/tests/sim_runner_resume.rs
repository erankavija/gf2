//! Point-boundary interruption and CSV resume through the campaign CLI.
#![cfg(all(unix, feature = "sim-observability", feature = "parallel"))]

use gf2_coding::simulation::SimulationResult;
use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

const PRODUCT: &str = r#"
type = "product"
component = "ebch_16_11"
turbo = { max_iterations = 1, alpha = 0.5, list_size = 1, max_queries = 10 }
"#;
const LDPC: &str = r#"
type = "ldpc"
base_graph = 2
n = 32
k = 8
algorithm = "nms"
"#;

fn campaign(dir: &Path, curve: &str, checkpoint: bool, snr: &str, errors: usize, frames: usize) {
    let extra = if checkpoint {
        "checkpoint_dir = 'checkpoints'"
    } else {
        ""
    };
    fs::write(
        dir.join("campaign.toml"),
        format!(
            r#"
[campaign]
name = "test"
output_dir = "results"
[[curve]]
name = "sample"
{curve}
{extra}
snr = {{ {snr} }}
min_errors = {errors}
max_frames = {frames}
"#
        ),
    )
    .unwrap();
}

fn command(dir: &Path, parallel: bool) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sim_runner"));
    cmd.current_dir(dir)
        .arg("campaign.toml")
        .env("RAYON_NUM_THREADS", "2");
    if parallel {
        cmd.arg("--parallel");
    }
    cmd
}

struct CampaignChild(Child);
impl Drop for CampaignChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn stderr_stream() -> (fs::File, Stdio, usize) {
    let (reader, writer) = UnixStream::pair().unwrap();
    let mut reader = fs::File::from(OwnedFd::from(reader));
    writer.set_nonblocking(true).unwrap();
    let mut probe = fs::File::from(OwnedFd::from(writer.try_clone().unwrap()));
    let mut buffered = 0;
    let block = [0; 65536];
    loop {
        match probe.write(&block) {
            Ok(n) => buffered += n,
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) => panic!("measuring stderr socket capacity failed: {e}"),
        }
    }
    reader.read_exact(&mut vec![0; buffered]).unwrap();
    writer.set_nonblocking(false).unwrap();
    (reader, OwnedFd::from(writer).into(), buffered)
}

fn assert_sigint_drains_admitted_points(curve: &str, parallel: bool, checkpoint: bool, late: bool) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let frames = if curve == LDPC { 20_000 } else { 12 };
    let (stderr, child_stderr, buffered) = stderr_stream();
    const MIN_DONE_LINE_BYTES: usize = 32;
    // The remaining DONE lines exceed the stderr buffer even if the test is
    // descheduled until the child blocks.
    let steps = 500 + 2 * buffered.div_ceil(MIN_DONE_LINE_BYTES);
    let stop = 20.0 + steps as f64 * 0.01;
    campaign(
        path,
        curve,
        checkpoint,
        &format!("start = 20.0, stop = {stop}, step = 0.01"),
        frames + 1,
        frames,
    );
    let csv = path.join("results/sample.csv");
    let admission_log = path.join("admissions");
    let mut child = CampaignChild(
        command(path, parallel)
            .env("GF2_SIM_POINT_LOG", &admission_log)
            .stdout(Stdio::null())
            .stderr(child_stderr)
            .spawn()
            .unwrap(),
    );
    let mut stderr = BufReader::with_capacity(1024, stderr);
    let mut line = String::new();
    let mut completed = 0;
    loop {
        line.clear();
        assert_ne!(
            stderr.read_line(&mut line).unwrap(),
            0,
            "child exited before readiness"
        );
        completed += usize::from(line.contains(" DONE:"));
        let ready = if late {
            completed == 2
        } else if curve == LDPC {
            line.contains("frames=1000,")
        } else {
            completed == 1
        };
        if ready {
            break;
        }
    }
    assert!(Command::new("kill")
        .arg("-INT")
        .arg(child.0.id().to_string())
        .status()
        .unwrap()
        .success());

    // Keep stderr backpressure until the handler reaches the admission gate.
    while child.0.try_wait().unwrap().is_none()
        && !fs::read_to_string(&admission_log)
            .unwrap()
            .contains("interrupt\n")
    {
        sleep(Duration::from_millis(1));
    }
    let mut remaining_stderr = String::new();
    stderr.read_to_string(&mut remaining_stderr).unwrap();
    let status = child.0.wait().unwrap();
    assert_eq!(
        status.code(),
        Some(1),
        "parallel={parallel}, checkpoint={checkpoint}, late={late}: {status}\n{remaining_stderr}"
    );
    let log = fs::read_to_string(&admission_log).unwrap();
    let (before, after) = log
        .split_once("interrupt\n")
        .expect("child exited without an interrupt receipt");
    assert!(after.is_empty(), "admission after SIGINT: {after}");
    let admitted: BTreeSet<_> = before
        .lines()
        .map(|line| line.strip_prefix("admitted ").unwrap().to_owned())
        .collect();
    assert_eq!(
        admitted.len(),
        before.lines().count(),
        "duplicate admission"
    );
    assert!((1..=steps).contains(&admitted.len()));

    let csv = fs::read_to_string(&csv).unwrap();
    let mut finished = BTreeSet::new();
    for line in csv.lines().skip(1) {
        let point = SimulationResult::from_csv_row(line).unwrap();
        assert_eq!(point.num_frames, frames);
        assert!(finished.insert(format!("{:.6}", point.eb_n0_db)));
    }
    assert_eq!(finished, admitted);
    if late {
        assert!(finished.len() >= 2);
    }
    let ck_dir = path.join("checkpoints/sample");
    assert_eq!(ck_dir.exists(), checkpoint);
    if checkpoint {
        let mut saved = BTreeSet::new();
        for file in fs::read_dir(ck_dir).unwrap() {
            let file = file.unwrap();
            if file.path().extension().is_some_and(|ext| ext == "json") {
                let row: serde_json::Value =
                    serde_json::from_slice(&fs::read(file.path()).unwrap()).unwrap();
                assert_eq!(row["completed"], true);
                assert_eq!(row["frames_completed"], frames);
                assert!(saved.insert(format!("{:.6}", row["eb_n0_db"].as_f64().unwrap())));
            }
        }
        assert_eq!(saved, finished);
    }
}

#[test]
fn sigint_finishes_inflight_points() {
    for (curve, parallel) in [
        (LDPC, false),
        (LDPC, true),
        (PRODUCT, false),
        (PRODUCT, true),
    ] {
        for checkpoint in [false, true] {
            assert_sigint_drains_admitted_points(curve, parallel, checkpoint, false);
        }
    }
}

#[test]
fn sigint_after_two_sequential_points_finish() {
    assert_sigint_drains_admitted_points(LDPC, false, false, true);
}

#[test]
fn parallel_product_resumes_sparse_csv_in_original_seed_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    campaign(
        path,
        PRODUCT,
        false,
        "start = -40.0, stop = 40.0, step = 20.0",
        1,
        2,
    );
    let csv = path.join("results/sample.csv");
    let full = command(path, true).output().unwrap();
    assert!(
        full.status.success(),
        "{}",
        String::from_utf8_lossy(&full.stderr)
    );
    let expected = fs::read_to_string(&csv).unwrap();
    let lines: Vec<_> = expected.lines().collect();
    assert_eq!(lines.len(), 6);
    let error_limited = gf2_coding::simulation::SimulationResult::from_csv_row(lines[2]).unwrap();
    let frame_limited = gf2_coding::simulation::SimulationResult::from_csv_row(lines[5]).unwrap();
    assert_eq!(error_limited.num_frame_errors, 1);
    assert_eq!(frame_limited.num_frames, 2);
    assert_eq!(frame_limited.num_frame_errors, 0);
    let prefix = format!("{}\n{}\n{}\n", lines[0], lines[2], lines[5]);
    fs::write(&csv, prefix).unwrap();
    let resumed = command(path, true).output().unwrap();
    assert!(
        resumed.status.success(),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert_eq!(fs::read_to_string(csv).unwrap(), expected);
    let log = String::from_utf8_lossy(&resumed.stderr);
    assert_eq!(log.matches(" DONE:").count(), 3, "{log}");
}
