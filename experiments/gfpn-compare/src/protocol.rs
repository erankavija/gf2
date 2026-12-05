use std::fs;
use std::io::{BufWriter, Write};
use std::path::Path;

use experiments_common::Sha256Digest;
use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::sparse_matrix::SparseFieldMatrix;
use gf2_core::field::{ConstField, FieldIdentity, FieldVec};
use serde::{Deserialize, Serialize};

use crate::grid::SPARSE_DENSE_COLS;
use crate::{Cell, FieldSpec, Operation, Result};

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
    /// File name relative to the fixture directory.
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
    /// Derived operand seed.
    pub seed: Option<u64>,
    /// Payload files in dense or offsets/cols/vals order.
    pub files: Vec<FileRecord>,
}

/// Library-neutral fixture metadata; shapes never enter binary payloads.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    /// Stable workload identifier, without a budget.
    pub cell: String,
    /// Characteristic and agreed modulus.
    pub field: FieldSpec,
    /// Sampling root for fixture reproduction.
    pub master_seed: u64,
    /// Ordered input operands.
    pub operands: Vec<OperandRecord>,
}

impl Manifest {
    pub(crate) fn new(cell: Cell) -> Self {
        Self {
            cell: cell.id(),
            field: cell.field.spec(),
            master_seed: gf2_core::bench_seed::MASTER_SEED,
            operands: Vec::new(),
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

pub(crate) struct Payload {
    pub(crate) name: String,
    pub(crate) rows: usize,
    pub(crate) cols: usize,
    pub(crate) storage: Storage,
}

impl Payload {
    pub(crate) fn dense(name: &str, rows: usize, cols: usize) -> Self {
        Self {
            name: name.into(),
            rows,
            cols,
            storage: Storage::Dense,
        }
    }

    pub(crate) fn for_cell(cell: Cell, dir: &Path) -> Result<Self> {
        let (name, rows, cols, storage) = match cell.operation {
            Operation::Gemm => ("C", cell.rows, cell.cols, Storage::Dense),
            Operation::Inv => ("inverse", cell.rows, cell.cols, Storage::Dense),
            Operation::Solve => ("x", cell.cols, 1, Storage::Dense),
            Operation::SparseMatvec => ("y", cell.rows, 1, Storage::Dense),
            Operation::SparseMatmat => ("C", cell.rows, SPARSE_DENSE_COLS, Storage::Dense),
            Operation::SparseMatmul => ("C", cell.rows, cell.cols, Storage::Csr),
            Operation::Rref => ("R", cell.rows, cell.cols, Storage::Dense),
            Operation::SparseRref => ("R", cell.rows, cell.cols, Storage::Csr),
            Operation::Charpoly => ("coefficients", cell.rows + 1, 1, Storage::Dense),
            Operation::Minpoly => {
                let bytes = fs::metadata(dir.join("coefficients.bin"))?.len();
                let width = (cell.field.spec().degree * 8) as u64;
                if !bytes.is_multiple_of(width) {
                    return Err("truncated field element".into());
                }
                let rows = usize::try_from(bytes / width)?;
                if rows == 0 || rows > cell.rows + 1 {
                    return Err("minimal polynomial degree out of bounds".into());
                }
                ("coefficients", rows, 1, Storage::Dense)
            }
            Operation::Ple => return Err("PLE has separate rank and factor payloads".into()),
        };
        Ok(Self {
            name: name.into(),
            rows,
            cols,
            storage,
        })
    }

    pub(crate) fn files(&self) -> Vec<String> {
        match self.storage {
            Storage::Dense | Storage::Indices => vec![format!("{}.bin", self.name)],
            Storage::Csr => ["offsets", "cols", "vals"]
                .map(|suffix| format!("{}.{suffix}.bin", self.name))
                .into(),
        }
    }

    pub(crate) fn read<F: ConstField + FieldIdentity>(
        &self,
        dir: &Path,
        vector: bool,
    ) -> Result<Data<F>> {
        let files = self.files();
        read_data_with(
            self.rows,
            self.cols,
            self.storage,
            None,
            vector,
            CoordinateOrder::Power,
            |i| read_payload_words(dir, &files[i]),
        )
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

pub(crate) fn write_words(
    dir: &Path,
    name: &str,
    words: impl IntoIterator<Item = u64>,
) -> Result<()> {
    let mut out = BufWriter::new(fs::File::create(dir.join(name))?);
    for word in words {
        out.write_all(&word.to_le_bytes())?;
    }
    out.flush()?;
    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) enum CoordinateOrder {
    Power,
    Tower,
}

impl CoordinateOrder {
    // The tower groups even and odd powers since y = z² and x = z.
    const TOWER_TO_POWER: [usize; 6] = [0, 2, 4, 1, 3, 5];

    fn import<F: FieldIdentity>(self, witness: &F, words: &[u64]) -> Result<F> {
        Ok(match self {
            Self::Power => witness.from_prime_coords(words)?,
            Self::Tower => witness.from_prime_coords(&Self::TOWER_TO_POWER.map(|i| words[i]))?,
        })
    }

    fn export(self, native: &[u64], words: &mut Vec<u64>) {
        match self {
            Self::Power => words.extend_from_slice(native),
            Self::Tower => {
                let mut power = [0; 6];
                for (i, &coord) in Self::TOWER_TO_POWER.iter().zip(native) {
                    power[*i] = coord;
                }
                words.extend(power);
            }
        }
    }
}

fn coordinates<F: FieldIdentity>(
    values: impl IntoIterator<Item = F>,
    order: CoordinateOrder,
) -> Vec<u64> {
    let mut words = Vec::new();
    let mut buffer = Vec::new();
    for value in values {
        value.write_prime_coords(&mut buffer);
        order.export(&buffer, &mut words);
    }
    words
}

pub(crate) fn matrix_values<F: ConstField>(a: &FieldMatrix<F>) -> impl Iterator<Item = F> + '_ {
    (0..a.rows()).flat_map(move |i| (0..a.cols()).map(move |j| a.get(i, j)))
}

pub(crate) fn write_payload<F: ConstField + FieldIdentity>(
    dir: &Path,
    name: &str,
    data: &Data<F>,
    order: CoordinateOrder,
) -> Result<Payload> {
    let (rows, cols, storage) = match data {
        Data::Dense(a) => {
            write_words(
                dir,
                &format!("{name}.bin"),
                coordinates(matrix_values(a), order),
            )?;
            (a.rows(), a.cols(), Storage::Dense)
        }
        Data::Vector(a) => {
            write_words(
                dir,
                &format!("{name}.bin"),
                coordinates(a.iter().copied(), order),
            )?;
            (a.len(), 1, Storage::Dense)
        }
        Data::Sparse(a) => {
            let (offsets, cols, vals) = a.as_raw_parts();
            write_words(
                dir,
                &format!("{name}.offsets.bin"),
                offsets.iter().map(|&i| i as u64),
            )?;
            write_words(
                dir,
                &format!("{name}.cols.bin"),
                cols.iter().map(|&i| i as u64),
            )?;
            write_words(
                dir,
                &format!("{name}.vals.bin"),
                coordinates(vals.iter().copied(), order),
            )?;
            (a.rows(), a.cols(), Storage::Csr)
        }
    };
    Ok(Payload {
        name: name.into(),
        rows,
        cols,
        storage,
    })
}

pub(crate) fn write_data<F: ConstField + FieldIdentity>(
    dir: &Path,
    name: &str,
    data: &Data<F>,
    seed: Option<u64>,
) -> Result<OperandRecord> {
    let payload = write_payload(dir, name, data, CoordinateOrder::Power)?;
    let files = payload
        .files()
        .into_iter()
        .map(|name| {
            let sha256 = Sha256Digest::of_file(&dir.join(&name))?;
            Ok(FileRecord { name, sha256 })
        })
        .collect::<Result<_>>()?;
    Ok(OperandRecord {
        name: payload.name,
        rows: payload.rows,
        cols: payload.cols,
        storage: payload.storage,
        nnz: match data {
            Data::Sparse(a) => Some(a.nnz()),
            _ => None,
        },
        seed,
        files,
    })
}

pub(crate) fn write_permutation(dir: &Path, indices: &[usize]) -> Result<()> {
    write_words(dir, "P.bin", indices.iter().map(|&i| i as u64))
}

fn decode_words(bytes: &[u8]) -> Result<Vec<u64>> {
    if !bytes.len().is_multiple_of(8) {
        return Err("truncated u64".into());
    }
    Ok(bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|&chunk| u64::from_le_bytes(chunk))
        .collect())
}

pub(crate) fn read_payload_words(dir: &Path, name: &str) -> Result<Vec<u64>> {
    decode_words(&fs::read(dir.join(name))?)
}

fn read_words(dir: &Path, record: &FileRecord) -> Result<Vec<u64>> {
    let bytes = fs::read(dir.join(&record.name))?;
    if Sha256Digest::of(&bytes) != record.sha256 {
        return Err(format!("SHA-256 mismatch: {}", record.name).into());
    }
    decode_words(&bytes)
}

fn elements<F: ConstField + FieldIdentity>(
    words: &[u64],
    order: CoordinateOrder,
) -> Result<Vec<F>> {
    let witness = F::zero();
    let degree = witness.field_id().degree();
    if !words.len().is_multiple_of(degree) {
        return Err("truncated field element".into());
    }
    words
        .chunks_exact(degree)
        .map(|coords| order.import(&witness, coords))
        .collect()
}

pub(crate) fn read_data<F: ConstField + FieldIdentity>(
    dir: &Path,
    record: &OperandRecord,
    vector: bool,
    order: CoordinateOrder,
) -> Result<Data<F>> {
    let count = match record.storage {
        Storage::Dense => 1,
        Storage::Csr => 3,
        Storage::Indices => return Err("expected field elements".into()),
    };
    if record.files.len() != count || (record.storage == Storage::Csr && record.nnz.is_none()) {
        return Err("operand files/nnz mismatch".into());
    }
    read_data_with(
        record.rows,
        record.cols,
        record.storage,
        record.nnz,
        vector,
        order,
        |i| read_words(dir, &record.files[i]),
    )
}

fn read_data_with<F: ConstField + FieldIdentity>(
    rows: usize,
    columns: usize,
    storage: Storage,
    nnz: Option<usize>,
    vector: bool,
    order: CoordinateOrder,
    mut read: impl FnMut(usize) -> Result<Vec<u64>>,
) -> Result<Data<F>> {
    if storage == Storage::Dense {
        let vals = elements::<F>(&read(0)?, order)?;
        if vals.len() != rows * columns {
            return Err("dense shape mismatch".into());
        }
        if vector {
            return Ok(Data::Vector(vals.into_iter().collect()));
        }
        let mut a = FieldMatrix::zeros(rows, columns);
        for (i, value) in vals.into_iter().enumerate() {
            a.set(i / columns, i % columns, value);
        }
        return Ok(Data::Dense(a));
    }
    if storage != Storage::Csr {
        return Err("sparse operand needs offsets/cols/vals files".into());
    }
    let offsets = read(0)?;
    let cols = read(1)?;
    let vals = elements::<F>(&read(2)?, order)?;
    if offsets.len() != rows + 1
        || offsets.first() != Some(&0)
        || offsets.last() != Some(&(vals.len() as u64))
        || cols.len() != vals.len()
        || nnz.is_some_and(|nnz| nnz != vals.len())
        || offsets.windows(2).any(|w| w[0] > w[1])
    {
        return Err("CSR shape/offset/nnz mismatch".into());
    }
    let mut triplets = Vec::with_capacity(vals.len());
    for row in 0..rows {
        let range = offsets[row] as usize..offsets[row + 1] as usize;
        let row_cols = &cols[range.clone()];
        if row_cols.windows(2).any(|w| w[0] >= w[1])
            || row_cols.iter().any(|&c| c >= columns as u64)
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
        rows, columns, triplets,
    )))
}
