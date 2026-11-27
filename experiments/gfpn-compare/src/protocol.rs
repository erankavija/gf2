use std::fs;
use std::io::{BufWriter, Write};
use std::path::Path;

use experiments_common::Sha256Digest;
use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::sparse_matrix::SparseFieldMatrix;
use gf2_core::field::{ConstField, FieldIdentity, FieldVec};
use serde::{Deserialize, Serialize};

use crate::{Cell, FieldSpec, Result};

/// Storage of an operand in canonical files.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Storage {
    /// Row-major field elements (vectors and polynomials have one column).
    Dense,
    /// CSR offsets, sorted unique columns and nonzero field values.
    Csr,
    /// A row-permutation vector, one little-endian u64 per row.
    Indices,
}

/// One headerless file and its content digest.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileRecord {
    /// File name relative to the fixture or output directory.
    pub name: String,
    /// SHA-256 of the exact file bytes.
    pub sha256: Sha256Digest,
}

/// Shape, seed and storage metadata for one operand.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OperandRecord {
    /// Mathematical operand name, also the file-name prefix.
    pub name: String,
    /// Logical rows (element count for a vector or polynomial).
    pub rows: usize,
    /// Logical columns (one for a vector or polynomial).
    pub cols: usize,
    /// Encoding of the files.
    pub storage: Storage,
    /// CSR value count; absent for dense operands and permutations.
    pub nnz: Option<usize>,
    /// Derived operand seed; absent for outputs.
    pub seed: Option<u64>,
    /// Payload files in dense or offsets/cols/vals order.
    pub files: Vec<FileRecord>,
}

/// Library-neutral input or output metadata; shapes never enter binary payloads.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    /// Stable workload identifier, without a budget.
    pub cell: String,
    /// Characteristic and agreed modulus.
    pub field: FieldSpec,
    /// Sampling root for fixture reproduction.
    pub master_seed: u64,
    /// Ordered operands or outputs.
    pub operands: Vec<OperandRecord>,
    /// Factorisation rank, present only for PLE outputs (also in rank.txt).
    pub rank: Option<usize>,
}

impl Manifest {
    pub(crate) fn new(cell: Cell) -> Self {
        Self {
            cell: cell.id(),
            field: cell.field.spec(),
            master_seed: gf2_core::bench_seed::MASTER_SEED,
            operands: Vec::new(),
            rank: None,
        }
    }

    /// Reads metadata, reporting IO or JSON errors.
    pub fn read(path: &Path) -> Result<Self> {
        Ok(serde_json::from_reader(fs::File::open(path)?)?)
    }

    pub(crate) fn write(&self, path: &Path) -> Result<()> {
        let mut file = BufWriter::new(fs::File::create(path)?);
        serde_json::to_writer_pretty(&mut file, self)?;
        writeln!(file)?;
        file.flush()?;
        Ok(())
    }
}

pub(crate) enum Data<F: ConstField + FieldIdentity> {
    Dense(FieldMatrix<F>),
    Vector(FieldVec<F>),
    Sparse(SparseFieldMatrix<F>),
}

impl<F: ConstField + FieldIdentity> Data<F> {
    pub(crate) fn dense(&self) -> &FieldMatrix<F> {
        match self {
            Self::Dense(a) => a,
            _ => unreachable!("validated dense operand"),
        }
    }
    pub(crate) fn vector(&self) -> &FieldVec<F> {
        match self {
            Self::Vector(a) => a,
            _ => unreachable!("validated vector operand"),
        }
    }
    pub(crate) fn sparse(&self) -> &SparseFieldMatrix<F> {
        match self {
            Self::Sparse(a) => a,
            _ => unreachable!("validated sparse operand"),
        }
    }
}

fn write_words(
    dir: &Path,
    name: String,
    words: impl IntoIterator<Item = u64>,
) -> Result<FileRecord> {
    let path = dir.join(&name);
    let mut out = BufWriter::new(fs::File::create(&path)?);
    for word in words {
        out.write_all(&word.to_le_bytes())?;
    }
    out.flush()?;
    Ok(FileRecord {
        name,
        sha256: Sha256Digest::of_file(&path)?,
    })
}

fn coordinates<F: FieldIdentity>(values: impl IntoIterator<Item = F>) -> Vec<u64> {
    let mut words = Vec::new();
    let mut buffer = Vec::new();
    for value in values {
        value.write_prime_coords(&mut buffer);
        words.extend_from_slice(&buffer);
    }
    words
}

pub(crate) fn matrix_values<F: ConstField>(a: &FieldMatrix<F>) -> impl Iterator<Item = F> + '_ {
    (0..a.rows()).flat_map(move |i| (0..a.cols()).map(move |j| a.get(i, j)))
}

pub(crate) fn write_data<F: ConstField + FieldIdentity>(
    dir: &Path,
    name: &str,
    data: &Data<F>,
    seed: Option<u64>,
) -> Result<OperandRecord> {
    let (rows, cols, nnz, files, storage) = match data {
        Data::Dense(a) => (
            a.rows(),
            a.cols(),
            None,
            vec![write_words(
                dir,
                format!("{name}.bin"),
                coordinates(matrix_values(a)),
            )?],
            Storage::Dense,
        ),
        Data::Vector(a) => (
            a.len(),
            1,
            None,
            vec![write_words(
                dir,
                format!("{name}.bin"),
                coordinates(a.iter().copied()),
            )?],
            Storage::Dense,
        ),
        Data::Sparse(a) => {
            let (offsets, cols, vals) = a.as_raw_parts();
            (
                a.rows(),
                a.cols(),
                Some(a.nnz()),
                vec![
                    write_words(
                        dir,
                        format!("{name}.offsets.bin"),
                        offsets.iter().map(|&i| i as u64),
                    )?,
                    write_words(
                        dir,
                        format!("{name}.cols.bin"),
                        cols.iter().map(|&i| i as u64),
                    )?,
                    write_words(
                        dir,
                        format!("{name}.vals.bin"),
                        coordinates(vals.iter().copied()),
                    )?,
                ],
                Storage::Csr,
            )
        }
    };
    Ok(OperandRecord {
        name: name.into(),
        rows,
        cols,
        storage,
        nnz,
        seed,
        files,
    })
}

pub(crate) fn write_permutation(dir: &Path, indices: &[usize]) -> Result<OperandRecord> {
    Ok(OperandRecord {
        name: "P".into(),
        rows: indices.len(),
        cols: 1,
        storage: Storage::Indices,
        nnz: None,
        seed: None,
        files: vec![write_words(
            dir,
            "P.bin".into(),
            indices.iter().map(|&i| i as u64),
        )?],
    })
}

fn read_words(dir: &Path, record: &FileRecord) -> Result<Vec<u64>> {
    let bytes = fs::read(dir.join(&record.name))?;
    if Sha256Digest::of(&bytes) != record.sha256 {
        return Err(format!("SHA-256 mismatch: {}", record.name).into());
    }
    if !bytes.len().is_multiple_of(8) {
        return Err(format!("truncated u64: {}", record.name).into());
    }
    Ok(bytes
        .chunks_exact(8)
        .map(|chunk| u64::from_le_bytes(chunk.try_into().unwrap()))
        .collect())
}

fn elements<F: ConstField + FieldIdentity>(words: &[u64]) -> Result<Vec<F>> {
    let witness = F::zero();
    let degree = witness.field_id().degree();
    if !words.len().is_multiple_of(degree) {
        return Err("truncated field element".into());
    }
    words
        .chunks_exact(degree)
        .map(|coords| Ok(witness.from_prime_coords(coords)?))
        .collect()
}

pub(crate) fn read_data<F: ConstField + FieldIdentity>(
    dir: &Path,
    record: &OperandRecord,
    vector: bool,
) -> Result<Data<F>> {
    if record.storage == Storage::Dense {
        if record.files.len() != 1 {
            return Err("dense operand needs one file".into());
        }
        let vals = elements::<F>(&read_words(dir, &record.files[0])?)?;
        if vals.len() != record.rows * record.cols {
            return Err("dense shape mismatch".into());
        }
        if vector {
            return Ok(Data::Vector(vals.into_iter().collect()));
        }
        let mut a = FieldMatrix::zeros(record.rows, record.cols);
        for (i, value) in vals.into_iter().enumerate() {
            a.set(i / record.cols, i % record.cols, value);
        }
        return Ok(Data::Dense(a));
    }
    if record.storage != Storage::Csr || record.files.len() != 3 {
        return Err("sparse operand needs offsets/cols/vals files".into());
    }
    let offsets = read_words(dir, &record.files[0])?;
    let cols = read_words(dir, &record.files[1])?;
    let vals = elements::<F>(&read_words(dir, &record.files[2])?)?;
    if offsets.len() != record.rows + 1
        || offsets.first() != Some(&0)
        || offsets.last() != Some(&(vals.len() as u64))
        || cols.len() != vals.len()
        || record.nnz != Some(vals.len())
        || offsets.windows(2).any(|w| w[0] > w[1])
    {
        return Err("CSR shape/offset/nnz mismatch".into());
    }
    let mut triplets = Vec::with_capacity(vals.len());
    for row in 0..record.rows {
        let range = offsets[row] as usize..offsets[row + 1] as usize;
        let row_cols = &cols[range.clone()];
        if row_cols.windows(2).any(|w| w[0] >= w[1])
            || row_cols.iter().any(|&c| c >= record.cols as u64)
        {
            return Err("CSR columns must be sorted, unique and in bounds".into());
        }
        for i in range {
            if vals[i].is_zero() {
                return Err("CSR stores a zero value".into());
            }
            triplets.push((row, cols[i] as usize, vals[i]));
        }
    }
    Ok(Data::Sparse(SparseFieldMatrix::from_triplets(
        record.rows,
        record.cols,
        triplets,
    )))
}
