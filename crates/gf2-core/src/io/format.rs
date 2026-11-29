//! Constants and header types of the GF2DATA binary format.

/// Magic bytes at offset 0 of a GF2DATA file.
pub const MAGIC_BYTES: &[u8; 8] = b"GF2DATA\0";

/// Current format version
pub const FORMAT_VERSION: u16 = 1;

/// Fixed header size in bytes.
pub const HEADER_SIZE: usize = 32;

/// Header type byte naming the serialized data structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum TypeTag {
    /// `BitVec` payload.
    BitVec = 1,
    /// `BitMatrix` payload.
    BitMatrix = 2,
    /// `SpBitMatrix` payload.
    SpBitMatrix = 3,
    /// `SpBitMatrixDual` payload.
    SpBitMatrixDual = 4,
}

impl TypeTag {
    /// Tag with wire value `value`; `None` for an unassigned value.
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(TypeTag::BitVec),
            2 => Some(TypeTag::BitMatrix),
            3 => Some(TypeTag::SpBitMatrix),
            4 => Some(TypeTag::SpBitMatrixDual),
            _ => None,
        }
    }
}

/// Decoded fields of the fixed header.
#[derive(Debug, Clone)]
pub struct Header {
    /// Format version
    pub version: u16,
    /// Data structure type
    pub type_tag: TypeTag,
    /// Opaque byte at offset 11, preserved when a header is read and written.
    pub reserved_byte: u8,
    /// Length of JSON metadata in bytes
    pub metadata_len: u32,
    /// Length of binary payload in bytes
    pub data_len: u64,
}

impl Header {
    /// Header at [`FORMAT_VERSION`] with a zero reserved byte.
    pub fn new(type_tag: TypeTag, metadata_len: u32, data_len: u64) -> Self {
        Self {
            version: FORMAT_VERSION,
            type_tag,
            reserved_byte: 0,
            metadata_len,
            data_len,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_magic_bytes() {
        assert_eq!(MAGIC_BYTES.len(), 8);
        assert_eq!(MAGIC_BYTES, b"GF2DATA\0");
    }

    #[test]
    fn test_header_size() {
        assert_eq!(HEADER_SIZE, 32);
    }

    #[test]
    fn test_type_tag_values() {
        assert_eq!(TypeTag::BitVec as u8, 1);
        assert_eq!(TypeTag::BitMatrix as u8, 2);
        assert_eq!(TypeTag::SpBitMatrix as u8, 3);
        assert_eq!(TypeTag::SpBitMatrixDual as u8, 4);
    }

    #[test]
    fn test_type_tag_roundtrip() {
        for tag in [
            TypeTag::BitVec,
            TypeTag::BitMatrix,
            TypeTag::SpBitMatrix,
            TypeTag::SpBitMatrixDual,
        ] {
            let byte = tag as u8;
            assert_eq!(TypeTag::from_u8(byte), Some(tag));
        }
    }

    #[test]
    fn test_type_tag_invalid() {
        assert_eq!(TypeTag::from_u8(0), None);
        assert_eq!(TypeTag::from_u8(5), None);
        assert_eq!(TypeTag::from_u8(255), None);
    }

    #[test]
    fn test_header_creation() {
        let header = Header::new(TypeTag::BitVec, 100, 8000);

        assert_eq!(header.version, FORMAT_VERSION);
        assert_eq!(header.type_tag, TypeTag::BitVec);
        assert_eq!(header.metadata_len, 100);
        assert_eq!(header.data_len, 8000);
        assert_eq!(header.reserved_byte, 0);
    }
}
