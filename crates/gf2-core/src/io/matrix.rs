//! `BitMatrix` serialization.

use super::{error::*, format::*};
use crate::BitMatrix;
use std::io::{Read, Write};

#[derive(Debug)]
#[cfg_attr(feature = "io", derive(serde::Serialize, serde::Deserialize))]
struct BitMatrixMetadata {
    #[serde(rename = "type")]
    type_name: String,
    rows: usize,
    cols: usize,
    version: u32,
}

/// Word count of a `rows × cols` [`BitMatrix`], or an error when its storage
/// exceeds `isize::MAX` bytes.
fn checked_word_count(rows: usize, cols: usize) -> Result<usize> {
    let words = rows.checked_mul(cols.div_ceil(64));
    match words {
        Some(words) if std::alloc::Layout::array::<u64>(words).is_ok() => Ok(words),
        _ => Err(IoError::InvalidData(format!(
            "{}x{} exceeds the addressable BitMatrix size",
            rows, cols
        ))),
    }
}

impl BitMatrix {
    /// Save BitMatrix to a file with specified format
    pub fn save_to_file_with_format<P: AsRef<std::path::Path>>(
        &self,
        path: P,
        format: super::SerializationFormat,
    ) -> Result<()> {
        let file = std::fs::File::create(path)?;
        let mut writer = std::io::BufWriter::new(file);
        self.write_to_with_format(&mut writer, format)
    }

    /// Save BitMatrix to a file (binary format)
    pub fn save_to_file<P: AsRef<std::path::Path>>(&self, path: P) -> Result<()> {
        self.save_to_file_with_format(path, super::SerializationFormat::Binary)
    }

    /// Load BitMatrix from a file (binary format)
    pub fn load_from_file<P: AsRef<std::path::Path>>(path: P) -> Result<Self> {
        let file = std::fs::File::open(path)?;
        let mut reader = std::io::BufReader::new(file);
        Self::read_from(&mut reader)
    }

    /// Load BitMatrix from a file with specified format
    pub fn load_from_file_with_format<P: AsRef<std::path::Path>>(
        path: P,
        format: super::SerializationFormat,
    ) -> Result<Self> {
        let file = std::fs::File::open(path)?;
        let mut reader = std::io::BufReader::new(file);
        Self::read_from_with_format(&mut reader, format)
    }

    /// Write BitMatrix to a writer with specified format
    pub fn write_to_with_format<W: Write>(
        &self,
        writer: &mut W,
        format: super::SerializationFormat,
    ) -> Result<()> {
        match format {
            super::SerializationFormat::Binary => self.write_binary(writer),
            super::SerializationFormat::Text => self.write_text(writer),
            super::SerializationFormat::Hex => self.write_hex(writer),
        }
    }

    /// Write BitMatrix to a writer (binary format)
    pub fn write_to<W: Write>(&self, writer: &mut W) -> Result<()> {
        self.write_binary(writer)
    }

    fn write_binary<W: Write>(&self, writer: &mut W) -> Result<()> {
        let metadata = BitMatrixMetadata {
            type_name: TypeTag::BitMatrix.metadata_name().to_string(),
            rows: self.rows(),
            cols: self.cols(),
            version: METADATA_VERSION,
        };

        let metadata_json = serde_json::to_vec(&metadata)
            .map_err(|e| IoError::InvalidData(format!("Failed to serialize metadata: {}", e)))?;

        let data_len = self.rows() * self.stride_words() * 8;

        let header = Header::new(
            TypeTag::BitMatrix,
            metadata_json.len() as u32,
            data_len as u64,
        );
        header.write_to(writer)?;

        writer.write_all(&metadata_json)?;

        for row_idx in 0..self.rows() {
            for word in self.row_words(row_idx) {
                writer.write_all(&word.to_le_bytes())?;
            }
        }

        Ok(())
    }

    fn write_text<W: Write>(&self, writer: &mut W) -> Result<()> {
        writeln!(writer, "{} {}", self.rows(), self.cols())?;

        for row in 0..self.rows() {
            for col in 0..self.cols() {
                write!(writer, "{}", if self.get(row, col) { '1' } else { '0' })?;
            }
            writeln!(writer)?;
        }

        Ok(())
    }

    fn write_hex<W: Write>(&self, writer: &mut W) -> Result<()> {
        writeln!(writer, "{} {}", self.rows(), self.cols())?;

        for row in 0..self.rows() {
            for word in self.row_words(row) {
                write!(writer, "{:016X}", word)?;
            }
            writeln!(writer)?;
        }

        Ok(())
    }

    /// Read BitMatrix from reader with specified format
    pub fn read_from_with_format<R: Read>(
        reader: &mut R,
        format: super::SerializationFormat,
    ) -> Result<Self> {
        match format {
            super::SerializationFormat::Binary => Self::read_binary(reader),
            super::SerializationFormat::Text => Self::read_text(reader),
            super::SerializationFormat::Hex => Self::read_hex(reader),
        }
    }

    /// Read BitMatrix from reader (binary format)
    pub fn read_from<R: Read>(reader: &mut R) -> Result<Self> {
        Self::read_binary(reader)
    }

    fn read_binary<R: Read>(reader: &mut R) -> Result<Self> {
        let header = Header::read_from(reader)?;

        if header.type_tag != TypeTag::BitMatrix {
            return Err(IoError::InvalidData(format!(
                "Expected BitMatrix type tag, got {:?}",
                header.type_tag
            )));
        }

        let metadata: BitMatrixMetadata = header.read_metadata(reader)?;

        TypeTag::BitMatrix.check_metadata(&metadata.type_name, metadata.version)?;

        let expected_words = checked_word_count(metadata.rows, metadata.cols)?;
        // `checked_word_count` bounds the byte count by `isize::MAX`.
        let expected_bytes = expected_words * 8;

        if header.data_len != expected_bytes as u64 {
            return Err(IoError::InvalidData(format!(
                "Data length mismatch: header says {} bytes, expected {} bytes for {}x{} matrix",
                header.data_len, expected_bytes, metadata.rows, metadata.cols
            )));
        }

        let mut words = Vec::new();
        for _ in 0..expected_words {
            let mut word_buf = [0u8; 8];
            reader.read_exact(&mut word_buf)?;
            words.push(u64::from_le_bytes(word_buf));
        }

        Ok(Self::from_row_words(metadata.rows, metadata.cols, words))
    }

    fn read_text<R: Read>(reader: &mut R) -> Result<Self> {
        use std::io::BufRead;
        let mut reader = std::io::BufReader::new(reader);

        let mut dim_line = String::new();
        reader.read_line(&mut dim_line)?;
        let dims: Vec<&str> = dim_line.split_whitespace().collect();
        if dims.len() != 2 {
            return Err(IoError::InvalidData(
                "Text format must start with 'rows cols'".to_string(),
            ));
        }

        let rows: usize = dims[0]
            .parse()
            .map_err(|_| IoError::InvalidData("Invalid row count".to_string()))?;
        let cols: usize = dims[1]
            .parse()
            .map_err(|_| IoError::InvalidData("Invalid column count".to_string()))?;

        checked_word_count(rows, cols)?;
        let stride_words = cols.div_ceil(64);
        let mut words = Vec::new();

        for row in 0..rows {
            let mut line = String::new();
            if reader.read_line(&mut line)? == 0 {
                return Err(IoError::InvalidData(format!(
                    "Input ends at row {} of {}",
                    row, rows
                )));
            }
            let line = line.trim();

            if line.len() != cols {
                return Err(IoError::InvalidData(format!(
                    "Row {} has {} bits, expected {}",
                    row,
                    line.len(),
                    cols
                )));
            }

            let row_start = words.len();
            words.resize(row_start + stride_words, 0);
            for (col, ch) in line.chars().enumerate() {
                match ch {
                    '0' => {}
                    '1' => words[row_start + (col >> 6)] |= 1u64 << (col & 63),
                    _ => {
                        return Err(IoError::InvalidData(format!(
                            "Invalid character '{}' at row {}, col {}",
                            ch, row, col
                        )))
                    }
                }
            }
        }

        Ok(Self::from_row_words(rows, cols, words))
    }

    fn read_hex<R: Read>(reader: &mut R) -> Result<Self> {
        use std::io::BufRead;
        let mut reader = std::io::BufReader::new(reader);

        let mut dim_line = String::new();
        reader.read_line(&mut dim_line)?;
        let dims: Vec<&str> = dim_line.split_whitespace().collect();
        if dims.len() != 2 {
            return Err(IoError::InvalidData(
                "Hex format must start with 'rows cols'".to_string(),
            ));
        }

        let rows: usize = dims[0]
            .parse()
            .map_err(|_| IoError::InvalidData("Invalid row count".to_string()))?;
        let cols: usize = dims[1]
            .parse()
            .map_err(|_| IoError::InvalidData("Invalid column count".to_string()))?;

        checked_word_count(rows, cols)?;
        let stride_words = cols.div_ceil(64);
        let mut words = Vec::new();

        for row in 0..rows {
            let mut line = String::new();
            if reader.read_line(&mut line)? == 0 {
                return Err(IoError::InvalidData(format!(
                    "Input ends at row {} of {}",
                    row, rows
                )));
            }
            let line = line.trim();

            let expected_hex_chars = stride_words * 16;
            if line.len() != expected_hex_chars {
                return Err(IoError::InvalidData(format!(
                    "Row {} has {} hex chars, expected {}",
                    row,
                    line.len(),
                    expected_hex_chars
                )));
            }

            if !line.is_ascii() {
                return Err(IoError::InvalidData(format!(
                    "Non-ASCII hex digit at row {row}"
                )));
            }
            for word_idx in 0..stride_words {
                let start = word_idx * 16;
                let end = start + 16;
                let hex_word = &line[start..end];
                let word = u64::from_str_radix(hex_word, 16).map_err(|_| {
                    IoError::InvalidData(format!(
                        "Invalid hex word '{}' at row {}, word {}",
                        hex_word, row, word_idx
                    ))
                })?;
                words.push(word);
            }
        }

        Ok(Self::from_row_words(rows, cols, words))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::format::tests::with_metadata_version_2;
    use crate::test_scratch::scratch;
    use crate::BitMatrix;

    fn create_test_matrix() -> BitMatrix {
        let mut m = BitMatrix::zeros(3, 5);
        m.set(0, 0, true);
        m.set(0, 4, true);
        m.set(1, 2, true);
        m.set(2, 1, true);
        m.set(2, 3, true);
        m
    }

    #[test]
    fn metadata_fixture_bytes_load_and_are_rewritten() {
        let metadata = br#"{"type":"BitMatrix","rows":2,"cols":65,"version":1}"#;
        let mut file = b"GF2DATA\0\x01\x00\x02\x00".to_vec();
        file.extend_from_slice(&[0; 8]);
        file.extend_from_slice(&(metadata.len() as u32).to_le_bytes());
        file.extend_from_slice(&32u64.to_le_bytes());
        file.extend_from_slice(metadata);
        for word in [1u64, 1, 2, 0] {
            file.extend_from_slice(&word.to_le_bytes());
        }

        let mut expected = BitMatrix::zeros(2, 65);
        expected.set(0, 0, true);
        expected.set(0, 64, true);
        expected.set(1, 1, true);
        let mut encoded = Vec::new();
        expected.write_to(&mut encoded).unwrap();
        assert_eq!(encoded, file);
        assert_eq!(
            BitMatrix::read_from(&mut file.as_slice()).unwrap(),
            expected
        );
    }

    #[test]
    fn rejects_another_metadata_version() {
        let mut file = Vec::new();
        create_test_matrix().write_to(&mut file).unwrap();
        let file = with_metadata_version_2(file);
        assert!(matches!(
            BitMatrix::read_from(&mut file.as_slice()),
            Err(IoError::UnsupportedMetadataVersion(2))
        ));
    }

    #[test]
    fn test_binary_roundtrip_simple() {
        let original = create_test_matrix();
        let mut buffer = Vec::new();

        original.write_to(&mut buffer).unwrap();
        let loaded = BitMatrix::read_from(&mut buffer.as_slice()).unwrap();

        assert_eq!(original, loaded);
    }

    #[test]
    fn test_binary_roundtrip_empty() {
        let original = BitMatrix::zeros(0, 0);
        let mut buffer = Vec::new();

        original.write_to(&mut buffer).unwrap();
        let loaded = BitMatrix::read_from(&mut buffer.as_slice()).unwrap();

        assert_eq!(original, loaded);
    }

    #[test]
    fn test_binary_roundtrip_single_row() {
        let original = BitMatrix::zeros(1, 100);
        let mut buffer = Vec::new();

        original.write_to(&mut buffer).unwrap();
        let loaded = BitMatrix::read_from(&mut buffer.as_slice()).unwrap();

        assert_eq!(original, loaded);
    }

    #[test]
    fn test_binary_roundtrip_single_col() {
        let original = BitMatrix::zeros(100, 1);
        let mut buffer = Vec::new();

        original.write_to(&mut buffer).unwrap();
        let loaded = BitMatrix::read_from(&mut buffer.as_slice()).unwrap();

        assert_eq!(original, loaded);
    }

    #[test]
    fn test_binary_roundtrip_word_boundary() {
        let mut original = BitMatrix::zeros(3, 64);
        original.set(0, 0, true);
        original.set(0, 63, true);
        original.set(1, 32, true);

        let mut buffer = Vec::new();
        original.write_to(&mut buffer).unwrap();
        let loaded = BitMatrix::read_from(&mut buffer.as_slice()).unwrap();

        assert_eq!(original, loaded);
    }

    #[test]
    fn test_binary_roundtrip_multi_word() {
        let mut original = BitMatrix::zeros(2, 65);
        original.set(0, 0, true);
        original.set(0, 64, true);
        original.set(1, 32, true);

        let mut buffer = Vec::new();
        original.write_to(&mut buffer).unwrap();
        let loaded = BitMatrix::read_from(&mut buffer.as_slice()).unwrap();

        assert_eq!(original, loaded);
    }

    #[test]
    fn test_binary_roundtrip_identity() {
        let original = BitMatrix::identity(10);
        let mut buffer = Vec::new();

        original.write_to(&mut buffer).unwrap();
        let loaded = BitMatrix::read_from(&mut buffer.as_slice()).unwrap();

        assert_eq!(original, loaded);
    }

    #[test]
    fn test_text_format_simple() {
        let original = create_test_matrix();
        let mut buffer = Vec::new();

        original
            .write_to_with_format(&mut buffer, super::super::SerializationFormat::Text)
            .unwrap();
        let text = String::from_utf8(buffer.clone()).unwrap();

        assert!(text.starts_with("3 5\n"));
        assert!(text.contains("10001\n"));
        assert!(text.contains("00100\n"));
        assert!(text.contains("01010\n"));

        let loaded = BitMatrix::read_from_with_format(
            &mut buffer.as_slice(),
            super::super::SerializationFormat::Text,
        )
        .unwrap();
        assert_eq!(original, loaded);
    }

    #[test]
    fn test_text_format_empty() {
        let original = BitMatrix::zeros(0, 0);
        let mut buffer = Vec::new();

        original
            .write_to_with_format(&mut buffer, super::super::SerializationFormat::Text)
            .unwrap();
        let loaded = BitMatrix::read_from_with_format(
            &mut buffer.as_slice(),
            super::super::SerializationFormat::Text,
        )
        .unwrap();

        assert_eq!(original, loaded);
    }

    #[test]
    fn test_hex_format_simple() {
        let original = create_test_matrix();
        let mut buffer = Vec::new();

        original
            .write_to_with_format(&mut buffer, super::super::SerializationFormat::Hex)
            .unwrap();
        let text = String::from_utf8(buffer.clone()).unwrap();

        assert!(text.starts_with("3 5\n"));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4); // dimensions + 3 rows

        let loaded = BitMatrix::read_from_with_format(
            &mut buffer.as_slice(),
            super::super::SerializationFormat::Hex,
        )
        .unwrap();
        assert_eq!(original, loaded);
    }

    #[test]
    fn test_file_io_roundtrip() {
        let original = create_test_matrix();
        let scratch = scratch("gf2-matrix");
        let temp_file = scratch.path().join("test_matrix.gf2");

        original.save_to_file(&temp_file).unwrap();
        let loaded = BitMatrix::load_from_file(&temp_file).unwrap();

        assert_eq!(original, loaded);
    }

    #[test]
    fn test_file_io_text_format() {
        let original = create_test_matrix();
        let scratch = scratch("gf2-matrix-text");
        let temp_file = scratch.path().join("test_matrix.txt");

        original
            .save_to_file_with_format(&temp_file, super::super::SerializationFormat::Text)
            .unwrap();
        let loaded = BitMatrix::load_from_file_with_format(
            &temp_file,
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

        let result = BitMatrix::read_from(&mut buffer.as_slice());
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), IoError::InvalidData(_)));
    }

    #[test]
    fn test_metadata_validation() {
        let mut buffer = Vec::new();

        let metadata = r#"{"type":"NotAMatrix","rows":10,"cols":20,"version":1}"#;
        let metadata_bytes = metadata.as_bytes();

        let header = Header::new(TypeTag::BitMatrix, metadata_bytes.len() as u32, 0);
        header.write_to(&mut buffer).unwrap();
        buffer.extend_from_slice(metadata_bytes);

        let result = BitMatrix::read_from(&mut buffer.as_slice());
        assert!(result.is_err());
    }

    #[test]
    fn checked_dense_shape_rejects_word_and_byte_overflow() {
        assert!(checked_word_count(usize::MAX, 65).is_err());
        assert!(checked_word_count(isize::MAX as usize, 64).is_err());
    }

    #[test]
    fn dense_loaders_reject_missing_rows_and_words() {
        use super::super::SerializationFormat;
        for format in [SerializationFormat::Text, SerializationFormat::Hex] {
            for shape in ["2 0\n\n", "1 65\n"] {
                assert!(BitMatrix::read_from_with_format(&mut shape.as_bytes(), format).is_err());
            }
        }
        let mut binary = Vec::new();
        BitMatrix::zeros(2, 65).write_to(&mut binary).unwrap();
        binary.pop();
        assert!(BitMatrix::read_from(&mut binary.as_slice()).is_err());
    }

    #[test]
    fn hex_row_requires_ascii_and_clears_tail_padding() {
        let input = "1 65\n0000000000000000FFFFFFFFFFFFFFFF\n";
        let loaded = BitMatrix::read_hex(&mut input.as_bytes()).unwrap();
        assert_eq!(loaded.row_words(0), &[0, 1]);
        let invalid = "1 65\n000000000000000é000000000000000\n";
        assert!(BitMatrix::read_hex(&mut invalid.as_bytes()).is_err());
    }

    #[cfg(test)]
    mod proptests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn roundtrip_binary_format(rows in 0..20usize, cols in 0..100usize) {
                let original = BitMatrix::zeros(rows, cols);
                let mut buffer = Vec::new();

                original.write_to(&mut buffer)?;
                let loaded = BitMatrix::read_from(&mut buffer.as_slice())?;

                prop_assert_eq!(original.rows(), loaded.rows());
                prop_assert_eq!(original.cols(), loaded.cols());
                prop_assert_eq!(original, loaded);
            }

            #[test]
            fn roundtrip_text_format(rows in 0..10usize, cols in 0..50usize) {
                let original = BitMatrix::zeros(rows, cols);
                let mut buffer = Vec::new();

                original.write_to_with_format(&mut buffer, super::super::super::SerializationFormat::Text)?;
                let loaded = BitMatrix::read_from_with_format(&mut buffer.as_slice(), super::super::super::SerializationFormat::Text)?;

                prop_assert_eq!(original, loaded);
            }

            #[test]
            fn roundtrip_hex_format(rows in 0..10usize, cols in 0..50usize) {
                let original = BitMatrix::zeros(rows, cols);
                let mut buffer = Vec::new();

                original.write_to_with_format(&mut buffer, super::super::super::SerializationFormat::Hex)?;
                let loaded = BitMatrix::read_from_with_format(&mut buffer.as_slice(), super::super::super::SerializationFormat::Hex)?;

                prop_assert_eq!(original, loaded);
            }

            #[test]
            fn roundtrip_with_identity(n in 1..20usize) {
                let original = BitMatrix::identity(n);
                let mut buffer = Vec::new();

                original.write_to(&mut buffer)?;
                let loaded = BitMatrix::read_from(&mut buffer.as_slice())?;

                prop_assert_eq!(original, loaded);
            }
        }
    }
}
