//! Point-boundary interruption and CSV resume through the campaign CLI.
#![cfg(all(unix, feature = "sim-observability"))]

use gf2_coding::product::{ExtendedBchComponent, ProductCode, TurboDecoder, TurboDecoderConfig};
use gf2_coding::simulation::{count_bit_errors, BpskAwgnChannel, ChannelModel, SimulationResult};
use gf2_coding::EbN0Db;
use gf2_core::BitVec;
use rand::{rngs::StdRng, SeedableRng};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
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
const GLDPC: &str = r#"
type = "gldpc"
variant = "lentmaier_1024"
sogrand = { list_size = 1, max_queries = 10 }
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
    let mut lines = csv.lines();
    let header = lines.next().unwrap();
    for line in lines {
        let point = SimulationResult::from_csv_row(header, line).unwrap();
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
    for (curve, parallel, checkpoint) in [
        (LDPC, false, true),
        (LDPC, true, false),
        (PRODUCT, false, false),
        (PRODUCT, true, true),
    ] {
        assert_sigint_finishes_points(curve, parallel, checkpoint, 1);
    }
}

#[test]
fn sigint_after_two_sequential_points_finish() {
    assert_sigint_finishes_points(LDPC, false, false, 2);
}

#[test]
fn parallel_product_resumes_sparse_csv_exactly() {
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
    let error_limited =
        gf2_coding::simulation::SimulationResult::from_csv_row(lines[0], lines[2]).unwrap();
    let frame_limited =
        gf2_coding::simulation::SimulationResult::from_csv_row(lines[0], lines[5]).unwrap();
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
const SWEEP_COUNTS: [(usize, usize); 5] = [(1, 70), (1, 60), (1, 21), (2, 0), (2, 0)];

fn counts(csv: &str) -> Vec<(usize, usize)> {
    let mut lines = csv.lines();
    let header = lines.next().unwrap();
    lines
        .map(|line| {
            let point = SimulationResult::from_csv_row(header, line).unwrap();
            (point.num_frames, point.num_bit_errors)
        })
        .collect()
}

/// The CSV of `curve` over `snr` with one frame error and two frames, after a
/// run that finds the CSV `stored`.
fn run(curve: &str, parallel: bool, checkpoint: bool, snr: &str, stored: Option<&str>) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    campaign(path, curve, checkpoint, snr, 1, 2);
    fs::create_dir(path.join("results")).unwrap();
    let csv = path.join("results/sample.csv");
    if let Some(stored) = stored {
        fs::write(&csv, stored).unwrap();
    }
    complete(path, parallel)
}

/// Runs the campaign in `dir` to its end and returns its CSV.
fn complete(dir: &Path, parallel: bool) -> String {
    let output = command(dir, parallel).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    fs::read_to_string(dir.join("results/sample.csv")).unwrap()
}

/// Counts at -2, -0.5, 1 and 2.5 dB with the default seed, equal in every
/// build and with either runner.
#[test]
fn counts_are_the_same_in_every_build() {
    type Counts = [(usize, usize); 4];
    let cases: [(&str, usize, usize, Counts); 3] = [
        (PRODUCT, 5, 20, [(5, 119), (5, 131), (5, 51), (6, 29)]),
        (LDPC, 5, 20, [(6, 19), (5, 12), (20, 12), (20, 6)]),
        (GLDPC, 1, 2, [(1, 142), (1, 94), (1, 66), (2, 0)]),
    ];
    for (curve, errors, frames, expected) in cases {
        for parallel in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let snr = "start = -2.0, stop = 2.5, step = 1.5";
            campaign(dir.path(), curve, false, snr, errors, frames);
            let csv = complete(dir.path(), parallel);
            assert_eq!(counts(&csv), expected, "{curve} {parallel}");
        }
    }
}

/// The stored rows a resumed sweep finds, bit `i` for row `i`: none, the first,
/// a gap at either end, the last two and all.
const KEPT: [u32; 6] = [0b00000, 0b00001, 0b01010, 0b10101, 0b11000, 0b11111];

/// Runs `curve` with the points of each set of [`KEPT`] already stored, over shorter lists and with a checkpoint folder. Every row
/// equals that of the full sweep, which it returns.
fn assert_rows_stand_alone(curve: &str, parallel: bool) -> String {
    let full = run(curve, parallel, false, SWEEP, None);
    let lines: Vec<_> = full.lines().collect();
    let table = |rows: &[usize]| {
        let rows: String = rows.iter().map(|i| format!("{}\n", lines[i + 1])).collect();
        format!("{}\n{rows}", lines[0])
    };
    for kept in KEPT {
        let rows: Vec<_> = (0..5).filter(|i| kept >> i & 1 == 1).collect();
        let resumed = run(curve, parallel, false, SWEEP, Some(&table(&rows)));
        assert_eq!(resumed, full, "{curve} {parallel}, rows kept: {rows:?}");
    }
    let lists: [(&str, &[usize]); 3] = [
        ("start = 0.0, stop = 40.0, step = 40.0", &[2, 4]),
        ("start = -20.0, stop = 20.0, step = 40.0", &[1, 3]),
        ("start = -40.0, stop = -40.0, step = 1.0", &[0]),
    ];
    for (snr, rows) in lists {
        let listed = run(curve, parallel, false, snr, None);
        assert_eq!(listed, table(rows), "{curve} {parallel}, {snr}");
    }
    let checkpointed = run(curve, parallel, true, SWEEP, None);
    assert_eq!(checkpointed, full, "{curve} {parallel}, checkpoints");
    full
}

#[test]
fn product_rows_stand_alone_and_agree_between_the_runners() {
    let simd = cfg!(feature = "simd");
    for parallel in [false, true] {
        let full = assert_rows_stand_alone(PRODUCT, parallel);
        assert_eq!(counts(&full), SWEEP_COUNTS, "simd: {simd} {parallel}");
    }
}

#[test]
fn ldpc_rows_stand_alone_and_agree_between_the_runners() {
    let sequential = assert_rows_stand_alone(LDPC, false);
    let parallel = assert_rows_stand_alone(LDPC, true);
    assert_eq!(sequential, parallel);
}

#[test]
fn gldpc_rows_stand_alone_and_agree_between_the_runners() {
    let sequential = assert_rows_stand_alone(GLDPC, false);
    let parallel = assert_rows_stand_alone(GLDPC, true);
    assert_eq!(sequential, parallel);
}

/// 1.3 dB is one point as a range end, as `1.30` and in a CSV row.
#[test]
fn a_point_is_its_value_however_it_is_written() {
    let range = run(
        LDPC,
        false,
        false,
        "start = 1.1, stop = 1.3, step = 0.1",
        None,
    );
    let last = range.lines().last().unwrap();
    assert!(last.starts_with("1.3,"), "{last}");
    let header = range.lines().next().unwrap();
    let alone = format!("{header}\n{last}\n");
    let snr = "start = 1.30, stop = 1.30, step = 1.0";
    assert_eq!(run(LDPC, false, false, snr, None), alone);

    // A stored row is recognized by value: the marked count survives.
    let mut fields: Vec<_> = last.split(',').collect();
    fields[0] = "1.30";
    fields[4] = "7";
    fields[6] = "1";
    let stored = format!("{header}\n{}\n", fields.join(","));
    let resumed = run(LDPC, false, false, snr, Some(&stored));
    assert_eq!(counts(&resumed)[0].1, 7);
}

/// The CLI refuses a CSV of another seed and leaves the file as it is.
#[test]
fn a_csv_of_another_seed_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    for (curve, parallel) in [(LDPC, false), (LDPC, true), (PRODUCT, true)] {
        campaign(dir.path(), curve, false, SWEEP, 1, 2);
        let csv = dir.path().join("results/sample.csv");
        let _ = fs::remove_file(&csv);
        let stored = complete(dir.path(), parallel);
        assert!(stored.lines().skip(1).all(|row| row.contains(",42,")));
        let refused = command(dir.path(), parallel)
            .args(["--seed", "7"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(!refused.status.success());
        assert!(stderr.contains("Result CSV seed mismatch"), "{stderr}");
        assert_eq!(fs::read_to_string(&csv).unwrap(), stored);
    }
}

/// Every file below `dir` with its bytes.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut pending = vec![dir.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.insert(path.clone(), fs::read(path).unwrap());
            }
        }
    }
    files
}

/// Stores a sweep at `scale = 0.75` without its last point, then resumes it at
/// `scale = 0.5`. The sweep is refused with both factors named, and every file
/// stays as it was.
fn assert_another_factor_is_refused(checkpoint: bool) {
    for parallel in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let at_scale = |scale: &str| {
            let curve = format!("{LDPC}scale = {scale}\n");
            campaign(path, &curve, checkpoint, SWEEP, 1, 2);
        };
        at_scale("0.75");
        let full = complete(path, parallel);
        let csv = path.join("results/sample.csv");
        if checkpoint {
            fs::remove_file(&csv).unwrap();
            fs::remove_file(path.join("checkpoints/sample/snr_0004.json")).unwrap();
        } else {
            let kept: String = full.lines().take(5).map(|l| format!("{l}\n")).collect();
            fs::write(&csv, kept).unwrap();
        }

        at_scale("0.5");
        let stored = snapshot(path);
        let output = command(path, parallel).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success(),
            "parallel={parallel}: the sweep at 0.5 resumed points decoded at 0.75\n{stderr}"
        );
        for factor in ["alpha=0.75", "alpha=0.5"] {
            assert!(stderr.contains(factor), "{factor}: {stderr}");
        }
        assert!(
            snapshot(path) == stored,
            "parallel={parallel}: files changed"
        );
    }
}

#[test]
fn a_checkpoint_of_another_factor_is_refused() {
    assert_another_factor_is_refused(true);
}

#[test]
fn a_csv_of_another_factor_is_refused() {
    assert_another_factor_is_refused(false);
}

/// The link in the last column of a CSV row.
fn stored_link(csv: &str) -> &str {
    csv.lines().last().unwrap().rsplit_once(',').unwrap().1
}

/// The CSV names the values that the curve runs with, defaults included, and
/// a change to any of them is refused.
#[test]
fn a_csv_names_the_resolved_link_and_refuses_another() {
    let rician = "channel = { kind = 'rician', k_factor = 5.0, coherence_block = 512, taps = 1 }\n";
    let offset = LDPC.replace("nms", "offset_ms") + "scale = 0.75\n";
    let with_rician = format!("{LDPC}{rician}");
    let cases: [(&str, String, &[&str]); 10] = [
        (LDPC, LDPC.replace("k = 8", "k = 10"), &["k=8", "k=10"]),
        (
            LDPC,
            LDPC.replace("graph = 2", "graph = 1"),
            &["bg=2", "bg=1"],
        ),
        (LDPC, with_rician.clone(), &["bpsk awgn", "qpsk rician"]),
        (
            &with_rician,
            with_rician.replace("5.0", "4.0"),
            &["k_factor=5", "k_factor=4"],
        ),
        (LDPC, offset, &["nms alpha=", "offset_ms beta=0.75"]),
        (LDPC, format!("{LDPC}scale = 0.5\n"), &["nms alpha=0.5"]),
        (
            PRODUCT,
            PRODUCT.replace("ebch_16_11", "ebch_16_7"),
            &["ebch_16_11", "ebch_16_7"],
        ),
        (
            PRODUCT,
            PRODUCT.replace("alpha = 0.5", "alpha = 0.25"),
            &["sogrand", "alpha=0.5", "alpha=0.25"],
        ),
        (
            PRODUCT,
            PRODUCT.replace("alpha", "engine = 'bcjr', alpha"),
            &["turbo sogrand", "turbo bcjr"],
        ),
        (
            GLDPC,
            GLDPC.replace("list_size = 1", "alpha = 0.5, list_size = 1"),
            &["alpha=0.7", "alpha=0.5"],
        ),
    ];
    for (stored, requested, named) in cases {
        for parallel in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path();
            let snr = "start = 0.0, stop = 0.0, step = 1.0";
            campaign(path, stored, false, snr, 1, 1);
            let csv = complete(path, parallel);
            assert!(stored_link(&csv).starts_with("code="), "{csv}");
            assert_eq!(complete(path, parallel), csv, "{stored}");

            campaign(path, &requested, false, snr, 1, 1);
            let files = snapshot(path);
            let output = command(path, parallel).output().unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{requested}: {stderr}");
            for text in named {
                assert!(stderr.contains(text), "{text}: {stderr}");
            }
            assert!(snapshot(path) == files, "{requested}: files changed");
        }
    }
}

/// A `gpu_bcjr` curve that the CPU decodes is a `bcjr` curve: its CSV and
/// checkpoints name `bcjr`, resume a `bcjr` curve and refuse GPU results.
#[cfg(not(feature = "hip"))]
#[test]
fn a_gpu_bcjr_curve_without_a_device_is_stored_and_resumed_as_bcjr() {
    let snr = "start = 0.0, stop = 0.0, step = 1.0";
    let engine = |name| PRODUCT.replace("alpha", &format!("engine = '{name}', alpha"));
    for parallel in [false, true] {
        for checkpoint in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path();
            campaign(path, &engine("gpu_bcjr"), checkpoint, snr, 1, 1);
            let output = command(path, parallel).output().unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{stderr}");
            let notices = stderr.lines().filter(|l| l.contains("gpu_bcjr")).count();
            assert_eq!(notices, 1, "{stderr}");
            let csv_path = path.join("results/sample.csv");
            let csv = fs::read_to_string(&csv_path).unwrap();
            assert!(stored_link(&csv).contains("decoder=turbo bcjr"), "{csv}");

            campaign(path, &engine("bcjr"), checkpoint, snr, 1, 1);
            assert_eq!(complete(path, parallel), csv);

            campaign(path, &engine("gpu_bcjr"), checkpoint, snr, 1, 1);
            let stored = if checkpoint {
                fs::remove_file(&csv_path).unwrap();
                path.join("checkpoints/sample/config_hash.txt")
            } else {
                csv_path
            };
            let text = fs::read_to_string(&stored).unwrap();
            fs::write(&stored, text.replace("turbo bcjr", "turbo gpu_bcjr")).unwrap();
            let files = snapshot(path);
            let output = command(path, parallel).output().unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{stderr}");
            for text in ["stored:    turbo gpu_bcjr", "requested: turbo bcjr"] {
                assert!(stderr.contains(text), "{text}: {stderr}");
            }
            assert!(snapshot(path) == files, "files changed");
        }
    }
}

/// The counts equal those of the frames drawn and decoded here one by one,
/// last point and last frame first, each on a decoder of its own. The key is
/// written out, so the test pins the documented stream of a frame.
#[test]
fn product_counts_equal_a_reversed_frame_by_frame_evaluation() {
    let code = ProductCode::new(ExtendedBchComponent::ebch_16_11());
    let errors_of = |point: usize, frame: u64| {
        let eb_n0_db = 20.0 * point as f64 - 40.0;
        let mut key = [0; 32];
        key[..8].copy_from_slice(&42u64.to_le_bytes());
        key[8..16].copy_from_slice(&eb_n0_db.to_bits().to_le_bytes());
        key[16..24].copy_from_slice(&frame.to_le_bytes());
        key[24..].copy_from_slice(b"gf2pt-01");
        let mut rng = StdRng::from_seed(key);
        let message = BitVec::random(code.k(), &mut rng);
        let llrs = BpskAwgnChannel.transmit_and_demodulate(
            &code.encode_product(&message),
            EbN0Db(eb_n0_db),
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
        let decoder =
            TurboDecoder::with_config(ExtendedBchComponent::ebch_16_11(), config).unwrap();
        count_bit_errors(&message, &decoder.decode(&llrs).decoded_bits)
    };
    for (point, expected) in SWEEP_COUNTS.into_iter().enumerate().rev() {
        let second = errors_of(point, 1);
        let first = errors_of(point, 0);
        let counted = if first > 0 { (1, first) } else { (2, second) };
        assert_eq!(counted, expected, "point {point}");
    }
}
