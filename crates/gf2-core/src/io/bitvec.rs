//! `BitVec` serialization.

use super::{error::*, format::*};
use crate::BitVec;
use std::io::{Read, Write};

#[derive(Debug)]
#[cfg_attr(feature = "io", derive(serde::Serialize, serde::Deserialize))]
struct BitVecMetadata {
    #[serde(rename = "type")]
    type_name: String,
    len_bits: usize,
    version: u32,
}

impl BitVec {
    /// Save BitVec to a file with specified format
    pub fn save_to_file_with_format<P: AsRef<std::path::Path>>(
        &self,
        path: P,
        format: super::SerializationFormat,
    ) -> Result<()> {
        let file = std::fs::File::create(path)?;
        let mut writer = std::io::BufWriter::new(file);
        self.write_to_with_format(&mut writer, format)
    }

    /// Save BitVec to a file (binary format)
    pub fn save_to_file<P: AsRef<std::path::Path>>(&self, path: P) -> Result<()> {
        self.save_to_file_with_format(path, super::SerializationFormat::Binary)
    }

    /// Load BitVec from a file with auto-detection
    pub fn load_from_file<P: AsRef<std::path::Path>>(path: P) -> Result<Self> {
        let file = std::fs::File::open(path)?;
        let mut reader = std::io::BufReader::new(file);
        Self::read_from_with_auto_detect(&mut reader)
    }

    /// Write BitVec to a writer with specified format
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

    /// Write BitVec to a writer (binary format)
    pub fn write_to<W: Write>(&self, writer: &mut W) -> Result<()> {
        self.write_binary(writer)
    }

    fn write_binary<W: Write>(&self, writer: &mut W) -> Result<()> {
        let metadata = BitVecMetadata {
            type_name: TypeTag::BitVec.metadata_name().to_string(),
            len_bits: self.len(),
            version: METADATA_VERSION,
        };

        let metadata_json = serde_json::to_vec(&metadata)
            .map_err(|e| IoError::InvalidData(format!("Failed to serialize metadata: {}", e)))?;

        let data_len = self.words().len() * 8;

        let header = Header::new(TypeTag::BitVec, metadata_json.len() as u32, data_len as u64);
        header.write_to(writer)?;

        writer.write_all(&metadata_json)?;

        for &word in self.words() {
            writer.write_all(&word.to_le_bytes())?;
        }

        Ok(())
    }

    fn write_text<W: Write>(&self, writer: &mut W) -> Result<()> {
        writeln!(writer, "{}", self.len())?;

        const CHARS_PER_LINE: usize = 80;
        for chunk_start in (0..self.len()).step_by(CHARS_PER_LINE) {
            let chunk_end = (chunk_start + CHARS_PER_LINE).min(self.len());
            for i in chunk_start..chunk_end {
                writer.write_all(if self.get(i) { b"1" } else { b"0" })?;
            }
            writer.write_all(b"\n")?;
        }

        Ok(())
    }

    fn write_hex<W: Write>(&self, writer: &mut W) -> Result<()> {
        writeln!(writer, "{}", self.len())?;

        for &word in self.words() {
            writeln!(writer, "{:016X}", word)?;
        }

        Ok(())
    }

    fn read_from_with_auto_detect<R: Read>(reader: &mut R) -> Result<Self> {
        let mut content = Vec::new();
        reader.read_to_end(&mut content)?;

        let format = super::SerializationFormat::detect(&content)
            .ok_or_else(|| IoError::InvalidData("Unable to detect file format".to_string()))?;

        let mut cursor = std::io::Cursor::new(content);

        match format {
            super::SerializationFormat::Binary => Self::read_binary(&mut cursor),
            super::SerializationFormat::Text => Self::read_text(&mut cursor),
            super::SerializationFormat::Hex => Self::read_hex(&mut cursor),
        }
    }

    /// Read BitVec from a reader (binary format)
    pub fn read_from<R: Read>(reader: &mut R) -> Result<Self> {
        Self::read_binary(reader)
    }

    fn read_binary<R: Read>(reader: &mut R) -> Result<Self> {
        let header = Header::read_from(reader)?;

        if header.type_tag != TypeTag::BitVec {
            return Err(IoError::InvalidData(format!(
                "Expected BitVec type, got {:?}",
                header.type_tag
            )));
        }

        let metadata: BitVecMetadata = header.read_metadata(reader)?;

        TypeTag::BitVec.check_metadata(&metadata.type_name, metadata.version)?;

        let num_words = metadata.len_bits.div_ceil(64);
        let expected_data_len = num_words * 8;

        if header.data_len != expected_data_len as u64 {
            return Err(IoError::InvalidData(format!(
                "Data length mismatch: expected {} bytes, got {}",
                expected_data_len, header.data_len
            )));
        }

        // `num_words` is untrusted; the vector grows with the payload actually read.
        let mut words = Vec::new();
        for _ in 0..num_words {
            let mut word_bytes = [0u8; 8];
            reader.read_exact(&mut word_bytes)?;
            words.push(u64::from_le_bytes(word_bytes));
        }

        let bv = BitVec::from_words(words, metadata.len_bits);

        Ok(bv)
    }

    fn read_text<R: Read>(reader: &mut R) -> Result<Self> {
        use std::io::BufRead;

        let mut buf_reader = std::io::BufReader::new(reader);
        let mut first_line = String::new();
        buf_reader.read_line(&mut first_line)?;

        let len_bits = first_line
            .trim()
            .parse::<usize>()
            .map_err(|e| IoError::InvalidData(format!("Invalid length: {}", e)))?;

        let mut bv = BitVec::new();
        let mut line = String::new();
        while buf_reader.read_line(&mut line)? > 0 {
            for c in line.trim().chars() {
                match c {
                    '0' => bv.push_bit(false),
                    '1' => bv.push_bit(true),
                    _ => return Err(IoError::InvalidData(format!("Invalid character: {}", c))),
                }
            }
            line.clear();
        }

        if bv.len() != len_bits {
            return Err(IoError::InvalidData(format!(
                "Length mismatch: expected {}, got {}",
                len_bits,
                bv.len()
            )));
        }

        Ok(bv)
    }

    fn read_hex<R: Read>(reader: &mut R) -> Result<Self> {
        use std::io::BufRead;

        let mut buf_reader = std::io::BufReader::new(reader);
        let mut first_line = String::new();
        buf_reader.read_line(&mut first_line)?;

        let len_bits = first_line
            .trim()
            .parse::<usize>()
            .map_err(|e| IoError::InvalidData(format!("Invalid length: {}", e)))?;

        let mut words = Vec::new();
        let mut line = String::new();
        while buf_reader.read_line(&mut line)? > 0 {
            let hex_str = line.trim();
            if !hex_str.is_empty() {
                let word = u64::from_str_radix(hex_str, 16)
                    .map_err(|e| IoError::InvalidData(format!("Invalid hex: {}", e)))?;
                words.push(word);
            }
            line.clear();
        }

        let expected_words = len_bits.div_ceil(64);
        if words.len() != expected_words {
            return Err(IoError::InvalidData(format!(
                "Word count mismatch: expected {}, got {}",
                expected_words,
                words.len()
            )));
        }

        Ok(BitVec::from_words(words, len_bits))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::format::tests::with_metadata_version_2;
    use crate::test_scratch::scratch;
    use std::io::Cursor;

    #[test]
    fn bitvec_reads_v1_payload_with_reserved_byte() {
        let metadata = br#"{"type":"BitVec","len_bits":65,"version":1}"#;
        let mut file = b"GF2DATA\0\x01\x00\x01\x00".to_vec();
        file.extend_from_slice(&[0; 8]);
        file.extend_from_slice(&(metadata.len() as u32).to_le_bytes());
        file.extend_from_slice(&16u64.to_le_bytes());
        file.extend_from_slice(metadata);
        file.extend_from_slice(&[0xef, 0xcd, 0xab, 0x89, 0x67, 0x45, 0x23, 0x01]);
        file.extend_from_slice(&1u64.to_le_bytes());

        let expected = BitVec::from_words(vec![0x0123_4567_89ab_cdef, 1], 65);
        let mut encoded = Vec::new();
        expected.write_to(&mut encoded).unwrap();
        assert_eq!(encoded, file);

        for reserved in [0, 0x83] {
            file[11] = reserved;
            let header = Header::read_from(&mut file.as_slice()).unwrap();
            let mut rewritten = Vec::new();
            header.write_to(&mut rewritten).unwrap();
            assert_eq!(rewritten, file[..32]);
            assert_eq!(BitVec::read_from(&mut file.as_slice()).unwrap(), expected);
        }
    }

    #[test]
    fn rejects_another_metadata_version() {
        let mut file = Vec::new();
        BitVec::zeros(1).write_to(&mut file).unwrap();
        let file = with_metadata_version_2(file);
        assert!(matches!(
            BitVec::read_from(&mut file.as_slice()),
            Err(IoError::UnsupportedMetadataVersion(2))
        ));
    }

    #[test]
    fn test_bitvec_write_read_roundtrip_empty() {
        let original = BitVec::new();

        let mut buffer = Vec::new();
        original.write_to(&mut buffer).unwrap();

        let mut cursor = Cursor::new(buffer);
        let restored = BitVec::read_from(&mut cursor).unwrap();

        assert_eq!(original.len(), restored.len());
        assert_eq!(original, restored);
    }

    #[test]
    fn test_bitvec_write_read_roundtrip_single_bit() {
        let mut original = BitVec::new();
        original.push_bit(true);

        let mut buffer = Vec::new();
        original.write_to(&mut buffer).unwrap();

        let mut cursor = Cursor::new(buffer);
        let restored = BitVec::read_from(&mut cursor).unwrap();

        assert_eq!(original.len(), restored.len());
        assert_eq!(original.get(0), restored.get(0));
        assert_eq!(original, restored);
    }

    #[test]
    fn test_bitvec_write_read_roundtrip_one_word() {
        let mut original = BitVec::new();
        for i in 0..64 {
            original.push_bit(i % 3 == 0);
        }

        let mut buffer = Vec::new();
        original.write_to(&mut buffer).unwrap();

        let mut cursor = Cursor::new(buffer);
        let restored = BitVec::read_from(&mut cursor).unwrap();

        assert_eq!(original, restored);
    }

    #[test]
    fn test_bitvec_write_read_roundtrip_multiple_words() {
        let mut original = BitVec::new();
        for i in 0..200 {
            original.push_bit(i % 2 == 0);
        }

        let mut buffer = Vec::new();
        original.write_to(&mut buffer).unwrap();

        let mut cursor = Cursor::new(buffer);
        let restored = BitVec::read_from(&mut cursor).unwrap();

        assert_eq!(original.len(), restored.len());
        for i in 0..original.len() {
            assert_eq!(original.get(i), restored.get(i), "Bit {} mismatch", i);
        }
        assert_eq!(original, restored);
    }

    #[test]
    fn test_bitvec_write_read_roundtrip_not_word_aligned() {
        let mut original = BitVec::new();
        for i in 0..100 {
            original.push_bit(i % 5 == 0);
        }

        let mut buffer = Vec::new();
        original.write_to(&mut buffer).unwrap();

        let mut cursor = Cursor::new(buffer);
        let restored = BitVec::read_from(&mut cursor).unwrap();

        assert_eq!(original, restored);
    }

    #[test]
    fn test_bitvec_write_has_correct_header() {
        let mut bv = BitVec::new();
        for _ in 0..100 {
            bv.push_bit(true);
        }

        let mut buffer = Vec::new();
        bv.write_to(&mut buffer).unwrap();

        assert_eq!(&buffer[0..8], MAGIC_BYTES);

        let version = u16::from_le_bytes([buffer[8], buffer[9]]);
        assert_eq!(version, FORMAT_VERSION);

        assert_eq!(buffer[10], TypeTag::BitVec as u8);
    }

    #[test]
    fn test_bitvec_read_wrong_type() {
        let header = Header::new(TypeTag::BitMatrix, 50, 100);

        let mut buffer = Vec::new();
        header.write_to(&mut buffer).unwrap();
        buffer.resize(buffer.len() + 150, 0);

        let mut cursor = Cursor::new(buffer);
        let result = BitVec::read_from(&mut cursor);

        assert!(matches!(result, Err(IoError::InvalidData(_))));
    }

    #[test]
    fn rejects_incomplete_or_excess_hex_words() {
        for input in ["65\n1\n", "1\n1\n2\n"] {
            assert!(matches!(
                BitVec::read_hex(&mut input.as_bytes()),
                Err(IoError::InvalidData(_))
            ));
        }
    }

    #[test]
    fn test_bitvec_preserves_tail_masking() {
        let mut original = BitVec::new();
        for i in 0..100 {
            original.push_bit(i < 50);
        }

        let mut buffer = Vec::new();
        original.write_to(&mut buffer).unwrap();

        let mut cursor = Cursor::new(buffer);
        let restored = BitVec::read_from(&mut cursor).unwrap();

        assert_eq!(original.words(), restored.words());
    }

    #[test]
    fn test_bitvec_large() {
        let mut original = BitVec::zeros(10000);
        for i in (0..10000).step_by(7) {
            original.set(i, true);
        }

        let mut buffer = Vec::new();
        original.write_to(&mut buffer).unwrap();

        let mut cursor = Cursor::new(buffer);
        let restored = BitVec::read_from(&mut cursor).unwrap();

        assert_eq!(original, restored);
    }

    #[test]
    fn test_bitvec_file_roundtrip() {
        let mut original = BitVec::zeros(500);
        for i in (0..500).step_by(3) {
            original.set(i, true);
        }

        let scratch = scratch("gf2-bitvec");
        let temp_file = scratch.path().join("test_bitvec.gf2");
        original.save_to_file(&temp_file).unwrap();

        let restored = BitVec::load_from_file(&temp_file).unwrap();
        assert_eq!(original, restored);
    }

    #[test]
    fn test_bitvec_text_format() {
        let mut original = BitVec::new();
        for i in 0..100 {
            original.push_bit(i % 3 == 0);
        }

        let mut buffer = Vec::new();
        original
            .write_to_with_format(&mut buffer, super::super::SerializationFormat::Text)
            .unwrap();

        let text = String::from_utf8(buffer.clone()).unwrap();
        assert!(text.starts_with("100\n"));
        assert!(text.contains('0'));
        assert!(text.contains('1'));

        let mut cursor = Cursor::new(buffer);
        let restored = BitVec::read_text(&mut cursor).unwrap();

        assert_eq!(original, restored);
    }

    #[test]
    fn test_bitvec_hex_format() {
        let mut original = BitVec::new();
        for i in 0..128 {
            original.push_bit(i % 2 == 0);
        }

        let mut buffer = Vec::new();
        original
            .write_to_with_format(&mut buffer, super::super::SerializationFormat::Hex)
            .unwrap();

        let text = String::from_utf8(buffer.clone()).unwrap();
        assert!(text.starts_with("128\n"));
        assert!(text.chars().any(|c| c.is_ascii_hexdigit()));

        let mut cursor = Cursor::new(buffer);
        let restored = BitVec::read_hex(&mut cursor).unwrap();

        assert_eq!(original, restored);
    }

    #[test]
    fn test_bitvec_format_auto_detect() {
        let original = BitVec::from_bytes_le(&[0xAA, 0x55]);

        let mut binary_buf = Vec::new();
        original
            .write_to_with_format(&mut binary_buf, super::super::SerializationFormat::Binary)
            .unwrap();
        let mut cursor = Cursor::new(binary_buf);
        let restored_binary = BitVec::read_from_with_auto_detect(&mut cursor).unwrap();
        assert_eq!(original, restored_binary);

        let mut text_buf = Vec::new();
        original
            .write_to_with_format(&mut text_buf, super::super::SerializationFormat::Text)
            .unwrap();
        let mut cursor = Cursor::new(text_buf);
        let restored_text = BitVec::read_from_with_auto_detect(&mut cursor).unwrap();
        assert_eq!(original, restored_text);

        let mut hex_buf = Vec::new();
        original
            .write_to_with_format(&mut hex_buf, super::super::SerializationFormat::Hex)
            .unwrap();
        let mut cursor = Cursor::new(hex_buf);
        let restored_hex = BitVec::read_from_with_auto_detect(&mut cursor).unwrap();
        assert_eq!(original, restored_hex);
    }

    #[cfg(test)]
    mod proptests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn prop_bitvec_roundtrip(bytes in prop::collection::vec(any::<u8>(), 0..100)) {
                let original = BitVec::from_bytes_le(&bytes);

                let mut buffer = Vec::new();
                original.write_to(&mut buffer).unwrap();

                let mut cursor = Cursor::new(buffer);
                let restored = BitVec::read_from(&mut cursor).unwrap();

                prop_assert_eq!(original.len(), restored.len());
                prop_assert_eq!(original, restored);
            }

            #[test]
            fn prop_bitvec_preserves_all_bits(
                len in 0usize..1000,
                seed in any::<u64>()
            ) {
                let mut original = BitVec::zeros(len);
                for i in 0..len {
                    if (i as u64).wrapping_mul(seed) % 7 == 0 {
                        original.set(i, true);
                    }
                }

                let mut buffer = Vec::new();
                original.write_to(&mut buffer).unwrap();

                let mut cursor = Cursor::new(buffer);
                let restored = BitVec::read_from(&mut cursor).unwrap();

                prop_assert_eq!(original.len(), restored.len());
                for i in 0..len {
                    prop_assert_eq!(
                        original.get(i),
                        restored.get(i),
                        "Bit {} mismatch", i
                    );
                }
            }
        }
    }
}
