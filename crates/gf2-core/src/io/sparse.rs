//! Sparse GF(2) matrix serialization.

use super::{error::*, format::*};
use crate::{SpBitMatrix, SpBitMatrixDual};
use std::io::{Read, Write};

/// The `format` value of [`SpBitMatrix`] metadata.
const COO_FORMAT: &str = "coo";

#[derive(Debug)]
#[cfg_attr(feature = "io", derive(serde::Serialize, serde::Deserialize))]
struct SpBitMatrixMetadata {
    #[serde(rename = "type")]
    type_name: String,
    rows: usize,
    cols: usize,
    nnz: usize,
    format: String,
    version: u32,
}

#[derive(Debug)]
#[cfg_attr(feature = "io", derive(serde::Serialize, serde::Deserialize))]
struct SpBitMatrixDualMetadata {
    #[serde(rename = "type")]
    type_name: String,
    rows: usize,
    cols: usize,
    nnz: usize,
    version: u32,
}

fn checked_u32(value: usize, field: &str) -> Result<u32> {
    u32::try_from(value).map_err(|_| {
        IoError::InvalidData(format!(
            "{} does not fit in the sparse binary format",
            field
        ))
    })
}

fn coo_payload_bytes(nnz: usize) -> Result<u64> {
    (nnz as u64)
        .checked_mul(8)
        .ok_or_else(|| IoError::InvalidData("COO payload length overflows u64".into()))
}

impl SpBitMatrixDualMetadata {
    fn payload_bytes(&self) -> Result<u64> {
        [self.rows, self.nnz, self.cols, self.nnz]
            .into_iter()
            .try_fold(2u64, |words, len| words.checked_add(len as u64))
            .and_then(|words| words.checked_mul(4))
            .ok_or_else(|| IoError::InvalidData("CSR/CSC payload length overflows u64".into()))
    }
}

#[cfg(test)]
thread_local! {
    static ARRAY_BYTE_LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
}

fn check_array_size<T>(count: usize) -> Result<()> {
    let layout = std::alloc::Layout::array::<T>(count).ok();
    #[cfg(test)]
    let layout = layout.filter(|layout| layout.size() <= ARRAY_BYTE_LIMIT.get());
    layout.map(|_| ()).ok_or_else(|| {
        IoError::InvalidData("Sparse index array exceeds addressable storage".into())
    })
}

fn read_indices(reader: &mut impl Read, count: usize) -> Result<Vec<usize>> {
    check_array_size::<usize>(count)?;
    let mut values = Vec::new();
    for _ in 0..count {
        let mut buf = [0; 4];
        reader.read_exact(&mut buf)?;
        values.push(u32::from_le_bytes(buf) as usize);
    }
    Ok(values)
}

fn offset_count(dim: usize) -> Result<usize> {
    dim.checked_add(1)
        .ok_or_else(|| IoError::InvalidData("Sparse offset count overflows usize".into()))
}

fn check_coordinate(row: usize, col: usize, rows: usize, cols: usize) -> Result<()> {
    if row >= rows || col >= cols {
        return Err(IoError::InvalidData(format!(
            "COO coordinate ({row}, {col}) is outside {rows}×{cols}"
        )));
    }
    Ok(())
}

fn write_u32<W: Write>(writer: &mut W, value: usize, field: &str) -> Result<()> {
    writer.write_all(&checked_u32(value, field)?.to_le_bytes())?;
    Ok(())
}

fn validate_compressed_arrays(
    name: &str,
    inner_bound: usize,
    offsets: &[usize],
    indices: &[usize],
) -> Result<()> {
    let nnz = indices.len();
    if offsets.first() != Some(&0) || offsets.last() != Some(&nnz) {
        return Err(IoError::InvalidData(format!(
            "{} offsets must start at zero and end at nnz ({})",
            name, nnz
        )));
    }
    for range in offsets.windows(2) {
        let segment = indices.get(range[0]..range[1]).ok_or_else(|| {
            IoError::InvalidData(format!(
                "{name} offsets must be monotone and bounded by {nnz}"
            ))
        })?;
        if segment.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(IoError::InvalidData(format!(
                "{name} indices must be strictly increasing within each segment"
            )));
        }
        if segment.last().is_some_and(|index| *index >= inner_bound) {
            return Err(IoError::InvalidData(format!(
                "{name} index outside dimension {inner_bound}"
            )));
        }
    }
    Ok(())
}

fn validate_csr_csc_consistency(
    row_offsets: &[usize],
    row_indices: &[usize],
    col_offsets: &[usize],
    col_indices: &[usize],
) -> Result<()> {
    for (row, range) in row_offsets.windows(2).enumerate() {
        for &col in &row_indices[range[0]..range[1]] {
            let column_rows = &col_indices[col_offsets[col]..col_offsets[col + 1]];
            if column_rows.binary_search(&row).is_err() {
                return Err(IoError::InvalidData(format!(
                    "CSR entry ({}, {}) is missing from CSC",
                    row, col
                )));
            }
        }
    }
    Ok(())
}

struct Coo {
    rows: usize,
    cols: usize,
    edges: Vec<(usize, usize)>,
}

fn read_text_coo(reader: &mut impl Read) -> Result<Coo> {
    use std::io::BufRead;
    let mut reader = std::io::BufReader::new(reader);

    let mut first_line = String::new();
    reader.read_line(&mut first_line)?;
    let dims: Vec<&str> = first_line.split_whitespace().collect();
    if dims.len() != 3 {
        return Err(IoError::InvalidData(
            "Text format must start with 'rows cols nnz'".to_string(),
        ));
    }

    let rows: usize = dims[0]
        .parse()
        .map_err(|_| IoError::InvalidData("Invalid row count".to_string()))?;
    let cols: usize = dims[1]
        .parse()
        .map_err(|_| IoError::InvalidData("Invalid column count".to_string()))?;
    let nnz: usize = dims[2]
        .parse()
        .map_err(|_| IoError::InvalidData("Invalid nnz count".to_string()))?;
    check_array_size::<Vec<usize>>(rows)?;
    check_array_size::<(usize, usize)>(nnz)?;

    let mut edges = Vec::new();
    for _ in 0..nnz {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() != 2 {
            return Err(IoError::InvalidData(format!(
                "Expected 'row col' pair, got: {}",
                line
            )));
        }
        let row: usize = parts[0]
            .parse()
            .map_err(|_| IoError::InvalidData("Invalid row in edge".to_string()))?;
        let col: usize = parts[1]
            .parse()
            .map_err(|_| IoError::InvalidData("Invalid col in edge".to_string()))?;
        check_coordinate(row, col, rows, cols)?;
        edges.push((row, col));
    }

    Ok(Coo { rows, cols, edges })
}

impl SpBitMatrix {
    /// Save SpBitMatrix to a file with specified format
    pub fn save_to_file_with_format<P: AsRef<std::path::Path>>(
        &self,
        path: P,
        format: super::SerializationFormat,
    ) -> Result<()> {
        let file = std::fs::File::create(path)?;
        let mut writer = std::io::BufWriter::new(file);
        self.write_to_with_format(&mut writer, format)
    }

    /// Save SpBitMatrix to a file (binary COO format)
    pub fn save_to_file<P: AsRef<std::path::Path>>(&self, path: P) -> Result<()> {
        self.save_to_file_with_format(path, super::SerializationFormat::Binary)
    }

    /// Load SpBitMatrix from a file (binary format)
    pub fn load_from_file<P: AsRef<std::path::Path>>(path: P) -> Result<Self> {
        let file = std::fs::File::open(path)?;
        let mut reader = std::io::BufReader::new(file);
        Self::read_from(&mut reader)
    }

    /// Load SpBitMatrix from a file with specified format
    pub fn load_from_file_with_format<P: AsRef<std::path::Path>>(
        path: P,
        format: super::SerializationFormat,
    ) -> Result<Self> {
        let file = std::fs::File::open(path)?;
        let mut reader = std::io::BufReader::new(file);
        Self::read_from_with_format(&mut reader, format)
    }

    /// Write SpBitMatrix to a writer with specified format
    pub fn write_to_with_format<W: Write>(
        &self,
        writer: &mut W,
        format: super::SerializationFormat,
    ) -> Result<()> {
        match format {
            super::SerializationFormat::Binary => self.write_binary(writer),
            super::SerializationFormat::Text => self.write_text(writer),
            super::SerializationFormat::Hex => Err(IoError::InvalidData(
                "Hex format not supported for sparse matrices".to_string(),
            )),
        }
    }

    /// Write SpBitMatrix to a writer (binary COO format)
    pub fn write_to<W: Write>(&self, writer: &mut W) -> Result<()> {
        self.write_binary(writer)
    }

    fn write_binary<W: Write>(&self, writer: &mut W) -> Result<()> {
        let metadata = SpBitMatrixMetadata {
            type_name: TypeTag::SpBitMatrix.metadata_name().to_string(),
            rows: self.rows(),
            cols: self.cols(),
            nnz: self.nnz(),
            format: COO_FORMAT.to_string(),
            version: METADATA_VERSION,
        };

        let metadata_json = serde_json::to_vec(&metadata)
            .map_err(|e| IoError::InvalidData(format!("Failed to serialize metadata: {}", e)))?;

        let header = Header::new(
            TypeTag::SpBitMatrix,
            checked_u32(metadata_json.len(), "metadata length")?,
            coo_payload_bytes(self.nnz())?,
        );
        header.write_to(writer)?;

        writer.write_all(&metadata_json)?;

        for row in 0..self.rows() {
            for col in self.row_iter(row) {
                write_u32(writer, row, "COO row index")?;
                write_u32(writer, col, "COO column index")?;
            }
        }

        Ok(())
    }

    fn write_text<W: Write>(&self, writer: &mut W) -> Result<()> {
        writeln!(writer, "{} {} {}", self.rows(), self.cols(), self.nnz())?;

        for row in 0..self.rows() {
            for col in self.row_iter(row) {
                writeln!(writer, "{} {}", row, col)?;
            }
        }

        Ok(())
    }

    /// Read SpBitMatrix from reader with specified format
    pub fn read_from_with_format<R: Read>(
        reader: &mut R,
        format: super::SerializationFormat,
    ) -> Result<Self> {
        match format {
            super::SerializationFormat::Binary => Self::read_binary(reader),
            super::SerializationFormat::Text => Self::read_text(reader),
            super::SerializationFormat::Hex => Err(IoError::InvalidData(
                "Hex format not supported for sparse matrices".to_string(),
            )),
        }
    }

    /// Read SpBitMatrix from reader (binary format)
    pub fn read_from<R: Read>(reader: &mut R) -> Result<Self> {
        Self::read_binary(reader)
    }

    fn read_binary<R: Read>(reader: &mut R) -> Result<Self> {
        let header = Header::read_from(reader)?;

        if header.type_tag != TypeTag::SpBitMatrix {
            return Err(IoError::InvalidData(format!(
                "Expected SpBitMatrix type tag, got {:?}",
                header.type_tag
            )));
        }

        let metadata: SpBitMatrixMetadata = header.read_metadata(reader)?;

        TypeTag::SpBitMatrix.check_metadata(&metadata.type_name, metadata.version)?;

        if metadata.format != COO_FORMAT {
            return Err(IoError::InvalidData(format!(
                "Expected COO format, got {}",
                metadata.format
            )));
        }
        check_array_size::<Vec<usize>>(metadata.rows)?;
        check_array_size::<(usize, usize)>(metadata.nnz)?;
        let expected_bytes = coo_payload_bytes(metadata.nnz)?;
        if header.data_len != expected_bytes {
            return Err(IoError::InvalidData(format!(
                "Data length mismatch: header says {} bytes, expected {} for {} edges",
                header.data_len, expected_bytes, metadata.nnz
            )));
        }

        let mut edges = Vec::new();
        for _ in 0..metadata.nnz {
            let mut row_buf = [0u8; 4];
            let mut col_buf = [0u8; 4];
            reader.read_exact(&mut row_buf)?;
            reader.read_exact(&mut col_buf)?;
            let row = u32::from_le_bytes(row_buf) as usize;
            let col = u32::from_le_bytes(col_buf) as usize;
            check_coordinate(row, col, metadata.rows, metadata.cols)?;
            edges.push((row, col));
        }

        Ok(SpBitMatrix::from_coo_deduplicated(
            metadata.rows,
            metadata.cols,
            &edges,
        ))
    }

    fn read_text<R: Read>(reader: &mut R) -> Result<Self> {
        let Coo { rows, cols, edges } = read_text_coo(reader)?;
        Ok(Self::from_coo_deduplicated(rows, cols, &edges))
    }
}

impl SpBitMatrixDual {
    /// Save SpBitMatrixDual to a file with specified format
    pub fn save_to_file_with_format<P: AsRef<std::path::Path>>(
        &self,
        path: P,
        format: super::SerializationFormat,
    ) -> Result<()> {
        let file = std::fs::File::create(path)?;
        let mut writer = std::io::BufWriter::new(file);
        self.write_to_with_format(&mut writer, format)
    }

    /// Save SpBitMatrixDual to a file (binary format)
    pub fn save_to_file<P: AsRef<std::path::Path>>(&self, path: P) -> Result<()> {
        self.save_to_file_with_format(path, super::SerializationFormat::Binary)
    }

    /// Load SpBitMatrixDual from a file (binary format)
    pub fn load_from_file<P: AsRef<std::path::Path>>(path: P) -> Result<Self> {
        let file = std::fs::File::open(path)?;
        let mut reader = std::io::BufReader::new(file);
        Self::read_from(&mut reader)
    }

    /// Load SpBitMatrixDual from a file with specified format
    pub fn load_from_file_with_format<P: AsRef<std::path::Path>>(
        path: P,
        format: super::SerializationFormat,
    ) -> Result<Self> {
        let file = std::fs::File::open(path)?;
        let mut reader = std::io::BufReader::new(file);
        Self::read_from_with_format(&mut reader, format)
    }

    /// Write SpBitMatrixDual to a writer with specified format
    pub fn write_to_with_format<W: Write>(
        &self,
        writer: &mut W,
        format: super::SerializationFormat,
    ) -> Result<()> {
        match format {
            super::SerializationFormat::Binary => self.write_binary(writer),
            super::SerializationFormat::Text => self.write_text(writer),
            super::SerializationFormat::Hex => Err(IoError::InvalidData(
                "Hex format not supported for sparse matrices".to_string(),
            )),
        }
    }

    /// Write SpBitMatrixDual to a writer (binary format)
    pub fn write_to<W: Write>(&self, writer: &mut W) -> Result<()> {
        self.write_binary(writer)
    }

    fn write_binary<W: Write>(&self, writer: &mut W) -> Result<()> {
        let metadata = SpBitMatrixDualMetadata {
            type_name: TypeTag::SpBitMatrixDual.metadata_name().to_string(),
            rows: self.rows(),
            cols: self.cols(),
            nnz: self.nnz(),
            version: METADATA_VERSION,
        };

        let metadata_json = serde_json::to_vec(&metadata)
            .map_err(|e| IoError::InvalidData(format!("Failed to serialize metadata: {}", e)))?;

        let header = Header::new(
            TypeTag::SpBitMatrixDual,
            checked_u32(metadata_json.len(), "metadata length")?,
            metadata.payload_bytes()?,
        );
        header.write_to(writer)?;

        writer.write_all(&metadata_json)?;

        for array in [
            self.row_offsets(),
            self.row_indices(),
            self.col_offsets(),
            self.col_indices(),
        ] {
            for &value in array {
                write_u32(writer, value, "offset or index")?;
            }
        }

        Ok(())
    }

    fn write_text<W: Write>(&self, writer: &mut W) -> Result<()> {
        writeln!(writer, "{} {} {}", self.rows(), self.cols(), self.nnz())?;

        for row in 0..self.rows() {
            for col in self.row_iter(row) {
                writeln!(writer, "{} {}", row, col)?;
            }
        }

        Ok(())
    }

    /// Read SpBitMatrixDual from reader with specified format
    pub fn read_from_with_format<R: Read>(
        reader: &mut R,
        format: super::SerializationFormat,
    ) -> Result<Self> {
        match format {
            super::SerializationFormat::Binary => Self::read_binary(reader),
            super::SerializationFormat::Text => Self::read_text(reader),
            super::SerializationFormat::Hex => Err(IoError::InvalidData(
                "Hex format not supported for sparse matrices".to_string(),
            )),
        }
    }

    /// Read SpBitMatrixDual from reader (binary format)
    pub fn read_from<R: Read>(reader: &mut R) -> Result<Self> {
        Self::read_binary(reader)
    }

    fn read_binary<R: Read>(reader: &mut R) -> Result<Self> {
        let header = Header::read_from(reader)?;

        if header.type_tag != TypeTag::SpBitMatrixDual {
            return Err(IoError::InvalidData(format!(
                "Expected SpBitMatrixDual type tag, got {:?}",
                header.type_tag
            )));
        }

        let metadata: SpBitMatrixDualMetadata = header.read_metadata(reader)?;

        TypeTag::SpBitMatrixDual.check_metadata(&metadata.type_name, metadata.version)?;
        let expected_bytes = metadata.payload_bytes()?;
        if header.data_len != expected_bytes {
            return Err(IoError::InvalidData(format!(
                "Data length mismatch: header says {} bytes, expected {}",
                header.data_len, expected_bytes
            )));
        }

        let row_offsets = read_indices(reader, offset_count(metadata.rows)?)?;
        let row_indices = read_indices(reader, metadata.nnz)?;
        let col_offsets = read_indices(reader, offset_count(metadata.cols)?)?;
        let col_indices = read_indices(reader, metadata.nnz)?;

        validate_compressed_arrays("CSR", metadata.cols, &row_offsets, &row_indices)?;
        validate_compressed_arrays("CSC", metadata.rows, &col_offsets, &col_indices)?;
        validate_csr_csc_consistency(&row_offsets, &row_indices, &col_offsets, &col_indices)?;

        Ok(SpBitMatrixDual::from_csr_csc(
            metadata.rows,
            metadata.cols,
            row_offsets,
            row_indices,
            col_offsets,
            col_indices,
        ))
    }

    fn read_text<R: Read>(reader: &mut R) -> Result<Self> {
        let Coo { rows, cols, edges } = read_text_coo(reader)?;
        check_array_size::<usize>(offset_count(cols)?)?;
        Ok(Self::from_coo_deduplicated(rows, cols, &edges))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::format::tests::with_metadata_version_2;
    use crate::test_scratch::scratch;
    use crate::{SpBitMatrix, SpBitMatrixDual};
    use serde_json::json;

    fn sparse_binary_input(
        type_tag: TypeTag,
        metadata: serde_json::Value,
        declared_data_len: u64,
        payload: &[u8],
    ) -> Vec<u8> {
        let metadata = serde_json::to_vec(&metadata).unwrap();
        let mut bytes = Vec::new();
        Header::new(type_tag, metadata.len() as u32, declared_data_len)
            .write_to(&mut bytes)
            .unwrap();
        bytes.extend_from_slice(&metadata);
        bytes.extend_from_slice(payload);
        bytes
    }

    fn u32_payload(values: &[u32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    #[test]
    fn metadata_fixture_bytes_load_and_are_rewritten() {
        let coo = sparse_fixture(
            TypeTag::SpBitMatrix,
            br#"{"type":"SpBitMatrix","rows":2,"cols":3,"nnz":2,"format":"coo","version":1}"#,
            &[0, 2, 1, 0],
        );
        let expected = SpBitMatrix::from_coo(2, 3, &[(0, 2), (1, 0)]);
        let mut encoded = Vec::new();
        expected.write_to(&mut encoded).unwrap();
        assert_eq!(encoded, coo);
        let loaded = SpBitMatrix::read_from(&mut coo.as_slice()).unwrap();
        let mut rewritten = Vec::new();
        loaded.write_to(&mut rewritten).unwrap();
        assert_eq!(rewritten, coo);

        let dual = sparse_fixture(
            TypeTag::SpBitMatrixDual,
            br#"{"type":"SpBitMatrixDual","rows":2,"cols":3,"nnz":2,"version":1}"#,
            &[0, 1, 2, 2, 0, 0, 1, 1, 2, 1, 0],
        );
        let expected = SpBitMatrixDual::from_coo(2, 3, &[(0, 2), (1, 0)]);
        let mut encoded = Vec::new();
        expected.write_to(&mut encoded).unwrap();
        assert_eq!(encoded, dual);
        let loaded = SpBitMatrixDual::read_from(&mut dual.as_slice()).unwrap();
        let mut rewritten = Vec::new();
        loaded.write_to(&mut rewritten).unwrap();
        assert_eq!(rewritten, dual);
    }

    fn sparse_fixture(type_tag: TypeTag, metadata: &[u8], words: &[u32]) -> Vec<u8> {
        let mut file = b"GF2DATA\0\x01\x00".to_vec();
        file.extend_from_slice(&[type_tag as u8, 0]);
        file.extend_from_slice(&[0; 8]);
        file.extend_from_slice(&(metadata.len() as u32).to_le_bytes());
        file.extend_from_slice(&(words.len() as u64 * 4).to_le_bytes());
        file.extend_from_slice(metadata);
        file.extend(u32_payload(words));
        file
    }

    #[test]
    fn rejects_another_metadata_version() {
        let mut file = Vec::new();
        SpBitMatrix::from_coo(1, 1, &[(0, 0)])
            .write_to(&mut file)
            .unwrap();
        let file = with_metadata_version_2(file);
        assert!(matches!(
            SpBitMatrix::read_from(&mut file.as_slice()),
            Err(IoError::UnsupportedMetadataVersion(2))
        ));

        let mut file = Vec::new();
        SpBitMatrixDual::from_coo(1, 1, &[(0, 0)])
            .write_to(&mut file)
            .unwrap();
        let file = with_metadata_version_2(file);
        assert!(matches!(
            SpBitMatrixDual::read_from(&mut file.as_slice()),
            Err(IoError::UnsupportedMetadataVersion(2))
        ));
    }

    #[test]
    fn coo_loaders_reject_invalid_entries_and_missing_payload() {
        let metadata =
            json!({"type":"SpBitMatrix", "rows":2, "cols":1, "nnz":1, "format":"coo", "version":1});
        for payload in [vec![], u32_payload(&[2, 0]), u32_payload(&[0, 1])] {
            let input = sparse_binary_input(TypeTag::SpBitMatrix, metadata.clone(), 8, &payload);
            assert!(SpBitMatrix::read_from(&mut input.as_slice()).is_err());
        }
        for text in ["2 1 1\n", "2 1 1\n2 0\n", "2 1 1\n0 1\n"] {
            assert!(SpBitMatrix::read_text(&mut text.as_bytes()).is_err());
            assert!(SpBitMatrixDual::read_text(&mut text.as_bytes()).is_err());
        }
    }

    #[test]
    fn compressed_loader_requires_consistent_ordered_adjacencies() {
        // CSR and CSC for the 2x2 identity. Each adjacency is individually
        // checked, and valid adjacencies must also encode the same entries.
        let valid = [0, 1, 2, 0, 1, 0, 1, 2, 0, 1];
        let metadata = json!({"type":"SpBitMatrixDual","rows":2,"cols":2,"nnz":2,"version":1});
        for (slot, value) in [
            (0, 1),
            (1, 3),
            (2, 0),
            (3, 2),
            (5, 1),
            (6, 3),
            (7, 0),
            (8, 2),
            (9, 0),
        ] {
            let mut words = valid;
            words[slot] = value;
            let input = sparse_binary_input(
                TypeTag::SpBitMatrixDual,
                metadata.clone(),
                40,
                &u32_payload(&words),
            );
            assert!(
                SpBitMatrixDual::read_from(&mut input.as_slice()).is_err(),
                "slot {slot}"
            );
        }
        for offset in [0, 5] {
            let mut words = valid;
            words[offset + 1] = 2;
            words[offset + 4] = 0; // Duplicate neighbour within one segment.
            let input = sparse_binary_input(
                TypeTag::SpBitMatrixDual,
                metadata.clone(),
                40,
                &u32_payload(&words),
            );
            assert!(SpBitMatrixDual::read_from(&mut input.as_slice()).is_err());
        }
        let truncated = sparse_binary_input(
            TypeTag::SpBitMatrixDual,
            metadata,
            40,
            &u32_payload(&valid[..8]),
        );
        assert!(SpBitMatrixDual::read_from(&mut truncated.as_slice()).is_err());
    }

    #[test]
    fn sparse_readers_report_unaddressable_index_storage() {
        use crate::io::SerializationFormat::{Binary, Text};

        // A separate thread confines the simulated address-space limit to these reads.
        std::thread::spawn(|| {
            let edges: Vec<_> = (0..9).map(|i| (i / 5, i % 5)).collect();
            let sparse = SpBitMatrix::from_coo_deduplicated(2, 5, &edges);
            let dual = SpBitMatrixDual::from_coo_deduplicated(2, 5, &edges);
            ARRAY_BYTE_LIMIT.set(size_of::<[usize; 8]>());
            for format in [Binary, Text] {
                let mut coo_bytes = Vec::new();
                let mut dual_bytes = Vec::new();
                sparse.write_to_with_format(&mut coo_bytes, format).unwrap();
                dual.write_to_with_format(&mut dual_bytes, format).unwrap();
                let coo = SpBitMatrix::read_from_with_format(&mut coo_bytes.as_slice(), format);
                let compressed =
                    SpBitMatrixDual::read_from_with_format(&mut dual_bytes.as_slice(), format);
                for error in [coo.unwrap_err(), compressed.unwrap_err()] {
                    assert!(matches!(error, IoError::InvalidData(message)
                        if message == "Sparse index array exceeds addressable storage"));
                }
            }
        })
        .join()
        .unwrap();
    }

    #[test]
    fn sparse_count_bounds_are_checked_before_storage() {
        assert!(offset_count(usize::MAX).is_err());
        assert!(check_array_size::<Vec<usize>>(usize::MAX).is_err());
        assert!(check_array_size::<(usize, usize)>(usize::MAX).is_err());
        assert!(check_array_size::<usize>(usize::MAX).is_err());
        #[cfg(target_pointer_width = "64")]
        assert!(coo_payload_bytes(usize::MAX).is_err());
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn coo_writer_rejects_an_unencodable_column_index() {
        // CSR stores one row and one entry independently of the column count.
        let col = u32::MAX as usize + 1;
        let matrix = SpBitMatrix::from_coo_deduplicated(1, col + 1, &[(0, col)]);
        assert!(matrix.write_to(&mut Vec::new()).is_err());
    }

    fn create_test_sparse() -> SpBitMatrix {
        let edges = vec![(0, 1), (0, 3), (1, 2), (2, 0), (2, 3)];
        SpBitMatrix::from_coo_deduplicated(3, 4, &edges)
    }

    #[test]
    fn test_spbitmatrix_binary_roundtrip() {
        let original = create_test_sparse();
        let mut buffer = Vec::new();

        original.write_to(&mut buffer).unwrap();
        let loaded = SpBitMatrix::read_from(&mut buffer.as_slice()).unwrap();

        assert_eq!(original, loaded);
    }

    #[test]
    fn test_spbitmatrix_text_roundtrip() {
        let original = create_test_sparse();
        let mut buffer = Vec::new();

        original
            .write_to_with_format(&mut buffer, super::super::SerializationFormat::Text)
            .unwrap();
        let loaded = SpBitMatrix::read_from_with_format(
            &mut buffer.as_slice(),
            super::super::SerializationFormat::Text,
        )
        .unwrap();

        assert_eq!(original, loaded);
    }

    #[test]
    fn test_spbitmatrix_empty() {
        let original = SpBitMatrix::zeros(0, 0);
        let mut buffer = Vec::new();

        original.write_to(&mut buffer).unwrap();
        let loaded = SpBitMatrix::read_from(&mut buffer.as_slice()).unwrap();

        assert_eq!(original, loaded);
    }

    #[test]
    fn test_spbitmatrix_identity() {
        let original = SpBitMatrix::identity(10);
        let mut buffer = Vec::new();

        original.write_to(&mut buffer).unwrap();
        let loaded = SpBitMatrix::read_from(&mut buffer.as_slice()).unwrap();

        assert_eq!(original, loaded);
    }

    #[test]
    fn test_spbitmatrix_file_io() {
        let original = create_test_sparse();
        let scratch = scratch("gf2-sparse");
        let temp_file = scratch.path().join("test_sparse.gf2");

        original.save_to_file(&temp_file).unwrap();
        let loaded = SpBitMatrix::load_from_file(&temp_file).unwrap();

        assert_eq!(original, loaded);
    }

    #[test]
    fn test_spbitmatrixdual_binary_roundtrip() {
        let edges = vec![(0, 1), (0, 3), (1, 2), (2, 0), (2, 3)];
        let original = SpBitMatrixDual::from_coo_deduplicated(3, 4, &edges);
        let mut buffer = Vec::new();

        original.write_to(&mut buffer).unwrap();
        let loaded = SpBitMatrixDual::read_from(&mut buffer.as_slice()).unwrap();

        assert_eq!(original, loaded);
    }

    #[test]
    fn test_spbitmatrixdual_text_roundtrip() {
        let edges = vec![(0, 1), (0, 3), (1, 2), (2, 0), (2, 3)];
        let original = SpBitMatrixDual::from_coo_deduplicated(3, 4, &edges);
        let mut buffer = Vec::new();

        original
            .write_to_with_format(&mut buffer, super::super::SerializationFormat::Text)
            .unwrap();
        let loaded = SpBitMatrixDual::read_from_with_format(
            &mut buffer.as_slice(),
            super::super::SerializationFormat::Text,
        )
        .unwrap();

        assert_eq!(original, loaded);
    }

    #[test]
    fn test_invalid_type_tag() {
        let bv = crate::BitVec::from_bytes_le(&[0xFF]);
        let mut buffer = Vec::new();
        bv.write_to(&mut buffer).unwrap();

        let result = SpBitMatrix::read_from(&mut buffer.as_slice());
        assert!(result.is_err());
    }

    #[test]
    fn test_compression_ratio_dvb_t2_simulation() {
        let rows = 32400;
        let cols = 64800;
        let target_nnz = 194400;

        let mut edges = Vec::new();
        for col in 0..cols {
            for i in 0..3 {
                let row = (col * 7 + i * 13) % rows;
                edges.push((row, col));
            }
        }
        edges.truncate(target_nnz);

        let sparse = SpBitMatrix::from_coo_deduplicated(rows, cols, &edges);

        let mut sparse_buf = Vec::new();
        sparse.write_to(&mut sparse_buf).unwrap();

        let dense_size = rows * cols.div_ceil(64) * 8;
        let sparse_size = sparse_buf.len();
        let compression = dense_size as f64 / sparse_size as f64;

        assert!(
            compression > 100.0,
            "Expected >100x compression, got {:.1}x",
            compression
        );
        assert_eq!(sparse.nnz(), target_nnz);
    }

    #[cfg(test)]
    mod proptests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn roundtrip_spbitmatrix_binary(nnz in 0..50usize) {
                let rows = 10;
                let cols = 20;
                let edges: Vec<(usize, usize)> = (0..nnz)
                    .map(|i| (i % rows, (i * 7) % cols))
                    .collect();
                let original = SpBitMatrix::from_coo_deduplicated(rows, cols, &edges);
                let mut buffer = Vec::new();

                original.write_to(&mut buffer)?;
                let loaded = SpBitMatrix::read_from(&mut buffer.as_slice())?;

                prop_assert_eq!(original.rows(), loaded.rows());
                prop_assert_eq!(original.cols(), loaded.cols());
                prop_assert_eq!(original.nnz(), loaded.nnz());
                prop_assert_eq!(original, loaded);
            }

            #[test]
            fn roundtrip_spbitmatrix_text(nnz in 0..50usize) {
                let rows = 10;
                let cols = 20;
                let edges: Vec<(usize, usize)> = (0..nnz)
                    .map(|i| (i % rows, (i * 7) % cols))
                    .collect();
                let original = SpBitMatrix::from_coo_deduplicated(rows, cols, &edges);
                let mut buffer = Vec::new();

                original.write_to_with_format(&mut buffer, super::super::super::SerializationFormat::Text)?;
                let loaded = SpBitMatrix::read_from_with_format(&mut buffer.as_slice(), super::super::super::SerializationFormat::Text)?;

                prop_assert_eq!(original, loaded);
            }

            #[test]
            fn roundtrip_spbitmatrixdual_binary(nnz in 0..50usize) {
                let rows = 10;
                let cols = 20;
                let edges: Vec<(usize, usize)> = (0..nnz)
                    .map(|i| (i % rows, (i * 7) % cols))
                    .collect();
                let original = SpBitMatrixDual::from_coo_deduplicated(rows, cols, &edges);
                let mut buffer = Vec::new();

                original.write_to(&mut buffer)?;
                let loaded = SpBitMatrixDual::read_from(&mut buffer.as_slice())?;

                prop_assert_eq!(original.rows(), loaded.rows());
                prop_assert_eq!(original.cols(), loaded.cols());
                prop_assert_eq!(original.nnz(), loaded.nnz());
                prop_assert_eq!(original, loaded);
            }
        }
    }
}
