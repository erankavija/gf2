//! Synthetic arm for protocol smoke runs: XOR-folds a seeded buffer. It exists
//! to prove the receipt pipeline end to end and measures nothing that is
//! claimed as a performance result. It reads the canonical child-v2 request on
//! stdin and writes exactly one result line. `GF2_SMOKE_FAULT` names one
//! contract violation a timed execution reports, so tests drive the runner's
//! checks of fresh results: `calibrate`, `cold-calls`, `cache-state`,
//! `workers`, `cpus`, `iteration-cap`, `stopping` or an invalid quality field.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::hint::black_box;
use std::io;
use std::time::Duration;
use tuning_campaign_support::abtest::SplitMix64;
use tuning_campaign_support::abtest::{frame_ber_interval, wilson_interval_95};
use tuning_campaign_support::host::CpuAffinity;
use tuning_campaign_support::protocol::{DecoderCell, StoppingKind};
use tuning_campaign_support::receipt::{ArmQuality, DecoderArmSettings, IterationDistribution};
use tuning_campaign_support::timing::{execution_windows_fixed_or_calibrated, FIXTURE_BANKS};
use tuning_campaign_support::transport;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Request {
    schema: String,
    cell_id: String,
    arm: String,
    role: String,
    pair: u32,
    case: Value,
    cache_state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cold_calls: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    decoder: Option<DecoderCell>,
    windows: u32,
    window_target_ms: u32,
    cpus: Vec<u32>,
    workers_declared: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    words: usize,
    seed: u64,
}

#[derive(Serialize)]
struct Window {
    calls: u64,
    elapsed_ns: u64,
}

#[derive(Serialize)]
struct Result_ {
    schema: String,
    windows: Vec<Window>,
    cache_state_applied: String,
    workers_observed: u32,
    cpus_observed: Vec<u32>,
    selected_path: Option<String>,
    conversion: Option<Value>,
    quality: Option<ArmQuality>,
    calibrated: bool,
}

fn fold(buffer: &[u64]) -> u64 {
    buffer.iter().fold(0, |acc, word| acc ^ word.rotate_left(1))
}

fn main() {
    let sentinel = std::env::var(transport::FRESH_CASE_VAR).ok();
    let request: Request =
        match transport::read_guarded_case(sentinel.as_deref(), io::stdin().lock()) {
            Ok(request) => request,
            Err(error) => {
                eprintln!("ab-smoke-workload: {error}");
                std::process::exit(2);
            }
        };
    let case: Case = match serde_json::from_value(request.case.clone()) {
        Ok(case) => case,
        Err(error) => {
            eprintln!("ab-smoke-workload: case does not decode: {error}");
            std::process::exit(2);
        }
    };
    // The validation position asks for one untimed dispatch and no window.
    let timed = request.role != "validation";
    // Arms differ through their environment, never through the shared case.
    let passes: u32 = std::env::var("GF2_SMOKE_PASSES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(1);
    let banks = if request.cache_state == "streaming" {
        FIXTURE_BANKS
    } else {
        1
    };
    let mut mixer = SplitMix64::new(case.seed);
    let buffers: Vec<Vec<u64>> = (0..banks)
        .map(|_| (0..case.words).map(|_| mixer.next_u64()).collect())
        .collect();
    if timed && request.cache_state == "cold" && request.cold_calls.is_none() {
        eprintln!("cold cell requires frozen calls; pre-calibration is forbidden");
        std::process::exit(2);
    }
    let mut sink = 0u64;
    if request.cache_state == "warm" {
        sink ^= fold(black_box(&buffers[0]));
    }
    let mut body = |bank: usize| {
        let buffer = &buffers[bank % banks];
        for _ in 0..passes.max(1) {
            sink ^= fold(black_box(buffer));
        }
    };
    let samples = if timed {
        match execution_windows_fixed_or_calibrated(
            0,
            u64::from(request.windows),
            Duration::from_millis(u64::from(request.window_target_ms)),
            request.cold_calls,
            &mut body,
            |_| Ok(()),
        ) {
            Ok(samples) => samples,
            Err(error) => {
                eprintln!("ab-smoke-workload: timing failed: {error}");
                std::process::exit(1);
            }
        }
    } else {
        body(0);
        Vec::new()
    };
    black_box(sink);
    let mut cpus_observed = CpuAffinity::observe()
        .map(|affinity| affinity.cpus().to_vec())
        .unwrap_or_default();
    let fault = std::env::var("GF2_SMOKE_FAULT")
        .ok()
        .filter(|_| timed)
        .unwrap_or_default();
    let mut result = Result_ {
        schema: "zen3-benchmark-arm-result-v1".into(),
        windows: samples
            .iter()
            .map(|sample| Window {
                calls: sample.calls,
                elapsed_ns: sample.elapsed_ns,
            })
            .collect(),
        cache_state_applied: request.cache_state.clone(),
        workers_observed: 1,
        cpus_observed: Vec::new(),
        selected_path: Some("xor-fold-scalar".into()),
        conversion: None,
        quality: request
            .decoder
            .as_ref()
            .map(|decoder| synthetic_quality(decoder, &fault)),
        calibrated: timed && request.cold_calls.is_none(),
    };
    match fault.as_str() {
        "" | "aggregate-v1" | "degraded-aggregate-v1" => {}
        "calibrate" => result.calibrated = true,
        "cold-calls" => result.windows[0].calls += 1,
        "cache-state" => result.cache_state_applied = "streaming".into(),
        "workers" => result.workers_observed += 1,
        "cpus" => cpus_observed.push(u32::MAX),
        "iteration-cap" | "stopping" => {
            let settings = &mut result
                .quality
                .as_mut()
                .expect("the settings faults need a decoder cell")
                .settings;
            if fault == "iteration-cap" {
                settings.iteration_cap += 1;
            } else {
                settings.stopping.kind = StoppingKind::Fixed;
            }
        }
        "frame-count"
        | "bit-denominator"
        | "aggregate-errors"
        | "quality-interval"
        | "aggregate-v1-interval" => {
            let quality = result
                .quality
                .as_mut()
                .expect("the quality faults need a decoder cell");
            match fault.as_str() {
                "frame-count" => quality.frames += 1,
                "bit-denominator" => quality.bits += 1,
                "aggregate-errors" => quality.bit_errors += 1,
                _ => quality.ber_interval = [0.0, 1.0],
            }
        }
        other => {
            eprintln!("ab-smoke-workload: unknown GF2_SMOKE_FAULT {other:?}");
            std::process::exit(2);
        }
    }
    result.cpus_observed = cpus_observed;
    if let Err(error) = transport::write_result_line(io::stdout().lock(), &result) {
        eprintln!("ab-smoke-workload: {error}");
        std::process::exit(1);
    }
}

// Deterministic pipeline fixture, not a decoder performance/Monte Carlo result.
fn synthetic_quality(decoder: &DecoderCell, fault: &str) -> ArmQuality {
    let degraded = fault == "degraded-aggregate-v1";
    let aggregate = degraded || matches!(fault, "aggregate-v1" | "aggregate-v1-interval");
    let frame_bit_errors: Vec<_> = (0..decoder.input.frames)
        .map(|i| u64::from(degraded || i % 2 == 0))
        .collect();
    let frame_errors = frame_bit_errors.iter().filter(|e| **e != 0).count() as u64;
    let bit_errors = frame_errors;
    let bits = decoder.input.frames * decoder.code.k;
    let fer = wilson_interval_95(frame_errors, decoder.input.frames).unwrap();
    let (ber, frame_bit_errors, interval_method) = if aggregate {
        (
            wilson_interval_95(bit_errors, bits).unwrap(),
            Vec::new(),
            "wilson-95",
        )
    } else {
        (
            frame_ber_interval(&frame_bit_errors, decoder.code.k, 0.95).unwrap(),
            frame_bit_errors,
            "frame-hoeffding-95+fer-wilson-95",
        )
    };
    ArmQuality {
        frame_bit_errors,
        frames: decoder.input.frames,
        frame_errors,
        bits,
        bit_errors,
        fer: frame_errors as f64 / decoder.input.frames as f64,
        fer_interval: [fer.0, fer.1],
        ber: bit_errors as f64 / bits as f64,
        ber_interval: [ber.0, ber.1],
        interval_method: interval_method.into(),
        iterations: IterationDistribution {
            mean: 1.0,
            p50: 1,
            p90: 1,
            max: 1,
        },
        memory_bytes: 0,
        latency_ns_p50: 0,
        settings: DecoderArmSettings {
            precision: decoder.precision,
            schedule: decoder.schedule,
            normalization: decoder.normalization.clone(),
            iteration_cap: decoder.iteration_cap,
            stopping: decoder.stopping.clone(),
            batch_size: decoder.batching.batch_size,
        },
    }
}
