//! Byte views of `Gf256` storage, so callers and the GF(2^8) hooks hand
//! element storage to byte buffers and the byte-region kernels without
//! copying.
//!
//! This module is the one exception to gf2-core's rule that only the kernel
//! crates contain `unsafe`, by owner decision of 2026-11-10: the orphan rule
//! keeps the field arithmetic of a one-byte element in gf2-core, and the byte
//! kernels take the element storage without a copy. It holds the slice and
//! `Vec` views between `Gf256<Cfg>` and `u8` and nothing else.
#![allow(unsafe_code)]

use super::gf256::Gf256;
use super::Gf2mWideConfig;
use core::mem::ManuallyDrop;

// `Gf256<Cfg>` is `#[repr(transparent)]` over its `u8` value; its only other
// field is a zero-sized `PhantomData`, so it has the size, alignment and bit
// validity of `u8`, and every `u8` bit pattern is a valid element: the
// polynomial-basis coefficients of an element of GF(2^8). Each view below
// covers the same bytes as its argument and takes over its borrow or
// ownership.
impl<Cfg: Gf2mWideConfig<1>> Gf256<Cfg> {
    const LAYOUT_MATCHES_U8: () = assert!(
        core::mem::size_of::<Self>() == 1 && core::mem::align_of::<Self>() == 1,
        "Gf256 must have the layout of u8"
    );

    /// Views `bytes` as elements, byte `i` holding the coefficients of
    /// element `i`, without copying.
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
        let () = Self::DEGREE_IS_8;
        let () = Self::LAYOUT_MATCHES_U8;
        // SAFETY: see the impl block; `u8` and `Self` share layout and every
        // byte is a valid element.
        unsafe { core::slice::from_raw_parts(bytes.as_ptr().cast::<Self>(), bytes.len()) }
    }

    /// Views `bytes` as writable elements without copying, as
    /// [`Self::from_byte_slice`].
    #[must_use]
    pub fn from_byte_slice_mut(bytes: &mut [u8]) -> &mut [Self] {
        let () = Self::DEGREE_IS_8;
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

    /// Views `elements` as writable coefficient bytes without copying; any
    /// byte written leaves a valid element.
    #[must_use]
    pub fn as_byte_slice_mut(elements: &mut [Self]) -> &mut [u8] {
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
        let () = Self::DEGREE_IS_8;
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
