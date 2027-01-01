//! Scoped algorithm choices for tests and comparisons.
//!
//! A forced route bypasses automatic selection while preserving its result.
//! Pass [`Routes`] to a free function here, [borrow](Routes::on) a matrix or
//! [move](Routes::own) it into a consuming call. The same choices apply
//! throughout nested operations. Other calls and tuning profiles are unaffected.
//!
//! Named reference algorithms also include
//! [Keller–Gehrig](crate::field::matrix::FieldMatrix::charpoly_keller_gehrig)
//! and [cubic characteristic polynomial](crate::field::matrix::FieldMatrix::charpoly_cubic),
//! [NTT multiplication](crate::field::FieldPoly::mul_ntt),
//! [fast division](crate::field::FieldPoly::div_rem_fast),
//! [series inversion](crate::field::FieldPoly::invert_series),
//! [subproduct evaluation](crate::field::poly::batch_evaluate_subproduct) and
//! [Horner evaluation](crate::field::FieldPoly::eval_batch).

use crate::alg::m4rm::{self, M4rmScheduleRoute};
use crate::alg::rref::{
    self, OrderedEliminationError, OrderedEliminationResult, PivotOrder, Rref, TableSchedule,
};
use crate::bitpoly::BitPoly;
pub use crate::compute::row_strips::RowStrips;
#[cfg(not(verify_lean))]
use crate::field::panel_gemm::PanelThreshold;
use crate::field::{
    matrix::{self, FieldMatrix, MatView, MatViewMut},
    ple::Ple,
    sparse_matrix::SpFieldMatrix,
    triangular, winograd, FieldPoly, FieldVec, FiniteField,
};
use crate::gf2m::{wide, Gf256GemmBlocking, Gf2mField};
use crate::kernels::ops;
use crate::matrix::{BitMatrix, MatvecRoute};
#[cfg(not(verify_lean))]
use crate::matrix_like::MatrixLike;
use crate::sparse::{SpBitMatrix, SpBitMatrixBlockCsr};
#[cfg(feature = "simd")]
use crate::tuning::MontgomeryGemm;
use crate::tuning::{ExactTile, SkinnyOutputGemm, SkinnyOutputRoute};
use crate::BitVec;
#[cfg(feature = "simd")]
use std::num::NonZeroU32;
use std::num::NonZeroUsize;

/// Presentation of a tower matrix operation. For tests and comparisons,
/// bypass automatic selection while preserving the field result.
/// Conversion costs O(d) coordinate moves per entry for a permutation
/// and O(d²) prime operations per entry for a general basis at degree d.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TowerPresentation {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Recurse in the tower's own basis.
    Native,
    /// Skip the shape and conversion budget tests. A carrier without a
    /// configured, usable flat map still runs in its own basis.
    Flat,
}

/// Reduction of an owned Karatsuba panel product. For tests and comparisons,
/// bypass automatic selection with the same result and O(d²) base operations
/// per output entry at relative degree d.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KaratsubaFold {
    /// Follow ordinary dispatch, using signed additions when eligible.
    #[default]
    Automatic,
    /// Reduce by general multiply-adds, even for signed moduli. This
    /// leaves panel admission and the Karatsuba threshold unchanged.
    General,
}

/// Staged operand pairs per wave of parallel Karatsuba above relative degree
/// two. The cap combines with the minimum product count for batch admission.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PanelBatchCap {
    /// When batching is admitted, submit each full terminal group of three
    /// or six products.
    #[default]
    Automatic,
    /// Stage at most this many pairs per wave. A cap below the minimum
    /// product count runs the base products one at a time.
    AtMost(NonZeroUsize),
}

/// Packed working-set limit for skinny product admission.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SkinnyBytes {
    /// Use the field's structural cache bound.
    #[default]
    Automatic,
    /// Admit a packed operand or tables of at most this many bytes.
    AtMost(NonZeroUsize),
}

/// Whole products over odd byte primes. For tests and comparisons, bypass
/// automatic scalar selection while preserving the result and O(m·k·n) work.
/// Vector kernels retain priority.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BytePrimeKernel {
    /// Follow ordinary dispatch: without a vector byte kernel, pack both
    /// operands to bytes and compute one output per dot (lane width 1).
    ///
    /// The register block shares each left load across its four block columns
    /// but reads both operands as 64-bit words. Bytes fit eight times as many
    /// coefficients in L1d and L2, and their products accumulate in 32-bit
    /// sums. An indication on a Ryzen 9 5900X (32 KiB L1d, 512 KiB L2) favours
    /// packed bytes for primes 7 and 251 at orders 64 and 256, with one worker
    /// in a release build without `simd` (@/issue/d0c9e195).
    #[default]
    Automatic,
    /// Use the integer register block in place of packed scalar dots.
    PortableRegisterBlock,
}

/// Scheduling of concurrent coefficient products over byte primes.
/// The same byte row-panel kernel runs on either schedule. A single worker,
/// incompatible product widths or an unavailable kernel prevent row splitting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BytePrimeBatch {
    /// Split only when whole products leave a partial wave and the
    /// batch has more L2-sized chunks of work than products.
    #[default]
    Automatic,
    /// Schedule one task per product.
    Products,
    /// Pack concurrently and divide the combined rows among the workers,
    /// even if whole products already fill the pool.
    SplitRows,
}

/// Sparse multiplication algorithm in the presentation selected by
/// [`SpFieldMatrix::matmul`], including a flat tower presentation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SparseProduct {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Skip packed powers, bounded convolution and the pair-count test.
    /// Use a decoded power table if the presentation, drop-free carrier,
    /// operand logs and table budget permit it. Otherwise use carrier arithmetic.
    Table,
    /// Multiply each pair in the carrier, skipping packed and table products.
    Carrier,
    /// Skip packed powers and bounded convolution. The pair-count test then
    /// chooses between a decoded power table and carrier arithmetic.
    Unpacked,
}

/// Reference algorithms for forward [`SpFieldMatrix::matvec`] and
/// [`SpFieldMatrix::matmat`] products in the selected presentation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SparseForward {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Skip packed convolution, including that of a flat tower presentation.
    /// This preserves any packed-power route. A one-byte
    /// [table budget](Routes::with_table_budget) also excludes packed powers.
    Native,
}

/// Software prefetch in [`SpBitMatrixBlockCsr::matvec`]. The result is
/// independent of the choice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlockCsrPrefetch {
    /// Follow the ordinary schedule, which issues no hint.
    #[default]
    Automatic,
    /// On x86_64, hint the input word of the entry this many places later in
    /// the same row. Rows of at most this many entries issue no hint.
    Lookahead(NonZeroUsize),
}

/// How sparse RREF scales pivot rows. The result is independent of the product route.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PivotProducts {
    /// Use direct products for quadratic extensions and the batch hook elsewhere.
    #[default]
    Automatic,
    /// Multiply each pivot entry separately.
    Direct,
    /// Offer pivot scaling to the field's batch hook.
    Batch,
}

/// Leading columns eligible for the shortest pivot row in sparse RREF.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PivotWindow {
    /// Follow ordinary dispatch, which admits all columns.
    #[default]
    Automatic,
    /// Search from the leftmost lead through that column plus the given
    /// offset, inclusive. Zero limits each pivot to the leftmost lead.
    Within(usize),
}

/// Matrix inversion from the factors of one elimination. For tests and
/// comparisons, bypass automatic selection with the same result and O(n³) work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DenseInverse {
    /// Follow ordinary dispatch: solve on the identity, or keep the factors
    /// of an admitted prime field in f64 panels. Against the other route it
    /// needs the same leading number of products and inverts one pivot per
    /// row instead of one per cell of a leaf.
    #[default]
    Automatic,
    /// Invert both triangular factors and multiply the inverses.
    TriangularFactors,
}

/// Inversion of a bit matrix. For tests and comparisons, bypass the order test
/// of [`invert_route`](crate::alg::gauss::invert_route) with the same result
/// and O(n³/64) word operations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BitInverse {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Eliminate one column at a time.
    Scalar,
    /// Eliminate blocks of columns through combination tables.
    M4ri,
}

/// Kernels of the bit operations that bind once per word width: the XOR and
/// population counts of [`ops`]'s `resolve_*` functions and the combination
/// tables built on them. For tests and comparisons, bypass the structural
/// threshold with the same result and number of word operations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BitBackend {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Use the portable kernels at every width.
    Scalar,
    /// Use the detected SIMD kernels from this many words, zero for every
    /// width, and the portable ones below. A host or build without the
    /// kernels uses the portable ones throughout.
    SimdFrom(usize),
}

/// One extent of a grouped choice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Extent {
    /// Follow ordinary dispatch, given the other extents.
    #[default]
    Automatic,
    /// Use this extent.
    Exactly(NonZeroUsize),
}

impl Extent {
    #[inline]
    pub(crate) fn value(self) -> Option<usize> {
        self.nonzero().map(NonZeroUsize::get)
    }

    #[inline]
    pub(crate) fn nonzero(self) -> Option<NonZeroUsize> {
        match self {
            Self::Automatic => None,
            Self::Exactly(extent) => Some(extent),
        }
    }

    const fn assert_at_most(self, max: usize) {
        if let Self::Exactly(extent) = self {
            assert!(extent.get() <= max, "extent exceeds the kernel's limit");
        }
    }
}

/// Geometry of the grouped table product of bit matrices. For tests and
/// comparisons, replace each given extent of
/// [`m4rm_schedule_route`](m4rm::m4rm_schedule_route) with the same result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct M4rmShape {
    pub(crate) table_width: Extent,
    pub(crate) table_count: Extent,
    pub(crate) row_block: Extent,
}

impl M4rmShape {
    /// Follow ordinary dispatch in every extent.
    pub const AUTOMATIC: Self = Self {
        table_width: Extent::Automatic,
        table_count: Extent::Automatic,
        row_block: Extent::Automatic,
    };

    /// Index each table by this many inner columns.
    ///
    /// # Panics
    ///
    /// Panics if a table index above 8 bits is requested.
    #[must_use]
    pub const fn with_table_width(mut self, bits: Extent) -> Self {
        bits.assert_at_most(gf2_kernels_simd::ProductRows::MAX_WIDTH);
        self.table_width = bits;
        self
    }

    /// Apply up to this many tables per pass.
    ///
    /// # Panics
    ///
    /// Panics if more than 8 tables are requested.
    #[must_use]
    pub const fn with_table_count(mut self, tables: Extent) -> Self {
        tables.assert_at_most(gf2_kernels_simd::ProductRows::MAX_TABLES);
        self.table_count = tables;
        self
    }

    /// Rebuild the tables after this many output rows. Automatic row strips
    /// charge each strip for its builds, so this can change their number.
    #[must_use]
    pub const fn with_row_block(mut self, rows: Extent) -> Self {
        self.row_block = rows;
        self
    }
}

/// Row-strip selection for bit-matrix products using the current Rayon pool
/// with `parallel`. Admitted skinny parity products run serially.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum M4rmSplit {
    /// Use the structural strip minimum and pool hand-over rule.
    #[default]
    Automatic,
    /// Take the most strips, up to one per worker, whose estimated output
    /// traffic each reaches this many bytes. Charge a read and a write per
    /// table group, or one write for direct row XOR with a single inner
    /// column. This replaces the structural minimum and hand-over rule.
    /// Run serially if fewer than two strips qualify.
    AtLeastWorkerBytes(NonZeroUsize),
}

/// Bit-sliced Karatsuba products over binary fields of degree 8 and above.
/// For tests and comparisons, bypass the order test with the same result. The
/// carrier, field and enclosing-batch conditions remain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SlicedProduct {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Skip the sliced product.
    Baseline,
    /// Slice from this smallest dimension. Degree 8 needs a square whose order
    /// is a multiple of 64, and splits it over the pool at any amount of work.
    FromOrder(NonZeroUsize),
}

/// Shape limits and slab size of an automatically admitted narrow product.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SkinnyLimits {
    pub(crate) min_rows: Extent,
    pub(crate) min_inner: Extent,
    pub(crate) min_cols: Extent,
    pub(crate) max_cols: Extent,
    pub(crate) slab_bytes: Extent,
}

impl SkinnyLimits {
    /// Follow ordinary dispatch in every extent.
    pub const AUTOMATIC: Self = Self {
        min_rows: Extent::Automatic,
        min_inner: Extent::Automatic,
        min_cols: Extent::Automatic,
        max_cols: Extent::Automatic,
        slab_bytes: Extent::Automatic,
    };

    /// Accept products from this many output rows.
    #[must_use]
    pub const fn with_min_rows(mut self, rows: Extent) -> Self {
        self.min_rows = rows;
        self
    }

    /// Accept products from this inner dimension.
    #[must_use]
    pub const fn with_min_inner(mut self, inner: Extent) -> Self {
        self.min_inner = inner;
        self
    }

    /// Accept products from this many output columns.
    #[must_use]
    pub const fn with_min_cols(mut self, cols: Extent) -> Self {
        self.min_cols = cols;
        self
    }

    /// Accept products up to this many output columns. Mersenne31 also uses it
    /// as the width of its column panels.
    #[must_use]
    pub const fn with_max_cols(mut self, cols: Extent) -> Self {
        self.max_cols = cols;
        self
    }

    /// Size Mersenne31 panels and Newton–John table slabs by this many bytes.
    #[must_use]
    pub const fn with_slab_bytes(mut self, bytes: Extent) -> Self {
        self.slab_bytes = bytes;
        self
    }
}

/// Kernels for products with few output columns, including fused updates. For
/// tests and comparisons, bypass automatic admission with the same result. The
/// carrier, backend, layout and storage conditions still apply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SkinnyOutput {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Use the field's baseline product.
    Baseline,
    /// Admit by shape and byte budget.
    Admit(SkinnyLimits),
    /// Bypass shape and packed working-set admission. Forced parity skips
    /// the cache budget. Newton–John uses the slab budget with room for at
    /// least one word's table.
    Force {
        /// Output columns per tile, where the kernel tiles its output.
        tile_cols: Extent,
        /// Bytes per Mersenne31 panel or Newton–John table slab.
        slab_bytes: Extent,
    },
}

impl SkinnyOutput {
    /// Apply this route with the configured packed working-set limit.
    #[inline]
    pub(crate) fn over(self, max_bytes: Option<NonZeroUsize>) -> SkinnyOutputGemm {
        let ordinary = SkinnyOutputGemm {
            max_bytes,
            ..Default::default()
        };
        match self {
            Self::Automatic => ordinary,
            Self::Baseline => SkinnyOutputGemm {
                route: SkinnyOutputRoute::Baseline,
                ..ordinary
            },
            Self::Admit(limits) => SkinnyOutputGemm {
                route: SkinnyOutputRoute::Auto,
                min_rows: limits.min_rows.nonzero(),
                min_inner: limits.min_inner.nonzero(),
                min_cols: limits.min_cols.nonzero(),
                max_cols: limits.max_cols.nonzero(),
                slab_bytes: limits.slab_bytes.nonzero(),
                ..ordinary
            },
            Self::Force {
                tile_cols,
                slab_bytes,
            } => SkinnyOutputGemm {
                route: SkinnyOutputRoute::ForceSkinny,
                max_cols: tile_cols.nonzero(),
                slab_bytes: slab_bytes.nonzero(),
                ..ordinary
            },
        }
    }
}

/// Concurrency of the base products and transforms of coefficient panels. For
/// tests and comparisons, replace each given limit with the same result.
/// The pool width, batch cap and hooks of the base field still apply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PanelSchedule {
    pub(crate) min_products: Extent,
    pub(crate) recursive_grain: Extent,
    pub(crate) min_transform_bytes: Extent,
}

impl PanelSchedule {
    /// Follow ordinary dispatch in every limit.
    pub const AUTOMATIC: Self = Self {
        min_products: Extent::Automatic,
        recursive_grain: Extent::Automatic,
        min_transform_bytes: Extent::Automatic,
    };

    /// Batch groups of at least this many independent base products and stream
    /// smaller ones. One counts as two, and `usize::MAX` streams every group.
    #[must_use]
    pub const fn with_min_products(mut self, products: Extent) -> Self {
        self.min_products = products;
        self
    }

    /// Batch recursive Karatsuba products from this many vector chunks,
    /// `m·n·⌈k/lanes⌉`, per base product. One batches all of them.
    #[must_use]
    pub const fn with_recursive_grain(mut self, chunks: Extent) -> Self {
        self.recursive_grain = chunks;
        self
    }

    /// Run the point evaluation and folding of a batch on the pool from this
    /// many bytes in the larger base operand, one for every batch. Compact
    /// evaluation shares the pool under the same limit.
    #[must_use]
    pub const fn with_min_transform_bytes(mut self, bytes: Extent) -> Self {
        self.min_transform_bytes = bytes;
        self
    }
}

/// Kernel of a whole product over a Montgomery prime that no specialized
/// kernel serves. For tests and comparisons, bypass automatic selection with
/// the same result. Exactness bounds and missing CPU support still select the
/// integer block.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MontgomeryKernel {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Use the integer register block.
    Integer,
    /// Use full-length balanced digits at every nonempty shape.
    Digits,
    /// Admit
    /// full register tiles whose smaller packed operand, `8·min(m, n)·k` bytes,
    /// reaches this footprint.
    Admit(Extent),
}

/// Register tile of a digit product. The tile also sets the shapes that
/// ordinary admission accepts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DigitTile {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Use this tile.
    Exactly(ExactTile),
}

/// Kernel and packing of a digit product over a Montgomery prime. For tests
/// and comparisons, replace each given choice with the same result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MontgomeryProduct {
    kernel: MontgomeryKernel,
    tile: DigitTile,
    panel_group: Extent,
    digit_width: Extent,
}

impl MontgomeryProduct {
    /// Follow ordinary dispatch in every choice.
    pub const AUTOMATIC: Self = Self {
        kernel: MontgomeryKernel::Automatic,
        tile: DigitTile::Automatic,
        panel_group: Extent::Automatic,
        digit_width: Extent::Automatic,
    };

    /// Select the kernel.
    #[must_use]
    pub const fn with_kernel(mut self, kernel: MontgomeryKernel) -> Self {
        self.kernel = kernel;
        self
    }

    /// Select the register tile.
    #[must_use]
    pub const fn with_tile(mut self, tile: DigitTile) -> Self {
        self.tile = tile;
        self
    }

    /// Visit this many right micropanels per left one.
    #[must_use]
    pub const fn with_panel_group(mut self, panels: Extent) -> Self {
        self.panel_group = panels;
        self
    }

    /// Split full-length words into digits of this many bits. A width that is
    /// inexact at the inner dimension selects the integer block.
    #[must_use]
    pub const fn with_digit_width(mut self, bits: Extent) -> Self {
        self.digit_width = bits;
        self
    }

    /// Resolve the selected route and packing choices.
    #[cfg(feature = "simd")]
    pub(crate) fn resolve(self) -> MontgomeryGemm {
        let mut options = MontgomeryGemm::default();
        use crate::tuning::MontgomeryGemmRoute as Route;
        match self.kernel {
            MontgomeryKernel::Automatic => {}
            MontgomeryKernel::Integer => options.route = Route::Integer,
            MontgomeryKernel::Digits => options.route = Route::Digits,
            MontgomeryKernel::Admit(bytes) => {
                options.route = Route::Auto;
                options.min_operand_bytes = bytes.nonzero();
            }
        }
        if let DigitTile::Exactly(tile) = self.tile {
            options.tile = tile;
        }
        options.panel_group = self.panel_group.nonzero();
        if let Extent::Exactly(bits) = self.digit_width {
            // Saturation keeps an unrepresentable width inexact.
            options.digit_width = Some(bits.try_into().unwrap_or(NonZeroU32::MAX));
        }
        options
    }
}

/// Row stride of a right operand of bytes. For tests and comparisons, bypass
/// automatic selection with the same result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Gf256Padding {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Store the rows without padding.
    Unpadded,
    /// Pad each row by this many cache lines, and by one more where the rows
    /// would share a cache set. Rows that are no whole number of kernel strips,
    /// and paddings of more lines than the L2 cache has sets, follow ordinary
    /// dispatch.
    Lines(NonZeroUsize),
}

/// Widest column window of the byte panel kernel in a PLE decomposition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BytePanelLane {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Leave byte primes without the kernel. Matrices from the
    /// [resident order](crate::tuning::PrimeRouteSelectors::resident_min_order)
    /// are then factored in binary64.
    Disabled,
    /// Use the kernel up to this many columns.
    MaxCols(NonZeroUsize),
}

/// Column windows of a PLE decomposition and of the elimination that shares
/// them. For tests and comparisons, replace each given width of
/// [`ple_panel_route`](crate::field::ple::ple_panel_route) and
/// [`ple_base_route`](crate::field::ple::ple_base_route) with the same result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PleShape {
    pub(crate) panel_base: Extent,
    pub(crate) scalar_base: Extent,
    pub(crate) byte_lane: BytePanelLane,
    pub(crate) u16_lane: Extent,
}

impl PleShape {
    /// Follow ordinary dispatch in every width.
    pub const AUTOMATIC: Self = Self {
        panel_base: Extent::Automatic,
        scalar_base: Extent::Automatic,
        byte_lane: BytePanelLane::Automatic,
        u16_lane: Extent::Automatic,
    };

    /// Give windows of up to this many columns to a panel kernel, and walk
    /// wider ones in blocks of this width.
    #[must_use]
    pub const fn with_panel_base(mut self, cols: Extent) -> Self {
        self.panel_base = cols;
        self
    }

    /// Eliminate windows of up to this many columns column by column.
    #[must_use]
    pub const fn with_scalar_base(mut self, cols: Extent) -> Self {
        self.scalar_base = cols;
        self
    }

    /// Select the widest window of the byte panel kernel.
    ///
    /// # Panics
    ///
    /// Panics if the kernel cannot hold a window of the requested width.
    #[must_use]
    pub const fn with_byte_lane(mut self, lane: BytePanelLane) -> Self {
        if let BytePanelLane::MaxCols(cols) = lane {
            Extent::Exactly(cols)
                .assert_at_most(gf2_kernels_simd::fp_small_ple::PANEL_SCRATCH_COLS);
        }
        self.byte_lane = lane;
        self
    }

    /// Select the widest window of the u16 panel kernel.
    ///
    /// # Panics
    ///
    /// Panics if the kernel cannot hold a window of the requested width.
    #[must_use]
    pub const fn with_u16_lane(mut self, cols: Extent) -> Self {
        cols.assert_at_most(gf2_kernels_simd::fp_medium_ple::PANEL_SCRATCH_COLS);
        self.u16_lane = cols;
        self
    }
}

/// Zero discrepancies in a row after which a Krylov sequence offers its
/// polynomial for certification, or abandons a sequence that cannot reach full
/// degree. For tests and comparisons, bypass automatic selection with the same
/// result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OfferWindow {
    /// Follow ordinary dispatch, described at
    /// [`minpoly_route`](crate::field::charpoly::minpoly_route).
    #[default]
    Automatic,
    /// Offer after this many. A window longer than the sequence never offers.
    After(NonZeroUsize),
}

/// Largest order a triangular solve, product or inversion finishes by direct
/// loops. For tests and comparisons, bypass automatic selection with the same
/// result and the same order of field operations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TriangularLeaf {
    /// Follow ordinary dispatch, including the wider leaves of
    /// [`triangular_route`](triangular::triangular_route).
    #[default]
    Automatic,
    /// Recurse above this order in every field and for every right-hand side.
    MaxDim(NonZeroUsize),
}

/// Rows per panel of a dense solve, whose lower and upper triangles are
/// solved panel by panel. The same extent groups the identity columns of an
/// inverse and the multiplier rows that binary64 elimination packs together.
/// For tests and comparisons, bypass automatic selection with the same result
/// and the same order of field operations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TriangularPanel {
    /// Follow ordinary dispatch, described at
    /// [`trsm_route`](triangular::trsm_route).
    #[default]
    Automatic,
    /// Solve in panels of this many rows for every number of right-hand sides.
    /// A triangle of lower order is solved recursively, and so is every
    /// triangle over a field without a classical whole-matrix kernel.
    Rows(NonZeroUsize),
}

/// Back substitution of a dense RREF with its transform. For tests and
/// comparisons, force either route with the same result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BackSubstitution {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Clear the pivot columns one row operation at a time.
    Scalar,
    /// Solve with the pivot block, then multiply.
    Blocked,
}

/// Elimination updates of an extension field that admits both a logarithm
/// table and coefficient panels. For tests and comparisons, replace the
/// base-product limit with the same result. No limit admits an update that
/// ordinary dispatch would refuse.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EliminationUpdate {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Prefer panels to the table dot for each update that spends at most this
    /// many base products per extension product. Zero always prefers the
    /// table, `usize::MAX` the panels. In between, one elimination can use
    /// both, since the number of base products can depend on the shape.
    MaxBaseProducts(usize),
}

/// Admission of fused Schur updates, packed triangular operations and
/// their inner products. Backend, field and resource requirements still apply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FusedAdmission {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Admit each eligible product of volume at least the given minimum.
    /// A triangle of order `m` with `n` right-hand sides counts as `m × m × n`.
    /// Its updates use their own dimensions.
    MinVolume(NonZeroUsize),
}

#[cfg(not(verify_lean))]
impl FusedAdmission {
    #[inline]
    pub(crate) fn admits(
        self,
        (m, k, n): (usize, usize, usize),
        automatic: impl FnOnce() -> bool,
    ) -> bool {
        m != 0
            && k != 0
            && n != 0
            && match self {
                Self::Automatic => automatic(),
                Self::MinVolume(min) => m.saturating_mul(k).saturating_mul(n) >= min.get(),
            }
    }
}

/// Classical matrix products over split tables of GF(2^8) elements. For tests
/// and comparisons, bypass automatic selection with the same result.
///
/// The choice covers fused updates, eliminations and triangular operations,
/// including the packed panels and leaves of GF(2^4). Whole-matrix products of
/// the byte carrier [`Gf2mByte`](crate::gf2m::Gf2mByte) ignore it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Gf256Product {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Take the byte product for eligible operands on every backend, the
    /// portable one included.
    Classical,
    /// Decline the byte product and the packed kernels that depend on it.
    PerCell,
}

/// Per-call algorithm choices for tests and comparisons.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Routes {
    pub(crate) tower: TowerPresentation,
    pub(crate) karatsuba_fold: KaratsubaFold,
    pub(crate) byte_prime_kernel: BytePrimeKernel,
    pub(crate) byte_prime_batch: BytePrimeBatch,
    pub(crate) sparse_product: SparseProduct,
    pub(crate) sparse_forward: SparseForward,
    pub(crate) block_csr_prefetch: BlockCsrPrefetch,
    /// Zero selects structural admission.
    pub(crate) table_budget: usize,
    pub(crate) pivot_products: PivotProducts,
    pub(crate) pivot_window: PivotWindow,
    pub(crate) row_strips: RowStrips,
    pub(crate) dense_inverse: DenseInverse,
    pub(crate) bit_inverse: BitInverse,
    pub(crate) bit_backend: BitBackend,
    pub(crate) m4rm: M4rmShape,
    pub(crate) m4rm_split: M4rmSplit,
    pub(crate) sliced_product: SlicedProduct,
    pub(crate) panel_batch_cap: PanelBatchCap,
    pub(crate) skinny_bytes: SkinnyBytes,
    pub(crate) skinny_output: SkinnyOutput,
    pub(crate) panel_schedule: PanelSchedule,
    pub(crate) montgomery: MontgomeryProduct,
    pub(crate) byte_panels: Extent,
    pub(crate) gf256_product: Gf256Product,
    pub(crate) gf256_padding: Gf256Padding,
    pub(crate) transpose_tile: Extent,
    pub(crate) ple: PleShape,
    pub(crate) krylov_width: Extent,
    pub(crate) krylov_offer: OfferWindow,
    pub(crate) triangular_leaf: TriangularLeaf,
    pub(crate) triangular_panel: TriangularPanel,
    pub(crate) back_substitution: BackSubstitution,
    pub(crate) elimination_update: EliminationUpdate,
    pub(crate) fused_admission: FusedAdmission,
}

impl Routes {
    /// Reproduce the ordinary methods without forcing any algorithm.
    pub const AUTOMATIC: Self = Self {
        tower: TowerPresentation::Automatic,
        karatsuba_fold: KaratsubaFold::Automatic,
        byte_prime_kernel: BytePrimeKernel::Automatic,
        byte_prime_batch: BytePrimeBatch::Automatic,
        sparse_product: SparseProduct::Automatic,
        sparse_forward: SparseForward::Automatic,
        block_csr_prefetch: BlockCsrPrefetch::Automatic,
        table_budget: 0,
        pivot_products: PivotProducts::Automatic,
        pivot_window: PivotWindow::Automatic,
        row_strips: RowStrips::Automatic,
        dense_inverse: DenseInverse::Automatic,
        bit_inverse: BitInverse::Automatic,
        bit_backend: BitBackend::Automatic,
        m4rm: M4rmShape::AUTOMATIC,
        m4rm_split: M4rmSplit::Automatic,
        sliced_product: SlicedProduct::Automatic,
        panel_batch_cap: PanelBatchCap::Automatic,
        skinny_bytes: SkinnyBytes::Automatic,
        skinny_output: SkinnyOutput::Automatic,
        panel_schedule: PanelSchedule::AUTOMATIC,
        montgomery: MontgomeryProduct::AUTOMATIC,
        byte_panels: Extent::Automatic,
        gf256_product: Gf256Product::Automatic,
        gf256_padding: Gf256Padding::Automatic,
        transpose_tile: Extent::Automatic,
        ple: PleShape::AUTOMATIC,
        krylov_width: Extent::Automatic,
        krylov_offer: OfferWindow::Automatic,
        triangular_leaf: TriangularLeaf::Automatic,
        triangular_panel: TriangularPanel::Automatic,
        back_substitution: BackSubstitution::Automatic,
        elimination_update: EliminationUpdate::Automatic,
        fused_admission: FusedAdmission::Automatic,
    };

    /// Select the tower presentation, including nested products.
    #[must_use]
    pub const fn with_tower(mut self, route: TowerPresentation) -> Self {
        self.tower = route;
        self
    }

    /// Select the owned Karatsuba fold, including nested products.
    #[must_use]
    pub const fn with_karatsuba_fold(mut self, route: KaratsubaFold) -> Self {
        self.karatsuba_fold = route;
        self
    }

    /// Set the recursive Karatsuba batch cap, including for nested products.
    #[must_use]
    pub const fn with_panel_batch_cap(mut self, cap: PanelBatchCap) -> Self {
        self.panel_batch_cap = cap;
        self
    }

    /// Select the scalar kernel for byte primes, including nested products.
    #[must_use]
    pub const fn with_byte_prime_kernel(mut self, route: BytePrimeKernel) -> Self {
        self.byte_prime_kernel = route;
        self
    }

    /// Select how concurrent products over byte primes share the pool,
    /// including nested products. This leaves batch admission unchanged.
    #[must_use]
    pub const fn with_byte_prime_batch(mut self, route: BytePrimeBatch) -> Self {
        self.byte_prime_batch = route;
        self
    }

    /// Select the sparse-times-sparse product algorithm.
    #[must_use]
    pub const fn with_sparse_product(mut self, route: SparseProduct) -> Self {
        self.sparse_product = route;
        self
    }

    /// Select the algorithm of forward sparse times dense products.
    #[must_use]
    pub const fn with_sparse_forward(mut self, route: SparseForward) -> Self {
        self.sparse_forward = route;
        self
    }

    /// Select the prefetch of block-CSR matvec. Other operations ignore this
    /// choice.
    #[must_use]
    pub const fn with_block_csr_prefetch(mut self, route: BlockCsrPrefetch) -> Self {
        self.block_csr_prefetch = route;
        self
    }

    /// Set a reference budget for packed powers and logarithms of extension
    /// fields across sparse, dense and tower operations.
    ///
    /// `None` and `Some(0)` keep structural admission. A nonzero cap replaces
    /// private L2 under Ordinary and bounds Prepare. One byte excludes packed
    /// powers without excluding polynomial convolution.
    /// The decoded powers of [`SpFieldMatrix::matmul`] count towards the
    /// cap. In [`SpFieldMatrix::matmat`] the bytes that the table leaves,
    /// up to the L1 data cache, also bound the block of columns summed at once.
    /// A field under [`Prohibit`](crate::field::resources::ResourcePolicy::Prohibit)
    /// uses no table under any budget.
    #[must_use]
    pub const fn with_table_budget(mut self, bytes: Option<usize>) -> Self {
        self.table_budget = match bytes {
            Some(bytes) => bytes,
            None => 0,
        };
        self
    }

    /// Select the products used to scale sparse RREF pivots.
    #[must_use]
    pub const fn with_pivot_products(mut self, route: PivotProducts) -> Self {
        self.pivot_products = route;
        self
    }

    /// Select the sparse RREF pivot window.
    #[must_use]
    pub const fn with_pivot_window(mut self, window: PivotWindow) -> Self {
        self.pivot_window = window;
        self
    }

    /// Select how a dense inverse is formed from its factors.
    #[must_use]
    pub const fn with_dense_inverse(mut self, route: DenseInverse) -> Self {
        self.dense_inverse = route;
        self
    }

    /// Select the elimination that inverts a bit matrix.
    #[must_use]
    pub const fn with_bit_inverse(mut self, route: BitInverse) -> Self {
        self.bit_inverse = route;
        self
    }

    /// Select the kernels of bound bit operations, including nested ones.
    #[must_use]
    pub const fn with_bit_backend(mut self, backend: BitBackend) -> Self {
        self.bit_backend = backend;
        self
    }

    /// Select the geometry of grouped table products of bit matrices,
    /// including the leaves of sliced products.
    #[must_use]
    pub const fn with_m4rm(mut self, shape: M4rmShape) -> Self {
        self.m4rm = shape;
        self
    }

    /// Select how eligible bit-matrix products split rows. Without
    /// `parallel`, all products run serially.
    #[must_use]
    pub const fn with_m4rm_split(mut self, split: M4rmSplit) -> Self {
        self.m4rm_split = split;
        self
    }

    /// Select the admission of bit-sliced products, including nested ones.
    #[must_use]
    pub const fn with_sliced_product(mut self, route: SlicedProduct) -> Self {
        self.sliced_product = route;
        self
    }

    /// Set the packed byte limit for automatic and [`SkinnyOutput::Admit`] decisions.
    #[must_use]
    pub const fn with_skinny_bytes(mut self, bytes: SkinnyBytes) -> Self {
        self.skinny_bytes = bytes;
        self
    }

    /// Select the kernels of products with few output columns, including
    /// nested ones and fused updates.
    #[must_use]
    pub const fn with_skinny_output(mut self, route: SkinnyOutput) -> Self {
        self.skinny_output = route;
        self
    }

    /// Select the concurrency of coefficient panels, including nested ones.
    #[must_use]
    pub const fn with_panel_schedule(mut self, schedule: PanelSchedule) -> Self {
        self.panel_schedule = schedule;
        self
    }

    /// Select the products over Montgomery primes, including nested ones.
    #[must_use]
    pub const fn with_montgomery(mut self, product: MontgomeryProduct) -> Self {
        self.montgomery = product;
        self
    }

    /// Multiply byte primes in blocks of this many right columns, rounded down
    /// to whole column groups of the kernel.
    #[must_use]
    pub const fn with_byte_panels(mut self, cols: Extent) -> Self {
        self.byte_panels = cols;
        self
    }

    /// Select the classical product of GF(2^8), including nested updates on
    /// every worker.
    #[must_use]
    pub const fn with_gf256_product(mut self, product: Gf256Product) -> Self {
        self.gf256_product = product;
        self
    }

    /// Select the padding of byte products, including packed updates.
    #[must_use]
    pub const fn with_gf256_padding(mut self, padding: Gf256Padding) -> Self {
        self.gf256_padding = padding;
        self
    }

    /// Transpose in tiles of this many bytes. Packing a right operand to
    /// canonical bytes transposes this many elements at a time.
    #[must_use]
    pub const fn with_transpose_tile(mut self, bytes: Extent) -> Self {
        self.transpose_tile = bytes;
        self
    }

    /// Select the column windows of dense elimination.
    #[must_use]
    pub const fn with_ple(mut self, shape: PleShape) -> Self {
        self.ple = shape;
        self
    }

    /// Build the Krylov basis of a dense characteristic polynomial from blocks
    /// of this many columns, one for a scalar sequence. A width that reaches the
    /// order or exceeds the cache budget follows ordinary dispatch.
    #[must_use]
    pub const fn with_krylov_width(mut self, cols: Extent) -> Self {
        self.krylov_width = cols;
        self
    }

    /// Select when a Krylov sequence offers its polynomial.
    #[must_use]
    pub const fn with_krylov_offer(mut self, window: OfferWindow) -> Self {
        self.krylov_offer = window;
        self
    }

    /// Select the largest directly solved triangle, including nested ones.
    #[must_use]
    pub const fn with_triangular_leaf(mut self, leaf: TriangularLeaf) -> Self {
        self.triangular_leaf = leaf;
        self
    }

    /// Select the rows per panel of dense solves, including nested ones.
    #[must_use]
    pub const fn with_triangular_panel(mut self, panel: TriangularPanel) -> Self {
        self.triangular_panel = panel;
        self
    }

    /// Select the back substitution of an RREF with its transform.
    #[must_use]
    pub const fn with_back_substitution(mut self, route: BackSubstitution) -> Self {
        self.back_substitution = route;
        self
    }

    /// Select between the table dot and panels in elimination updates.
    #[must_use]
    pub const fn with_elimination_update(mut self, route: EliminationUpdate) -> Self {
        self.elimination_update = route;
        self
    }

    /// Select fused admission throughout this operation, including nested updates.
    #[must_use]
    pub const fn with_fused_admission(mut self, route: FusedAdmission) -> Self {
        self.fused_admission = route;
        self
    }

    /// Selects the threads of [`SpFieldMatrix::matvec`] and [`SpFieldMatrix::matmat`].
    /// Other operations ignore this choice.
    #[must_use]
    pub const fn with_row_strips(mut self, strips: RowStrips) -> Self {
        self.row_strips = strips;
        self
    }

    /// Move a matrix or expression into a view for consuming operations without a clone.
    pub fn own<M>(self, matrix: M) -> Owned<M> {
        Owned {
            matrix,
            routes: self,
        }
    }

    /// Borrow a matrix or polynomial for operations under these choices.
    pub fn on<M>(self, matrix: &M) -> Reference<'_, M> {
        Reference {
            matrix,
            routes: self,
        }
    }
}

/// Source of the choices of one bit operation. Drivers are generic over it, so
/// that [`Ordinary`] calls compile without a test of any choice.
pub(crate) trait Choices: Copy + Send + Sync {
    fn routes(self) -> Routes;
}

impl Choices for Routes {
    #[inline(always)]
    fn routes(self) -> Routes {
        self
    }
}

/// [`Routes::AUTOMATIC`] as a compile-time constant.
#[derive(Clone, Copy)]
pub(crate) struct Ordinary;

impl Choices for Ordinary {
    #[inline(always)]
    fn routes(self) -> Routes {
        Routes::AUTOMATIC
    }
}

/// A matrix or polynomial borrowed under [`Routes`] for tests and comparisons.
pub struct Reference<'a, M> {
    matrix: &'a M,
    routes: Routes,
}

impl<M> std::fmt::Debug for Reference<'_, M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reference")
            .field("routes", &self.routes)
            .finish_non_exhaustive()
    }
}

/// A matrix or expression moved into a reference operation for tests and comparisons.
pub struct Owned<M> {
    matrix: M,
    routes: Routes,
}

impl<M> std::fmt::Debug for Owned<M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Owned")
            .field("routes", &self.routes)
            .finish_non_exhaustive()
    }
}

impl<E> Owned<E> {
    /// Evaluate a matrix expression under the chosen product and transpose
    /// routes, with the cost and panics of [`crate::field::expr::Evaluate::evaluate_into`].
    pub fn evaluate_into<F: FiniteField>(self, out: &mut FieldMatrix<F>)
    where
        E: crate::field::expr::Evaluate<F>,
    {
        self.matrix.evaluate_into_dispatch(self.routes, out);
    }
}

impl<F: FiniteField> Reference<'_, FieldPoly<F>> {
    /// [`FieldPoly::eval_at_matrix`] with the chosen routes for each
    /// Horner product. Same cost and panics.
    pub fn eval_at_matrix(&self, a: &FieldMatrix<F>) -> FieldMatrix<F> {
        self.matrix.eval_at_matrix_dispatch(self.routes, a)
    }
}

impl<F: FiniteField> Owned<FieldMatrix<F>> {
    /// [`Self::ple`] without matrix route observations.
    #[cfg(any(test, feature = "test-support"))]
    pub fn ple_quiet_for_test(self) -> Ple<FieldMatrix<F>> {
        self.matrix.ple_quiet_dispatch(self.routes)
    }

    /// Factor as in [`FieldMatrix::ple`], bypassing automatic selection
    /// under the chosen routes. Same factors, panics and O(m·n·min(m,n)) work.
    pub fn ple(self) -> Ple<FieldMatrix<F>> {
        self.matrix.ple_dispatch(self.routes)
    }
}

/// The top-level Winograd decision and product under the selected routes.
/// Same cost and panics as [`winograd::gemm_winograd_observed`].
#[cfg(any(test, feature = "test-support"))]
pub fn gemm_winograd_observed<F: FiniteField>(
    routes: Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
) -> (FieldMatrix<F>, winograd::WinogradRoute) {
    winograd::observe_dispatch(routes, a, b)
}

/// The PLE panel decision under the selected column widths.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn ple_panel_route(
    routes: Routes,
    lane: Option<crate::field::PlePanelLane>,
    win: usize,
) -> crate::field::ple::PlePanelRoute {
    crate::field::ple::panel_dispatch(routes.ple, lane, win)
}

/// Multiply as in [`matrix::gemm`] for tests and comparisons, bypassing
/// automatic tower, fold or byte-prime selection under the chosen routes.
/// Same result and panics, with O(m·k·n) classical work at fixed degree.
pub fn gemm<F: FiniteField>(
    routes: Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
) -> FieldMatrix<F> {
    matrix::gemm_dispatch(&routes, a, b)
}

/// Multiply as in [`matrix::gemm_with_panel_threshold`] for tests and
/// comparisons under the chosen routes, with the same result, panics and cost.
#[cfg(not(verify_lean))]
pub fn panel_gemm<F: FiniteField>(
    routes: Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    threshold: PanelThreshold,
) -> FieldMatrix<F> {
    matrix::gemm_with_panel_threshold_dispatch(&routes, a, b, threshold)
}

/// Multiply into a view as in [`matrix::gemm_into_view_with_panel_threshold`]
/// for tests and comparisons under the chosen routes, with the same result,
/// panics and cost.
#[cfg(not(verify_lean))]
pub fn panel_gemm_into_view<F, A, B>(
    routes: Routes,
    a: &A,
    b: &B,
    out: MatViewMut<'_, F>,
    threshold: PanelThreshold,
) where
    F: FiniteField,
    A: MatrixLike<F> + ?Sized,
    B: MatrixLike<F> + ?Sized,
{
    matrix::gemm_into_view_with_panel_threshold_dispatch(routes, a, b, out, threshold);
}

/// Update a view as in [`matrix::gemm_axpy_into_view_with_panel_threshold`]
/// for tests and comparisons under the chosen routes, with the same result,
/// panics and cost.
#[cfg(not(verify_lean))]
pub fn panel_gemm_axpy_into_view<F: FiniteField>(
    routes: Routes,
    alpha: F,
    a: &MatView<'_, F>,
    b: &MatView<'_, F>,
    beta: F,
    out: MatViewMut<'_, F>,
    threshold: PanelThreshold,
) {
    matrix::gemm_update_entry::<F, matrix::RecordObservations>(
        routes, alpha, a, b, beta, out, threshold,
    );
}

/// Multiply using the supplied workspace under the chosen routes with the
/// same result, cost and panics as [`crate::field::panel_gemm::panel_gemm`].
#[cfg(all(feature = "test-support", not(verify_lean)))]
pub fn panel_gemm_with_workspace<
    F: crate::field::panel_gemm::PanelCarrier,
    A: MatrixLike<F> + ?Sized,
    B: MatrixLike<F> + ?Sized,
>(
    routes: Routes,
    alpha: &F,
    a: &A,
    b: &B,
    beta: &F,
    out: &mut MatViewMut<'_, F>,
    workspace: &mut crate::field::panel_gemm::PanelWorkspace<F::Base>,
) {
    crate::field::panel_gemm::panel_gemm_with_workspace(routes, alpha, a, b, beta, out, workspace);
}

/// Update a view under the chosen routes with the same semantics, panics
/// and cost as [`matrix::gemm_axpy_into_view_diag_with_panel_threshold`].
#[cfg(all(feature = "test-support", not(verify_lean)))]
#[allow(clippy::too_many_arguments)]
pub fn panel_gemm_axpy_into_view_diag<F, A, B>(
    routes: Routes,
    diag_a: matrix::UnitDiag,
    alpha: F,
    a: &A,
    diag_b: matrix::UnitDiag,
    b: &B,
    beta: F,
    out: MatViewMut<'_, F>,
    threshold: PanelThreshold,
) where
    F: FiniteField,
    A: MatrixLike<F> + ?Sized,
    B: MatrixLike<F> + ?Sized,
{
    matrix::gemm_diag_dispatch(routes, diag_a, alpha, a, diag_b, b, beta, out, threshold);
}

/// Multiply as in [`winograd::gemm_winograd_with_threshold`] for tests and
/// comparisons under the chosen routes, with the same result, panics and cost.
pub fn gemm_winograd_with_threshold<F: FiniteField>(
    routes: Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    threshold: usize,
) -> FieldMatrix<F> {
    winograd::gemm_winograd_with_threshold_dispatch(routes, a, b, threshold)
}

/// Multiply bytes as in [`Gf2mField::gf256_gemm_with`] for tests and
/// comparisons under the chosen [`Gf256Padding`], with the same result, panics
/// and cost.
pub fn gf256_gemm_with(
    routes: Routes,
    field: &Gf2mField,
    shape: (usize, usize, usize),
    a: &[u8],
    b: &[u8],
    c: &mut [u8],
    blocking: Gf256GemmBlocking,
) {
    field.gf256_gemm_dispatch(routes, shape, a, b, c, blocking);
}

/// Multiply with a transposed right operand as in
/// [`Gf2mField::gf256_gemm_transposed_with`] under the selected routes.
/// The slice lengths, panics and cost are the same.
pub fn gf256_gemm_transposed_with(
    routes: Routes,
    field: &Gf2mField,
    shape: (usize, usize, usize),
    a: &[u8],
    b_t: &[u8],
    c: &mut [u8],
    blocking: Gf256GemmBlocking,
) {
    field.gf256_gemm_transposed_dispatch(routes, shape, a, b_t, c, blocking);
}

impl<F: FiniteField> std::ops::Mul<&FieldMatrix<F>> for Reference<'_, FieldMatrix<F>> {
    type Output = FieldMatrix<F>;

    /// Multiply under the same choices as [`gemm`].
    fn mul(self, rhs: &FieldMatrix<F>) -> Self::Output {
        gemm(self.routes, self.matrix, rhs)
    }
}

/// Dense operations for tests and comparisons. Forced choices bypass
/// automatic selection throughout the calculation, with the same results
/// and panics as the corresponding [`FieldMatrix`] methods.
impl<F: FiniteField> Reference<'_, FieldMatrix<F>> {
    /// [`FieldMatrix::transpose`] in the chosen tiles, O(m·n) moves.
    pub fn transpose(&self) -> FieldMatrix<F> {
        self.matrix.transpose_reusing(self.routes, None)
    }

    /// [`FieldMatrix::ple`] on a clone, O(m·n·min(m,n)) field operations.
    pub fn ple(&self) -> Ple<FieldMatrix<F>> {
        self.routes.own(self.matrix.clone()).ple()
    }

    /// [`FieldMatrix::rank`] via [`Self::ple`] at the same cost.
    pub fn rank(&self) -> usize {
        self.matrix.rank_dispatch(self.routes)
    }

    /// Canonical [`FieldMatrix::rref`] and rank, O(m·n·min(m,n)) work.
    pub fn rref(&self) -> (FieldMatrix<F>, usize) {
        self.matrix.rref_dispatch(self.routes)
    }

    /// [`FieldMatrix::rref_with_metadata`], at the cost of [`Self::rref`].
    pub fn rref_with_metadata(&self) -> Rref<FieldMatrix<F>> {
        self.matrix.rref_with_metadata_dispatch(self.routes)
    }

    /// [`FieldMatrix::nullspace`], at the cost of [`Self::rref`].
    pub fn nullspace(&self) -> Vec<FieldVec<F>> {
        self.matrix.nullspace_dispatch(self.routes)
    }

    /// [`FieldMatrix::echelon_form`] and rank, O(m·n·min(m,n)) work.
    pub fn echelon_form(&self) -> (FieldMatrix<F>, usize) {
        self.matrix.echelon_form_dispatch(self.routes)
    }

    /// [`FieldMatrix::row_echelon`], O(m²·(m+n)) work.
    pub fn row_echelon(&self) -> (FieldMatrix<F>, FieldMatrix<F>) {
        self.matrix.row_echelon_dispatch(self.routes)
    }

    /// [`FieldMatrix::det`] via [`Self::ple`] at the same cost.
    pub fn det(&self) -> F {
        self.ple().det()
    }

    /// [`FieldMatrix::minpoly_krylov_offer`] under the selected offer window.
    /// Panics unless the matrix is square and both vectors match its order.
    #[cfg(any(test, feature = "test-support"))]
    pub fn minpoly_krylov_offer(
        &self,
        u: &FieldVec<F>,
        v: &FieldVec<F>,
    ) -> (Option<FieldPoly<F>>, bool) {
        self.matrix.minpoly_krylov_offer_dispatch(self.routes, u, v)
    }

    /// [`Self::ple`] without matrix route observations.
    #[cfg(any(test, feature = "test-support"))]
    pub fn ple_quiet_for_test(&self) -> Ple<FieldMatrix<F>> {
        self.matrix.clone().ple_quiet_dispatch(self.routes)
    }

    /// [`Self::solve_batch`] without matrix route observations.
    #[cfg(any(test, feature = "test-support"))]
    pub fn solve_batch_quiet_for_test(&self, b: &FieldMatrix<F>) -> Option<FieldMatrix<F>> {
        self.matrix.solve_batch_quiet_dispatch(self.routes, b)
    }

    /// [`FieldMatrix::rref_with_transform`], O(m²·(m+n)) work.
    pub fn rref_with_transform(&self) -> (FieldMatrix<F>, FieldMatrix<F>) {
        self.matrix.rref_with_transform_dispatch(self.routes)
    }

    /// [`FieldMatrix::inv`] by factorization, O(n³) work.
    pub fn inv(&self) -> Option<FieldMatrix<F>> {
        self.matrix.inv_dispatch(self.routes)
    }

    /// [`FieldMatrix::solve`] by factorization, O(n³) work.
    pub fn solve(&self, b: &FieldVec<F>) -> Option<FieldVec<F>> {
        self.matrix.solve_dispatch(self.routes, b)
    }

    /// [`FieldMatrix::solve_batch`], O(n³+n²·k) work for k right-hand sides.
    pub fn solve_batch(&self, b: &FieldMatrix<F>) -> Option<FieldMatrix<F>> {
        self.matrix.solve_batch_dispatch(self.routes, b)
    }

    /// [`FieldMatrix::matvec_transpose`] under the chosen transpose tile.
    /// Same cost and panics.
    pub fn matvec_transpose(&self, x: &FieldVec<F>) -> FieldVec<F> {
        self.matrix.matvec_transpose_dispatch(self.routes, x)
    }

    /// [`FieldMatrix::minpoly_annihilation_check`] under the chosen routes.
    /// Same cost and panics.
    #[cfg(any(test, feature = "test-support"))]
    pub fn minpoly_annihilation_check(&self, p: &FieldPoly<F>) -> Option<usize> {
        self.matrix
            .minpoly_annihilation_check_dispatch(self.routes, p)
    }

    /// [`FieldMatrix::frobenius_form`] under the chosen reduction routes.
    /// Same cost and panics.
    pub fn frobenius_form(&self) -> (FieldMatrix<F>, FieldMatrix<F>) {
        self.matrix.frobenius_form_dispatch(self.routes)
    }

    /// [`FieldMatrix::charpoly`] via projection with O(n³) cubic fallback.
    pub fn charpoly(&self) -> FieldPoly<F> {
        self.matrix.charpoly_with_routes(self.routes)
    }

    /// [`FieldMatrix::charpoly_keller_gehrig`] with the chosen routes for
    /// basis products, the solve and the annihilation check. Same cost and panics.
    pub fn charpoly_keller_gehrig(&self, seed: u64) -> Option<FieldPoly<F>> {
        self.matrix
            .charpoly_keller_gehrig_dispatch(self.routes, seed)
    }

    /// [`FieldMatrix::minpoly`] via projection and cyclic decomposition.
    /// A degree-d candidate may take O(d·n³) operations to verify.
    pub fn minpoly(&self) -> FieldPoly<F> {
        self.matrix.minpoly_with_routes(self.routes)
    }
}

/// Solves on held factors for tests and comparisons, with the same results and
/// panics as the corresponding [`Ple`] methods.
impl<F: FiniteField> Reference<'_, Ple<FieldMatrix<F>>> {
    /// Solve for one right-hand side as in [`Ple::solve`], O(n²) work.
    pub fn solve(&self, b: &FieldVec<F>) -> Option<FieldVec<F>> {
        self.matrix.solve_dispatch(self.routes, b)
    }

    /// Solve for k right-hand sides as in [`Ple::solve_batch`], O(n²·k) work.
    pub fn solve_batch(&self, b: &FieldMatrix<F>) -> Option<FieldMatrix<F>> {
        self.matrix.solve_batch_dispatch(self.routes, b)
    }

    /// [`Self::solve_batch`] without matrix route observations.
    #[cfg(any(test, feature = "test-support"))]
    pub fn solve_batch_quiet_for_test(&self, b: &FieldMatrix<F>) -> Option<FieldMatrix<F>> {
        self.matrix.solve_batch_quiet_dispatch(self.routes, b)
    }

    /// Invert as in [`Ple::inv`], O(n³) work.
    pub fn inv(&self) -> Option<FieldMatrix<F>> {
        self.matrix.inv_dispatch(self.routes)
    }
}

/// Bind [`ops::resolve_xor_sources`] under the selected backend for this word width.
#[must_use]
pub fn bind_xor_sources(routes: Routes, words: usize) -> ops::XorSourcesFn {
    ops::bind_xor_sources(routes, words)
}

/// Bind [`ops::resolve_and_popcount`] under the selected backend for this word width.
#[must_use]
pub fn bind_and_popcount(routes: Routes, words: usize) -> ops::AndPopcountFn {
    ops::bind_and_popcount(routes, words)
}

/// The backend bound for both population counts at this word width.
#[must_use]
pub fn popcount_route(routes: Routes, words: usize) -> ops::PopcountRoute {
    ops::popcount_route_dispatch(routes, words)
}

/// XOR `src` into `dst` as in [`ops::xor_inplace`] for tests and comparisons,
/// on the kernel that [`ops::resolve_xor_inplace`] binds for `dst.len()` words
/// under the chosen [`BitBackend`]. Linear time.
///
/// # Panics
///
/// Panics in debug mode if the slices have different lengths.
pub fn xor_inplace(routes: Routes, dst: &mut [u64], src: &[u64]) {
    debug_assert_eq!(
        dst.len(),
        src.len(),
        "xor_inplace: dst and src must have same length"
    );
    ops::bind_xor_inplace(routes, dst.len())(dst, src);
}

/// XOR every source into `dst` over the shortest slice for tests and
/// comparisons, on the kernel that [`ops::resolve_xor_sources`] binds for
/// `dst.len()` words under the chosen [`BitBackend`]. O(words · sources) time.
pub fn xor_sources(routes: Routes, dst: &mut [u64], sources: &[&[u64]]) {
    ops::bind_xor_sources(routes, dst.len())(dst, sources);
}

/// Count set bits as in [`ops::popcount`] for tests and comparisons, on the
/// kernel that [`ops::resolve_popcount`] binds for `words.len()` words under
/// the chosen [`BitBackend`]. Linear time.
#[must_use]
pub fn popcount(routes: Routes, words: &[u64]) -> u64 {
    ops::bind_popcount(routes, words.len())(words)
}

/// Count the set bits of `lhs & rhs` over the shorter slice as in
/// [`ops::and_popcount`] for tests and comparisons, on the kernel that
/// [`ops::resolve_and_popcount`] binds for that length under the chosen
/// [`BitBackend`]. Linear time.
#[must_use]
pub fn and_popcount(routes: Routes, lhs: &[u64], rhs: &[u64]) -> u64 {
    ops::bind_and_popcount(routes, lhs.len().min(rhs.len()))(lhs, rhs)
}

/// Multiply by a matrix-vector product as in [`BitMatrix::matvec`] for tests
/// and comparisons, on the given lane whatever the row width. The result is
/// the same, with O(m·⌈n/64⌉) word operations.
///
/// [`MatvecRoute::Simd`] runs the scalar lane in a build without the `simd`
/// feature, on a host without the kernels and for a matrix without columns.
///
/// # Panics
///
/// Panics if `x.len() != a.cols()`.
#[must_use]
pub fn matvec(route: MatvecRoute, a: &BitMatrix, x: &BitVec) -> BitVec {
    a.matvec_on(route, x)
}

/// Shift left as in [`BitVec::shift_left`] for tests and comparisons, with the
/// partial-word shift on
/// [`ScalarFunnel`](crate::residual_shift::ResidualShiftRoute::ScalarFunnel)
/// instead of the automatic route. Same result and O(⌈n/64⌉) word operations.
pub fn shift_left_scalar(v: &mut BitVec, k: usize) {
    v.shift_left_routed::<true>(k);
}

/// Shift right as in [`BitVec::shift_right`] for tests and comparisons, on the
/// route of [`shift_left_scalar`]. Same result and O(⌈n/64⌉) word operations.
pub fn shift_right_scalar(v: &mut BitVec, k: usize) {
    v.shift_right_routed::<true>(k);
}

/// Multiply as in [`BitPoly::mul`] for tests and comparisons, bypassing the
/// dispatched carry-less kernels for the portable ones. Same result and
/// asymptotic cost.
#[must_use]
pub fn bitpoly_mul_portable(a: &BitPoly, b: &BitPoly) -> BitPoly {
    a.mul_blocks(b, |a, b, out| {
        wide::clmul_portable_into(a, b, out, wide::ProductWrite::Overwrite);
    })
}

/// Multiply `N`-word binary polynomials for tests and comparisons, bypassing
/// the dispatched carry-less kernels for the portable split product. Adds the
/// product to `out` as [`wide::clmul_wide_slice`] does when `accumulate`, and
/// otherwise writes the words of [`wide::clmul_wide`]. Same result and
/// asymptotic cost.
///
/// # Panics
///
/// Panics unless `out.len() == 2 * N`.
pub fn clmul_wide_portable<const N: usize>(
    a: &[u64; N],
    b: &[u64; N],
    out: &mut [u64],
    accumulate: bool,
) {
    let write = if accumulate {
        wide::ProductWrite::Accumulate
    } else {
        wide::ProductWrite::Overwrite
    };
    wide::clmul_portable_into(a, b, out, write);
}

/// Factor as in [`FieldMatrix::ple`] for tests and comparisons, eliminating
/// one column at a time without panel kernels, triangular solves or Schur
/// products. Same factors and O(m·n·min(m,n)) field operations.
///
/// # Panics
///
/// Panics if a nonzero pivot fails to invert.
#[must_use]
pub fn ple_scalar<F: FiniteField>(a: FieldMatrix<F>) -> Ple<FieldMatrix<F>> {
    a.ple_scalar()
}

/// Compute [`FieldMatrix::charpoly`] for tests and comparisons by the cubic
/// Krylov decomposition, with every packed field hook declined. Same
/// polynomial in O(n³) field operations.
///
/// # Panics
///
/// As [`FieldMatrix::charpoly_cubic`].
#[must_use]
pub fn charpoly_cubic_generic<F: FiniteField>(routes: Routes, a: &FieldMatrix<F>) -> FieldPoly<F> {
    a.charpoly_cubic_generic(routes)
}

/// Compute [`FieldMatrix::minpoly`] for tests and comparisons without the
/// field's packed hooks, early termination, the generator certificate or the
/// acceptance of a degree-`n` candidate without a second projection. Same
/// polynomial. A degree-d candidate may take O(d·n³) operations to verify.
///
/// # Panics
///
/// As [`FieldMatrix::minpoly`].
#[must_use]
pub fn minpoly_generic<F: FiniteField>(routes: Routes, a: &FieldMatrix<F>) -> FieldPoly<F> {
    a.minpoly_generic(routes)
}

/// Multiply bit matrices for tests and comparisons by XORing, for each output
/// row, the rows of `b` that the row of `a` selects. This bypasses the
/// combination tables of the automatic product with the same result, in
/// O(nnz(a)·⌈n/64⌉) word operations under the selected bit backend.
/// Panics when the inner dimensions differ.
#[must_use]
pub fn mul_row_xor(routes: Routes, a: &BitMatrix, b: &BitMatrix) -> BitMatrix {
    a.mul_row_xor_dispatch(routes, b, 1)
}

/// Multiply bit matrices for tests and comparisons by the baseline M4RM
/// product with one row strip per worker of the current Rayon pool, including
/// one-worker pools. This bypasses skinny-output and strip admission under the
/// selected table geometry and bit backend, with the same result and
/// O(m·k·⌈n/64⌉) word operations. Panics when the inner dimensions differ.
#[cfg(feature = "parallel")]
#[must_use]
pub fn m4rm_multiply_parallel(routes: Routes, a: &BitMatrix, b: &BitMatrix) -> BitMatrix {
    /// A type of its own keeps this call's Rayon arm out of the code that
    /// ordinary field products share through [`Routes`].
    #[derive(Clone, Copy)]
    struct Baseline(Routes);
    impl Choices for Baseline {
        #[inline(always)]
        fn routes(self) -> Routes {
            self.0
        }
    }
    let choice = Baseline(routes.with_skinny_output(SkinnyOutput::Baseline));
    m4rm::multiply_with_row_strips(choice, a, b, RowStrips::Rayon)
}

/// Multiply row-major GF(256) squares with the chosen XOR kernels and
/// a caller-supplied binary product. The modulus omits its leading bit.
/// The callback marks splitting, multiplication, reduction and joining.
/// With `parallel`, `PARALLEL` schedules independent subproducts on Rayon.
/// Panics unless buffers hold squares of positive order divisible by 64.
/// The leaf must preserve the order. Plane storage is quadratic.
#[cfg(any(test, feature = "test-support"))]
pub fn gf256_karatsuba<const PARALLEL: bool>(
    routes: Routes,
    operands: [&[u8]; 2],
    n: usize,
    modulus: u8,
    out: &mut [u8],
    leaf: impl Fn(&BitMatrix, &BitMatrix) -> BitMatrix + Sync,
    phase_done: impl FnMut(),
) {
    crate::gf2m::gf256_karatsuba_dispatch::<PARALLEL>(
        routes, operands, n, modulus, out, leaf, phase_done,
    )
}

/// [`FieldVec::axpy`] under the chosen base product routes.
/// Same cost and panics.
pub fn axpy<F: FiniteField>(routes: Routes, dst: &mut FieldVec<F>, factor: &F, rhs: &FieldVec<F>) {
    dst.axpy_dispatch(routes, factor, rhs);
}

/// [`FieldMatrix::axpy_row`] under the chosen base product routes.
/// Same cost and panics.
pub fn axpy_row<F: FiniteField>(
    routes: Routes,
    a: &mut FieldMatrix<F>,
    dst: usize,
    src: usize,
    factor: F,
) {
    a.axpy_row_dispatch(routes, dst, src, factor);
}

/// Run a GEMM update with quiet matrix witnesses under the chosen routes.
/// Same cost and panics as [`matrix::run_gemm_axpy_quiet_for_test`].
#[cfg(feature = "test-support")]
pub fn run_gemm_axpy_quiet_for_test<F: FiniteField>(
    routes: Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    out: &mut FieldMatrix<F>,
) {
    matrix::run_gemm_axpy_with_policy::<F, matrix::QuietObservations>(routes, a, b, out);
}

/// Build the row combinations of [`m4rm::build_gray_table_flat`] under
/// the chosen [`BitBackend`]. Takes O(2^width · stride) word operations.
/// Panics on table size overflow or a short buffer.
pub fn build_gray_table_flat(
    routes: Routes,
    b: &BitMatrix,
    start: usize,
    width: usize,
    buffer: &mut [u64],
) {
    m4rm::build_gray_table_dispatch(routes, b, start, width, buffer);
}

/// The schedule of a [`BitMatrix`] product when skinny-output admission declines, as
/// [`m4rm::m4rm_schedule_route`] reports it for an ordinary product.
#[must_use]
pub fn m4rm_schedule(routes: Routes, k: usize, n: usize) -> M4rmScheduleRoute {
    m4rm::schedule_dispatch(routes, k, n)
}

/// Multiply serially under these routes with the same cost and panics as
/// [`m4rm::multiply`].
#[must_use]
pub fn m4rm_multiply_serial(routes: Routes, a: &BitMatrix, b: &BitMatrix) -> BitMatrix {
    m4rm::multiply_serial(routes, a, b)
}

impl std::ops::Mul<&BitMatrix> for Reference<'_, BitMatrix> {
    type Output = BitMatrix;

    /// Multiply as the [`BitMatrix`] operator does, under the chosen
    /// [`M4rmShape`], [`M4rmSplit`] and [`BitBackend`]. Same result and
    /// panics, with O(m·k·⌈n/64⌉) word operations.
    fn mul(self, rhs: &BitMatrix) -> Self::Output {
        crate::alg::matmul::multiply(self.routes, self.matrix, rhs)
    }
}

/// Bit-matrix elimination and invariants for tests and comparisons under the
/// chosen [`BitBackend`] and, in products, [`M4rmShape`] and [`M4rmSplit`], with the
/// results and panics of the corresponding [`BitMatrix`] methods. Row buffers
/// keep their ordinary layout.
impl Reference<'_, BitMatrix> {
    /// [`BitMatrix::charpoly`] at the same cost.
    pub fn charpoly(&self) -> BitPoly {
        self.matrix.charpoly_dispatch(self.routes)
    }

    /// [`BitMatrix::minpoly`] at the same cost.
    pub fn minpoly(&self) -> BitPoly {
        self.matrix.minpoly_dispatch(self.routes)
    }

    /// Invert as in [`BitMatrix::inv`] under the chosen [`BitInverse`], with
    /// the same result, panics and O(n³/64) word operations.
    pub fn inv(&self) -> Option<BitMatrix> {
        self.matrix.inv_dispatch(self.routes)
    }

    /// [`BitMatrix::inv_with_schedule`], O(n³/64) word operations.
    pub fn inv_with_schedule(&self, schedule: TableSchedule) -> Option<BitMatrix> {
        self.matrix.inv_schedule_dispatch(self.routes, schedule)
    }

    /// [`BitMatrix::rref_with_schedule`], O(m² · ⌈n/64⌉) word operations.
    pub fn rref_with_schedule(
        &self,
        order: PivotOrder,
        schedule: TableSchedule,
    ) -> Rref<BitMatrix> {
        self.matrix.rref_dispatch(self.routes, order, schedule)
    }

    /// [`rref::ordered_column_elimination_with_schedule`] at the same cost.
    ///
    /// # Errors
    ///
    /// Returns an error if `preference` is not a permutation of the columns.
    pub fn ordered_column_elimination_with_schedule(
        &self,
        preference: &[usize],
        schedule: TableSchedule,
    ) -> Result<OrderedEliminationResult, OrderedEliminationError> {
        rref::ordered_column_elimination_dispatch(self.routes, self.matrix, preference, schedule)
    }

    /// [`BitMatrix::ple_with_schedule`] on a clone, O(m · n · ⌈n/64⌉) word
    /// operations.
    pub fn ple_with_schedule(&self, schedule: TableSchedule) -> Ple<BitMatrix> {
        Ple::<BitMatrix>::factor(self.routes, self.matrix.clone(), schedule)
    }
}

/// Solves on held packed factors for tests and comparisons under the chosen
/// [`BitBackend`], with the results and panics of the corresponding [`Ple`]
/// methods.
impl Reference<'_, Ple<BitMatrix>> {
    /// Solve for k right-hand sides, O(n² · ⌈k/64⌉) word operations.
    pub fn solve_batch(&self, b: &BitMatrix) -> Option<BitMatrix> {
        self.matrix.solve_batch_dispatch(self.routes, b)
    }

    /// Invert in O(n² · ⌈n/64⌉) word operations.
    pub fn inv(&self) -> Option<BitMatrix> {
        self.matrix.inv_dispatch(self.routes)
    }
}

/// Block-CSR products for tests and comparisons.
impl Reference<'_, SpBitMatrixBlockCsr> {
    /// [`SpBitMatrixBlockCsr::matvec`] under the chosen [`BlockCsrPrefetch`],
    /// with the same result and panics, in O(rows + nnz).
    pub fn matvec(&self, x: &BitVec) -> BitVec {
        self.matrix.matvec_dispatch(self.routes, x)
    }
}

/// Sparse bit-matrix products for tests and comparisons.
impl Reference<'_, SpBitMatrix> {
    /// [`SpBitMatrix::matmat`] under the chosen [`BitBackend`], with the same
    /// result, panics and O(nnz · ⌈k/64⌉) word operations for k columns.
    pub fn matmat(&self, b: &BitMatrix) -> BitMatrix {
        self.matrix.matmat_dispatch(self.routes, b)
    }
}

/// Sparse operations for tests and comparisons. Forced choices bypass
/// automatic selection, with the same results and panics as the corresponding
/// [`SpFieldMatrix`] methods.
impl<F: FiniteField> Reference<'_, SpFieldMatrix<F>> {
    /// [`SpFieldMatrix::matvec`] in the selected tower basis under the
    /// chosen [`SparseForward`] and table budget, O(nnz) multiply-adds.
    pub fn matvec(&self, x: &FieldVec<F>) -> FieldVec<F> {
        self.matrix.matvec_dispatch(self.routes, x)
    }

    /// [`SpFieldMatrix::matvec_transpose`] under the chosen table budget,
    /// O(nnz) multiply-adds.
    pub fn matvec_transpose(&self, x: &FieldVec<F>) -> FieldVec<F> {
        self.matrix.matvec_transpose_dispatch(self.routes, x)
    }

    /// [`SpFieldMatrix::matmat`] in the selected tower basis under the
    /// chosen [`SparseForward`] and table budget, O(nnz·k) multiply-adds for
    /// k columns.
    pub fn matmat(&self, b: &FieldMatrix<F>) -> FieldMatrix<F> {
        self.matrix.matmat_dispatch(self.routes, b)
    }

    /// Compute the same canonical CSR as [`SpFieldMatrix::matmul`],
    /// bypassing automatic product selection when [`SparseProduct`] is forced.
    /// The scatter visits each contributing pair once. The decoded table
    /// additionally stores and decodes q − 1 field elements for order q.
    ///
    /// # Panics
    ///
    /// Panics if the matrix column count differs from `other.rows()`.
    pub fn matmul(&self, other: &SpFieldMatrix<F>) -> SpFieldMatrix<F> {
        self.matrix.matmul_dispatch(other, self.routes)
    }

    /// Compute the same canonical CSR as [`SpFieldMatrix::rref`],
    /// bypassing automatic pivot scheduling with [`PivotWindow::Within`].
    /// Worst-case cost is `O(rows · cols · min(rows, cols))` field operations.
    pub fn rref(&self) -> SpFieldMatrix<F> {
        self.matrix.rref_dispatch(self.routes)
    }
}

/// Solve an upper triangular system as in [`triangular::trsm_upper`] for
/// tests and comparisons. Forced routes bypass automatic product selection
/// with the same result, panics and O(m²·n) work.
pub fn trsm_upper<F: FiniteField>(routes: Routes, a: MatView<'_, F>, b: MatViewMut<'_, F>) {
    triangular::trsm_upper_dispatch(routes, a, b);
}

/// Solve a lower triangular system as in [`triangular::trsm_lower`] for
/// tests and comparisons. Forced routes bypass automatic product selection
/// with the same result, panics and O(m²·n) work.
pub fn trsm_lower<F: FiniteField>(routes: Routes, a: MatView<'_, F>, b: MatViewMut<'_, F>) {
    triangular::trsm_lower_dispatch(routes, a, b);
}

/// Solve an upper triangular system as in [`triangular::trsm_upper_blocked`] for
/// tests and comparisons. Forced routes bypass automatic product selection
/// with the same result, panics and O(m²·n) work.
pub fn trsm_upper_blocked<F: FiniteField>(
    routes: Routes,
    a: MatView<'_, F>,
    b: MatViewMut<'_, F>,
    block_size: usize,
) {
    triangular::trsm_upper_blocked_dispatch(routes, a, b, block_size);
}

/// Solve a lower triangular system as in [`triangular::trsm_lower_blocked`] for
/// tests and comparisons. Forced routes bypass automatic product selection
/// with the same result, panics and O(m²·n) work.
pub fn trsm_lower_blocked<F: FiniteField>(
    routes: Routes,
    a: MatView<'_, F>,
    b: MatViewMut<'_, F>,
    block_size: usize,
) {
    triangular::trsm_lower_blocked_dispatch(routes, a, b, block_size);
}

/// Multiply by an upper triangle as in [`triangular::trmm_upper`] for tests
/// and comparisons, with the same result, panics and O(m²·n) work.
pub fn trmm_upper<F: FiniteField>(routes: Routes, a: MatView<'_, F>, b: MatViewMut<'_, F>) {
    triangular::trmm_upper_dispatch(routes, a, b);
}

/// Multiply by a lower triangle as in [`triangular::trmm_lower`] for tests
/// and comparisons, with the same result, panics and O(m²·n) work.
pub fn trmm_lower<F: FiniteField>(routes: Routes, a: MatView<'_, F>, b: MatViewMut<'_, F>) {
    triangular::trmm_lower_dispatch(routes, a, b);
}

/// Invert an upper triangle as in [`triangular::trtri_upper`] for tests and
/// comparisons, with the same result, panics and O(m³) work.
pub fn trtri_upper<F: FiniteField>(routes: Routes, a: MatViewMut<'_, F>) {
    triangular::trtri_upper_dispatch(routes, a);
}

/// Invert a lower triangle as in [`triangular::trtri_lower`] for tests and
/// comparisons, with the same result, panics and O(m³) work.
pub fn trtri_lower<F: FiniteField>(routes: Routes, a: MatViewMut<'_, F>) {
    triangular::trtri_lower_dispatch(routes, a);
}

/// Multiply two triangles as in [`triangular::trtrm`] for tests and
/// comparisons, with the same result, panics and O(m³) work.
pub fn trtrm<F: FiniteField>(routes: Routes, l: MatViewMut<'_, F>, u: MatView<'_, F>) {
    triangular::trtrm_dispatch(routes, l, u);
}

/// Run independent base GEMMs in the caller's pool for tests and comparisons.
/// Each product keeps the supplied choices, bypassing automatic kernel and
/// fold selection with the same result and classical O(m·k·n) work per pair.
/// Results and optional observations follow pair order. Field overrides can
/// return this function as their [`crate::field::panel_gemm::PanelProductBatch`].
/// Pass `None` for `parts` outside a field hook.
///
/// # Panics
///
/// As in [`crate::field::panel_gemm::parallel_base_products`], a pair must
/// have compatible fields and dimensions. Lent parts must match the pair count.
#[cfg(all(feature = "parallel", not(verify_lean)))]
pub fn parallel_base_products<B: FiniteField>(
    choice: Routes,
    products: &mut [crate::field::panel_gemm::PanelProduct<'_, B>],
    record_observations: bool,
    parts: Option<&mut [crate::field::panel_gemm::ProductParts]>,
) -> Vec<FieldMatrix<B>> {
    crate::field::panel_gemm::parallel_base_products_dispatch(
        choice,
        products,
        record_observations,
        parts,
    )
}

/// A prime field type whose GEMM route [`prime_gemm_route`] can predict:
/// [`Fp<P, M>`](crate::gfp::Fp) for every resource marker `M`.
#[cfg(feature = "simd")]
pub trait PrimeGemmField {
    #[doc(hidden)]
    fn gemm_route(
        routes: Routes,
        m: usize,
        k: usize,
        n: usize,
    ) -> crate::gfp::simd_ops::PrimeGemmRoute;
}

#[cfg(feature = "simd")]
impl<const P: u64, M: crate::field::resources::ResourceMarker> PrimeGemmField
    for crate::gfp::Fp<P, M>
{
    fn gemm_route(
        routes: Routes,
        m: usize,
        k: usize,
        n: usize,
    ) -> crate::gfp::simd_ops::PrimeGemmRoute {
        crate::gfp::simd_ops::prime_gemm_route_dispatch::<P>(routes, m, k, n)
    }
}

/// Predict the route a prime-field GEMM of `m × k` by `k × n` takes over `F`
/// for tests and comparisons, bypassing automatic scalar selection as in
/// [`gemm`]. `F` is [`Fp<P, M>`](crate::gfp::Fp): all resource markers
/// select the same product routes. The portable integer block is reported as deferred.
/// `crate::field::matrix::observe_gemm` under `test-support` records the
/// executed route of a product for comparison.
///
/// | Prime band | Default route on a supported host |
/// |---|---|
/// | 2 | Bitwise field arithmetic (deferred) |
/// | 3 through 251 | Byte lanes, integer panels on skinny outputs at 251, packed byte dots without vector kernels |
/// | 252 through 65535 | u16 panel, f64 cascade on wide outputs |
/// | Mersenne31 | Row-major strips or transposed dots |
/// | Other canonical Mersenne and Proth primes | Canonical field arithmetic (deferred) |
/// | Other Montgomery primes above 65536 | `Digits(D)` on admitted shapes, otherwise the portable integer block (deferred) |
///
/// `GoldilocksFp` has its own canonical carrier. The small and medium windows
/// use compile-time bounds. For full-length Montgomery digit products,
/// `D = ceil(bit_length(P−1)/s)` and `k · 2^(2s) ≤ 2^53`. One through four
/// digits take one, three, six and ten exact products. Centered inner chunks
/// report `Digits(1)`. Splitting only the right operand reports `Digits(2)`
/// for its two channels. AVX2/FMA, a full register tile and the private L2
/// footprint govern automatic admission.
/// Without a vector byte kernel, odd byte primes report
/// `ScalarByte` at nonempty shapes, and a forced register block defers to the
/// portable integer block. Constant work. Available with `simd`; the kernel
/// choice itself also applies to builds without `simd`.
#[cfg(feature = "simd")]
#[must_use]
pub fn prime_gemm_route<F: PrimeGemmField>(
    routes: Routes,
    m: usize,
    k: usize,
    n: usize,
) -> crate::gfp::simd_ops::PrimeGemmRoute {
    F::gemm_route(routes, m, k, n)
}

/// Predict the structural panel threshold for tests and comparisons under
/// the chosen byte-prime kernel, bypassing automatic scalar selection.
/// Constant work. Panics as in [`crate::field::panel_gemm::structural_min_volume`].
#[cfg(not(verify_lean))]
#[must_use]
pub fn structural_min_volume<B: FiniteField>(
    routes: Routes,
    d: usize,
    m: usize,
    k: usize,
    n: usize,
) -> usize {
    crate::field::panel_gemm::structural_min_volume_dispatch::<B>(routes, d, m, k, n)
}

/// Predict the panel route for tests and comparisons, bypassing automatic
/// byte-prime selection as in [`gemm`]. At most cubic work in the relative
/// degree. Panics as in [`crate::field::panel_gemm::panel_route`].
#[cfg(not(verify_lean))]
#[must_use]
pub fn panel_route<F: crate::field::panel_gemm::PanelCarrier>(
    routes: Routes,
    sample: &F,
    m: usize,
    k: usize,
    n: usize,
    threshold: crate::field::panel_gemm::PanelThreshold,
) -> crate::field::panel_gemm::PanelRoute {
    crate::field::panel_gemm::panel_route_with_policy(routes, sample, m, k, n, threshold, false)
}

#[cfg(all(test, not(verify_lean)))]
mod tests;
