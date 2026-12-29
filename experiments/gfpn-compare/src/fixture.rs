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
    matrix_values, read_compressed_rows, read_data, write_data, CompressedRows, CoordinateOrder,
    Data, Manifest, Storage,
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
                Data::Vector(matrix_values(&a).copied().collect())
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

pub(crate) fn load<F: FieldIdentity>(
    cell: Cell,
    dir: &Path,
    order: CoordinateOrder,
    witness: &F,
) -> Result<Vec<Data<F>>> {
    let manifest = read_manifest(cell, dir)?;
    cell.inputs()
        .iter()
        .zip(&manifest.operands)
        .map(|(spec, record)| {
            read_data(dir, record, spec.kind == InputKind::Vector, order, witness)
        })
        .collect()
}

pub(crate) fn load_forward<F: FieldIdentity>(
    cell: Cell,
    dir: &Path,
    order: CoordinateOrder,
    witness: &F,
) -> Result<(CompressedRows<F>, Data<F>)> {
    let manifest = read_manifest(cell, dir)?;
    let [a, b] = manifest.operands.as_slice() else {
        return Err("expected two forward sparse operands".into());
    };
    Ok((
        read_compressed_rows(dir, a, order, witness)?,
        read_data(
            dir,
            b,
            cell.operation == crate::Operation::SparseMatvec,
            order,
            witness,
        )?,
    ))
}

fn read_manifest(cell: Cell, dir: &Path) -> Result<Manifest> {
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
    for (i, (spec, record)) in specs.iter().zip(&manifest.operands).enumerate() {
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
    }
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::{off_grid_cells, OFF_GRID_BYTES};
    use crate::Field;
    use gf2_core::gfp::Fp;
    use gf2_core::gfpn::{ConstQuotient, ConstQuotientConfig};

    #[test]
    fn binary_working_fields_use_the_library_selection_and_all_workloads() -> Result<()> {
        if OFF_GRID_BYTES != include_bytes!("../offgrid.json") {
            return Ok(());
        }
        for degree in [16, 128] {
            let field = Field::OFF_GRID
                .iter()
                .copied()
                .find(|field| field.spec().p == 2 && field.spec().degree == degree)
                .unwrap_or_else(|| panic!("missing GF(2^{degree})"));
            assert_eq!(
                field.spec().modulus,
                gf2_core::field::select_modulus_for_prime(2, degree)?
            );
            assert_eq!(
                off_grid_cells()
                    .iter()
                    .filter(|cell| cell.field == field)
                    .count(),
                crate::cells()
                    .iter()
                    .filter(|cell| cell.field == Field::ALL[0])
                    .count()
                    + crate::grid::OFF_GRID_EXTRA_WORKLOADS.len()
            );
        }
        Ok(())
    }

    fn compare_fixtures<
        const D: usize,
        C: ConstQuotientConfig<D, BaseField = Fp<P>>,
        const P: u64,
    >(
        field: Field,
    ) -> Result<()> {
        assert_eq!(
            field.spec().modulus,
            C::MODULUS
                .into_iter()
                .map(|c| c.value())
                .chain([1])
                .collect::<Vec<_>>()
        );
        let scratch = tempfile::tempdir()?;
        let legacy = scratch.path().join("legacy");
        let configured = scratch.path().join("configured");
        for mut cell in off_grid_cells()
            .into_iter()
            .filter(|cell| cell.field == field)
        {
            cell.cols = if cell.cols > cell.rows { 16 } else { 8 };
            cell.rows = 8;
            cell.regime = match cell.regime {
                Regime::Rank(_) => Regime::Rank(4),
                Regime::RowWeight(weight) => Regime::RowWeight(weight.min(cell.cols)),
                regime => regime,
            };
            let manifest = WriteFixture { cell, dir: &legacy }.run::<ConstQuotient<D, C>>()?;
            write_fixture(cell, &configured)?;
            for name in manifest
                .operands
                .iter()
                .flat_map(|operand| &operand.files)
                .map(|file| file.name.as_str())
                .chain(["fixture.json"])
            {
                assert_eq!(
                    fs::read(legacy.join(name))?,
                    fs::read(configured.join(name))?,
                    "{} {name}",
                    cell.id()
                );
            }
        }
        Ok(())
    }

    #[test]
    fn working_configuration_preserves_the_compiled_presentations_and_fixtures() -> Result<()> {
        if OFF_GRID_BYTES != include_bytes!("../offgrid.json") {
            return Ok(());
        }
        let [a, b, c, d, e, ..] = Field::OFF_GRID else {
            panic!("missing an odd-characteristic working field");
        };
        assert_eq!(
            [a, b, c, d, e].map(|field| field.spec().name),
            ["65521^2", "4294967291^2", "251^3", "7^8", "31^6"]
        );
        for field in [a, b, c, d, e] {
            let encoded = serde_json::to_value(field)?;
            assert_eq!(encoded, serde_json::json!(field.spec().name));
            assert_eq!(*field, serde_json::from_value::<Field>(encoded)?);
        }
        assert!(e.has_tower());

        macro_rules! legacy {
            ($field:expr, $p:literal, $d:literal, [$($c:literal),+]) => {{
                struct Legacy;
                impl ConstQuotientConfig<$d> for Legacy {
                    type BaseField = Fp<$p>;
                    const MODULUS: [Fp<$p>; $d] = [$(Fp::new($c)),+];
                }
                compare_fixtures::<$d, Legacy, $p>(*$field)?;
            }};
        }
        legacy!(a, 65521, 2, [17, 0]);
        legacy!(b, 4294967291, 2, [1, 0]);
        legacy!(c, 251, 3, [4, 1, 0]);
        legacy!(d, 7, 8, [3, 1, 0, 0, 0, 0, 0, 0]);
        legacy!(e, 31, 6, [28, 0, 0, 0, 0, 0]);
        Ok(())
    }
}
