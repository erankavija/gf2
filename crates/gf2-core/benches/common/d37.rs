//! Fixed-call mode shared by the dense D-37 witnesses.

use std::hint::black_box;
use std::process::ExitCode;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub(super) enum Request {
    Describe,
    Calls(usize),
}

impl Request {
    pub(super) fn parse(token: &str) -> Option<Self> {
        if [
            "GF2_DENSE_COMPARE_GF256",
            "GF2_GF251_ROUTE_A",
            "GF2_GF251_ROUTE_C",
        ]
        .iter()
        .any(|name| std::env::var_os(name).is_some())
        {
            return None;
        }
        match token {
            "describe" => Some(Self::Describe),
            n => n.parse().ok().map(Self::Calls),
        }
    }

    /// The zero-call pass still constructs both operands. Description allocates neither.
    pub(super) fn run<P>(
        self,
        inputs: serde_json::Value,
        setup: impl FnOnce() -> P,
        mut operation: impl FnMut(&P) -> Option<Duration>,
    ) -> ExitCode {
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
                "after_first_ns": (elapsed - first).as_nanos(),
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

/// PLE clones its consumed input before this timer. Results drop after it.
/// Counter slopes and entry-to-entry Callgrind pairs include both costs.
pub(super) fn timed<T>(operation: impl FnOnce() -> Option<T>) -> Option<Duration> {
    let start = Instant::now();
    let result = operation();
    let elapsed = start.elapsed();
    black_box(result).is_some().then_some(elapsed)
}
