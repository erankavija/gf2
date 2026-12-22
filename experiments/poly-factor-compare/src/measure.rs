use std::hint::black_box;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use gf2_core::field::{factor, FieldIdentity, FieldPoly};
use serde::{Deserialize, Serialize};
use tuning_campaign_support::campaign::{
    ProcessOutcome, CHILD_KILL_GRACE_SECONDS, CHILD_TIMEOUT_SECONDS,
};
use tuning_campaign_support::process::run_process;
use tuning_campaign_support::statistics::empirical_summary;
use tuning_campaign_support::timing::TARGET;

use crate::flint::Arm;
use crate::rounds::ROUNDS;
use crate::{Cell, Result, SEEDS};

pub fn batch<F: FieldIdentity>(inputs: &[FieldPoly<F>]) -> Result<Vec<u8>> {
    let cycle = |min_cycles| -> Result<_> {
        let start = Instant::now();
        let mut cycles = 0;
        loop {
            for input in inputs {
                drop(black_box(factor(input)?));
            }
            cycles += 1;
            let elapsed = start.elapsed();
            if cycles >= min_cycles && elapsed >= TARGET {
                return Ok([elapsed.as_nanos() as u64, cycles * inputs.len() as u64]);
            }
        }
    };
    cycle(2)?;
    Ok(cycle(1)?.into_iter().flat_map(u64::to_le_bytes).collect())
}

pub fn invoke(cell: Cell, arm: &Arm, data: &[u8], timed: bool) -> Result<Vec<u8>> {
    let mut cmd = match arm {
        Arm::Gf2(carrier) => {
            let mut cmd = Command::new(std::env::current_exe()?);
            cmd.arg("--worker")
                .arg(serde_json::to_string(&(cell, carrier, timed))?);
            cmd
        }
        Arm::Flint { client, algorithm } => {
            let mut cmd = Command::new(client);
            cmd.arg(algorithm)
                .arg(if timed { TARGET.as_nanos() } else { 0 }.to_string());
            cmd
        }
    };
    cmd.env("RAYON_NUM_THREADS", "1")
        .env("OPENBLAS_NUM_THREADS", "1")
        .env("OMP_NUM_THREADS", "1");
    let output = run_process(
        cmd,
        data,
        Duration::from_secs(CHILD_TIMEOUT_SECONDS),
        Duration::from_secs(CHILD_KILL_GRACE_SECONDS),
        || Ok(()),
        &AtomicBool::new(true),
        |_| Ok(()),
        |_| Ok(()),
    )?;
    if !output.outcome.accepts_result()? {
        let reason = match output.outcome {
            ProcessOutcome::TimedOut { .. } => "timeout",
            ProcessOutcome::Exited { exit_code: 3, .. } => "unsupported",
            _ => "failed",
        };
        return Err(format!(
            "{reason} ({:?}): {}",
            output.outcome,
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    if let Some(error) = output.callback_error {
        return Err(error.into());
    }
    Ok(output.stdout)
}

/// Untimed-mode worker output: the canonical results, then the total time of
/// their factorization calls, one per input, as read by the worker itself.
pub struct Checked {
    pub canonical: Vec<u8>,
    pub elapsed_ns: u64,
}

impl Checked {
    pub fn parse(mut bytes: Vec<u8>) -> Result<Self> {
        let elapsed_ns = match bytes.split_last_chunk::<8>() {
            Some((canonical, &time)) if !canonical.is_empty() => u64::from_le_bytes(time),
            _ => return Err("missing canonical result".into()),
        };
        if elapsed_ns == 0 {
            return Err("verified calls have no duration".into());
        }
        bytes.truncate(bytes.len() - 8);
        Ok(Self {
            canonical: bytes,
            elapsed_ns,
        })
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Sample {
    elapsed_ns: u64,
    calls: u64,
}

impl Sample {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != 16 {
            return Err("invalid measurement length".into());
        }
        let elapsed_ns = u64::from_le_bytes(bytes[..8].try_into()?);
        let calls = u64::from_le_bytes(bytes[8..].try_into()?);
        if u128::from(elapsed_ns) < TARGET.as_nanos()
            || calls == 0
            || !calls.is_multiple_of(SEEDS.len() as u64)
        {
            return Err("incomplete batch".into());
        }
        Ok(Self { elapsed_ns, calls })
    }

    pub fn ns(self) -> f64 {
        self.elapsed_ns as f64 / self.calls as f64
    }
}

pub fn quartiles(samples: [f64; ROUNDS]) -> Result<[f64; 3]> {
    let summary = empirical_summary(&samples)?;
    Ok([summary.iqr_low, summary.median, summary.iqr_high])
}
