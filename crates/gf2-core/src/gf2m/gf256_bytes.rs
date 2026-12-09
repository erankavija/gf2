//! Zero-copy views between byte-carrier elements and their coefficient bytes.
#![allow(unsafe_code)]

use super::gf256::Gf2mByte;
use super::Gf2mWideConfig;
use core::mem::ManuallyDrop;

// A transparent u8 and a zero-sized marker give Self the layout and Rust
// bit validity of u8. Canonical field coefficients are a mathematical
// precondition only. Each view preserves the input borrow or ownership.
impl<Cfg: Gf2mWideConfig<1>> Gf2mByte<Cfg> {
    const LAYOUT_MATCHES_U8: () = {
        let _ = Self::MASK;
        assert!(
            core::mem::size_of::<Self>() == 1 && core::mem::align_of::<Self>() == 1,
            "Gf2mByte must have the layout of u8"
        );
    };

    fn validate_bytes(bytes: &[u8]) {
        if Cfg::M < 8 {
            assert!(
                bytes.iter().all(|&b| b <= Self::MASK),
                "byte exceeds field degree"
            );
        }
    }

    /// Views `bytes` as elements, byte `i` holding the coefficients of
    /// element `i`, without copying.
    ///
    /// # Panics
    ///
    /// Panics if any byte is at least `2^Cfg::M`. Checking takes linear time
    /// below degree eight and constant time at degree eight.
    ///
    /// # Examples
    ///
    /// A caller holding a byte buffer runs the element API over it in place:
    ///
    /// ```
    /// use gf2_core::gf2m::{Gf256, Gf2mWideConfig};
    ///
    /// struct Aes;
    /// impl Gf2mWideConfig<1> for Aes {
    ///     const M: usize = 8;
    ///     const MODULUS: [u64; 1] = [0x1b];
    /// }
    ///
    /// let mut buffer = vec![0x57u8, 0x01, 0x00];
    /// for element in Gf256::<Aes>::from_byte_slice_mut(&mut buffer) {
    ///     *element *= Gf256::new(0x83);
    /// }
    /// assert_eq!(buffer, [0xc1, 0x83, 0x00]);
    /// ```
    #[must_use]
    pub fn from_byte_slice(bytes: &[u8]) -> &[Self] {
        Self::validate_bytes(bytes);
        Self::from_byte_slice_unchecked(bytes)
    }

    /// As [`Self::from_byte_slice`], in constant time. The caller must ensure
    /// every byte is below `2^Cfg::M` for meaningful field arithmetic.
    #[must_use]
    pub fn from_byte_slice_unchecked(bytes: &[u8]) -> &[Self] {
        let () = Self::LAYOUT_MATCHES_U8;
        // SAFETY: see the impl block; `u8` and `Self` share layout and every
        // byte is a valid Rust representation.
        unsafe { core::slice::from_raw_parts(bytes.as_ptr().cast::<Self>(), bytes.len()) }
    }

    /// Views `bytes` as writable elements without copying, as
    /// [`Self::from_byte_slice`].
    ///
    /// # Panics
    ///
    /// Panics if any byte is at least `2^Cfg::M`.
    #[must_use]
    pub fn from_byte_slice_mut(bytes: &mut [u8]) -> &mut [Self] {
        Self::validate_bytes(bytes);
        Self::from_byte_slice_mut_unchecked(bytes)
    }

    /// As [`Self::from_byte_slice_mut`], in constant time. The caller must ensure
    /// every byte is below `2^Cfg::M` for meaningful field arithmetic.
    #[must_use]
    pub fn from_byte_slice_mut_unchecked(bytes: &mut [u8]) -> &mut [Self] {
        let () = Self::LAYOUT_MATCHES_U8;
        // SAFETY: see the impl block; the result holds the unique borrow.
        unsafe { core::slice::from_raw_parts_mut(bytes.as_mut_ptr().cast::<Self>(), bytes.len()) }
    }

    /// Views `elements` as their coefficient bytes, one per element, without
    /// copying.
    #[must_use]
    pub fn as_byte_slice(elements: &[Self]) -> &[u8] {
        let () = Self::LAYOUT_MATCHES_U8;
        // SAFETY: see the impl block.
        unsafe { core::slice::from_raw_parts(elements.as_ptr().cast::<u8>(), elements.len()) }
    }

    /// Views `elements` as writable coefficient bytes without copying. Every
    /// byte is an element at degree eight, so any write keeps the slice valid.
    ///
    /// Rejected at compile time below degree eight, where a write can store a
    /// byte that is not an element; use [`Self::as_byte_slice_mut_unchecked`]
    /// there.
    ///
    /// ```compile_fail
    /// # use gf2_core::gf2m::{Gf2mByte, Gf2mWideConfig};
    /// # struct Gf16;
    /// # impl Gf2mWideConfig<1> for Gf16 {
    /// #     const M: usize = 4;
    /// #     const MODULUS: [u64; 1] = [0x3];
    /// # }
    /// # let mut elements = [Gf2mByte::<Gf16>::new(1)];
    /// # let _ = Gf2mByte::as_byte_slice_mut(&mut elements);
    /// ```
    #[must_use]
    pub fn as_byte_slice_mut(elements: &mut [Self]) -> &mut [u8] {
        const { assert!(Cfg::M == 8, "as_byte_slice_mut requires degree 8") };
        Self::as_byte_slice_mut_unchecked(elements)
    }

    /// As [`Self::as_byte_slice_mut`], at every degree. The caller must leave
    /// each byte below `2^Cfg::M`; otherwise later arithmetic on the elements
    /// gives unspecified results.
    #[must_use]
    pub fn as_byte_slice_mut_unchecked(elements: &mut [Self]) -> &mut [u8] {
        let () = Self::LAYOUT_MATCHES_U8;
        // SAFETY: see the impl block; the result holds the unique borrow.
        unsafe {
            core::slice::from_raw_parts_mut(elements.as_mut_ptr().cast::<u8>(), elements.len())
        }
    }

    /// Takes over the allocation of `bytes` as a vector of elements, without
    /// copying, so a byte buffer becomes a [`crate::field::FieldVec`] or the
    /// storage of a [`crate::field::matrix::FieldMatrix`] in place.
    ///
    /// # Panics
    ///
    /// Panics if any byte is at least `2^Cfg::M`. Checking takes linear time
    /// below degree eight and constant time at degree eight.
    ///
    /// # Examples
    ///
    /// ```
    /// use gf2_core::field::matrix::{gemm, FieldMatrix};
    /// use gf2_core::gf2m::{Gf256, Gf2mWideConfig};
    ///
    /// struct Aes;
    /// impl Gf2mWideConfig<1> for Aes {
    ///     const M: usize = 8;
    ///     const MODULUS: [u64; 1] = [0x1b];
    /// }
    ///
    /// let storage = vec![0x02u8, 0x03, 0x01, 0x02];
    /// let m = FieldMatrix::from_row_major(2, 2, Gf256::<Aes>::from_byte_vec(storage).into());
    /// let square = gemm(&m, &m);
    /// let bytes = Gf256::into_byte_vec(square.into_row_major().into());
    /// assert_eq!(bytes, [0x07, 0x00, 0x00, 0x07]);
    /// ```
    #[must_use]
    pub fn from_byte_vec(bytes: Vec<u8>) -> Vec<Self> {
        Self::validate_bytes(&bytes);
        Self::from_byte_vec_unchecked(bytes)
    }

    /// As [`Self::from_byte_vec`], in constant time. The caller must ensure
    /// every byte is below `2^Cfg::M` for meaningful field arithmetic.
    #[must_use]
    pub fn from_byte_vec_unchecked(bytes: Vec<u8>) -> Vec<Self> {
        let () = Self::LAYOUT_MATCHES_U8;
        let mut bytes = ManuallyDrop::new(bytes);
        // SAFETY: see the impl block; the allocation was made for `u8`, whose
        // size and alignment `Self` shares, so it is released correctly as a
        // `Vec<Self>` of the same length and capacity. `bytes` is not dropped.
        unsafe {
            Vec::from_raw_parts(
                bytes.as_mut_ptr().cast::<Self>(),
                bytes.len(),
                bytes.capacity(),
            )
        }
    }

    /// Takes over the allocation of `elements` as their coefficient bytes,
    /// without copying.
    #[must_use]
    pub fn into_byte_vec(elements: Vec<Self>) -> Vec<u8> {
        let () = Self::LAYOUT_MATCHES_U8;
        let mut elements = ManuallyDrop::new(elements);
        // SAFETY: as in `from_byte_vec`, with the roles of the types swapped.
        unsafe {
            Vec::from_raw_parts(
                elements.as_mut_ptr().cast::<u8>(),
                elements.len(),
                elements.capacity(),
            )
        }
    }
}
