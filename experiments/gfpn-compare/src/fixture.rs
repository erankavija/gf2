use std::fs;
use std::path::Path;

use gf2_core::bench_seed::{
    derive_seed, field_matrix_from_seed, field_matrix_with_rank_from_seed, field_sparse_from_seed,
    MASTER_SEED,
};
use gf2_core::field::matrix::{gemm, FieldMatrix};
use gf2_core::field::{ConstField, FieldIdentity};

use crate::grid::{dispatch, FieldTask, InputKind};
use crate::protocol::{
    matrix_values, read_data, write_data, CoordinateOrder, Data, Manifest, Storage,
};
use crate::{Cell, Regime, Result};

pub(crate) fn operand_seed(cell: Cell, index: usize) -> u64 {
    derive_seed(MASTER_SEED, &cell.id(), index as u64, 0, 0)
}

// Repeated companion blocks of f(x) = x^8 + x + 1; a cyclic block has
// minimal polynomial f even when f itself is reducible or inseparable.
fn degree8_matrix<F: ConstField + FieldIdentity>(n: usize, seed: u64) -> FieldMatrix<F> {
    let mut diagonal = FieldMatrix::<F>::zeros(n, n);
    for base in (0..n).step_by(8) {
        for j in 0..7 {
            diagonal.set(base + j + 1, base + j, F::one());
        }
        diagonal.set(base, base + 7, -F::one());
        diagonal.set(base + 1, base + 7, -F::one());
    }
    let s = field_matrix_with_rank_from_seed(&F::zero(), n, n, n, seed);
    gemm(
        &gemm(&s, &diagonal),
        &s.inv().expect("rank generator is invertible"),
    )
}

pub(crate) fn generate<F: ConstField + FieldIdentity>(cell: Cell) -> Result<Vec<Data<F>>> {
    cell.validate()?;
    cell.inputs()
        .iter()
        .enumerate()
        .map(|(i, spec)| {
            let seed = operand_seed(cell, i);
            if spec.kind == InputKind::Csr {
                let Regime::RowWeight(w) = cell.regime else {
                    unreachable!()
                };
                return Ok(Data::Sparse(field_sparse_from_seed(
                    &F::zero(),
                    spec.rows,
                    spec.cols,
                    w,
                    seed,
                )));
            }
            let a = if i == 0 {
                match cell.regime {
                    Regime::FullRank => field_matrix_with_rank_from_seed(
                        &F::zero(),
                        spec.rows,
                        spec.cols,
                        spec.rows.min(spec.cols),
                        seed,
                    ),
                    Regime::Rank(r) => {
                        field_matrix_with_rank_from_seed(&F::zero(), spec.rows, spec.cols, r, seed)
                    }
                    Regime::Degree8 => degree8_matrix(spec.rows, seed),
                    _ => field_matrix_from_seed(&F::zero(), spec.rows, spec.cols, seed),
                }
            } else {
                field_matrix_from_seed(&F::zero(), spec.rows, spec.cols, seed)
            };
            Ok(if spec.kind == InputKind::Vector {
                Data::Vector(matrix_values(&a).collect())
            } else {
                Data::Dense(a)
            })
        })
        .collect()
}

struct WriteFixture<'a> {
    cell: Cell,
    dir: &'a Path,
}
impl FieldTask for WriteFixture<'_> {
    type Output = Manifest;
    fn run<F: ConstField + FieldIdentity>(self) -> Result<Manifest> {
        let inputs = generate::<F>(self.cell)?;
        fs::create_dir_all(self.dir)?;
        let mut manifest = Manifest::new(self.cell);
        for (i, (spec, input)) in self.cell.inputs().iter().zip(&inputs).enumerate() {
            manifest.operands.push(write_data(
                self.dir,
                spec.name,
                input,
                Some(operand_seed(self.cell, i)),
            )?);
        }
        manifest.write(&self.dir.join("fixture.json"))?;
        Ok(manifest)
    }
}

/// Generates one cell from MASTER_SEED and its stable identifier, certifying
/// the modulus first. Writes headerless payloads and fixture.json into `dir`.
/// Existing files with the same names are replaced. Costs the operand sampling
/// plus rank-generation products; degree-8 construction includes an inverse
/// and two products, outside every timed region.
///
/// # Errors
/// Returns invalid-cell, certification or filesystem errors.
///
/// # Panics
/// May panic if allocation fails or the library's rank generator violates its contract.
pub fn write_fixture(cell: Cell, dir: &Path) -> Result<Manifest> {
    dispatch(cell.field, WriteFixture { cell, dir })
}

pub(crate) fn load<F: ConstField + FieldIdentity>(
    cell: Cell,
    dir: &Path,
    order: CoordinateOrder,
) -> Result<Vec<Data<F>>> {
    cell.validate()?;
    let manifest = Manifest::read(&dir.join("fixture.json"))?;
    let specs = cell.inputs();
    if manifest.cell != cell.id()
        || manifest.field != cell.field.spec()
        || manifest.master_seed != MASTER_SEED
        || manifest.operands.len() != specs.len()
    {
        return Err("fixture cell, field, master seed or operand count mismatch".into());
    }
    specs
        .iter()
        .zip(&manifest.operands)
        .enumerate()
        .map(|(i, (spec, record))| {
            let expected_storage = if spec.kind == InputKind::Csr {
                Storage::Csr
            } else {
                Storage::Dense
            };
            let expected_names = if expected_storage == Storage::Csr {
                vec![
                    format!("{}.offsets.bin", spec.name),
                    format!("{}.cols.bin", spec.name),
                    format!("{}.vals.bin", spec.name),
                ]
            } else {
                vec![format!("{}.bin", spec.name)]
            };
            if record.name != spec.name
                || record.rows != spec.rows
                || record.cols != spec.cols
                || record.storage != expected_storage
                || record.seed != Some(operand_seed(cell, i))
                || record
                    .files
                    .iter()
                    .map(|f| &f.name)
                    .ne(expected_names.iter())
            {
                return Err(format!("operand metadata mismatch: {}", spec.name).into());
            }
            read_data(dir, record, spec.kind == InputKind::Vector, order)
        })
        .collect()
}
