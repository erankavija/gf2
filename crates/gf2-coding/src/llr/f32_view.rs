//! `f32` views of `Llr` slices, so a caller's `f32` buffer reaches every
//! decoder entry point that takes `&[Llr]` without a copy.
//!
//! This module is gf2-coding's one exception to the rule that only the kernel
//! crates contain `unsafe`. It holds these two views and nothing else.
#![allow(unsafe_code)]

use super::Llr;

// `Llr` is `#[repr(transparent)]` over `f32`, so it has the size, alignment
// and bit validity of `f32`, and every `f32` value, NaN included, is a valid
// `Llr`. Each view covers the same values as its argument and takes over its
// borrow.
impl Llr {
    const LAYOUT_MATCHES_F32: () = assert!(
        core::mem::size_of::<Llr>() == core::mem::size_of::<f32>()
            && core::mem::align_of::<Llr>() == core::mem::align_of::<f32>(),
        "Llr must have the layout of f32"
    );

    /// Views `values` as LLRs, value `i` the LLR of bit `i`, without copying.
    ///
    /// # Examples
    ///
    /// A demodulator that writes `f32` LLRs hands its buffer to a decoder:
    ///
    /// ```
    /// use gf2_coding::ldpc::{LdpcCode, LdpcDecoder};
    /// use gf2_coding::llr::Llr;
    /// use gf2_coding::traits::SoftDecoder;
    /// use gf2_coding::CodeRate;
    ///
    /// let decoder = LdpcDecoder::new(LdpcCode::dvb_t2_short(CodeRate::Rate1_2));
    /// // The all-zero codeword, received with one unreliable wrong sign.
    /// let mut channel = vec![4.0f32; decoder.n()];
    /// channel[17] = -0.5;
    /// let codeword = decoder.decode_soft(Llr::from_f32_slice(&channel));
    /// assert_eq!(codeword.count_ones(), 0);
    /// ```
    #[must_use]
    pub fn from_f32_slice(values: &[f32]) -> &[Llr] {
        let () = Self::LAYOUT_MATCHES_F32;
        // SAFETY: `Llr` and `f32` share size, alignment and bit validity (see
        // the impl block); the result covers the same `values.len()` values
        // and borrows `values`.
        unsafe { core::slice::from_raw_parts(values.as_ptr().cast::<Llr>(), values.len()) }
    }

    /// Views `values` as writable LLRs without copying, as
    /// [`Self::from_f32_slice`].
    #[must_use]
    pub fn from_f32_slice_mut(values: &mut [f32]) -> &mut [Llr] {
        let () = Self::LAYOUT_MATCHES_F32;
        // SAFETY: as in `from_f32_slice`; every `Llr` written through the view
        // is a valid `f32`, and the result holds the unique borrow of `values`.
        unsafe { core::slice::from_raw_parts_mut(values.as_mut_ptr().cast::<Llr>(), values.len()) }
    }
}
