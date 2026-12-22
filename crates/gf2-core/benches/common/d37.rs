//! Fixed-call mode shared by the dense D-37 witnesses.

use std::hint::black_box;
use std::process::ExitCode;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub(super) enum Request {
    Describe,
    Calls(usize),
    /// Prints the values of one call. A witness that supports it answers it
    /// without `run`.
    Result,
}

/// What `timed` covers when it holds one operation.
const SINGLE_SCOPE: &str =
    "one run of the operation, without setup, operand clones and result drop";

impl Request {
    pub(super) fn parse(token: &str) -> Option<Self> {
        if std::env::var_os("GF2_DENSE_COMPARE_GF256").is_some() {
            return None;
        }
        match token {
            "describe" => Some(Self::Describe),
            "result" => Some(Self::Result),
            n => n.parse().ok().map(Self::Calls),
        }
    }

    /// The zero-call pass still constructs both operands. Description allocates neither.
    pub(super) fn run<P>(
        self,
        inputs: serde_json::Value,
        setup: impl FnOnce() -> P,
        operation: impl FnMut(&P) -> Option<Duration>,
    ) -> ExitCode {
        self.run_scoped(SINGLE_SCOPE, inputs, setup, operation)
    }

    /// `timed_scope` states what the timer covers in each call. The output
    /// carries it into the records.
    pub(super) fn run_scoped<P>(
        self,
        timed_scope: &str,
        inputs: serde_json::Value,
        setup: impl FnOnce() -> P,
        mut operation: impl FnMut(&P) -> Option<Duration>,
    ) -> ExitCode {
        if matches!(self, Self::Result) {
            eprintln!("this witness prints no result");
            return ExitCode::from(2);
        }
        #[cfg(feature = "parallel")]
        let workers = rayon::current_num_threads();
        #[cfg(not(feature = "parallel"))]
        let workers = 1;
        let mut elapsed = Duration::ZERO;
        let mut calls = 0;
        let mut first = Duration::ZERO;
        if let Self::Calls(n) = self {
            let operands = black_box(setup());
            for _ in 0..n {
                let Some(duration) = d37_invoke(&mut || operation(&operands)) else {
                    eprintln!("seeded uniform input is singular");
                    return ExitCode::from(3);
                };
                if calls == 0 {
                    first = duration;
                }
                elapsed += duration;
                calls += 1;
            }
        }
        println!(
            "{}",
            serde_json::json!({
                "inputs": inputs, "workers": workers, "calls": calls, "elapsed_ns": elapsed.as_nanos(),
                "after_first_ns": (elapsed - first).as_nanos(), "timed_scope": timed_scope,
            })
        );
        ExitCode::SUCCESS
    }
}

// One merged-thread Callgrind dump per entry, including calls skipped as warmup.
#[inline(never)]
fn d37_invoke(operation: &mut dyn FnMut() -> Option<Duration>) -> Option<Duration> {
    operation()
}

/// The returned value drops after this timer. The caller clones in-place
/// operands before it. Counter slopes and entry-to-entry Callgrind pairs
/// include both costs.
pub(super) fn timed<T>(operation: impl FnOnce() -> Option<T>) -> Option<Duration> {
    let start = Instant::now();
    let result = operation();
    let elapsed = start.elapsed();
    black_box(result).is_some().then_some(elapsed)
}
