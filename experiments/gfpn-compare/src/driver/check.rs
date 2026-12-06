use std::fs;
use std::path::Path;

use gf2_core::field::matrix::gemm;
use gf2_core::field::{ConstField, FieldIdentity, Permutation};

use crate::grid::{dispatch, FieldTask};
use crate::protocol::{read_payload_words, CoordinateOrder, Payload, Storage};
use crate::{Cell, Operation, Result};

pub(super) enum Problem {
    Mismatch(String),
    Invalid(String),
}

fn rank(dir: &Path) -> Result<usize> {
    Ok(fs::read_to_string(dir.join("rank.txt"))?.trim().parse()?)
}

pub(super) fn equal(
    cell: Cell,
    expected: &Path,
    actual: &Path,
) -> std::result::Result<(), Problem> {
    let payload = Payload::for_cell(cell, expected).map_err(|e| Problem::Invalid(e.to_string()))?;
    for (file_index, file) in payload.files().iter().enumerate() {
        let left = fs::read(expected.join(file)).map_err(|e| Problem::Invalid(e.to_string()))?;
        let right = fs::read(actual.join(file)).map_err(|e| Problem::Invalid(e.to_string()))?;
        if let Some(byte) = left.iter().zip(&right).position(|(a, b)| a != b) {
            let word = byte / 8;
            if payload.storage == Storage::Csr && file_index < 2 {
                return Err(Problem::Mismatch(format!("{file} index {word}")));
            }
            let degree = cell.field.spec().degree;
            return Err(Problem::Mismatch(format!(
                "{file} word {word}, element {}, coefficient {}",
                word / degree,
                word % degree
            )));
        }
        if left.len() != right.len() {
            return Err(Problem::Mismatch(format!(
                "{file} length at byte {}",
                left.len().min(right.len())
            )));
        }
    }
    Ok(())
}

struct Validate<'a> {
    cell: Cell,
    fixture: &'a Path,
    out: &'a Path,
    expected: Option<&'a Path>,
}
impl FieldTask for Validate<'_> {
    type Output = ();
    fn run<F: ConstField + FieldIdentity>(self) -> Result<()> {
        if self.cell.operation != Operation::Ple {
            let payload = Payload::for_cell(self.cell, self.out)?;
            let data = payload.read::<F>(self.out, false)?;
            if matches!(
                self.cell.operation,
                Operation::Charpoly | Operation::Minpoly
            ) && !data.dense().get(payload.rows - 1, 0).is_one()
            {
                return Err("polynomial is not monic".into());
            }
            return Ok(());
        }
        let rank = rank(self.out)?;
        if rank > self.cell.rows.min(self.cell.cols) {
            return Err("rank out of bounds".into());
        }
        if let Some(expected) = self.expected {
            if self::rank(expected)? != rank {
                return Err("rank differs from gf2".into());
            }
        }
        let indices = read_payload_words(self.out, "P.bin")?;
        let mut seen = vec![false; self.cell.rows];
        for &index in &indices {
            let index = usize::try_from(index)?;
            if index >= seen.len() || seen[index] {
                return Err("P is not a permutation".into());
            }
            seen[index] = true;
        }
        if indices.len() != seen.len() {
            return Err("P length".into());
        }
        let l = Payload::dense("L", self.cell.rows, rank).read::<F>(self.out, false)?;
        let e = Payload::dense("E", rank, self.cell.cols).read::<F>(self.out, false)?;
        let (l, e) = (l.dense(), e.dense());
        for i in 0..self.cell.rows {
            if i < rank && !l.get(i, i).is_one() {
                return Err(format!("L diagonal at {i} is not one").into());
            }
            for j in i + 1..rank {
                if !l.get(i, j).is_zero() {
                    return Err(format!("L above diagonal at ({i},{j})").into());
                }
            }
        }
        let mut previous = None;
        for i in 0..rank {
            let pivot = (0..self.cell.cols)
                .find(|&j| !e.get(i, j).is_zero())
                .ok_or("E zero row inside rank")?;
            if previous.is_some_and(|p| p >= pivot) {
                return Err(format!("E pivot order at row {i}").into());
            }
            previous = Some(pivot);
        }
        let inputs =
            crate::fixture::load(self.cell, self.fixture, CoordinateOrder::Power, &F::zero())?;
        let p = Permutation::from_indices(indices.into_iter().map(|i| i as usize).collect());
        let reconstructed = p.apply(&gemm(l, e));
        if reconstructed != *inputs[0].dense() {
            return Err("P L E does not reconstruct A".into());
        }
        Ok(())
    }
}

pub(super) fn validate(
    cell: Cell,
    fixture: &Path,
    out: &Path,
    expected: Option<&Path>,
) -> std::result::Result<(), Problem> {
    if cell.operation != Operation::Ple {
        if let Some(expected) = expected {
            equal(cell, expected, out)?;
        }
    }
    dispatch(
        cell.field,
        Validate {
            cell,
            fixture,
            out,
            expected,
        },
    )
    .map_err(|e| Problem::Invalid(e.to_string()))
}
