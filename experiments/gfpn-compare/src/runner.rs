use std::fs;
use std::hint::black_box;
use std::path::Path;
use std::time::{Duration, Instant};

use gf2_core::field::matrix::{gemm, FieldMatrix};
use gf2_core::field::{ConstField, FieldIdentity, Permutation};
use serde::Serialize;

use crate::fixture::load;
use crate::grid::{dispatch, FieldTask};
use crate::protocol::{write_data, write_permutation, Data, Manifest};
use crate::{Cell, Operation, Result};

/// Accumulated public-call time, excluding import, projection and output IO.
#[derive(Clone, Debug, Serialize)]
pub struct Timing {
    /// Stable workload identifier.
    pub cell: String,
    /// Number of completed public calls.
    pub calls: u64,
    /// Sum of measured call durations in nanoseconds.
    pub total_ns: u128,
    /// Arithmetic mean of the measured public calls, in nanoseconds.
    pub ns_per_call: f64,
}

enum Output<F: ConstField + FieldIdentity> {
    Data(&'static str, Data<F>),
    Ple(Permutation, FieldMatrix<F>, FieldMatrix<F>, usize),
}

fn measure<T>(call: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    let value = call();
    let elapsed = start.elapsed();
    black_box(&value);
    (value, elapsed)
}

fn call<F: ConstField + FieldIdentity>(
    op: Operation,
    inputs: &[Data<F>],
) -> Result<(Output<F>, Duration)> {
    use Operation::*;
    // Operand lookup, result projection and error handling stay outside measure.
    let result = match op {
        Gemm => {
            let (a, b) = (inputs[0].dense(), inputs[1].dense());
            let (c, time) = measure(|| gemm(a, b));
            (Output::Data("C", Data::Dense(c)), time)
        }
        Ple => {
            let a = inputs[0].dense();
            let ((p, l, e, rank), time) = measure(|| a.ple());
            (Output::Ple(p, l, e, rank), time)
        }
        Rref => {
            let a = inputs[0].dense();
            let ((_, r), time) = measure(|| a.rref());
            (Output::Data("R", Data::Dense(r)), time)
        }
        Inv => {
            let a = inputs[0].dense();
            let (inverse, time) = measure(|| a.inv());
            (
                Output::Data(
                    "inverse",
                    Data::Dense(inverse.ok_or("singular inv fixture")?),
                ),
                time,
            )
        }
        Solve => {
            let (a, b) = (inputs[0].dense(), inputs[1].vector());
            let (x, time) = measure(|| a.solve(b));
            (
                Output::Data("x", Data::Vector(x.ok_or("unsolvable solve fixture")?)),
                time,
            )
        }
        Charpoly | Minpoly => {
            let a = inputs[0].dense();
            let (poly, time) = match op {
                Charpoly => measure(|| a.charpoly()),
                _ => measure(|| a.minpoly()),
            };
            (
                Output::Data("coefficients", Data::Vector(poly.iter().copied().collect())),
                time,
            )
        }
        SparseMatvec => {
            let (a, b) = (inputs[0].sparse(), inputs[1].vector());
            let (y, time) = measure(|| a.matvec(b));
            (Output::Data("y", Data::Vector(y)), time)
        }
        SparseMatmat => {
            let (a, b) = (inputs[0].sparse(), inputs[1].dense());
            let (c, time) = measure(|| a.matmat(b));
            (Output::Data("C", Data::Dense(c)), time)
        }
        SparseMatmul => {
            let (a, b) = (inputs[0].sparse(), inputs[1].sparse());
            let (c, time) = measure(|| a.matmul(b));
            (Output::Data("C", Data::Sparse(c)), time)
        }
        SparseRref => {
            let a = inputs[0].sparse();
            let (r, time) = measure(|| a.rref());
            (Output::Data("R", Data::Sparse(r)), time)
        }
    };
    Ok(result)
}

fn write_output<F: ConstField + FieldIdentity>(
    cell: Cell,
    dir: &Path,
    output: Output<F>,
) -> Result<()> {
    fs::create_dir_all(dir)?;
    let mut manifest = Manifest::new(cell);
    match output {
        Output::Data(name, data) => manifest.operands.push(write_data(dir, name, &data, None)?),
        Output::Ple(p, l, e, rank) => {
            fs::write(dir.join("rank.txt"), format!("{rank}\n"))?;
            manifest.rank = Some(rank);
            manifest.operands.push(write_permutation(dir, p.indices())?);
            manifest
                .operands
                .push(write_data(dir, "L", &Data::Dense(l), None)?);
            manifest
                .operands
                .push(write_data(dir, "E", &Data::Dense(e), None)?);
        }
    }
    manifest.write(&dir.join("output.json"))
}

struct Run<'a> {
    cell: Cell,
    fixture: &'a Path,
    out: &'a Path,
    minimum: Duration,
}
impl FieldTask for Run<'_> {
    type Output = Timing;
    fn run<F: ConstField + FieldIdentity>(self) -> Result<Timing> {
        let inputs = load::<F>(self.cell, self.fixture)?;
        let (output, mut total) = call(self.cell.operation, &inputs)?;
        write_output(self.cell, self.out, output)?;
        let mut calls = 1;
        while total < self.minimum {
            let (output, elapsed) = call(self.cell.operation, &inputs)?;
            total += elapsed;
            calls += 1;
            drop(output);
        }
        Ok(Timing {
            cell: self.cell.id(),
            calls,
            total_ns: total.as_nanos(),
            ns_per_call: total.as_nanos() as f64 / calls as f64,
        })
    }
}

/// Loads one fixture, times the shipped public call, writes its first output,
/// then repeats until accumulated call time reaches `minimum`. The first call
/// always runs. Modulus certification and all IO are outside the timed region.
/// `workers = None` uses the global Rayon pool; a positive count builds a local
/// pool used for import and calls. This function does not pin CPUs.
///
/// # Errors
/// Returns certification, fixture, operation, worker-pool or filesystem errors.
///
/// # Panics
/// May panic on allocation failure or a violated gf2 operation contract.
pub fn run_cell(
    cell: Cell,
    fixture: &Path,
    out: &Path,
    workers: Option<usize>,
    minimum: Duration,
) -> Result<Timing> {
    let run = || {
        dispatch(
            cell.field,
            Run {
                cell,
                fixture,
                out,
                minimum,
            },
        )
    };
    match workers {
        Some(0) => Err("workers must be positive".into()),
        Some(n) => rayon::ThreadPoolBuilder::new()
            .num_threads(n)
            .build()?
            .install(run),
        None => run(),
    }
}

#[cfg(test)]
mod tests;
