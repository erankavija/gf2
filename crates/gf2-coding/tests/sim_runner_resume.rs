//! Point-boundary interruption and CSV resume through the campaign CLI.
#![cfg(all(unix, feature = "sim-observability", feature = "parallel"))]

use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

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

#[test]
fn sigint_finishes_inflight_points() {
    for (curve, parallel) in [
        (LDPC, false),
        (LDPC, true),
        (PRODUCT, false),
        (PRODUCT, true),
    ] {
        for checkpoint in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path();
            let frames = if curve == LDPC { 20_000 } else { 12 };
            campaign(
                path,
                curve,
                checkpoint,
                "start = 20.0, stop = 25.0, step = 0.01",
                frames + 1,
                frames,
            );
            let csv = path.join("results/sample.csv");
            let log = path.join("stderr");
            let mut child = CampaignChild(
                command(path, parallel)
                    .stdout(Stdio::null())
                    .stderr(fs::File::create(&log).unwrap())
                    .spawn()
                    .unwrap(),
            );
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut sent = false;
            let status = loop {
                if let Some(status) = child.0.try_wait().unwrap() {
                    break status;
                };
                assert!(
                    Instant::now() < deadline,
                    "parallel={parallel}, checkpoint={checkpoint}: child timed out"
                );
                let ready = if curve == LDPC {
                    // The progress line proves a frame of an in-flight point has run.
                    fs::read_to_string(&log).unwrap().contains("frames=1000,")
                } else {
                    fs::read_to_string(&csv).is_ok_and(|s| s.lines().count() >= 2)
                };
                if !sent && ready {
                    assert!(Command::new("kill")
                        .arg("-INT")
                        .arg(child.0.id().to_string())
                        .status()
                        .unwrap()
                        .success());
                    sent = true;
                }
                sleep(Duration::from_millis(1));
            };
            assert!(sent);
            assert_eq!(
                status.code(),
                Some(1),
                "parallel={parallel}, checkpoint={checkpoint}: {status}"
            );
            let csv = fs::read_to_string(&csv).unwrap();
            let rows = csv.lines().skip(1).count();
            if curve == LDPC {
                let workers = if parallel { 2 } else { 1 };
                assert!((1..=workers).contains(&rows), "{rows} SNR points finished");
            } else {
                assert!((1..501).contains(&rows));
            }
            assert!(csv.lines().skip(1).all(|line| {
                gf2_coding::simulation::SimulationResult::from_csv_row(line)
                    .unwrap()
                    .num_frames
                    == frames
            }));
            let ck_dir = path.join("checkpoints/sample");
            assert_eq!(ck_dir.exists(), checkpoint);
            if checkpoint {
                let mut saved = 0;
                for file in fs::read_dir(ck_dir)
                    .unwrap()
                    .flatten()
                    .filter(|e| e.path().extension().is_some_and(|ext| ext == "json"))
                {
                    let row: serde_json::Value =
                        serde_json::from_slice(&fs::read(file.path()).unwrap()).unwrap();
                    assert_eq!(row["completed"], true);
                    assert_eq!(row["frames_completed"], frames);
                    saved += 1;
                }
                assert_eq!(saved, rows);
            }
        }
    }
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
