use std::fs;
use std::hint::black_box;
use std::path::Path;
use std::time::{Duration, Instant};

use gf2_core::field::matrix::{gemm, FieldMatrix};
use gf2_core::field::modulus_select::SelectExtension;
use gf2_core::field::panel_gemm::{
    panel_route, PanelAlgorithm, PanelCarrier, PanelRoute, PanelThreshold,
};
use gf2_core::field::sparse_matrix::{SpFieldMatrix, SparseProductPacking};
use gf2_core::field::{
    BinaryPrimeExt, ConstField, FieldIdentity, Permutation, PresentationCoordinates,
};
use gf2_core::gf2m::Gf2mField_;
use gf2_core::gfp::Fp;
use serde::{Deserialize, Serialize};

use crate::fixture::{load, load_forward};
use crate::grid::{
    dispatch, dispatch_runtime_quotient, dispatch_tower, FieldTask, Grid, RuntimeFieldTask,
};
use crate::protocol::{write_payload, write_permutation, CoordinateOrder, Data};
use crate::{Cell, Operation, Result};

/// The thread that makes the timed calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CallingThread {
    /// A thread outside every Rayon pool, whose parallel calls hand over to one.
    Main,
    /// A worker of a Rayon pool, whose parallel calls stay in that pool.
    PoolWorker,
}

impl CallingThread {
    /// Returns the context of the thread that calls this function.
    pub fn current() -> Self {
        match rayon::current_thread_index() {
            Some(_) => Self::PoolWorker,
            None => Self::Main,
        }
    }
}

/// Accumulated sample time, excluding fixture IO and output projection.
#[derive(Clone, Debug, Serialize)]
pub struct Timing {
    /// Stable workload identifier.
    pub cell: String,
    /// Number of calls included in the mean.
    pub calls: u64,
    /// Sum of the durations included in the mean, in nanoseconds.
    pub total_ns: u128,
    /// Mean duration of the counted calls, in nanoseconds.
    pub ns_per_call: f64,
    /// Time from compressed rows through the first sparse product, in nanoseconds.
    /// For other operations, present only when a separate warm-up is requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cold_ns: Option<u128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cold_scope: Option<ColdScope>,
    /// Worker count applied by the Rayon pool executing the call.
    pub workers: usize,
    /// Thread that made the calls.
    pub calling_thread: CallingThread,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) routes: Option<Routes>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ColdScope {
    CompressedRows,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Routes {
    #[serde(skip_serializing_if = "Option::is_none")]
    panel: Option<Panel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    packed_power_table: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sparse_product: Option<SparseProductPacking>,
    #[serde(skip_serializing_if = "Option::is_none")]
    packing_bytes: Option<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "algorithm", rename_all = "kebab-case")]
enum Panel {
    Generic,
    Karatsuba { base_products: usize },
    EvaluationInterpolation { base_products: usize },
}

impl Routes {
    fn panel<F: ConstField + PanelCarrier + FieldIdentity>(cell: Cell) -> Option<Panel> {
        let witness = F::zero();
        (cell.operation == Operation::Gemm).then(|| {
            match panel_route(
                &witness,
                cell.rows,
                cell.cols,
                cell.cols,
                PanelThreshold::Structural,
            ) {
                PanelRoute::Generic => Panel::Generic,
                PanelRoute::Panels {
                    algorithm: PanelAlgorithm::Karatsuba,
                    base_products,
                    ..
                } => Panel::Karatsuba { base_products },
                PanelRoute::Panels {
                    algorithm: PanelAlgorithm::EvaluationInterpolation,
                    base_products,
                    ..
                } => Panel::EvaluationInterpolation { base_products },
            }
        })
    }

    fn for_field<F: FieldIdentity>(witness: &F, sparse: Option<&SpFieldMatrix<F>>) -> Self {
        let packed_power_table = (!witness
            .presentation_coordinates()
            .is_some_and(|codec| codec.admits_packed_powers()))
        .then_some(false);
        let packing = sparse.map(SpFieldMatrix::product_packing);
        Self {
            sparse_product: packing.map(|(route, _)| route),
            packing_bytes: packing.map(|(_, bytes)| bytes),
            panel: None,
            packed_power_table,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Carrier {
    Quotient,
    Tower,
    Runtime,
}

impl Carrier {
    pub(crate) const ALL: [Self; 3] = [Self::Quotient, Self::Tower, Self::Runtime];

    pub(crate) fn for_cell(cell: Cell) -> &'static [Self] {
        match Grid::for_field(cell.field) {
            Grid::Frozen => &[Self::Quotient],
            Grid::OffGrid if cell.field.has_tower() => {
                &[Self::Quotient, Self::Tower, Self::Runtime]
            }
            Grid::OffGrid => &[Self::Quotient, Self::Runtime],
        }
    }

    pub(crate) fn option(self) -> Option<&'static str> {
        match self {
            Self::Quotient => None,
            Self::Tower => Some("tower"),
            Self::Runtime => Some("runtime"),
        }
    }

    pub(crate) fn arm_name(self) -> &'static str {
        match self {
            Self::Quotient => "gf2",
            Self::Tower => "gf2-tower",
            Self::Runtime => "gf2-runtime",
        }
    }

    pub(crate) fn gap(self, cell: Cell) -> Option<&'static str> {
        if self != Self::Runtime {
            return None;
        }
        let spec = cell.field.spec();
        (spec.p == 2 && spec.degree > Gf2mField_::<u128>::MAX_DEGREE)
            .then_some("gf2 gap: binary extension degree exceeds the run-time carrier limit")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RrefMode {
    Reduced,
    WithTransform,
}

impl RrefMode {
    pub(crate) const TRANSFORM_ARM: &'static str = "gf2-rref-with-transform";
    pub(crate) const TRANSFORM_FLAG: &'static str = "--rref-with-transform";
}

enum Output<F: FieldIdentity> {
    Data(&'static str, Data<F>),
    Rref(FieldMatrix<F>, usize),
    Ple(Permutation, FieldMatrix<F>, FieldMatrix<F>, usize),
}

fn measure<T>(call: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    let value = call();
    let elapsed = start.elapsed();
    black_box(&value);
    (value, elapsed)
}

fn call<F: FieldIdentity>(
    op: Operation,
    inputs: &[Data<F>],
    rref_mode: RrefMode,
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
            let a = inputs[0].dense().clone();
            let (factors, time) = measure(|| a.ple());
            let rank = factors.rank();
            let (p, l, e) = factors.into_factors();
            (Output::Ple(p, l, e, rank), time)
        }
        Rref if rref_mode == RrefMode::WithTransform => {
            let a = inputs[0].dense();
            let ((_, r), time) = measure(|| a.rref_with_transform());
            (Output::Data("R", Data::Dense(r)), time)
        }
        Rref => {
            let a = inputs[0].dense();
            let ((r, rank), time) = measure(|| a.rref());
            (Output::Rref(r, rank), time)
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
                Output::Data("coefficients", Data::Vector(poly.iter().cloned().collect())),
                time,
            )
        }
        SparseMatvec | SparseMatmat => unreachable!("forward sparse sampling builds its matrix"),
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

fn write_output<F: FieldIdentity>(
    dir: &Path,
    output: Output<F>,
    order: CoordinateOrder,
) -> Result<()> {
    fs::create_dir_all(dir)?;
    match output {
        Output::Data(name, data) => {
            write_payload(dir, name, &data, order)?;
        }
        Output::Rref(r, rank) => {
            fs::write(dir.join("rank.txt"), format!("{rank}\n"))?;
            write_payload(dir, "R", &Data::Dense(r), order)?;
        }
        Output::Ple(p, l, e, rank) => {
            fs::write(dir.join("rank.txt"), format!("{rank}\n"))?;
            write_permutation(dir, p.indices())?;
            write_payload(dir, "L", &Data::Dense(l), order)?;
            write_payload(dir, "E", &Data::Dense(e), order)?;
        }
    }
    Ok(())
}

/// The calls of one sample.
#[derive(Debug, PartialEq)]
pub struct Sample {
    /// Calls in the mean.
    pub calls: u64,
    /// Sum of their durations.
    pub total: Duration,
    /// Duration of first use, when it is reported apart.
    pub cold: Option<Duration>,
}

/// Repeats `call`, which returns its output and its duration, until the
/// counted durations reach `minimum`; `first` takes the first output. Returns
/// the output of the last later call, each earlier one being dropped before
/// its successor runs.
///
/// The first call counts toward the mean unless `split_first` is set, which
/// reports it as `cold` and, with a positive `minimum`, keeps it out of the
/// mean: then it is a separate warm-up followed by at least one counted call.
/// This is the rule of `record_call` in `ext/protocol.h`.
///
/// # Errors
/// Returns the first error of `call` or `first`.
pub fn sample<T>(
    split_first: bool,
    minimum: Duration,
    mut call: impl FnMut() -> Result<(T, Duration)>,
    first: impl FnOnce(T) -> Result<()>,
) -> Result<(Sample, Option<T>)> {
    let mut call = || -> Result<(T, Duration)> {
        let (output, elapsed) = call()?;
        Ok((output, elapsed.max(Duration::from_nanos(1))))
    };
    let (output, elapsed) = call()?;
    first(output)?;
    let mut sample = Sample {
        calls: 1,
        total: elapsed,
        cold: split_first.then_some(elapsed),
    };
    if split_first && !minimum.is_zero() {
        (sample.calls, sample.total) = (0, Duration::ZERO);
    }
    let mut last = None;
    while sample.total < minimum {
        drop(last.take());
        let (output, elapsed) = call()?;
        last = Some(output);
        sample.total += elapsed;
        sample.calls += 1;
    }
    Ok((sample, last))
}

fn sample_forward<M, T, Stop: FnOnce() -> Duration>(
    minimum: Duration,
    mut start: impl FnMut() -> Stop,
    build: impl FnOnce() -> M,
    product: impl Fn(&M) -> T,
    first: impl FnOnce(T) -> Result<()>,
) -> Result<(Sample, M, Option<T>)> {
    let mut build = Some(build);
    let mut matrix = None;
    let (timing, last) = sample(
        true,
        minimum,
        || {
            let stop = start();
            let matrix = matrix.get_or_insert_with(|| build.take().expect("first product")());
            let output = product(matrix);
            let elapsed = stop();
            black_box(&output);
            Ok((output, elapsed))
        },
        first,
    )?;
    Ok((timing, matrix.expect("at least one product"), last))
}

struct Run<'a> {
    cell: Cell,
    fixture: &'a Path,
    out: &'a Path,
    minimum: Duration,
    warmup: bool,
    order: CoordinateOrder,
    rref_mode: RrefMode,
}
impl FieldTask for Run<'_> {
    type Output = Timing;
    fn run<F: ConstField + FieldIdentity>(self) -> Result<Timing> {
        self.run_with(F::zero())
    }

    fn run_panel<F: ConstField + FieldIdentity + PanelCarrier>(self) -> Result<Timing> {
        let cell = self.cell;
        let mut timing = self.run::<F>()?;
        if let Some(routes) = timing.routes.as_mut() {
            routes.panel = Routes::panel::<F>(cell);
        }
        Ok(timing)
    }
}

impl RuntimeFieldTask for Run<'_> {
    type Output = Timing;
    fn run_with<F: FieldIdentity>(self, witness: F) -> Result<Timing> {
        let forward_sparse = self.cell.operation.is_forward_sparse();
        let first = |output| write_output(self.out, output, self.order);
        let (sample, last, sparse) = if forward_sparse {
            let (mut source, rhs) = load_forward(self.cell, self.fixture, self.order, &witness)?;
            // Prepare field tables without preparing the measured matrix's packing.
            witness.prepare_resources();
            let (sample, matrix, last) = sample_forward(
                self.minimum,
                || {
                    let start = Instant::now();
                    move || start.elapsed()
                },
                || source.take_matrix(),
                |a| match &rhs {
                    Data::Vector(b) => Output::Data("y", Data::Vector(a.matvec(b))),
                    Data::Dense(b) => Output::Data("C", Data::Dense(a.matmat(b))),
                    Data::Sparse(_) => unreachable!("validated dense right-hand side"),
                },
                first,
            )?;
            (sample, last, Some(matrix))
        } else {
            let inputs = load(self.cell, self.fixture, self.order, &witness)?;
            let (sample, last) = sample(
                self.warmup,
                self.minimum,
                || call(self.cell.operation, &inputs, self.rref_mode),
                first,
            )?;
            (sample, last, None)
        };
        if let Some(output) = last.filter(|_| self.warmup) {
            write_output(&self.out.join("last"), output, self.order)?;
        }
        // Characteristic-2 carriers take no prime-field route.
        let routes = (self.cell.field.spec().p != 2
            && (forward_sparse || Grid::for_field(self.cell.field) == Grid::OffGrid))
            .then(|| Routes::for_field(&witness, sparse.as_ref()));
        Ok(Timing {
            cell: self.cell.id(),
            workers: rayon::current_num_threads(),
            calling_thread: CallingThread::current(),
            calls: sample.calls,
            cold_ns: sample.cold.map(|cold| cold.as_nanos()),
            cold_scope: forward_sparse.then_some(ColdScope::CompressedRows),
            total_ns: sample.total.as_nanos(),
            ns_per_call: sample.total.as_nanos() as f64 / sample.calls as f64,
            routes,
        })
    }
}

/// Loads one fixture, times the shipped public call, writes its first output,
/// then repeats until accumulated call time reaches `minimum`. The first call
/// always runs. For forward sparse products with a positive minimum, the
/// repeated-call mean excludes first use. First use includes construction from
/// compressed rows, matrix packing and the first product's output allocation.
/// Modulus certification, field preparation and all IO are outside the timer.
/// `workers = None` calls from the current thread and uses the global Rayon
/// pool; a positive count builds a local pool and imports and calls on one of
/// its workers. This function does not pin CPUs.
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
    run_cell_variant(
        cell,
        fixture,
        out,
        workers,
        minimum,
        Carrier::Quotient,
        RrefMode::Reduced,
    )
}

/// The steady-state form of [`run_cell`] on the current thread and its pool:
/// one separate warm-up, reported as `cold_ns`, then timed calls until
/// their total reaches `floor`, at least one. The last output is written to
/// `out/last`, outside the timed region.
///
/// # Errors
/// As [`run_cell`], and on a zero `floor`.
///
/// # Panics
/// As [`run_cell`].
pub fn run_cell_steady(cell: Cell, fixture: &Path, out: &Path, floor: Duration) -> Result<Timing> {
    if floor.is_zero() {
        return Err("the steady-state floor must be positive".into());
    }
    dispatch(
        cell.field,
        Run {
            cell,
            fixture,
            out,
            minimum: floor,
            warmup: true,
            order: CoordinateOrder::Power,
            rref_mode: RrefMode::Reduced,
        },
    )
}

pub(crate) fn run_cell_variant(
    cell: Cell,
    fixture: &Path,
    out: &Path,
    workers: Option<usize>,
    minimum: Duration,
    carrier: Carrier,
    rref_mode: RrefMode,
) -> Result<Timing> {
    if !Carrier::for_cell(cell).contains(&carrier) {
        return Err(format!("{} is unavailable on {}", carrier.arm_name(), cell.id()).into());
    }
    if let Some(reason) = carrier.gap(cell) {
        return Err(reason.into());
    }
    if rref_mode == RrefMode::WithTransform && cell.operation != Operation::Rref {
        return Err("the RREF transform arm requires a dense RREF cell".into());
    }
    let run = || {
        let task = Run {
            cell,
            fixture,
            out,
            minimum,
            warmup: false,
            rref_mode,
            order: match carrier {
                Carrier::Tower => CoordinateOrder::Tower,
                Carrier::Quotient | Carrier::Runtime => CoordinateOrder::Power,
            },
        };
        match carrier {
            Carrier::Quotient => dispatch(cell.field, task),
            Carrier::Tower => dispatch_tower(cell.field, task),
            Carrier::Runtime => {
                let spec = cell.field.spec();
                if spec.degree == 1 {
                    dispatch(cell.field, task)
                } else if spec.p != 2 {
                    dispatch_runtime_quotient(cell.field, task)
                } else if spec.degree <= Gf2mField_::<u64>::MAX_DEGREE {
                    task.run_with(
                        BinaryPrimeExt::<u64>::select(Fp::new(0), spec.degree)?
                            .field()
                            .zero(),
                    )
                } else {
                    task.run_with(
                        BinaryPrimeExt::<u128>::select(Fp::new(0), spec.degree)?
                            .field()
                            .zero(),
                    )
                }
            }
        }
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
