//! Authoritative fields, shapes, regimes, outputs and resource budgets.

use gf2_core::field::{ConstField, FieldIdentity};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{ConstQuotient, ConstQuotientConfig};
use serde::{Deserialize, Serialize};

use crate::Result;

pub(crate) trait FieldTask {
    type Output;
    fn run<F: ConstField + FieldIdentity>(self) -> Result<Self::Output>;
}

macro_rules! fields {
    ($( $variant:ident, $config:ident, $name:literal, $p:literal, $d:literal, [$($c:literal),+]; )+) => {
        /// Field presentations in the frozen comparison.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum Field {
            $(#[doc = $name] #[serde(rename = $name)] $variant,)+
        }
        $(struct $config;
        impl ConstQuotientConfig<$d> for $config {
            type BaseField = Fp<$p>;
            const MODULUS: [Fp<$p>; $d] = [$(Fp::new($c)),+];
        })+
        impl Field {
            /// All field presentations, independent of workload selection.
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            /// Returns the presentation, including its monic modulus low-first.
            pub fn spec(self) -> FieldSpec {
                match self {
                    $(Self::$variant => FieldSpec {
                        field: self, name: $name.into(), p: $p, degree: $d,
                        modulus: vec![$($c),+, 1],
                    }),+
                }
            }
        }
        pub(crate) fn dispatch<T: FieldTask>(field: Field, task: T) -> Result<T::Output> {
            match field {
                $(Field::$variant => {
                    certify::<$d, $config>()?;
                    task.run::<ConstQuotient<$d, $config>>()
                }),+
            }
        }
    }
}

// Each row supplies both the runtime descriptor and the compile-time carrier.
fields! {
    F7D2, C7D2, "7^2", 7, 2, [3, 6];
    F7D3, C7D3, "7^3", 7, 3, [4, 0, 6];
    F31D2, C31D2, "31^2", 31, 2, [3, 29];
    F3D5, C3D5, "3^5", 3, 5, [1, 2, 0, 0, 0];
    M31D2, CM31D2, "(2^31-1)^2", 2147483647, 2, [1, 0];
    P62D2, CP62D2, "p62^2", 4611686018427387847, 2, [2, 1];
    P62D4, CP62D4, "p62^4", 4611686018427387847, 4, [2, 1, 0, 0];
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
    /// GF2_CCX1_CPUS pinned set; gf2 defaults, references at one and set size.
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
    /// Dense reduced echelon form, charged for both returned components.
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
    /// Describes the output used by reference eligibility checks.
    pub fn output_contract(self) -> &'static str {
        match self {
            Self::Gemm => "C = A B, dense row-major",
            Self::Ple => "rank and P,L,E: A = P L E; P destination-to-source; L unit lower-trapezoidal; E echelon with increasing pivots",
            Self::Rref => "canonical R from (X,R) = A.rref(), X A = R",
            Self::Inv => "A inverse, dense row-major",
            Self::Solve => "x solving A x = b",
            Self::Charpoly | Self::Minpoly => "monic polynomial coefficients, constant first",
            Self::SparseMatvec => "y = A b",
            Self::SparseMatmat => "C = A B, dense row-major",
            Self::SparseMatmul | Self::SparseRref => "canonical CSR, sorted unique columns and nonzero values",
        }
    }

    fn name(self) -> &'static str {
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

/// Enumerates the frozen workloads, once each, independent of CLI filters.
pub fn cells() -> Vec<Cell> {
    use Operation::*;
    use Regime::*;
    // The shape of sparse-matmat's right operand is fixed at 16 columns.
    let workloads = [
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
    ];
    Field::ALL
        .iter()
        .flat_map(|&field| {
            workloads.map(|(operation, rows, cols, regime)| Cell {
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
    cells().into_iter().find(|cell| cell.id() == id)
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
            Self::CoreSet => "Pinned set from GF2_CCX1_CPUS (ccx1-bench-flock.sh default); gf2 uses its default workers for that set; references run at one worker and at the set size.",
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
