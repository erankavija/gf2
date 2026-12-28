//! Authoritative fields, shapes, regimes, outputs and resource budgets.

use std::sync::LazyLock;

use gf2_core::field::panel_gemm::PanelCarrier;
use gf2_core::field::{
    prove_irreducible, ConstExt, ConstField, FieldIdentity, FieldPoly, FiniteField,
    FlatPresentation, FlatShape,
};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{ConstQuotient, ConstQuotientConfig, CubicExt, ExtConfig, QuadraticExt};
use serde::{Deserialize, Serialize};

use crate::offgrid_config::FieldConfig;
use crate::Result;

pub(crate) trait FieldTask {
    type Output;
    fn run<F: ConstField + FieldIdentity>(self) -> Result<Self::Output>;

    fn run_panel<F: ConstField + FieldIdentity + PanelCarrier>(self) -> Result<Self::Output>
    where
        Self: Sized,
    {
        self.run::<F>()
    }
}

pub(crate) trait RuntimeFieldTask {
    type Output;
    fn run_with<F: FieldIdentity>(self, witness: F) -> Result<Self::Output>;
}

macro_rules! fields {
    ($($group:ident { $( $variant:ident, $config:ident, $name:literal, $p:literal, $d:literal, [$($c:expr),+]; )+ })+) => {
        /// Field presentations in the comparison.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum Field {
            $($(#[doc = $name] #[serde(rename = $name)] $variant,)+)+
            /// A presentation from the selected off-grid configuration.
            #[serde(untagged)]
            OffGrid(OffGridField),
        }
        $($(struct $config;
        impl ConstQuotientConfig<$d> for $config {
            type BaseField = Fp<$p>;
            const MODULUS: [Fp<$p>; $d] = [$(Fp::new($c)),+];
        })+)+
        impl Field {
            /// The configured off-grid presentations in configuration order.
            pub const OFF_GRID: &'static [Self] = CONFIGURED_FIELDS;

            $(
                /// Field presentations belonging to this workload set.
                pub const $group: &'static [Self] = &[$(Self::$variant),+];
            )+

            /// Returns the presentation, including its monic modulus low-first.
            pub fn spec(self) -> FieldSpec {
                match self {
                    $($(Self::$variant => FieldSpec {
                        field: self, name: $name.into(), p: $p, degree: $d,
                        modulus: vec![$($c),+, 1],
                    },)+)+
                    Self::OffGrid(index) => {
                        let config = &OFF_GRID_CONFIG[index.0];
                        FieldSpec { field: self, name: config.name(), p: config.p,
                            degree: config.degree(), modulus: config.modulus.clone() }
                    }
                }
            }
        }
        pub(crate) fn dispatch<T: FieldTask>(field: Field, task: T) -> Result<T::Output> {
            match field {
                $($(Field::$variant => {
                    certify::<$d, $config>()?;
                    task.run_panel::<ConstQuotient<$d, $config>>()
                },)+)+
                #[cfg(test)]
                Field::SUBLEADING => task.run_panel::<ConstQuotient<2, Subleading>>(),
                Field::OffGrid(index) => dispatch_configured(index, task),
            }
        }
    }
}

include!("frozen_fields.rs");
include!(concat!(env!("OUT_DIR"), "/offgrid.rs"));

pub(crate) const OFF_GRID_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/offgrid.json"));
static OFF_GRID_CONFIG: LazyLock<Vec<FieldConfig>> = LazyLock::new(|| {
    let fields: Vec<FieldConfig> =
        serde_json::from_slice(OFF_GRID_BYTES).expect("validated off-grid configuration");
    #[cfg(test)]
    let fields = fields.into_iter().chain([subleading()]).collect();
    fields
});

/// An off-grid field outside every grid, x^2 + x + 1 over F_11: its modulus has a nonzero
/// coefficient of degree d-1, which the modulus selection of a configured field avoids.
#[cfg(test)]
struct Subleading;
#[cfg(test)]
impl ConstQuotientConfig<2> for Subleading {
    type BaseField = Fp<11>;
    const MODULUS: [Fp<11>; 2] = [Fp::new(1), Fp::new(1)];
}
#[cfg(test)]
fn subleading() -> FieldConfig {
    FieldConfig {
        p: 11,
        modulus: vec![1, 1, 1],
        tower: false,
    }
}
#[cfg(test)]
impl Field {
    pub(crate) const SUBLEADING: Self = Self::OffGrid(OffGridField(CONFIGURED_FIELDS.len()));
}

/// A field in the off-grid configuration, serialized by its presentation name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OffGridField(usize);

impl Serialize for OffGridField {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&OFF_GRID_CONFIG[self.0].name())
    }
}

impl<'de> Deserialize<'de> for OffGridField {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        OFF_GRID_CONFIG
            .iter()
            .position(|field| field.name() == name)
            .map(Self)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown off-grid field {name}")))
    }
}

impl Field {
    pub(crate) fn has_tower(self) -> bool {
        matches!(self, Self::OffGrid(field) if OFF_GRID_CONFIG[field.0].tower)
    }
}

struct TowerCubic<const P: u64, const A: u64>;
impl<const P: u64, const A: u64> ExtConfig for TowerCubic<P, A> {
    type BaseField = Fp<P>;
    const NON_RESIDUE: Fp<P> = Fp::new(A);
}

type TowerBase<const P: u64, const A: u64> = CubicExt<TowerCubic<P, A>>;

struct TowerQuadratic<const P: u64, const A: u64, C>(std::marker::PhantomData<C>);
impl<const P: u64, const A: u64, C: ConstQuotientConfig<6, BaseField = Fp<P>>> ExtConfig
    for TowerQuadratic<P, A, C>
{
    #[inline(always)]
    fn quadratic_flat(
        shape: FlatShape,
    ) -> Option<FlatPresentation<QuadraticExt<Self>, impl FiniteField>> {
        ConstQuotient::<6, C>::for_tower(
            shape,
            QuadraticExt::new(Self::BaseField::zero(), Self::BaseField::one()),
        )
    }
    type BaseField = TowerBase<P, A>;
    const NON_RESIDUE: Self::BaseField = CubicExt::new(Fp::new(0), Fp::new(1), Fp::new(0));
}

fn binomial<F: ConstField>(degree: usize, non_residue: F) -> FieldPoly<F> {
    FieldPoly::monomial(F::one(), degree) - FieldPoly::constant(non_residue)
}

#[allow(dead_code, reason = "a configuration may omit the tower carrier")]
fn run_tower<
    const P: u64,
    const A: u64,
    C: ConstQuotientConfig<6, BaseField = Fp<P>>,
    T: FieldTask,
>(
    task: T,
) -> Result<T::Output> {
    let cubic = prove_irreducible(
        &binomial(3, TowerCubic::<P, A>::NON_RESIDUE),
        &Fp::<P>::zero(),
    )?;
    ConstExt::<TowerBase<P, A>>::from_certificate_unchecked(cubic.extension_certificate())?;
    let quadratic = prove_irreducible(
        &binomial(2, TowerQuadratic::<P, A, C>::NON_RESIDUE),
        &TowerBase::<P, A>::zero(),
    )?;
    type Tower<const P: u64, const A: u64, C> = QuadraticExt<TowerQuadratic<P, A, C>>;
    ConstExt::<Tower<P, A, C>>::from_certificate_unchecked(quadratic.extension_certificate())?;
    task.run_panel::<Tower<P, A, C>>()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Grid {
    #[default]
    Frozen,
    OffGrid,
}

impl Grid {
    pub(crate) fn parse(value: &str) -> Result<Self> {
        match value {
            "frozen" => Ok(Self::Frozen),
            "offgrid" => Ok(Self::OffGrid),
            _ => Err("expected --grid frozen|offgrid".into()),
        }
    }

    pub(crate) fn for_field(field: Field) -> Self {
        if matches!(field, Field::OffGrid(_)) {
            Self::OffGrid
        } else {
            Self::Frozen
        }
    }

    pub(crate) fn fields(self) -> &'static [Field] {
        match self {
            Self::Frozen => Field::ALL,
            Self::OffGrid => Field::OFF_GRID,
        }
    }

    pub(crate) fn cells(self) -> Vec<Cell> {
        match self {
            Self::Frozen => cells(),
            Self::OffGrid => off_grid_cells(),
        }
    }
}

pub(crate) fn certify<const D: usize, C: ConstQuotientConfig<D>>() -> Result<()> {
    ConstQuotient::<D, C>::extension()?;
    Ok(())
}

/// Library-neutral field descriptor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldSpec {
    /// Typed field identity.
    pub field: Field,
    /// Human-readable identifier prefix.
    pub name: String,
    /// Prime characteristic.
    pub p: u64,
    /// Coordinates per element.
    pub degree: usize,
    /// Monic modulus coefficients, constant first.
    pub modulus: Vec<u64>,
}

/// Resource dimension, separate from a workload identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Budget {
    /// One pinned core and one worker for every arm.
    OneCore,
    /// Driver CPU set; gf2 defaults, references at one and set size.
    CoreSet,
}

impl Budget {
    /// The two resource budgets applied to every workload.
    pub const ALL: &'static [Self] = &[Self::OneCore, Self::CoreSet];
}

/// Shipped operation selected by a cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Operation {
    /// Dense matrix product.
    Gemm,
    /// Rank-revealing PLE factorisation.
    Ple,
    /// Dense reduced echelon form and rank.
    Rref,
    /// Dense inverse.
    Inv,
    /// Dense solve with one right-hand side.
    Solve,
    /// Characteristic polynomial.
    Charpoly,
    /// Matrix minimal polynomial.
    Minpoly,
    /// Sparse matrix-vector product.
    SparseMatvec,
    /// Sparse-times-dense product.
    SparseMatmat,
    /// Sparse-times-sparse product.
    SparseMatmul,
    /// Sparse reduced echelon form.
    SparseRref,
}

impl Operation {
    pub(crate) fn is_forward_sparse(self) -> bool {
        matches!(self, Self::SparseMatvec | Self::SparseMatmat)
    }

    /// Describes the output used by reference eligibility checks.
    pub fn output_contract(self) -> &'static str {
        match self {
            Self::Gemm => "C = A B, dense row-major",
            Self::Ple => "rank and P,L,E: A = P L E; P destination-to-source; L unit lower-trapezoidal; E echelon with increasing pivots",
            Self::Rref => "rank and canonical R",
            Self::Inv => "A inverse, dense row-major",
            Self::Solve => "x solving A x = b",
            Self::Charpoly | Self::Minpoly => "monic polynomial coefficients, constant first",
            Self::SparseMatvec => "y = A b",
            Self::SparseMatmat => "C = A B, dense row-major",
            Self::SparseMatmul | Self::SparseRref => "canonical CSR, sorted unique columns and nonzero values",
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Gemm => "gemm",
            Self::Ple => "ple",
            Self::Rref => "rref",
            Self::Inv => "inv",
            Self::Solve => "solve",
            Self::Charpoly => "charpoly",
            Self::Minpoly => "minpoly",
            Self::SparseMatvec => "sparse-matvec",
            Self::SparseMatmat => "sparse-matmat",
            Self::SparseMatmul => "sparse-matmul",
            Self::SparseRref => "sparse-rref",
        }
    }
}

/// Input construction, with rank or row-weight parameters where applicable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Regime {
    /// Uniform dense entries over the whole field.
    DenseRandom,
    /// Rank equal to the smaller dimension.
    FullRank,
    /// Exact specified rank.
    Rank(usize),
    /// Conjugated repeated companion blocks of x^8 + x + 1.
    Degree8,
    /// Uniform distinct support and nonzero values, this many per row.
    RowWeight(usize),
}

/// A workload; the resource budget is deliberately absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cell {
    /// Field presentation.
    pub field: Field,
    /// Public operation.
    pub operation: Operation,
    /// Left operand rows.
    pub rows: usize,
    /// Left operand columns.
    pub cols: usize,
    /// Input construction.
    pub regime: Regime,
}

impl Cell {
    /// Stable identifier from presentation, operation, shape and regime.
    pub fn id(self) -> String {
        let shape = if self.rows == self.cols {
            format!("n{}", self.rows)
        } else {
            format!("m{}-n{}", self.rows, self.cols)
        };
        let suffix = match self.regime {
            Regime::DenseRandom => String::new(),
            Regime::FullRank => "-full-rank".into(),
            Regime::Rank(r) => format!("-r{r}"),
            Regime::Degree8 => "-degree8".into(),
            Regime::RowWeight(w) => format!("-w{w}"),
        };
        format!(
            "{}/{}/{shape}{suffix}",
            self.field.spec().name,
            self.operation.name()
        )
    }
}

type Workload = (Operation, usize, usize, Regime);

const FROZEN_WORKLOADS: &[Workload] = &{
    use Operation::*;
    use Regime::*;
    // The shape of sparse-matmat's right operand is fixed at 16 columns.
    [
        (Gemm, 64, 64, DenseRandom),
        (Gemm, 256, 256, DenseRandom),
        (Gemm, 1024, 1024, DenseRandom),
        (Ple, 64, 64, FullRank),
        (Ple, 256, 256, FullRank),
        (Ple, 256, 256, Rank(128)),
        (Rref, 256, 512, FullRank),
        (Rref, 256, 256, Rank(128)),
        (Inv, 256, 256, FullRank),
        (Solve, 256, 256, FullRank),
        (Charpoly, 64, 64, DenseRandom),
        (Charpoly, 256, 256, DenseRandom),
        (Minpoly, 256, 256, DenseRandom),
        (Minpoly, 256, 256, Degree8),
        (SparseMatvec, 65536, 65536, RowWeight(8)),
        (SparseMatvec, 65536, 65536, RowWeight(32)),
        (SparseMatmat, 16384, 16384, RowWeight(8)),
        (SparseMatmat, 16384, 16384, RowWeight(32)),
        (SparseMatmul, 4096, 4096, RowWeight(4)),
        (SparseMatmul, 4096, 4096, RowWeight(16)),
        (SparseRref, 256, 512, RowWeight(4)),
        (SparseRref, 256, 512, RowWeight(16)),
    ]
};

/// Enumerates the frozen workloads, once each, independent of CLI filters.
pub fn cells() -> Vec<Cell> {
    workloads_for(Field::ALL, FROZEN_WORKLOADS.iter().copied())
}

/// Identifiers of the core-set cells whose calls are short enough for the hand-over
/// from the main thread to matter. The README states the rule.
static BOTH_THREADS: LazyLock<Vec<String>> = LazyLock::new(|| {
    #[derive(Deserialize)]
    #[serde(rename_all = "kebab-case")]
    struct Selection {
        core_set: Vec<String>,
    }
    serde_json::from_str::<Selection>(include_str!("../both-threads.json"))
        .expect("both-threads.json lists cell identifiers")
        .core_set
});

/// Whether gf2 is timed from the main thread and from a pool worker on this unit.
pub(crate) fn in_both_threads(cell: Cell, budget: Budget) -> bool {
    budget == Budget::CoreSet && BOTH_THREADS.contains(&cell.id())
}

/// Square full-rank reductions the off-grid fields add to the frozen workloads.
pub(crate) const OFF_GRID_EXTRA_WORKLOADS: [Workload; 3] = [
    (Operation::Rref, 64, 64, Regime::FullRank),
    (Operation::Rref, 256, 256, Regime::FullRank),
    (Operation::Rref, 1024, 1024, Regime::FullRank),
];

/// Enumerates the frozen workload shapes and the square full-rank RREFs for the off-grid fields.
pub fn off_grid_cells() -> Vec<Cell> {
    workloads_for(
        Field::OFF_GRID,
        FROZEN_WORKLOADS
            .iter()
            .copied()
            .chain(OFF_GRID_EXTRA_WORKLOADS),
    )
}

fn workloads_for(fields: &[Field], workloads: impl Iterator<Item = Workload> + Clone) -> Vec<Cell> {
    fields
        .iter()
        .flat_map(|&field| {
            workloads
                .clone()
                .map(move |(operation, rows, cols, regime)| Cell {
                    field,
                    operation,
                    rows,
                    cols,
                    regime,
                })
        })
        .collect()
}

/// Resolves a workload identifier; unknown identifiers return `None`.
pub fn find_cell(id: &str) -> Option<Cell> {
    cells()
        .into_iter()
        .chain(off_grid_cells())
        .find(|cell| cell.id() == id)
}

/// Dense columns in the sparse-times-dense workload.
pub const SPARSE_DENSE_COLS: usize = 16;

/// Native input kind, with vectors encoded as one-column dense payloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum InputKind {
    /// Dense matrix.
    Dense,
    /// Dense vector.
    Vector,
    /// Sparse matrix.
    Csr,
}

/// Shape of a named input before import into any library.
#[derive(Clone, Debug, Serialize)]
pub struct InputSpec {
    /// Operand name and file prefix.
    pub name: &'static str,
    /// Logical rows.
    pub rows: usize,
    /// Logical columns.
    pub cols: usize,
    /// Matrix, vector or CSR.
    pub kind: InputKind,
}

impl Cell {
    /// Input shapes in operand-seed order (A first, then B or b).
    pub fn inputs(self) -> Vec<InputSpec> {
        use InputKind::*;
        use Operation::*;
        let sparse = matches!(self.regime, Regime::RowWeight(_));
        let mut inputs = vec![InputSpec {
            name: "A",
            rows: self.rows,
            cols: self.cols,
            kind: if sparse { Csr } else { Dense },
        }];
        let right = match self.operation {
            Gemm => Some(("B", self.cols, self.cols, Dense)),
            Solve | SparseMatvec => Some(("b", self.cols, 1, Vector)),
            SparseMatmat => Some(("B", self.cols, SPARSE_DENSE_COLS, Dense)),
            SparseMatmul => Some(("B", self.cols, self.cols, Csr)),
            _ => None,
        };
        if let Some((name, rows, cols, kind)) = right {
            inputs.push(InputSpec {
                name,
                rows,
                cols,
                kind,
            });
        }
        inputs
    }

    pub(crate) fn validate(self) -> Result<()> {
        use Operation::*;
        use Regime::*;
        let compatible = match (self.operation, self.regime) {
            (Gemm | Charpoly | Minpoly, DenseRandom) => true,
            (Ple | Rref | Inv | Solve, FullRank) => true,
            (Ple | Rref, Rank(r)) => r <= self.rows.min(self.cols),
            (Minpoly, Degree8) => self.rows.is_multiple_of(8),
            (SparseMatvec | SparseMatmat | SparseMatmul | SparseRref, RowWeight(w)) => {
                w <= self.cols
            }
            _ => false,
        };
        if self.rows == 0
            || self.cols == 0
            || !compatible
            || (!matches!(self.operation, Rref | SparseRref | Ple) && self.rows != self.cols)
        {
            return Err("invalid operation, shape or regime".into());
        }
        Ok(())
    }
}

impl Budget {
    /// Worker and pinning policy consumed by the external comparison driver.
    pub fn description(self) -> &'static str {
        match self {
            Self::OneCore => "Every arm on one pinned core with one worker.",
            Self::CoreSet => "Driver CPU set (inherited affinity in window mode); gf2 uses its default workers for that set; references run at one worker and at the set size.",
        }
    }
}

pub(crate) fn markdown() -> String {
    use std::fmt::Write;
    let mut out = String::from(
        "| Field | p | Modulus, low-first (monic coefficient included) |\n|---|---|---|\n",
    );
    for field in Field::ALL {
        let spec = field.spec();
        writeln!(out, "| {} | {} | `{:?}` |", spec.name, spec.p, spec.modulus).unwrap();
    }
    out.push_str("\nEach field uses these workload suffixes:\n\n| Workload suffix | Inputs | Output contract |\n|---|---|---|\n");
    for cell in cells().iter().filter(|c| c.field == Field::ALL[0]) {
        let id = cell.id();
        let (_, suffix) = id.split_once('/').unwrap();
        let inputs = cell
            .inputs()
            .iter()
            .map(|s| format!("{}: {}×{}", s.name, s.rows, s.cols))
            .collect::<Vec<_>>()
            .join("; ");
        writeln!(
            out,
            "| `{suffix}` | {inputs} | {} |",
            cell.operation.output_contract()
        )
        .unwrap();
    }
    writeln!(
        out,
        "\n{} workloads per budget; {} workload/budget pairs.\n",
        cells().len(),
        cells().len() * Budget::ALL.len()
    )
    .unwrap();
    for budget in Budget::ALL {
        writeln!(
            out,
            "- `{}`: {}",
            serde_json::to_value(budget).unwrap().as_str().unwrap(),
            budget.description()
        )
        .unwrap();
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn readme_grid_is_a_projection_of_the_source() {
        let readme = include_str!("../README.md");
        let section = readme
            .split("<!-- grid:begin -->\n")
            .nth(1)
            .unwrap()
            .split("<!-- grid:end -->")
            .next()
            .unwrap();
        assert_eq!(section, super::markdown());
    }
}
