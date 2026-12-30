//! Stored results resume only under the link that they record, through every
//! entry point of the runner.

use gf2_coding::linear::LinearBlockCode;
use gf2_coding::simulation::{
    BpskAwgnChannel, LinkIdentity, SimulationConfig, SimulationError, SimulationResult,
    SimulationRunner,
};
use gf2_coding::traits::{DecoderResult, IterativeSoftDecoder, SoftDecoder};
use gf2_coding::{EbN0Db, Llr};
use gf2_core::BitVec;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Reads the message bits of a Hamming (7, 4) word off the channel.
struct HardDecision;

impl SoftDecoder for HardDecision {
    fn k(&self) -> usize {
        4
    }

    fn n(&self) -> usize {
        7
    }

    fn decode_soft(&self, llrs: &[Llr]) -> BitVec {
        let mut message = BitVec::new();
        for llr in &llrs[..4] {
            message.push_bit(llr.value() < 0.0);
        }
        message
    }
}

impl IterativeSoftDecoder for HardDecision {
    fn decode_iterative(&mut self, llrs: &[Llr], _: usize) -> DecoderResult {
        self.decode_soft_with_result(llrs)
    }

    fn last_iteration_count(&self) -> usize {
        1
    }

    fn reset(&mut self) {}
}

type Rows = Result<Vec<String>, SimulationError>;
type Sweep = fn(&SimulationConfig) -> Rows;

fn rows(points: &[SimulationResult]) -> Vec<String> {
    points.iter().map(SimulationResult::to_csv_row).collect()
}

fn code() -> LinearBlockCode {
    LinearBlockCode::hamming(3)
}

/// The entry points that read a CSV and checkpoints.
const CODED: [(&str, Sweep); 5] = [
    ("run_points", |config| {
        SimulationRunner::run_points(config, |_, db, _| {
            SimulationResult::from_coded_counts(db, 40, 3, 10, 2, 10, None)
        })
        .map(|results| rows(&results.points))
    }),
    ("run_coded", |config| {
        SimulationRunner::run_coded(&code(), &HardDecision, &BpskAwgnChannel, config)
            .map(|results| rows(&results.points))
    }),
    ("run_coded_iterative", |config| {
        SimulationRunner::run_coded_iterative(&code(), &mut HardDecision, &BpskAwgnChannel, config)
            .map(|results| rows(&results.points))
    }),
    ("run_coded_iterative_parallel", |config| {
        SimulationRunner::run_coded_iterative_parallel(
            &code(),
            || HardDecision,
            &BpskAwgnChannel,
            config,
        )
        .map(|results| rows(&results.points))
    }),
    ("run_with_decoder", |config| {
        let decode = |llrs: &[Llr]| HardDecision.decode_soft_with_result(llrs);
        SimulationRunner::run_with_decoder(&code(), decode, &BpskAwgnChannel, config)
            .map(|results| rows(&results.points))
    }),
];

const BASE: [&str; 3] = ["hamming r=3", "bpsk awgn", "nms alpha=0.75"];

fn link([code, channel, decoder]: [&str; 3]) -> Option<LinkIdentity> {
    let part = |text: &str| text.parse().unwrap();
    Some(LinkIdentity::new(part(code), part(channel), part(decoder)))
}

fn config() -> SimulationConfig {
    SimulationConfig {
        eb_n0_points_db: vec![EbN0Db(0.0), EbN0Db(1.0), EbN0Db(2.0)],
        min_errors: 2,
        max_frames: 10,
        max_decoder_iterations: 50,
        link: link(BASE),
        ..SimulationConfig::quick_test()
    }
}

/// Every configuration that differs from [`config`] in one part of its link,
/// with the stored and the requested text that the refusal names.
fn other_links() -> [(SimulationConfig, &'static str, &'static str); 4] {
    let with = |index: usize, text| {
        let mut parts = BASE;
        parts[index] = text;
        let mut config = config();
        config.link = link(parts);
        (config, BASE[index], text)
    };
    let mut capped = config();
    capped.max_decoder_iterations = 20;
    [
        with(0, "hamming r=4"),
        with(1, "qpsk awgn"),
        with(2, "nms alpha=0.5"),
        (capped, "50", "20"),
    ]
}

/// Every file below `dir` with its bytes.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let entries = fs::read_dir(dir).unwrap();
    entries
        .map(|entry| entry.unwrap().path())
        .map(|path| (path.clone(), fs::read(path).unwrap()))
        .collect()
}

/// Runs `sweep` with the results of `dir`, which it must refuse unchanged.
fn refusal(name: &str, sweep: Sweep, config: &SimulationConfig, dir: &Path) -> SimulationError {
    let stored = snapshot(dir);
    let error = sweep(config).expect_err(name);
    assert_eq!(snapshot(dir), stored, "{name}: {error}");
    error
}

/// `place` puts the stored results of a sweep into a directory. The sweep has
/// already run there and lost its last point.
fn assert_resumes_only_under_its_link(
    sweeps: &[(&str, Sweep)],
    place: fn(&mut SimulationConfig, &Path),
    lose_last_point: fn(&Path),
    strip_link: fn(&Path),
) {
    for &(name, sweep) in sweeps {
        let expected = sweep(&config()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let at = |mut config: SimulationConfig| {
            place(&mut config, dir.path());
            config
        };
        let same = at(config());
        assert_eq!(sweep(&same).unwrap(), expected, "{name}");
        let csv = || fs::read_to_string(dir.path().join(CSV)).ok();
        let uninterrupted = csv();
        lose_last_point(dir.path());

        for (other, stored, requested) in other_links() {
            let error = refusal(name, sweep, &at(other), dir.path());
            assert!(
                matches!(
                    error,
                    SimulationError::IdentityMismatch {
                        stored: Some(_),
                        ..
                    }
                ),
                "{name}: {error}"
            );
            let message = error.to_string();
            for (label, text) in [("stored", stored), ("requested", requested)] {
                let named = message
                    .lines()
                    .any(|line| line.trim_start().starts_with(label) && line.ends_with(text));
                assert!(named, "{name}: {label} {text} in {message}");
            }
            assert_eq!(message.matches("requested:").count(), 1, "{message}");
        }

        let mut unnamed = at(config());
        unnamed.link = None;
        let error = refusal(name, sweep, &unnamed, dir.path());
        assert!(
            matches!(error, SimulationError::MissingIdentity { .. }),
            "{name}: {error}"
        );

        assert_eq!(sweep(&same).unwrap(), expected, "{name}, resumed");
        assert_eq!(csv(), uninterrupted, "{name}, resumed");

        strip_link(dir.path());
        let error = refusal(name, sweep, &same, dir.path());
        assert!(
            matches!(
                error,
                SimulationError::IdentityMismatch { stored: None, .. }
            ),
            "{name}: {error}"
        );
        assert!(error.to_string().contains("does not record"), "{error}");
    }
}

const CSV: &str = "curve.csv";

fn place_csv(config: &mut SimulationConfig, dir: &Path) {
    config.output_path = Some(dir.join(CSV));
}

/// Rewrites each line of the CSV.
fn map_csv(dir: &Path, line: impl Fn(&str) -> String) {
    let path = dir.join(CSV);
    let text = fs::read_to_string(&path).unwrap();
    let lines: String = text.lines().map(|l| line(l) + "\n").collect();
    fs::write(path, lines).unwrap();
}

fn lose_last_row(dir: &Path) {
    let path = dir.join(CSV);
    let text = fs::read_to_string(&path).unwrap();
    let kept: String = text.lines().take(3).map(|l| format!("{l}\n")).collect();
    fs::write(path, kept).unwrap();
}

fn without_last_column(line: &str) -> String {
    line.rsplit_once(',').unwrap().0.to_owned()
}

#[test]
fn a_csv_resumes_only_under_its_link() {
    assert_resumes_only_under_its_link(&CODED, place_csv, lose_last_row, |dir| {
        map_csv(dir, without_last_column);
    });
}

/// The link column is present, and a row leaves it empty or unreadable.
#[test]
fn a_csv_row_without_a_readable_link_is_refused() {
    for field in ["", "nms"] {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config();
        place_csv(&mut config, dir.path());
        let (name, sweep) = CODED[0];
        sweep(&config).unwrap();
        map_csv(dir.path(), |line| match line.strip_prefix("1,") {
            Some(_) => format!("{},{field}", without_last_column(line)),
            None => line.to_owned(),
        });
        let error = refusal(name, sweep, &config, dir.path());
        assert!(
            matches!(
                error,
                SimulationError::IdentityMismatch { stored: None, .. }
            ),
            "{field:?}: {error}"
        );
    }
}

/// A sweep without a link writes its CSV and cannot continue it.
#[test]
fn a_sweep_without_a_link_writes_and_does_not_resume() {
    for (name, sweep) in CODED {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config();
        config.link = None;
        place_csv(&mut config, dir.path());
        assert_eq!(sweep(&config).unwrap().len(), 3, "{name}");
        let error = refusal(name, sweep, &config, dir.path());
        assert!(
            matches!(error, SimulationError::MissingIdentity { .. }),
            "{name}: {error}"
        );
    }
}

#[cfg(feature = "sim-observability")]
mod checkpoints {
    use super::*;

    const UNCODED: (&str, Sweep) = ("run_uncoded_ber_with_channel", |config| {
        SimulationRunner::run_uncoded_ber_with_channel(&BpskAwgnChannel, config)
            .map(|points| rows(&points))
    });

    fn place(config: &mut SimulationConfig, dir: &Path) {
        config.checkpoint_dir = Some(dir.to_owned());
    }

    fn lose_last_point(dir: &Path) {
        fs::remove_file(dir.join("snr_0002.json")).unwrap();
    }

    fn all() -> Vec<(&'static str, Sweep)> {
        CODED.into_iter().chain([UNCODED]).collect()
    }

    fn strip_points(dir: &Path) {
        for index in 0..3 {
            let path = dir.join(format!("snr_{index:04}.json"));
            let text = fs::read_to_string(&path).unwrap();
            let mut point: serde_json::Value = serde_json::from_str(&text).unwrap();
            point.as_object_mut().unwrap().remove("link").unwrap();
            fs::write(path, point.to_string()).unwrap();
        }
    }

    #[test]
    fn checkpoints_resume_only_under_their_link() {
        // A marker of one line, and points without the field under a full one.
        let strip_marker = |dir: &Path| {
            let path = dir.join("config_hash.txt");
            let text = fs::read_to_string(&path).unwrap();
            fs::write(path, text.lines().next().unwrap()).unwrap();
        };
        assert_resumes_only_under_its_link(&all(), place, lose_last_point, strip_marker);
        assert_resumes_only_under_its_link(&all(), place, lose_last_point, strip_points);
    }

    #[test]
    fn points_alone_resume_only_under_their_link() {
        fn lose_marker(dir: &Path) {
            lose_last_point(dir);
            fs::remove_file(dir.join("config_hash.txt")).unwrap();
        }
        assert_resumes_only_under_its_link(&all(), place, lose_marker, strip_points);
    }

    /// Nothing is created for a sweep whose checkpoints could not resume.
    #[test]
    fn a_checkpoint_directory_requires_a_link() {
        for (name, sweep) in all() {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("checkpoints");
            let mut config = config();
            config.link = None;
            place(&mut config, &dir);
            let error = refusal(name, sweep, &config, root.path());
            assert!(
                matches!(&error, SimulationError::MissingIdentity { path } if *path == dir),
                "{name}: {error}"
            );
            assert!(!dir.exists(), "{name}");
        }
    }
}
