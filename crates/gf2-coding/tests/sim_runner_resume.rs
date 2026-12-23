//! Point-boundary interruption and CSV resume through the campaign CLI.
#![cfg(all(unix, feature = "sim-observability"))]

use gf2_coding::product::{ExtendedBchComponent, ProductCode, TurboDecoder, TurboDecoderConfig};
use gf2_coding::simulation::{count_bit_errors, BpskAwgnChannel, ChannelModel, SimulationResult};
use gf2_coding::EbN0Db;
use gf2_core::rng::splitmix64;
use gf2_core::BitVec;
use rand::{rngs::StdRng, SeedableRng};
use std::collections::BTreeSet;
use std::fs;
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

/// SIGINT after `ready` rows exist stops the campaign at a point boundary:
/// every persisted row and checkpoint is a finished point, and the sweep ends
/// before its last point.
fn assert_sigint_finishes_points(curve: &str, parallel: bool, checkpoint: bool, ready: usize) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let frames = if curve == LDPC { 20_000 } else { 12 };
    const POINTS: usize = 10_000;
    let stop = 20.0 + POINTS as f64 * 0.01;
    campaign(
        path,
        curve,
        checkpoint,
        &format!("start = 20.0, stop = {stop}, step = 0.01"),
        frames + 1,
        frames,
    );
    let csv = path.join("results/sample.csv");
    let mut child = CampaignChild(
        command(path, parallel)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut completed = 0;
    while completed < ready {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "child exited before SIGINT readiness (completed {completed})"
        );
        sleep(Duration::from_millis(1));
        completed = fs::read_to_string(&csv)
            .map(|contents| contents.lines().skip(1).count())
            .unwrap_or_default();
    }
    assert!(Command::new("kill")
        .arg("-INT")
        .arg(child.0.id().to_string())
        .status()
        .unwrap()
        .success());
    let status = child.0.wait().unwrap();
    assert_eq!(
        status.code(),
        Some(1),
        "parallel={parallel}, checkpoint={checkpoint}, ready={ready}: {status}"
    );

    let csv = fs::read_to_string(&csv).unwrap();
    let mut finished = BTreeSet::new();
    for line in csv.lines().skip(1) {
        let point = SimulationResult::from_csv_row(line).unwrap();
        assert_eq!(point.num_frames, frames);
        assert!(finished.insert(format!("{:.6}", point.eb_n0_db)));
    }
    assert!((ready..POINTS).contains(&finished.len()));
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
            assert_sigint_finishes_points(curve, parallel, checkpoint, 1);
        }
    }
}

#[test]
fn sigint_after_two_sequential_points_finish() {
    assert_sigint_finishes_points(LDPC, false, false, 2);
}

#[test]
fn parallel_product_resumes_sparse_csv_in_original_seed_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    campaign(path, PRODUCT, false, SWEEP, 1, 2);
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
}

const SWEEP: &str = "start = -40.0, stop = 40.0, step = 20.0";

/// `(frames, bit errors)` of the five `SWEEP` points of `PRODUCT` with one
/// frame error, two frames and the default seed, in every build.
const SWEEP_COUNTS: [(usize, usize); 5] = [(1, 62), (1, 61), (1, 15), (2, 0), (2, 0)];

fn counts(csv: &str) -> Vec<(usize, usize)> {
    csv.lines()
        .skip(1)
        .map(|line| {
            let point = SimulationResult::from_csv_row(line).unwrap();
            (point.num_frames, point.num_bit_errors)
        })
        .collect()
}

/// Each subset of the points already in the CSV leaves another set of points
/// to compute before a given one.
#[test]
fn parallel_product_counts_do_not_depend_on_the_other_points_computed() {
    let simd = cfg!(feature = "simd");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    campaign(path, PRODUCT, false, SWEEP, 1, 2);
    fs::create_dir(path.join("results")).unwrap();
    let csv = path.join("results/sample.csv");
    let run = || {
        let output = command(path, true).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        fs::read_to_string(&csv).unwrap()
    };
    let full = run();
    let (header, rows) = full.split_once('\n').unwrap();
    let rows: Vec<_> = rows.lines().collect();
    for kept in 0u32..1 << rows.len() {
        let mut partial = format!("{header}\n");
        for (_, row) in rows.iter().enumerate().filter(|(i, _)| kept >> i & 1 == 1) {
            partial += &format!("{row}\n");
        }
        fs::write(&csv, partial).unwrap();
        assert_eq!(run(), full, "simd: {simd}, rows kept: {kept:05b}");
    }
    assert_eq!(counts(&full), SWEEP_COUNTS, "simd: {simd}");
}

/// The counts equal those of the frames drawn and decoded here one by one,
/// last point and last frame first, each on a decoder of its own.
#[test]
fn parallel_product_counts_equal_a_reversed_frame_by_frame_evaluation() {
    let code = ProductCode::new(ExtendedBchComponent::ebch_16_11());
    let errors_of = |point: usize, frame: u64| {
        let mut point_state = 42 ^ (point as u64).rotate_left(32);
        let mut frame_state = splitmix64(&mut point_state) ^ frame;
        let mut rng = StdRng::seed_from_u64(splitmix64(&mut frame_state));
        let message = BitVec::random(code.k(), &mut rng);
        let llrs = BpskAwgnChannel.transmit_and_demodulate(
            &code.encode_product(&message),
            EbN0Db(20.0 * point as f64 - 40.0),
            code.rate(),
            &mut rng,
        );
        let config = TurboDecoderConfig {
            max_iterations: 1,
            alpha: 0.5,
            list_size: 1,
            max_queries: 10,
            ..TurboDecoderConfig::default()
        };
        let decoder = TurboDecoder::new(ExtendedBchComponent::ebch_16_11(), config);
        count_bit_errors(&message, &decoder.decode(&llrs).decoded_bits)
    };
    for (point, expected) in SWEEP_COUNTS.into_iter().enumerate().rev() {
        let second = errors_of(point, 1);
        let first = errors_of(point, 0);
        let counted = if first > 0 { (1, first) } else { (2, second) };
        assert_eq!(counted, expected, "point {point}");
    }
}
