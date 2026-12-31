use super::*;
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};

fn manifest(workers: usize, wave: usize) -> Manifest {
    let settings = Settings {
        side: Side::Aff3ct,
        code: Code::DvbT2NormalR12,
        words: ["horizontal-ms", "inter", "f32"].map(str::to_owned),
        workers,
        call_batch: wave,
        wave,
        seed: 1,
        frame_ceiling: 200_000,
        core_hour_ceiling: 1.0,
        batch_core_hours: 1.0 / 360.0,
    };
    Manifest {
        record: RunRecord {
            identity: experiments_common::RunIdentity {
                executable_sha256: Sha256Digest::of(b"scripted executable"),
                build: experiments_common::BuildFlags {
                    profile: "test".to_owned(),
                    opt_level: "0".to_owned(),
                    lto: "false".to_owned(),
                    codegen_units: None,
                    target: "test".to_owned(),
                    rustflags: Vec::new(),
                },
                configuration_sha256: settings.digest().unwrap(),
                seed: settings.seed,
                rng: ldpc::rng_identity(),
                toolchain_version: "test".to_owned(),
                host: experiments_common::HostFacts {
                    cpu: experiments_common::CpuIdentity {
                        model: "scripted CPU".to_owned(),
                        physical_cores: 5,
                        logical_threads: 5,
                    },
                    accelerator: experiments_common::AcceleratorIdentity {
                        runtime: None,
                        model: None,
                    },
                },
            },
            source_revision: "0000000000000000000000000000000000000001".parse().unwrap(),
        },
        settings,
    }
}

fn point(frames: u64) -> PointSpec {
    PointSpec {
        stage: Stage::Development,
        point: 0,
        ebn0_db: 2.0,
        frames,
    }
}

struct Script {
    seconds: AtomicU64,
    cost: fn(u64) -> u64,
    error: fn(u64) -> bool,
}

impl Script {
    fn new(cost: fn(u64) -> u64, error: fn(u64) -> bool) -> Self {
        Self {
            seconds: AtomicU64::new(0),
            cost,
            error,
        }
    }

    fn elapsed(&self) -> Duration {
        Duration::from_secs(self.seconds.load(Ordering::SeqCst))
    }
}

impl Calls for (&Script, usize) {
    fn call(&mut self, _: PointSpec, first: u64) -> io::Result<CallResult> {
        let mask = (0..self.1).fold(0, |mask, lane| {
            mask | (u32::from((self.0.error)(first + lane as u64)) << lane)
        });
        self.0
            .seconds
            .fetch_add((self.0.cost)(first), Ordering::SeqCst);
        Ok(CallResult {
            masks: vec![mask],
            routes: vec!["scripted".to_owned()],
        })
    }
}

fn run_script(
    dir: &Path,
    manifest: &Manifest,
    point: PointSpec,
    script: &Script,
) -> io::Result<Count> {
    run(
        dir,
        manifest,
        point,
        Duration::ZERO,
        || script.elapsed(),
        |batch, _| {
            batch.score(
                &manifest.settings,
                point,
                serde_json::json!({"backend":"script"}),
                || Ok((script, manifest.settings.wave)),
                || script.elapsed(),
            )
        },
    )
}

#[test]
fn native_waves_keep_their_masks_and_dispersion() {
    for width in [1, 8, 16, 32] {
        let dir = tempfile::tempdir().unwrap();
        let manifest = manifest(1, width);
        let spec = point(2 * width as u64);
        let script = Script::new(|_| 0, |i| i < 32);
        let mut count = run_script(dir.path(), &manifest, spec, &script).unwrap();
        let full = u32::MAX >> (32 - width);
        let entry = &mut count.points[0];
        let expected = if width == 32 {
            vec![full, 0]
        } else {
            vec![full, full]
        };
        assert_eq!(entry.masks, expected);
        entry.masks = vec![full, 0];
        let report = entry.summary(width, 0.95);
        assert_eq!(report.wave_variance, Some(0.5));
        assert_eq!(report.dispersion, Some(2.0 * width as f64));
        assert_eq!(report.frame_errors, width as u64);
        let interval = if width == 1 {
            clopper_pearson_interval(1, 2, 0.95)
        } else {
            empirical_bernstein_interval(0.5, 0.5, 2, 0.95)
        };
        assert_eq!(report.interval, Some(interval));
        entry.masks = vec![1, 0];
        let report = entry.summary(width, 0.95);
        assert_eq!(report.wave_variance, Some(0.5 / (width * width) as f64));
        let p = 0.5 / width as f64;
        assert_eq!(report.dispersion, Some(1.0 / (1.0 - p)));
        entry.masks.fill(0);
        assert_eq!(entry.summary(width, 0.95).dispersion, None);
        entry.masks.fill(full);
        assert_eq!(entry.summary(width, 0.95).dispersion, None);
    }
}

#[test]
fn cut_depends_on_clock_and_completed_samples_keep_every_frame() {
    let spec = point(40);
    let manifest = manifest(1, 1);
    let error = |i| i % 3 == 0;
    let cost = |i| if i % 3 == 0 { 2 } else { 1 };
    let run = |error, cost| {
        let dir = tempfile::tempdir().unwrap();
        let count = run_script(dir.path(), &manifest, spec, &Script::new(cost, error)).unwrap();
        let ends: Vec<_> = ExecutionLog::read::<Event>(&dir.path().join(LOG))
            .unwrap()
            .into_iter()
            .filter_map(|event| match event {
                Event::Result(batch) => Some(batch.masks.len()),
                _ => None,
            })
            .collect();
        (count, ends)
    };
    let (cut, ends) = run(error, cost);
    let (uncut, uncut_ends) = run(error, |_| 0);
    assert_ne!(ends, uncut_ends);
    assert_eq!(ends, run(|i| i % 3 != 0, cost).1);
    assert_eq!(cut.points[0].masks, uncut.points[0].masks);
    assert!(cut.points[0].summary(1, 0.95).complete);
}

#[test]
fn every_event_prefix_resumes_to_the_same_ordered_sample() {
    let script = || Script::new(|_| 0, |i| i % 7 == 0);
    let spec = point(MAX_BATCH_FRAMES + 8);
    let expected: Vec<_> = (0..spec.frames)
        .step_by(8)
        .map(|first| {
            (0..8).fold(0, |mask, lane| {
                mask | ldpc::lane_error(lane, (first + lane as u64).is_multiple_of(7))
            })
        })
        .collect();
    for workers in [1, 2, 5] {
        let manifest = manifest(workers, 8);
        let original = tempfile::tempdir().unwrap();
        let uninterrupted = run_script(original.path(), &manifest, spec, &script()).unwrap();
        assert_eq!(uninterrupted.points[0].masks, expected);
        let events = ExecutionLog::read::<Event>(&original.path().join(LOG)).unwrap();
        for end in 0..=events.len() {
            let dir = tempfile::tempdir().unwrap();
            fs::copy(original.path().join(MANIFEST), dir.path().join(MANIFEST)).unwrap();
            {
                let mut log = ExecutionLog::open(&dir.path().join(LOG)).unwrap();
                for event in &events[..end] {
                    log.append(event).unwrap();
                }
            }
            OpenOptions::new()
                .append(true)
                .open(dir.path().join(LOG))
                .unwrap()
                .write_all(b"\n{\"begin\":")
                .unwrap();
            let resumed = run_script(dir.path(), &manifest, spec, &script()).unwrap();
            assert_eq!(resumed.points[0].masks, uninterrupted.points[0].masks);
            let lost = events[..end]
                .iter()
                .rev()
                .find_map(|event| match event {
                    Event::Begin { calls, .. } => Some(calls * 8),
                    Event::End { .. } => Some(0),
                    _ => None,
                })
                .unwrap_or(0);
            assert_eq!(resumed.charged_frames, spec.frames + lost);
            if lost > 0 {
                assert!(
                    (resumed.charged_seconds
                        - uninterrupted.charged_seconds
                        - manifest.settings.reserve())
                    .abs()
                        < 1e-10
                );
            }
        }
        let mut changed = spec;
        changed.ebn0_db += 0.25;
        assert!(run_script(original.path(), &manifest, changed, &script()).is_err());
    }
}

#[test]
fn ceilings_stop_before_admission_and_incomplete_points_have_no_interval() {
    for (limit_frames, stop) in [(true, Stop::FrameCeiling), (false, Stop::CoreHourCeiling)] {
        let dir = tempfile::tempdir().unwrap();
        let mut manifest = manifest(1, 8);
        let spec = point(800);
        if limit_frames {
            manifest.settings.frame_ceiling = 260;
        } else {
            manifest.settings.core_hour_ceiling = 12.0 / 3600.0;
        }
        manifest.record.identity.configuration_sha256 = manifest.settings.digest().unwrap();
        let count = run_script(dir.path(), &manifest, spec, &Script::new(|_| 2, |_| true)).unwrap();
        assert_eq!(count.stop, Some(stop));
        let report = count.points[0].summary(8, 0.95);
        assert!(!report.complete);
        assert!(report.frames > 0);
        assert_eq!(report.interval, None);
        let events = ExecutionLog::read::<Event>(&dir.path().join(LOG)).unwrap();
        assert!(matches!(events.last(), Some(Event::Stop { .. })));
        assert!(count.charged_frames <= manifest.settings.frame_ceiling);
        assert!(count.charged_seconds <= manifest.settings.core_hour_ceiling * 3600.0);
    }
}

#[test]
fn restart_refuses_a_changed_identity() {
    let dir = tempfile::tempdir().unwrap();
    let original = manifest(1, 1);
    let spec = point(2);
    let script = Script::new(|_| 0, |_| false);
    run_script(dir.path(), &original, spec, &script).unwrap();
    for change in 0..4 {
        let mut changed = original.clone();
        let identity = &mut changed.record.identity;
        match change {
            0 => identity.executable_sha256 = Sha256Digest::of(b"other executable"),
            1 => changed.settings.words[0].push_str("-other"),
            2 => changed.settings.seed = 2,
            _ => identity.host.cpu.model.push_str(" other host"),
        }
        identity.configuration_sha256 = changed.settings.digest().unwrap();
        identity.seed = changed.settings.seed;
        assert!(run_script(dir.path(), &changed, spec, &script).is_err());
    }
}

#[test]
fn replay_rejects_bits_outside_the_wave() {
    let manifest = manifest(1, 8);
    let spec = point(8);
    let mut count = Count::default();
    let settings = &manifest.settings;
    count.apply(Event::Point(spec), settings).unwrap();
    count
        .apply(
            Event::Begin {
                point: spec,
                first: 0,
                calls: 1,
            },
            settings,
        )
        .unwrap();
    assert!(count
        .apply(
            Event::Result(DecodedBatch {
                masks: vec![0x100],
                routes: vec![],
                observed: serde_json::Value::Null,
            }),
            settings
        )
        .is_err());
}

#[test]
fn calibration_and_qualification_require_clearance_for_other_decoders() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state.json");
    let words = ["horizontal-ms", "none", "f32"].map(str::to_owned);
    let other = ["vertical-ms", "none", "f32"].map(str::to_owned);
    let mut record = serde_json::json!({
        "cells": [[1, 1, "compact"]],
        "codes": {"dvb-t2-r12": {
            "candidates": {"1": ["horizontal-ms none f32"]},
            "gf2": {"vertical-ms none f32": {"frozen": "qualified"}}
        }}
    });
    let timing = || {
        let output = std::process::Command::new("python3")
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args([
                "-B",
                "-c",
                r#"
import json, sys
from speed_screen import Screen
with open(sys.argv[1]) as source:
    state = json.load(source)
inventory = {"aff3ct": lambda *_: [], "gf2": lambda *_: ["vertical-ms none f32"]}
screen = Screen(state, inventory, [])
try:
    runs = screen.plan(3)
except ValueError as error:
    if "no recorded clearance" not in str(error):
        raise
    runs = []
print(json.dumps([run["configuration"] for run in runs]))
"#,
            ])
            .arg(&state)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Vec<String>>(&output.stdout).unwrap()
    };
    for clearance in [
        None,
        Some(serde_json::json!(" \t")),
        Some(serde_json::json!(true)),
        Some(serde_json::json!(null)),
    ] {
        if let Some(clearance) = clearance {
            record["clearance"] = clearance;
        }
        fs::write(&state, serde_json::to_vec(&record).unwrap()).unwrap();
        assert!(timing().is_empty());
        for stage in [Stage::Calibration, Stage::Qualification] {
            let check = |side, words| check_clearance(&state, stage, side, "dvb-t2-r12", words);
            assert!(check(Side::Aff3ct, &words).is_ok());
            assert!(check(Side::Aff3ct, &other).is_err());
            assert!(check(Side::Gf2, &words).is_err());
        }
    }
    record["clearance"] = serde_json::json!("decision recorded");
    fs::write(&state, serde_json::to_vec(&record).unwrap()).unwrap();
    assert_eq!(timing(), [other.join(" ")]);
    assert!(check_clearance(
        &state,
        Stage::Qualification,
        Side::Aff3ct,
        "dvb-t2-r12",
        &other
    )
    .is_ok());
    assert!(check_clearance(&state, Stage::Calibration, Side::Gf2, "dvb-t2-r12", &other).is_ok());
}

#[test]
fn a_refused_campaign_request_creates_no_count_directory() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state.json");
    let count = dir.path().join("count");
    fs::write(
        &state,
        br#"{"codes":{"nr-bg1-r12":{"candidates":{"1":["horizontal-layered:ms:50 none f32"]}}}}"#,
    )
    .unwrap();
    let request = |kind, stage| {
        [
            count.to_str().unwrap(),
            "nr-bg1-r12",
            kind,
            "none",
            "f32",
            "1",
            "1",
            "7",
            "16",
            "1",
            "0.1",
            stage,
            "0",
            "2",
            "16",
            state.to_str().unwrap(),
        ]
        .map(str::to_owned)
    };
    for stage in ["calibration", "qualification"] {
        let refusal = cli::Request::parse(Side::Aff3ct, &request("vertical-layered:ms:50", stage));
        assert!(refusal
            .err()
            .unwrap()
            .to_string()
            .contains("no recorded clearance"));
        assert!(
            cli::Request::parse(Side::Aff3ct, &request("horizontal-layered:ms:50", stage)).is_ok()
        );
        assert!(!count.exists());
    }
}

#[test]
fn all_points_and_lost_batches_share_the_directory_ceiling() {
    let dir = tempfile::tempdir().unwrap();
    let mut manifest = manifest(1, 1);
    manifest.settings.frame_ceiling = 11;
    manifest.record.identity.configuration_sha256 = manifest.settings.digest().unwrap();
    let script = Script::new(|_| 0, |_| false);
    let first = point(4);
    run_script(dir.path(), &manifest, first, &script).unwrap();
    let second = PointSpec { point: 1, ..first };
    let path = dir.path().join(LOG);
    {
        let mut log = ExecutionLog::open(&path).unwrap();
        log.append(&Event::Point(second)).unwrap();
        log.append(&Event::Begin {
            point: second,
            first: 0,
            calls: 4,
        })
        .unwrap();
    }
    let count = run_script(dir.path(), &manifest, second, &script).unwrap();
    assert_eq!(count.charged_frames, 11);
    assert_eq!(count.stop, Some(Stop::FrameCeiling));
    let reports = summary(dir.path(), 0.95).unwrap();
    assert!(reports[0].complete);
    assert_eq!(reports[1].frames, 3);
    assert_eq!(reports[1].interval, None);
}

#[test]
fn frame_calls_forward_llrs_and_score_information_bytes_in_wave_order() {
    struct ScriptedDecoder {
        input: Vec<f32>,
        decisions: Vec<u8>,
    }
    impl Decoder for ScriptedDecoder {
        fn decode(&mut self, llrs: &[f32]) -> io::Result<(&[u8], Vec<String>)> {
            assert_eq!(llrs, self.input);
            Ok((&self.decisions, Vec::new()))
        }
    }

    let code = gf2_coding::ldpc::LdpcCode::from_edges(1, 2, &[(0, 0), (0, 1)]);
    let source = CodeFrames::new(code);
    let point = point(64);
    let first = 32;
    for (batch, width) in [(1, 1), (8, 8), (16, 16), (32, 32), (32, 8)] {
        let mut settings = manifest(1, width).settings;
        settings.call_batch = batch;
        if batch != width {
            settings.side = Side::Gf2;
        }
        let stream = Stream {
            seed: settings.seed,
            stage: point.stage as u8,
            code: settings.code,
            point: point.point,
        };
        let mut decoder = ScriptedDecoder {
            input: Vec::new(),
            decisions: Vec::new(),
        };
        for lane in 0..batch {
            let frame = source.draw(&stream, first + lane as u64, point.ebn0_db);
            decoder.input.extend(frame.llrs);
            let error = lane == 0 || lane == 7 || lane == batch - 1;
            decoder.decisions.push(u8::from(frame.word.get(0) ^ error));
        }
        let mut calls = FrameCalls {
            source: &source,
            settings: &settings,
            decoder,
        };
        let result = calls.call(point, first).unwrap();
        let mut expected = vec![0; batch / width];
        for lane in [0, 7, batch - 1].into_iter().filter(|&lane| lane < batch) {
            expected[lane / width] |= 1 << (lane % width);
        }
        assert_eq!(result.masks, expected);
    }
}

#[test]
fn an_overrun_never_qualifies_a_point_even_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut manifest = manifest(1, 1);
    manifest.settings.core_hour_ceiling = manifest.settings.batch_core_hours;
    manifest.record.identity.configuration_sha256 = manifest.settings.digest().unwrap();
    let overrun = Script::new(|_| 11, |_| false);
    assert!(run_script(dir.path(), &manifest, point(1), &overrun).is_err());
    let restart = Script::new(|_| 0, |_| false);
    assert!(run_script(dir.path(), &manifest, point(1), &restart).is_err());
    assert!(summary(dir.path(), 0.95).is_err());
}

#[test]
fn insufficient_reserves_and_expired_setup_never_start_work() {
    let dir = tempfile::tempdir().unwrap();
    let mut m = manifest(2, 1);
    m.settings.batch_core_hours = 2.0 / 3600.0;
    m.record.identity.configuration_sha256 = m.settings.digest().unwrap();
    let result = run(
        dir.path(),
        &m,
        point(1),
        Duration::ZERO,
        || Duration::ZERO,
        |_, _| panic!("unfunded worker"),
    );
    assert!(result.is_err());
    assert!(!dir.path().join(LOG).exists());

    let m = manifest(2, 1);
    let count = run(
        dir.path(),
        &m,
        point(1),
        Duration::ZERO,
        || Duration::from_secs(2),
        |_, _| panic!("late worker"),
    )
    .unwrap();
    assert_eq!(count.stop, Some(Stop::Setup));
    assert_eq!(count.charged_frames, 0);
    assert_eq!(count.charged_seconds, 4.2);
    assert!(!ExecutionLog::read::<Event>(&dir.path().join(LOG))
        .unwrap()
        .iter()
        .any(|e| matches!(e, Event::Begin { .. })));
}

#[test]
fn the_begin_sync_cannot_reset_the_clock() {
    let dir = tempfile::tempdir().unwrap();
    let m = manifest(2, 1);
    let clock = std::cell::RefCell::new([0, 2, 2].into_iter());
    let result = run(
        dir.path(),
        &m,
        point(1),
        Duration::ZERO,
        || Duration::from_secs(clock.borrow_mut().next().unwrap()),
        |_, _| panic!("worker started after intake closed"),
    );
    assert_eq!(result.err().unwrap().kind(), io::ErrorKind::TimedOut);
    let events = ExecutionLog::read::<Event>(&dir.path().join(LOG)).unwrap();
    assert!(matches!(events.last(), Some(Event::Begin { .. })));
}

fn single_result(observed: &str) -> DecodedBatch {
    DecodedBatch {
        masks: vec![0],
        routes: vec![],
        observed: serde_json::json!({"backend": observed}),
    }
}

#[test]
fn late_completion_or_worker_failure_keeps_the_entire_reservation() {
    for late in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let m = manifest(2, 1);
        let now = std::cell::Cell::new(Duration::ZERO);
        let result = run(
            dir.path(),
            &m,
            point(2),
            Duration::ZERO,
            || now.get(),
            |_, _| {
                let events = ExecutionLog::read::<Event>(&dir.path().join(LOG))?;
                assert!(matches!(events.last(), Some(Event::Begin { .. })));
                if late {
                    now.set(Duration::from_secs(4));
                    Ok(single_result("script"))
                } else {
                    Err(io::Error::other("decoder failed"))
                }
            },
        );
        assert!(result.is_err());
        assert_eq!(summary(dir.path(), 0.95).unwrap()[0].frames, 0);
        let count = run_script(dir.path(), &m, point(2), &Script::new(|_| 0, |_| false)).unwrap();
        assert_eq!(count.charged_frames, 4);
        assert!((count.charged_seconds - 10.2).abs() < 1e-10);
        assert_eq!(count.points[0].masks, [0, 0]);
    }
}

#[test]
fn setup_and_concurrent_drain_use_one_shared_worker_budget() {
    let dir = tempfile::tempdir().unwrap();
    let m = manifest(2, 1);
    let now = std::cell::Cell::new(Duration::from_secs(1));
    let result = run(
        dir.path(),
        &m,
        point(1),
        Duration::ZERO,
        || now.get(),
        |_, _| {
            now.set(Duration::from_secs(6));
            Err(io::Error::other("late decoder failure"))
        },
    );
    assert!(result.is_err());
    let events = ExecutionLog::read::<Event>(&dir.path().join(LOG)).unwrap();
    assert!(matches!(
        events.last(),
        Some(Event::Overrun { core_seconds: 12.0 })
    ));
    assert!(summary(dir.path(), 0.95).is_err());
    assert!(run_script(dir.path(), &m, point(1), &Script::new(|_| 0, |_| false)).is_err());
}

#[test]
fn result_sync_and_receipt_overruns_stop_replay() {
    for times in [[0, 0, 1, 11, 11], [0, 0, 1, 1, 11], [0, 0, 1, 1, 2]] {
        let dir = tempfile::tempdir().unwrap();
        let m = manifest(1, 1);
        let clock = std::cell::RefCell::new(times.into_iter());
        let result = run(
            dir.path(),
            &m,
            point(1),
            Duration::ZERO,
            || Duration::from_secs(clock.borrow_mut().next().unwrap()),
            |_, _| Ok(single_result("script")),
        );
        assert!(result.is_err());
        let events = ExecutionLog::read::<Event>(&dir.path().join(LOG)).unwrap();
        assert!(matches!(
            events.last(),
            Some(Event::Overrun { core_seconds }) if *core_seconds == times[4] as f64
        ));
        assert!(summary(dir.path(), 0.95).is_err());
    }
}

#[test]
fn observed_decoder_settings_stay_fixed_across_points() {
    let dir = tempfile::tempdir().unwrap();
    let m = manifest(1, 1);
    run_script(dir.path(), &m, point(1), &Script::new(|_| 0, |_| false)).unwrap();
    let other = PointSpec {
        point: 1,
        ..point(1)
    };
    let result = run(
        dir.path(),
        &m,
        other,
        Duration::ZERO,
        || Duration::ZERO,
        |_, _| Ok(single_result("changed")),
    );
    assert!(result
        .err()
        .unwrap()
        .to_string()
        .contains("changed decoder"));
    assert!(summary(dir.path(), 0.95).is_err());
}

#[test]
fn setup_and_receipts_are_charged_once_across_batches() {
    let dir = tempfile::tempdir().unwrap();
    let m = manifest(2, 1);
    // Each batch includes preflight, Begin, child completion, result sync and receipt.
    let times = [500, 600, 700, 800, 850, 900, 950, 1000, 1050, 1100];
    let clock = std::cell::RefCell::new(times.into_iter());
    let count = run(
        dir.path(),
        &m,
        point(2),
        Duration::ZERO,
        || Duration::from_millis(clock.borrow_mut().next().unwrap()),
        |_, _| Ok(single_result("script")),
    )
    .unwrap();
    // Two workers times (800 + 100) ms and (200 + 100) ms.
    assert!((count.charged_seconds - 2.4).abs() < 1e-10);
    assert_eq!(count.charged_frames, 2);
}

#[test]
fn simultaneous_claims_share_one_drain_deadline() {
    struct Simultaneous<'a> {
        both: &'a std::sync::Barrier,
        now: &'a AtomicU64,
    }
    impl Calls for Simultaneous<'_> {
        fn call(&mut self, _: PointSpec, first: u64) -> io::Result<CallResult> {
            assert!(first < 2);
            self.both.wait();
            self.now.store(4, Ordering::SeqCst);
            Ok(CallResult {
                masks: vec![1],
                routes: vec![],
            })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let m = manifest(2, 1);
    let point = point(3);
    let both = std::sync::Barrier::new(2);
    let now = AtomicU64::new(0);
    let clock = || Duration::from_secs(now.load(Ordering::SeqCst));
    let result = run(dir.path(), &m, point, Duration::ZERO, clock, |batch, _| {
        batch.score(
            &m.settings,
            point,
            serde_json::Value::Null,
            || {
                Ok(Simultaneous {
                    both: &both,
                    now: &now,
                })
            },
            clock,
        )
    });
    assert_eq!(result.err().unwrap().kind(), io::ErrorKind::TimedOut);
    let report = &summary(dir.path(), 0.95).unwrap()[0];
    assert_eq!(report.frames, 0);
    assert_eq!(report.core_hours, m.settings.batch_core_hours);
}

#[test]
fn setup_or_stop_costs_above_the_remaining_budget_are_terminal() {
    // Preflight itself exceeds the directory or batch, or the stop receipt runs late.
    for (ceiling, ready, finished) in [(1.0, 2, 2), (20.0, 11, 11), (2.0, 1, 3)] {
        let dir = tempfile::tempdir().unwrap();
        let mut m = manifest(1, 1);
        m.settings.core_hour_ceiling = ceiling / 3600.0;
        m.record.identity.configuration_sha256 = m.settings.digest().unwrap();
        let clock = std::cell::RefCell::new([ready, finished].into_iter());
        let result = run(
            dir.path(),
            &m,
            point(1),
            Duration::ZERO,
            || Duration::from_secs(clock.borrow_mut().next().unwrap()),
            |_, _| panic!("worker started without a reserve"),
        );
        assert!(result.is_err());
        let events = ExecutionLog::read::<Event>(&dir.path().join(LOG)).unwrap();
        assert!(
            matches!(events.last(), Some(Event::Overrun { core_seconds }) if *core_seconds == finished as f64)
        );
        assert!(!events.iter().any(|e| matches!(e, Event::Begin { .. })));
        assert!(run_script(dir.path(), &m, point(1), &Script::new(|_| 0, |_| false)).is_err());
        assert!(summary(dir.path(), 0.95).is_err());
    }
}

#[test]
fn an_interruption_can_leave_no_allowance_for_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut m = manifest(1, 1);
    m.settings.core_hour_ceiling = m.settings.batch_core_hours;
    m.record.identity.configuration_sha256 = m.settings.digest().unwrap();
    assert!(run(
        dir.path(),
        &m,
        point(1),
        Duration::ZERO,
        || Duration::ZERO,
        |_, _| Err(io::Error::other("interrupted"))
    )
    .is_err());
    let charged = summary(dir.path(), 0.95).unwrap();
    assert_eq!(charged[0].core_hours, m.settings.core_hour_ceiling);
    let restart = run(
        dir.path(),
        &m,
        point(1),
        Duration::ZERO,
        || Duration::from_secs(1),
        |_, _| panic!("worker started without a reserve"),
    );
    assert!(restart.is_err());
    let events = ExecutionLog::read::<Event>(&dir.path().join(LOG)).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Event::Begin { .. }))
            .count(),
        1
    );
    assert!(matches!(
        events.last(),
        Some(Event::Overrun { core_seconds: 1.0 })
    ));
    assert!(summary(dir.path(), 0.95).is_err());
}
