//! SIMD kernels for the gf2 workspace, among them logical bit operations, GF(p)
//! and GF(2^m) arithmetic, BCH encoding, LLR and modem arithmetic, and packed
//! F_3/F_5/F_7 bipedal operations. Unsafe and architecture-specific code is
//! confined to this crate.
//!
//! # Runtime dispatch
//!
//! Every kernel family follows one convention:
//!
//! - `detect() -> Option<_>` returns the accelerated bundle of function
//!   pointers, or the kernel itself where the family has one. It is `None`
//!   unless the target is x86_64 and the host reports every feature the
//!   bundle uses, drawn from AVX2, FMA, BMI2, PCLMULQDQ, VPCLMULQDQ, SSSE3,
//!   SSE4.1 and POPCNT. A portable bundle is the type's `portable()`.
//! - `detect` selects the kernels and caches nothing. The caller keeps the
//!   result, and no kernel probes the host again.
//! - The name of a function-pointer field ends in `_fn`.
//!
//! [`transpose::lane`] selects one named transpose kernel under the same
//! feature check. The pointers are safe to call because only `detect` and
//! `lane` publish them. A bundle whose methods reach vector code without a
//! check of their own is `non_exhaustive`, so holding one proves the
//! detection. The [`bipedal`] modules also expose `unsafe fn` entry points
//! with documented preconditions.

// The workspace denies unsafe code; this crate is its kernel layer.
#![allow(unsafe_code)]

/// Implements [`std::fmt::Debug`] for kernel tables, showing the listed fields
/// and omitting the kernel pointers.
macro_rules! table_debug {
    ($table:ident $({ $($field:ident),+ })?) => {
        impl std::fmt::Debug for $table {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_struct(stringify!($table))
                    $($(.field(stringify!($field), &self.$field))+)?
                    .finish_non_exhaustive()
            }
        }
    };
}

#[cfg(target_arch = "x86_64")]
mod x86;

pub mod bch_encode;
pub mod bipedal;
pub mod clmul_scalar;
#[cfg(any(test, feature = "test-support"))]
pub mod contract;
#[cfg(target_arch = "x86_64")]
pub mod cpu_features;
mod entry_check;
pub mod fp65537;
pub mod fp_generic;
pub mod fp_medium;
pub mod fp_medium_f64;
pub mod fp_medium_ple;
pub mod fp_small;
pub mod fp_small_f32;
pub mod fp_small_panel;
pub mod fp_small_ple;
pub mod gf256_region;
pub mod gf2m;
pub mod gf2m_batch;
pub mod gf2m_gemm;
pub mod gf2m_wide;
pub mod ldpc_lanes;
pub mod ldpc_layered;
pub mod ldpc_qc;
pub mod ldpc_signs;
pub mod llr;
pub mod m4rm;
pub mod mersenne;
pub mod modem;
pub mod prefetch;
#[cfg(test)]
mod prime_batch_tests;
pub mod shift_funnel;
mod table_rows;
pub mod transpose;

pub use clmul_scalar::clmul_u64_scalar;
pub use m4rm::m4rm_gray_build_scalar;
pub use prefetch::prefetch_read_l1;
pub use table_rows::{
    extend_table_rows_scalar, xor_product_rows_scalar, xor_sources_scalar,
    xor_table_rows_accumulate_scalar, xor_table_rows_indexed_scalar, xor_table_rows_scalar,
    ExtendTableRowsFn, ProductRows, XorProductRowsFn, XorTableRowsAccumulateFn, XorTableRowsFn,
    XorTableRowsIndexedFn,
};

/// Words one Harley-Seal carry-save block of [`LogicalFns::popcnt_csa_fn`]
/// folds: sixteen 256-bit vectors, 512 bytes.
///
/// A buffer shorter than one block reaches only the carry-save kernel's
/// per-vector remainder loop.
#[cfg(target_arch = "x86_64")]
pub const POPCOUNT_CSA_BLOCK_WORDS: usize = x86::popcount::CSA_BLOCK_WORDS;

/// Portable Gray-code table builder.
///
/// Builds an entire `table_size`-entry Gray-code table into `buffer`, given the
/// `valid_rows` contiguous panel rows of B in `panel` (each `stride_words` wide).
/// `buffer` and `panel` are laid out row-major with `stride_words` words per
/// entry/row. Entry 0 is the zero vector; entry `g` holds the XOR of panel rows
/// whose bit is set in binary index `g`. Only the first `valid_rows` panel rows
/// contribute (the rest are treated as absent, matching the M4RM tail panel).
///
/// # Panics
///
/// Panics if `table_size` is zero or not a power of two, if `table_size * stride_words`
/// or `valid_rows * stride_words` overflows `usize`, if `buffer` is smaller
/// than `table_size * stride_words`, or if `panel` is smaller than
/// `valid_rows * stride_words`.
pub type M4rmGrayBuildFn = fn(&mut [u64], &[u64], usize, usize, usize);

/// `(left, depth, groups, out)`: writes to `out[r]` the parities of left row
/// `r` against up to 64 transposed columns, bit `c` for column `c`, with zero
/// bits above the last column.
///
/// `left` holds rows of `depth` words, and `groups` is the layout
/// [`batched_parity_groups`] builds for the same `depth`. Runs in time
/// proportional to the number of rows times the number of group words.
///
/// # Panics
///
/// Panics if `depth` is zero or does not divide the lengths of `left` and
/// `groups`, if `groups` holds more than 64 columns, or if `out` is shorter
/// than the number of left rows.
pub type BatchedParityFn = fn(&[u64], usize, &[[u64; 4]], &mut [u64]);

/// Number of four-column groups in the next column block of the
/// [`BatchedParityFn`] layout: the largest power of two up to eight that is
/// at most `groups`.
pub(crate) fn batched_parity_block(groups: usize) -> usize {
    1 << groups.min(8).ilog2()
}

/// Lays out `columns`, consecutive transposed columns of `depth` words each,
/// for a [`BatchedParityFn`].
///
/// The columns, padded with zero columns to a multiple of four, split into
/// blocks of `b` four-column groups, `b` one of 8, 4, 2 and 1, largest first.
/// A block holds `depth` runs of `b` groups. Lane `l` of group `g` in run `p`
/// is word `p` of block column `b * l + g`, the order in which a reduction
/// tree over the block's group sums emits its parity bits.
///
/// # Panics
///
/// Panics if `depth` is zero or does not divide `columns.len()`, or if there
/// are more than 64 columns.
pub fn batched_parity_groups(columns: &[u64], depth: usize, groups: &mut Vec<[u64; 4]>) {
    assert!(
        depth > 0 && columns.len().is_multiple_of(depth),
        "batched_parity_groups: invalid depth"
    );
    let width = columns.len() / depth;
    assert!(width <= 64, "batched_parity_groups: more than 64 columns");
    let column = |c: usize, p: usize| if c < width { columns[c * depth + p] } else { 0 };
    groups.clear();
    groups.reserve(width.div_ceil(4) * depth);
    let mut start = 0;
    while start < width {
        let block = batched_parity_block((width - start).div_ceil(4));
        for p in 0..depth {
            groups.extend(
                (0..block).map(|g| std::array::from_fn(|l| column(start + block * l + g, p))),
            );
        }
        start += 4 * block;
    }
}

/// Set of accelerated logical operations. Each function must have identical
/// semantics to the scalar implementation (in-place dst modification, slice length min).
#[derive(Copy, Clone)]
pub struct LogicalFns {
    /// The bundle's vector width in u64 words.
    pub vector_words: usize,
    /// `dst[i] &= src[i]`.
    pub and_fn: fn(&mut [u64], &[u64]),
    /// `dst[i] |= src[i]`.
    pub or_fn: fn(&mut [u64], &[u64]),
    /// `dst[i] ^= src[i]`.
    pub xor_fn: fn(&mut [u64], &[u64]),
    /// XORs every source into `dst` in one pass per eight sources:
    /// `dst[i] ^= s₀[i] ^ s₁[i] ^ …` over the shortest of `dst` and the
    /// sources.
    pub xor_sources_fn: fn(&mut [u64], &[&[u64]]),
    /// See [`XorProductRowsFn`].
    pub xor_product_rows_fn: XorProductRowsFn,
    /// See [`ExtendTableRowsFn`].
    pub extend_table_rows_fn: ExtendTableRowsFn,
    /// See [`XorTableRowsFn`].
    pub xor_table_rows_fn: XorTableRowsFn,
    /// See [`XorTableRowsIndexedFn`].
    pub xor_table_rows_indexed_fn: XorTableRowsIndexedFn,
    /// See [`XorTableRowsAccumulateFn`].
    pub xor_table_rows_accumulate_fn: XorTableRowsAccumulateFn,
    /// `buf[i] = !buf[i]`.
    pub not_fn: fn(&mut [u64]),
    /// Counts the set bits.
    pub popcnt_fn: fn(&[u64]) -> u64,
    /// Counts the set bits of `lhs & rhs`.
    pub and_popcnt_fn: fn(&[u64], &[u64]) -> u64,
    /// Reports the parity of the set bits of `lhs & rhs` over the shorter
    /// slice by XOR-folding the intersection into one word and counting that
    /// word once.
    ///
    /// A comparator that `gf2-core`'s automatic dispatch does not select.
    /// `gf2-core`'s `tests/popcount_routes.rs` holds it to the low bit of
    /// every fused count.
    pub and_parity_fn: fn(&[u64], &[u64]) -> bool,
    /// Batched dot products for one output word of a packed matrix product.
    pub batched_parity_fn: BatchedParityFn,
    /// Counts set bits one word at a time with the scalar `POPCNT`
    /// instruction when the host reports it, and with the portable
    /// `u64::count_ones` lowering otherwise.
    ///
    /// This route holds no vector state and is a comparator that `gf2-core`'s
    /// automatic dispatch does not select. `gf2-core`'s
    /// `tests/popcount_routes.rs` holds it to the same counts as every other
    /// route.
    pub popcnt_scalar_fn: fn(&[u64]) -> u64,
    /// Counts set bits through a Harley-Seal carry-save loop over 512-byte
    /// blocks, counting every block remainder through the per-vector nibble
    /// lookup (`@/citation/Mula2018`).
    ///
    /// A comparator that `gf2-core`'s automatic dispatch does not select.
    pub popcnt_csa_fn: fn(&[u64]) -> u64,
    /// Counts the set bits of `lhs & rhs` through the same carry-save loop as
    /// [`Self::popcnt_csa_fn`], with each bit-plane ANDed from the two
    /// operands as it is loaded, so no temporary buffer exists.
    ///
    /// A comparator that `gf2-core`'s automatic dispatch does not select.
    pub and_popcnt_csa_fn: fn(&[u64], &[u64]) -> u64,
    /// Bit index of the first set bit.
    pub find_first_one_fn: fn(&[u64]) -> Option<usize>,
    /// Bit index of the first clear bit.
    pub find_first_zero_fn: fn(&[u64]) -> Option<usize>,
    /// Shifts the buffer towards higher indices by whole words.
    pub shift_left_words_fn: fn(&mut [u64], usize),
    /// Shifts the buffer towards lower indices by whole words.
    pub shift_right_words_fn: fn(&mut [u64], usize),
}

table_debug!(LogicalFns { vector_words });

/// The narrowest [`LogicalFns::vector_words`] over the bundles compiled for
/// the target, or `usize::MAX` where none is compiled.
#[cfg(target_arch = "x86_64")]
pub const MIN_VECTOR_WORDS: usize = x86::avx2::VECTOR_WORDS;

/// The narrowest [`LogicalFns::vector_words`] over the bundles compiled for
/// the target, or `usize::MAX` where none is compiled.
#[cfg(not(target_arch = "x86_64"))]
pub const MIN_VECTOR_WORDS: usize = usize::MAX;

/// Detect and return the best available logical function bundle.
pub fn detect() -> Option<LogicalFns> {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        return Some(x86::avx2::fns());
    }
    None
}

#[cfg(test)]
mod vector_width_tests {
    #[test]
    fn min_vector_words_is_the_width_of_the_compiled_bundle() {
        #[cfg(target_arch = "x86_64")]
        let width = super::x86::avx2::fns().vector_words;
        #[cfg(not(target_arch = "x86_64"))]
        let width = usize::MAX;
        assert_eq!(super::MIN_VECTOR_WORDS, width);
    }
}
