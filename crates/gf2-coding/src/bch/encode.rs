//! Systematic BCH encoding over any supported base field.
//!
//! # Coordinate convention
//!
//! A codeword is the coefficient vector of a multiple of the generator
//! polynomial $g$ modulo $x^n - 1$: internal coordinate $i$ carries the
//! coefficient of $x^i$, the convention
//! [`spec`](crate::bch::spec) constructs the code under. Systematic encoding
//! of a message polynomial $m$ of degree below $k$ takes
//! $p = -(x^{n-k} m \bmod g)$ and $c = x^{n-k} m + p$, so $g$ divides $c$, the
//! message occupies the internal coordinates $n-k$ to $n-1$, and the parity
//! occupies $0$ to $n-k-1$.
//!
//! # Allocation
//!
//! [`BchCode::encode_systematic_with`] and the workspace
//! [`BatchEncoder::encode_batch_into`] make zero heap allocations for the
//! whole call, input validation included, on every call from the first, once
//! the code, the workspace and the caller's symbols exist. Building a code, a
//! workspace, a field descriptor or an element may allocate and carries the
//! one-time state: a runtime field builds its identity when its descriptor is
//! constructed, and a workspace holds every buffer an encode writes and
//! builds the constants its code shares with the code's clones. A code
//! constructed separately with the same fingerprint builds its own on its
//! first encode.
//!
//! The contract covers every `gf2-core` symbol field that can carry a BCH
//! code: prime fields, runtime binary extensions,
//! [`Gf2mWide`](gf2_core::gf2m::Gf2mWide), `QuadraticExt`, `CubicExt`,
//! compile-time and runtime quotient fields and their towers, and symbols
//! built through a separately constructed descriptor of the code's field.
//! The field-generic path meets it through [`FiniteField::mul_add_assign`],
//! [`FiniteField::neg_assign`] and [`Clone::clone_from`] with scratch the
//! registers hold, so a symbol type that owns heap storage and keeps the
//! default bodies of those methods allocates per operation. The entry points
//! that take no workspace keep nothing between calls: they read the
//! constants the code builds on its first encode and shares with its clones,
//! and run over call-local registers, which a packed encode holds on the
//! stack up to a 2 KiB staging run and every other encode allocates and
//! frees within the call.
//!
//! # Examples
//!
//! A batch encode with a workspace allocated once and caller-owned outputs.
//!
//! ```
//! use gf2_coding::bch::spec::{BchSpec, BinaryBchCode, DesignedDistance};
//! use gf2_coding::traits::block::{BatchEncoder, BlockEncoder};
//! use gf2_core::field::extension::BinaryPrimeExt;
//! use gf2_core::gf2m::Gf2mField;
//! use gf2_core::BitVec;
//!
//! let extension = BinaryPrimeExt::new(Gf2mField::new(5, 0b100101))?;
//! let code = BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
//!     extension,
//!     designed_distance: DesignedDistance::try_from(7)?,
//! })?;
//!
//! let messages: Vec<BitVec> = (0..64)
//!     .map(|seed| BitVec::random_seeded(code.k(), seed))
//!     .collect();
//! let mut codewords = vec![BitVec::zeros(code.n()); messages.len()];
//!
//! let mut workspace = code.encode_workspace()?;
//! code.encode_batch_into(&messages, &mut workspace, &mut codewords)?;
//!
//! // Input order, and the same bytes the single-message path produces.
//! for (message, codeword) in messages.iter().zip(&codewords) {
//!     assert_eq!(*codeword, code.encode(message)?);
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use std::num::NonZeroUsize;
use std::slice;
use std::sync::OnceLock;

use gf2_core::compute::{for_each_partition, PartitionDispatch};
use gf2_core::field::extension::{FieldExtension, FieldIdentity};
use gf2_core::field::{FieldPoly, FieldVec, FiniteField};
use gf2_core::gfp::Fp;
use gf2_core::{packed_window, BitVec};
use gf2_kernels_simd::bch_encode::{self, BchEncodeFns, BITSLICE_LANES};

use crate::bch::error::BchError;
use crate::bch::spec::BchCode;
use crate::error::CodeError;
use crate::traits::block::{
    validate_symbol_field, BatchEncoder, BlockCode, BlockEncoder, SymbolMatrix, SymbolSequence,
};
use crate::transform::CoordinateMap;
use crate::tuning::EncodeSelectors;
use crate::CodeFingerprint;

/// The coordinate layout a systematic encoding presents to a caller.
///
/// A layout is a bijection from user coordinates onto the internal
/// coordinates described at the [module level](self#coordinate-convention),
/// where coordinate $i$ is the coefficient of $x^i$. Every variant satisfies
/// the same systematic contract: user coordinates $0$ to $k-1$ carry the
/// message degrees $n-k$ to $n-1$, and user coordinates $k$ to $n-1$ carry
/// the parity degrees $0$ to $n-k-1$. The message is therefore readable from
/// the first $k$ user coordinates under every layout, and the layout decides
/// which degree each of those coordinates carries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SystematicLayout {
    /// `[message | parity]` with both blocks in ascending degree order.
    ///
    /// User coordinate $u$ carries internal coordinate $(u + n - k) \bmod n$,
    /// a cyclic rotation by the redundancy. This is the default layout.
    #[default]
    MessageParityAscending,

    /// `[message | parity]` with both blocks in descending degree order.
    ///
    /// User coordinate $u$ carries internal coordinate $n - 1 - u$, so the
    /// first user coordinate holds the highest-degree coefficient. This is
    /// the transmission order the DVB-T2 outer BCH code declares.
    MessageParityDescending,
}

/// One code, one layout: the descriptor a systematic encode call consumes.
///
/// A plan borrows a constructed code's generator and encode preparation and
/// copies its dimensions and symbol-field witness, so its parameters are
/// consistent by construction: $k \le n$ and $\deg g = n - k$. It also carries the kernel
/// bundle resolved for the call, which every batch partition reads. Build one
/// with [`BchCode::systematic_plan`]. Evaluating the layout mapping through a plan
/// is arithmetic on `usize`, which is what makes layout selection free at the
/// call site.
#[derive(Clone, PartialEq, Eq)]
pub struct SystematicPlan<'a, F: FiniteField> {
    generator: &'a FieldPoly<F>,
    pub(super) preparation: &'a BchEncodePreparation,
    zero: &'a F,
    length: usize,
    dimension: usize,
    layout: SystematicLayout,
    /// The kernel bundle this plan's encodes run on every worker, resolved
    /// once when the plan is built.
    kernels: &'a PlanKernels,
}

/// A resolved kernel bundle. Its choice is the dispatch identity; its name is
/// for reporting.
#[derive(Clone, Copy)]
struct PlanKernels {
    fns: BchEncodeFns,
    choice: EncodeKernelChoice,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EncodeKernelChoice {
    Portable,
    Detected,
}

impl PartialEq for PlanKernels {
    fn eq(&self, other: &Self) -> bool {
        self.choice == other.choice
    }
}

impl Eq for PlanKernels {}

impl<F: FiniteField> std::fmt::Debug for SystematicPlan<'_, F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SystematicPlan")
            .field("length", &self.length)
            .field("dimension", &self.dimension)
            .field("layout", &self.layout)
            .finish_non_exhaustive()
    }
}

impl<'a, F: FiniteField> SystematicPlan<'a, F> {
    /// Returns the codeword length $n$.
    pub fn length(&self) -> usize {
        self.length
    }

    /// Returns the message dimension $k$.
    pub fn dimension(&self) -> usize {
        self.dimension
    }

    /// Returns the redundancy $r = n - k$, the degree of the generator.
    pub fn redundancy(&self) -> usize {
        self.length - self.dimension
    }

    /// Returns the layout this plan encodes under.
    pub fn layout(&self) -> SystematicLayout {
        self.layout
    }

    /// Returns the monic generator polynomial over the base field.
    pub fn generator(&self) -> &'a FieldPoly<F> {
        self.generator
    }

    /// Returns the zero witness of the code-symbol field.
    pub fn symbol_zero(&self) -> &'a F {
        self.zero
    }

    /// Returns the internal coordinate presented at `user`.
    ///
    /// The result is the exponent $i$ of the monomial $x^i$ whose coefficient
    /// user coordinate `user` carries.
    ///
    /// # Errors
    ///
    /// Returns [`CodeError::CoordinateOutOfRange`] when `user` is not below
    /// the codeword length.
    pub fn internal_coordinate(&self, user: usize) -> Result<usize, CodeError> {
        if user >= self.length {
            return Err(CodeError::CoordinateOutOfRange {
                coordinate: user,
                length: self.length,
            });
        }
        Ok(self.internal_at(user))
    }

    /// Returns the user coordinate that presents `internal`.
    ///
    /// This is the inverse of [`internal_coordinate`](Self::internal_coordinate).
    ///
    /// # Errors
    ///
    /// Returns [`CodeError::CoordinateOutOfRange`] when `internal` is not
    /// below the codeword length.
    pub fn user_coordinate(&self, internal: usize) -> Result<usize, CodeError> {
        if internal >= self.length {
            return Err(CodeError::CoordinateOutOfRange {
                coordinate: internal,
                length: self.length,
            });
        }
        Ok(self.user_at(internal))
    }

    /// Decides whether a message and codeword buffer have the lengths this
    /// plan encodes between.
    ///
    /// # Errors
    ///
    /// Returns [`CodeError::BufferLengthMismatch`] naming the dimension when
    /// `message` is not $k$, and naming the length when `codeword` is not
    /// $n$; the message is reported first.
    pub fn validate_lengths(&self, message: usize, codeword: usize) -> Result<(), CodeError> {
        if message != self.dimension {
            return Err(CodeError::BufferLengthMismatch {
                expected: self.dimension,
                actual: message,
            });
        }
        if codeword != self.length {
            return Err(CodeError::BufferLengthMismatch {
                expected: self.length,
                actual: codeword,
            });
        }
        Ok(())
    }

    /// Materializes the layout as a [`CoordinateMap`] from user coordinates
    /// to internal coordinates.
    ///
    /// The arithmetic accessors above are the form an encoding path uses; this
    /// materialization exists for consumers that compose the layout with the
    /// coordinate provenance of a derived code, and costs $O(n)$ time and
    /// memory.
    ///
    /// # Errors
    ///
    /// Propagates the [`CodeError`] [`CoordinateMap::from_permutation`]
    /// reports for a map that is not injective. A declared layout is a
    /// bijection, so a conforming plan does not produce one.
    pub fn to_coordinate_map(&self) -> Result<CoordinateMap, CodeError> {
        let coordinates: Vec<usize> = (0..self.length)
            .map(|user| self.internal_at(user))
            .collect();
        CoordinateMap::from_permutation(self.length, coordinates)
    }

    /// The layout mapping, for a `user` already known to be in range.
    pub(crate) fn internal_at(&self, user: usize) -> usize {
        match self.layout {
            SystematicLayout::MessageParityAscending => {
                let shifted = user + self.redundancy();
                if shifted >= self.length {
                    shifted - self.length
                } else {
                    shifted
                }
            }
            SystematicLayout::MessageParityDescending => self.length - 1 - user,
        }
    }

    /// The inverse layout mapping, for an `internal` already known to be in
    /// range.
    pub(crate) fn user_at(&self, internal: usize) -> usize {
        match self.layout {
            SystematicLayout::MessageParityAscending => {
                let shifted = internal + self.dimension;
                if shifted >= self.length {
                    shifted - self.length
                } else {
                    shifted
                }
            }
            SystematicLayout::MessageParityDescending => self.length - 1 - internal,
        }
    }

    /// Returns the correspondence $\sigma$ from the declared layout's
    /// coordinates to the default layout's coordinates that carry the same
    /// internal coordinate.
    ///
    /// The returned map takes a coordinate below $n$. It maps $0$ to $k - 1$
    /// onto itself, because every layout carries the message there.
    pub(crate) fn default_correspondence(&self, dimension: usize) -> impl Fn(usize) -> usize + '_ {
        let declared = SystematicPlan {
            dimension,
            length: dimension + self.redundancy(),
            ..self.clone()
        };
        let default = SystematicPlan {
            layout: SystematicLayout::default(),
            ..declared.clone()
        };
        move |user| default.user_at(declared.internal_at(user))
    }

    /// An upper bound on the internal coordinates the user coordinates
    /// `first..=last` carry, for `first <= last` below the length.
    ///
    /// The bound is exact when the range lies inside one systematic block
    /// under [`SystematicLayout::MessageParityAscending`], and always under
    /// [`SystematicLayout::MessageParityDescending`].
    pub(crate) fn internal_upper_bound(&self, first: usize, last: usize) -> usize {
        match self.layout {
            SystematicLayout::MessageParityAscending => {
                if last < self.dimension || first >= self.dimension {
                    self.internal_at(last)
                } else {
                    self.length - 1
                }
            }
            SystematicLayout::MessageParityDescending => self.internal_at(first),
        }
    }

    /// The user coordinate carrying the message coefficient of $x^{r+degree}$.
    fn message_at(&self, degree: usize) -> usize {
        self.user_at(self.redundancy() + degree)
    }

    /// The generator's coefficient of $x^{degree}$, for a `degree` below the
    /// redundancy, which is the form [`EncodeRegisters::low`] holds the low
    /// coefficients in.
    fn low_coefficient(&self, degree: usize) -> &F {
        self.generator.try_coeff(degree).unwrap_or(self.zero)
    }
}

/// The low `redundancy` coefficients of `generator` as one bit per degree,
/// set where the coefficient is nonzero, packed little-endian in
/// `redundancy.div_ceil(64)` words. Over `GF(2)` this is the packed
/// generator the shift register reduces by.
fn packed_low_words<F: FiniteField>(generator: &FieldPoly<F>, redundancy: usize) -> Box<[u64]> {
    let mut words = vec![0u64; redundancy.div_ceil(64)];
    for (degree, coefficient) in generator.iter().take(redundancy).enumerate() {
        words[degree / 64] |= u64::from(!coefficient.is_zero()) << (degree % 64);
    }
    words.into_boxed_slice()
}

/// The packed encode state a code shares with its clones:
/// [`packed_low_words`], and the fold headers with constants and the
/// reduction tables, built by the first encode that reads them.
pub(crate) struct BchEncodePreparation {
    packed_low: Box<[u64]>,
    /// Per bundle, portable last, the header and constants of each layout's
    /// [`packed_build_fold`] buffer.
    folds: [OnceLock<[Box<[u64]>; 2]>; 2],
    /// Reduction tables indexed by [`prepared_layout_tag`].
    tables: [OnceLock<Box<[u64]>>; 2],
}

/// Compares the generator words alone: the rest derives from them.
impl PartialEq for BchEncodePreparation {
    fn eq(&self, other: &Self) -> bool {
        self.packed_low == other.packed_low
    }
}

impl Eq for BchEncodePreparation {}

impl BchEncodePreparation {
    pub(crate) fn new<F: FiniteField>(generator: &FieldPoly<F>, redundancy: usize) -> Self {
        Self {
            packed_low: packed_low_words(generator, redundancy),
            folds: Default::default(),
            tables: Default::default(),
        }
    }

    /// The generator's low coefficients packed one bit per degree.
    pub(crate) fn packed_low(&self) -> &[u64] {
        &self.packed_low
    }

    /// The fold header and constants `plan` folds through, both layouts
    /// built under the active selectors on the first call for its bundle.
    fn fold_head(&self, plan: &SystematicPlan<'_, Fp<2>>) -> &[u64] {
        let slot = usize::from(!encode_kernels_accelerated(plan));
        let folds = self.folds[slot].get_or_init(|| {
            let (accumulators, run_blocks, frames) = fold_geometry(plan, active_encode_selectors());
            let words = self.packed_low.len();
            let mut register = vec![0u64; words];
            std::array::from_fn(|tag| {
                let plan = SystematicPlan {
                    layout: LAYOUTS[tag],
                    ..plan.clone()
                };
                let mut fold = Vec::new();
                let low = &self.packed_low;
                packed_build_fold(
                    &plan,
                    accumulators,
                    run_blocks,
                    frames,
                    low,
                    &mut register,
                    &mut fold,
                );
                fold.truncate(FOLD_HEADER_WORDS + fold_constant_words(accumulators, words));
                fold.into_boxed_slice()
            })
        });
        &folds[prepared_layout_tag(plan.layout()) as usize]
    }

    /// The reduction tables of `layout`, built on the first call for it.
    fn tables(&self, layout: SystematicLayout, redundancy: usize) -> &[u64] {
        self.tables[prepared_layout_tag(layout) as usize].get_or_init(|| {
            let low = &self.packed_low;
            let mut tables = vec![0u64; table_body_words(low.len()) - 1].into_boxed_slice();
            let build = match layout {
                SystematicLayout::MessageParityAscending => packed_build_ascending_tables,
                SystematicLayout::MessageParityDescending => packed_build_reflected_tables,
            };
            build(redundancy, low, &mut tables);
            tables
        })
    }
}

/// One registered batch-encoding algorithm family.
///
/// Every family computes the same systematic codeword — the one the
/// [module level](self#coordinate-convention) defines — so a batch encoded
/// under any two of them is bit-identical. They differ in how many message
/// coefficients one reduction step consumes and in what precomputation that
/// step needs, which is what makes the choice between them a profile
/// question rather than a semantic one.
///
/// [`REGISTERED`](Self::REGISTERED) is the registry. The dispatch seam walks
/// [`preference`](Self::preference) of the host's kernel bundle and takes
/// the first entry the representation implements for the plan and the active
/// profile admits. [`REFERENCE`](Self::REFERENCE) closes it and is
/// implemented for every plan in every representation, so the walk always
/// terminates on an available family.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum EncodeFamily {
    /// The bit-serial shift-register recurrence, one message coefficient per
    /// step.
    ///
    /// This is the reference: every representation implements it for every
    /// plan.
    PolyRemainderScalar,

    /// Table-driven remainder, consuming
    /// [`TABLE_REMAINDER_BLOCK_BITS`] message coefficients per step through
    /// four 256-entry reduction tables.
    ///
    /// A step costs one packed shift and four table reads whatever the
    /// generator degree is, against one shift and one conditional
    /// generator XOR per coefficient in the reference. The tables are a
    /// function of the generator alone and are built once per code and
    /// layout, on the first encode that reads them.
    /// Under [`SystematicLayout::MessageParityDescending`] the step runs in
    /// the reflected domain over reflected tables, reading message words in
    /// their stored bit order.
    TableRemainder,

    /// Bit-sliced interleaved reduction, advancing
    /// [`gf2_kernels_simd::bch_encode::BITSLICE_LANES`] frames of a batch per
    /// step.
    ///
    /// The batch is transposed into bit-slices — one word per register
    /// coefficient, one bit of that word per frame — and the shift-register
    /// recurrence then advances every frame of a lane group in the same word
    /// operations. A step costs one word per register coefficient for the
    /// whole group, so the per-message coefficient cost falls with the
    /// register width the kernel reduces in rather than with the generator
    /// degree, and a lane group's transposes are amortized over all $k$
    /// message degrees.
    ///
    /// The kernels are
    /// [`gf2_kernels_simd::bch_encode`]'s: its accelerated bundle where the
    /// host detects the features that module names, and its portable bundle
    /// otherwise. Both write the same bits.
    BitsliceInterleaved,

    /// Carry-less-multiply fold, consuming 64 message coefficients per
    /// multiply of each remainder word.
    ///
    /// For generators of degree up to 256 the message's 64-coefficient blocks
    /// fold in chunks of $L$ into an unreduced accumulator of $L$ words, one
    /// product with a precomputed $x^{64(L+i)} \bmod g$ per accumulator word
    /// and remainder word, and the accumulator reduces once at the end by
    /// Barrett steps. The products of a chunk are independent, so $L$, which
    /// [`gf2_kernels_simd::bch_encode::fold_accumulators`] derives from the
    /// multiplier's latency and issue rate, keeps the multiplier busy. Wider
    /// generators, and messages of fewer than $L$ blocks, fold one block at a
    /// time, reducing $R x^{64} + B x^{r}$ by one Barrett quotient and one
    /// product with the generator. Under
    /// [`SystematicLayout::MessageParityDescending`] both folds run in the
    /// reflected domain, over $g^*(x) = x^r g(1/x)$, so message words enter
    /// and parity leaves in their stored bit order: the chunk fold through the
    /// same kernels with reflected constants, the block fold through
    /// [`gf2_kernels_simd::bch_encode::BchFoldReflectedFn`], one frame at a
    /// time. Either way it
    /// is about $\lceil r/64 \rceil$ carry-less multiplies per 64 message
    /// coefficients, against one shift and one conditional generator
    /// exclusive-or per coefficient in the reference.
    ///
    /// The block fold advances groups of independent frames in lockstep
    /// with one dispatch per group's staged run. The kernels are
    /// [`gf2_kernels_simd::bch_encode`]'s: its PCLMULQDQ fold where the
    /// host detects the features that module names, and its portable
    /// carry-less multiply otherwise. Both write the same bits.
    ClmulFold,
}

impl EncodeFamily {
    /// The family every representation implements for every plan.
    pub const REFERENCE: Self = Self::PolyRemainderScalar;

    /// Every registered family, [`REFERENCE`](Self::REFERENCE) last.
    pub const REGISTERED: &'static [Self] = &[
        Self::BitsliceInterleaved,
        Self::ClmulFold,
        Self::TableRemainder,
        Self::REFERENCE,
    ];

    /// The order the dispatch seam considers the families in, cheapest per
    /// message coefficient first, for a host whose kernel bundle is
    /// `accelerated` or portable.
    ///
    /// The seam takes the first entry that is both available for the plan's
    /// representation and admitted by the active profile, and ends at
    /// [`REFERENCE`](Self::REFERENCE). An accelerated fold costs
    /// $1 + \lceil r/64 \rceil$ carry-less multiplies per 64 coefficients,
    /// below a table step's four lookups and $\lceil r/64 \rceil$-word shift
    /// per 32 and below a lane group's $r$ word operations per coefficient
    /// for 64 frames. A portable multiply is a loop over its operand's bits,
    /// so without acceleration the table leads.
    #[must_use]
    pub const fn preference(accelerated: bool) -> &'static [Self] {
        if accelerated {
            &[
                Self::ClmulFold,
                Self::BitsliceInterleaved,
                Self::TableRemainder,
                Self::REFERENCE,
            ]
        } else {
            &[
                Self::TableRemainder,
                Self::BitsliceInterleaved,
                Self::ClmulFold,
                Self::REFERENCE,
            ]
        }
    }

    /// Returns this family's stable spelling.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::PolyRemainderScalar => "poly-remainder-scalar",
            Self::TableRemainder => "table-remainder",
            Self::BitsliceInterleaved => "bitslice-interleaved",
            Self::ClmulFold => "clmul-fold",
        }
    }

    /// Returns the family a stable spelling names, or `None` for a spelling
    /// no registered family carries.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::REGISTERED
            .iter()
            .copied()
            .find(|family| family.name() == name)
    }
}

impl core::fmt::Display for EncodeFamily {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(self.name())
    }
}

/// Every declared layout, in [`prepared_layout_tag`] order.
const LAYOUTS: &[SystematicLayout] = &[
    SystematicLayout::MessageParityAscending,
    SystematicLayout::MessageParityDescending,
];

/// Message coefficients [`EncodeFamily::TableRemainder`] consumes per step.
pub const TABLE_REMAINDER_BLOCK_BITS: usize = 32;

/// Block coefficients one reduction table is indexed by.
const TABLE_REMAINDER_TABLE_BITS: usize = 8;

/// Reduction tables [`EncodeFamily::TableRemainder`] reads per step, one per
/// [`TABLE_REMAINDER_TABLE_BITS`]-coefficient slice of a
/// [`TABLE_REMAINDER_BLOCK_BITS`]-bit block.
const TABLE_REMAINDER_TABLES: usize = TABLE_REMAINDER_BLOCK_BITS / TABLE_REMAINDER_TABLE_BITS;

/// Entries in one reduction table, one per value of the slice it reads.
const TABLE_REMAINDER_ENTRIES: usize = 1 << TABLE_REMAINDER_TABLE_BITS;

/// Default minimum redundancy at which [`EncodeFamily::TableRemainder`] is
/// selected: one [`TABLE_REMAINDER_BLOCK_BITS`] block, the smallest register
/// the family's step splits.
///
/// A profile's `encode.table_remainder_min_redundancy` moves the boundary;
/// the selected codewords are the same bytes either way.
pub const TABLE_REMAINDER_MIN_REDUNDANCY: usize = TABLE_REMAINDER_BLOCK_BITS;

/// Default minimum batch length at which [`EncodeFamily::TableRemainder`] is
/// selected: one, since the family reduces each message on its own.
pub const TABLE_REMAINDER_MIN_BATCH: usize = 1;

/// Default minimum batch length at which
/// [`EncodeFamily::BitsliceInterleaved`] is selected: one full lane group of
/// [`gf2_kernels_simd::bch_encode::BITSLICE_LANES`] frames, below which the
/// group's unfilled lanes cost as much as filled ones.
///
/// A profile's `encode.bitslice_interleaved_min_batch` moves the boundary;
/// the selected codewords are the same bytes either way.
pub const BITSLICE_INTERLEAVED_MIN_BATCH: usize = bch_encode::BITSLICE_LANES;

/// Default minimum batch length at which [`EncodeFamily::ClmulFold`] is
/// selected: one, since the block fold accepts a partial frame group.
///
/// A profile's `encode.clmul_fold_min_batch` moves the boundary; the
/// selected codewords are the same bytes either way.
pub const CLMUL_FOLD_MIN_BATCH: usize = 1;

/// Decides whether the active selectors admit `family` for a plan of
/// redundancy `redundancy` over a batch of `batch_len` messages.
///
/// Admission is the profile's half of the decision. It composes with, and
/// never overrides, the availability
/// [`SystematicKernel::family_available`] reports, so no selector value
/// selects a family a representation cannot run.
fn family_admitted(
    selectors: &EncodeSelectors,
    family: EncodeFamily,
    redundancy: usize,
    batch_len: usize,
) -> bool {
    match family {
        EncodeFamily::PolyRemainderScalar => true,
        EncodeFamily::TableRemainder => {
            redundancy >= selectors.table_remainder_min_redundancy()
                && batch_len >= selectors.table_remainder_min_batch()
        }
        EncodeFamily::BitsliceInterleaved => {
            batch_len >= selectors.bitslice_interleaved_min_batch()
        }
        EncodeFamily::ClmulFold => batch_len >= selectors.clmul_fold_min_batch(),
    }
}

/// Reports the family the seam selects from already-resolved selectors.
///
/// `available` answers [`SystematicKernel::family_available`] for the plan
/// being encoded under. The walk is over [`EncodeFamily::preference`] of
/// `accelerated` and ends at [`EncodeFamily::REFERENCE`], which every
/// representation makes available, so the result is always a family the
/// caller can run.
fn select_family_resolved(
    selectors: &EncodeSelectors,
    redundancy: usize,
    batch_len: usize,
    accelerated: bool,
    available: impl Fn(EncodeFamily) -> bool,
) -> EncodeFamily {
    EncodeFamily::preference(accelerated)
        .iter()
        .copied()
        .find(|&family| {
            available(family) && family_admitted(selectors, family, redundancy, batch_len)
        })
        .unwrap_or(EncodeFamily::REFERENCE)
}

/// Reports the family the seam selects for `plan` over `batch_len` messages
/// under the process-wide profile.
///
/// This is the one place a batch entry point reads the profile. It resolves
/// the coding tuning section once per batch call, never per message, and
/// returns its encode selectors with the family, for the family's
/// preparation.
fn select_family<F, S>(
    plan: &SystematicPlan<'_, F>,
    batch_len: usize,
) -> (EncodeFamily, &'static EncodeSelectors)
where
    F: FieldIdentity,
    S: SystematicKernel<F>,
{
    let selectors = active_encode_selectors();
    let family = select_family_resolved(
        selectors,
        plan.redundancy(),
        batch_len,
        encode_kernels_accelerated(plan),
        |family| S::family_available(family, plan),
    );
    (family, selectors)
}

/// The encode selectors of the process-wide coding section. Reading them
/// resolves the process's tuning authority. Encode entry points and workspace
/// construction call this; representation-level register construction does not.
fn active_encode_selectors() -> &'static EncodeSelectors {
    // Valid because `PROCESS_TUNING` freezes on its first resolution and `install`
    // fails after it; a thread-local tuning override would make this cache wrong.
    static SELECTORS: OnceLock<&'static EncodeSelectors> = OnceLock::new();
    SELECTORS.get_or_init(|| crate::tuning::active().section.encode())
}

/// The encode selectors registers are built with: the structural defaults of
/// [`CodingSelectors::CONSERVATIVE`](crate::tuning::CodingSelectors::CONSERVATIVE),
/// which resolve no profile.
const STRUCTURAL_SELECTORS: &EncodeSelectors = &crate::tuning::CodingSelectors::CONSERVATIVE.encode;

/// The buffers a systematic recurrence runs over.
///
/// A representation fixes the word type $W$: base-field elements for the
/// field-generic path, packed `u64` words for the packed binary path. The
/// buffers are sized from the plan's redundancy $r$ and are only ever
/// overwritten in place afterwards, which is what makes an encode that owns
/// them allocation-free.
///
/// Build these through [`BatchEncoder::encode_workspace`], which pairs them with
/// the fingerprint of the code they were derived from;
/// [`SystematicKernel::registers`] is the representation-specific half a
/// kernel supplies.
#[derive(Clone)]
pub struct EncodeRegisters<W> {
    /// The shift register, holding the running remainder.
    ///
    /// The recurrence resets it before the first message degree, so its
    /// contents on entry carry no meaning.
    pub register: Vec<W>,

    /// The generator's low $r$ coefficients, in ascending degree order.
    ///
    /// The reduction $x^r \equiv -(g_{r-1}x^{r-1} + \cdots + g_0)$ uses
    /// exactly these, so the monic leading coefficient never enters the
    /// recurrence.
    pub low: Vec<W>,

    /// Precomputed reduction tables for the families that read one.
    ///
    /// [`SystematicKernel::registers`] fills this for every family the
    /// representation implements for the plan, so a batch call selects a
    /// prepared family whichever one the profile admits and never sizes this
    /// buffer itself. It stays empty when no available family reduces
    /// through a table, which is the case for
    /// [`EncodeFamily::REFERENCE`] alone. Its length and layout belong to
    /// the families that read it.
    pub tables: Vec<W>,

    /// Lane-group scratch for the families that reduce a whole batch slice
    /// at once.
    ///
    /// [`EncodeFamily::BitsliceInterleaved`] is the family that reads it, and
    /// [`gf2_kernels_simd::bch_encode::bitslice_split`] is what carves it
    /// into the generator masks, the bit-sliced register, and the per-lane
    /// parity runs. Its length is a function of the plan's redundancy and the
    /// kernel's fixed lane width, so one lane group of any batch reduces over
    /// the same buffer. It stays empty when no available family reduces in
    /// lanes.
    pub lanes: Vec<W>,

    /// Reduction constants and message-block run for the families that fold
    /// a block at a time.
    ///
    /// [`EncodeFamily::ClmulFold`] is the family that reads it, and it holds
    /// a reduction constant derived from the plan's generator, or from its
    /// reflection under [`SystematicLayout::MessageParityDescending`], the
    /// fold geometry, and either that generator's chunk constants with a
    /// message-block run, or a lockstep group's staged blocks and
    /// remainders. The redundancy and low coefficients follow
    /// the scratch. This buffer is empty when no available family folds. A
    /// packed workspace holds the staging alone, and the constants and
    /// reduction tables stay with its code.
    pub fold: Vec<W>,

    /// Element scratch of the field-generic recurrence: the negated feedback
    /// symbol and the product scratch its
    /// [`mul_add_assign`](FiniteField::mul_add_assign) steps write through.
    ///
    /// [`SystematicKernel::reset_registers`] sizes it, the product scratch
    /// to its full nested depth, and every encode overwrites it before
    /// reading, so a caller never initializes it. The
    /// packed binary representation leaves it empty.
    pub scratch: Vec<W>,
}

impl<W> std::fmt::Debug for EncodeRegisters<W> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EncodeRegisters")
            .field("register", &self.register.len())
            .field("low", &self.low.len())
            .field("tables", &self.tables.len())
            .field("lanes", &self.lanes.len())
            .field("fold", &self.fold.len())
            .field("scratch", &self.scratch.len())
            .finish_non_exhaustive()
    }
}

/// The reusable scratch one code's systematic encoding needs.
///
/// A workspace pairs one representation's [`EncodeRegisters`] with a
/// fingerprint of the code that built them. Allocate it once with
/// [`BatchEncoder::encode_workspace`] and pass the same value to every
/// [`encode_systematic_with`](BchCode::encode_systematic_with) or
/// [`encode_batch_into`](BatchEncoder::encode_batch_into) call: the buffers are
/// sized there and only overwritten afterwards, so an encode over it reaches
/// no allocator under the [module's allocation contract](self#allocation).
/// An encode rejects a workspace built by another code
/// with [`BchError::WorkspaceMismatch`], and one workspace serves every
/// [`SystematicLayout`] of its code.
#[derive(Clone, Debug)]
pub struct BchEncodeWorkspace<W> {
    /// Fingerprint of the producing code, checked on every encode.
    fingerprint: CodeFingerprint,
    registers: EncodeRegisters<W>,
}

impl<W> BchEncodeWorkspace<W> {
    /// Returns the fingerprint of the code this workspace was built for.
    ///
    /// Two workspaces are interchangeable exactly when this value agrees;
    /// an encode reports [`BchError::WorkspaceMismatch`] carrying both
    /// fingerprints otherwise.
    pub fn code_fingerprint(&self) -> CodeFingerprint {
        self.fingerprint
    }

    /// Returns the buffers the recurrence runs over.
    pub fn registers(&self) -> &EncodeRegisters<W> {
        &self.registers
    }
}

/// Returns how many workers a parallel batch encode can occupy here.
///
/// This is the rayon pool's width with the `parallel` feature, and one
/// without it. A larger worker count remains valid and produces the same
/// bytes: it fixes the partition boundaries and the workspace count, and the
/// partitions then share the threads available.
#[must_use]
pub fn max_parallel_batch_workers() -> NonZeroUsize {
    #[cfg(feature = "parallel")]
    {
        NonZeroUsize::new(rayon::current_num_threads()).unwrap_or(NonZeroUsize::MIN)
    }
    #[cfg(not(feature = "parallel"))]
    {
        NonZeroUsize::MIN
    }
}

/// Registers holding no buffer, which
/// [`SystematicKernel::reset_registers`] sizes for a plan.
fn unsized_registers<W>() -> EncodeRegisters<W> {
    EncodeRegisters {
        register: Vec::new(),
        low: Vec::new(),
        tables: Vec::new(),
        lanes: Vec::new(),
        fold: Vec::new(),
        scratch: Vec::new(),
    }
}

/// Runs `encode` over `words` zeroed words: on the stack up to a 2 KiB
/// staging run beside a chunk-fold register, allocated for the call above it.
fn with_call_scratch<R>(words: usize, encode: impl FnOnce(&mut [u64]) -> R) -> R {
    fn on_stack<const N: usize, R>(words: usize, encode: impl FnOnce(&mut [u64]) -> R) -> R {
        encode(&mut [0u64; N][..words])
    }
    const STACK: usize = 2048 / size_of::<u64>() + bch_encode::FOLD_UNROLLED_WORDS;
    match words {
        0..=8 => on_stack::<8, R>(words, encode),
        9..=64 => on_stack::<64, R>(words, encode),
        65..=STACK => on_stack::<STACK, R>(words, encode),
        _ => encode(&mut vec![0u64; words]),
    }
}

/// The address, length, and capacity of every buffer `registers` holds.
///
/// The encoding paths size these buffers once and overwrite them in place
/// afterwards, so two equal snapshots witness that the encodes between them
/// reached no allocator. Exposed to tests through
/// [`crate::test_support`].
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn register_shape<W>(registers: &EncodeRegisters<W>) -> Vec<(usize, usize, usize)> {
    [
        &registers.register,
        &registers.low,
        &registers.tables,
        &registers.lanes,
        &registers.fold,
        &registers.scratch,
    ]
    .into_iter()
    .map(|buffer| (buffer.as_ptr() as usize, buffer.len(), buffer.capacity()))
    .collect()
}

/// The accumulator count and run length in message blocks the
/// [`EncodeFamily::ClmulFold`] preparation of `registers` holds, or `None`
/// before it is prepared.
#[cfg(test)]
fn fold_run_shape(registers: &EncodeRegisters<u64>) -> Option<(usize, usize)> {
    let header = registers.fold.get(..FOLD_HEADER_WORDS)?;
    Some((header[1] as usize, header[2] as usize))
}

/// The accumulator count and run length of the fold header and constants
/// `plan`'s code shares, or `None` for a plan with no parity. Exposed to tests
/// through [`crate::test_support`].
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn prepared_fold_run(plan: &SystematicPlan<'_, Fp<2>>) -> Option<(usize, usize)> {
    let head = (plan.redundancy() > 0).then(|| plan.preparation.fold_head(plan))?;
    Some((head[1] as usize, head[2] as usize))
}

/// The systematic encoding kernel of one symbol representation.
///
/// The trait exists because a systematic encoder has two storage strategies:
/// packed `u64` words for a binary code and base-field elements for a code
/// over any other field. Implementing it for a representation is what makes
/// [`BchCode::encode_systematic`] and the canonical [`BlockEncoder`]
/// available for codes stored that way. This crate implements it for
/// [`FieldVec`] over every base field and for [`BitVec`] over `GF(2)`.
///
/// An implementation writes every codeword coordinate, so a buffer holding a
/// previous result needs no clearing, and it produces the same codeword as
/// the reference recurrence stated at the [module level](self).
///
/// [`encode_systematic_with`](Self::encode_systematic_with) is the primitive:
/// it runs the reference recurrence over registers the caller owns, under the
/// [module's allocation contract](self#allocation).
/// [`encode_systematic_into`](Self::encode_systematic_into)
/// is the form that takes no workspace, and runs over registers it owns for
/// the call. A representation that implements an algorithm family
/// beyond the reference declares it through
/// [`family_available`](Self::family_available) and runs it from
/// [`encode_systematic_family`](Self::encode_systematic_family).
pub trait SystematicKernel<F: FieldIdentity>: SymbolSequence<F> {
    /// The word this representation's shift register is stored in.
    type Word: Clone + core::fmt::Debug + 'static;

    /// Sizes `registers` for `plan` and writes its generator's low
    /// coefficients into them.
    ///
    /// Both buffers come back at the length this plan's recurrence reads,
    /// with `low` carrying the generator's low $r$ coefficients in this
    /// representation's words. The register's contents carry no meaning on
    /// entry to an encode, so only its length is established here. A buffer
    /// that is already long enough is rewritten in place and keeps its
    /// allocation.
    ///
    /// # Complexity
    ///
    /// $O(r)$ words, allocating only to reach a length the buffers have not
    /// held before.
    fn reset_registers(plan: &SystematicPlan<'_, F>, registers: &mut EncodeRegisters<Self::Word>);

    /// Builds the registers `plan`'s recurrence runs over, sized from its
    /// redundancy, carrying its generator's low coefficients, and prepared
    /// for every family this representation implements for `plan`.
    ///
    /// Preparing every available family here rather than the selected one
    /// later is what keeps a batch call allocation-free on its first
    /// iteration as well as its later ones: the profile chooses among
    /// families whose storage already exists, so no selection can reach the
    /// allocator. Each family is prepared under the structural selectors, so
    /// the buffers are a function of the plan alone and building them reads
    /// no profile. Workspace construction prepares any installed fold override
    /// before the first encode.
    ///
    /// # Complexity
    ///
    /// The packed binary representation makes two allocations, together
    /// $O(\lceil r/64 \rceil)$ words; the field-generic one makes three, the
    /// register, the low coefficients and the field scratch, together $O(r)$
    /// elements, plus whatever cloning a symbol that owns heap storage
    /// allocates. Each available family's own preparation comes on top.
    fn registers(plan: &SystematicPlan<'_, F>) -> EncodeRegisters<Self::Word> {
        let mut registers = unsized_registers();
        Self::reset_registers(plan, &mut registers);
        for &family in EncodeFamily::REGISTERED {
            if Self::family_available(family, plan) {
                Self::reset_family(family, plan, STRUCTURAL_SELECTORS, &mut registers);
            }
        }
        registers
    }

    /// Decides whether this representation implements `family` for `plan`.
    ///
    /// This is the representation's half of the dispatch decision; the
    /// active profile supplies the other half, and neither can select a
    /// family the other rejects. [`EncodeFamily::REFERENCE`] is available for
    /// every plan, which the default implementation reports and an override
    /// preserves, so a representation that adds no family of its own stays on
    /// the reference recurrence.
    fn family_available(family: EncodeFamily, plan: &SystematicPlan<'_, F>) -> bool {
        let _ = plan;
        family == EncodeFamily::REFERENCE
    }

    /// Prepares `registers` for `family` beyond what
    /// [`reset_registers`](Self::reset_registers) established.
    ///
    /// A family whose step reads precomputed state builds that state here
    /// rather than per message, shaped by `selectors`' caller overrides.
    /// [`registers`](Self::registers) runs it for every available family
    /// under the structural selectors when it builds the buffers. Workspace
    /// construction also prepares installed fold overrides. An encode entry
    /// point runs it for the selected family under the active selectors before
    /// its first message, unless the representation reads its code's
    /// preparation instead. The default
    /// implementation does nothing, which is what [`EncodeFamily::REFERENCE`]
    /// needs.
    ///
    /// An implementation resizes rather than reallocates, so a second call
    /// over buffers this one already prepared under the same selectors
    /// reaches no allocator.
    ///
    /// # Complexity
    ///
    /// Family-dependent, and paid per buffer preparation rather than per
    /// message.
    fn reset_family(
        family: EncodeFamily,
        plan: &SystematicPlan<'_, F>,
        selectors: &EncodeSelectors,
        registers: &mut EncodeRegisters<Self::Word>,
    ) {
        let _ = (family, plan, selectors, registers);
    }

    /// Writes the systematic codeword of `message` into `codeword` under
    /// `family`.
    ///
    /// Every family writes the codeword
    /// [`encode_systematic_with`](Self::encode_systematic_with) writes, so
    /// this is a choice of algorithm and never a choice of result. The
    /// default implementation runs the reference recurrence whatever the
    /// family is, which is what makes an unimplemented family degrade to the
    /// reference rather than to a wrong answer.
    ///
    /// `registers` has passed [`reset_family`](Self::reset_family) for the
    /// same `family` and `plan`.
    ///
    /// # Errors
    ///
    /// The errors of
    /// [`encode_systematic_with`](Self::encode_systematic_with).
    fn encode_systematic_family(
        family: EncodeFamily,
        plan: &SystematicPlan<'_, F>,
        message: &Self,
        registers: &mut EncodeRegisters<Self::Word>,
        codeword: &mut Self,
    ) -> Result<(), CodeError> {
        let _ = family;
        Self::encode_systematic_with(plan, message, registers, codeword)
    }

    /// Writes the systematic codeword of every message of `messages` into the
    /// matching entry of `codewords`, under `family`.
    ///
    /// This is the granularity a family whose step advances several frames at
    /// once needs: a lane-parallel reduction cannot be expressed one message
    /// at a time, and the per-message method cannot express it either. The
    /// default implementation is that per-message loop, so a family with
    /// nothing to gain from a batch inherits it and writes the same bytes.
    ///
    /// The batch is a partition of a larger one whenever more than one
    /// workspace encodes it, so an implementation groups frames inside the
    /// slice it is given and never across it. Every grouping writes the same
    /// bits — a partial final group runs with its unfilled lanes carrying
    /// zeros — which is what keeps a partition boundary out of the output.
    ///
    /// `registers` has passed [`reset_family`](Self::reset_family) for the
    /// same `family` and `plan`.
    ///
    /// # Errors
    ///
    /// The errors of
    /// [`encode_systematic_family`](Self::encode_systematic_family). The
    /// first rejected message decides, and a message already written stays
    /// written.
    ///
    /// # Complexity
    ///
    /// One reduction per message in `family`, at whatever granularity that
    /// family reduces.
    fn encode_batch_family(
        family: EncodeFamily,
        plan: &SystematicPlan<'_, F>,
        messages: &[Self],
        registers: &mut EncodeRegisters<Self::Word>,
        codewords: &mut [Self],
    ) -> Result<(), CodeError> {
        encode_each_message::<F, Self>(family, plan, messages, registers, codewords)
    }

    /// Writes the systematic codeword of `message` into `codeword`, using
    /// `registers` as its whole working storage.
    ///
    /// The register is reset before the first message degree, so registers
    /// left behind by a previous encode need no clearing.
    ///
    /// # Errors
    ///
    /// Returns the [`CodeError`] reported by
    /// [`SystematicPlan::validate_lengths`] when `message` does not hold
    /// `plan.dimension()` symbols or `codeword` does not hold
    /// `plan.length()`, and [`CodeError::BufferLengthMismatch`] when either
    /// buffer of `registers` is not the length
    /// [`registers`](Self::registers) gives it for this plan. No output
    /// symbol is written in either case.
    fn encode_systematic_with(
        plan: &SystematicPlan<'_, F>,
        message: &Self,
        registers: &mut EncodeRegisters<Self::Word>,
        codeword: &mut Self,
    ) -> Result<(), CodeError>;

    /// Writes the systematic codeword of `message` into `codeword`.
    ///
    /// This is the form that takes no workspace: it runs over registers it
    /// owns for the call, and keeps nothing afterwards.
    ///
    /// # Errors
    ///
    /// Returns the [`CodeError`] reported by
    /// [`SystematicPlan::validate_lengths`] when `message` does not hold
    /// `plan.dimension()` symbols or `codeword` does not hold
    /// `plan.length()`; no output symbol is written in that case.
    ///
    /// # Complexity
    ///
    /// That of the family a batch of one selects, plus the $O(r)$ register
    /// setup that [`BatchEncoder::encode_workspace`] pays once for a whole
    /// sequence instead.
    fn encode_systematic_into(
        plan: &SystematicPlan<'_, F>,
        message: &Self,
        codeword: &mut Self,
    ) -> Result<(), CodeError> {
        plan.validate_lengths(message.len(), codeword.len())?;
        let (family, selectors) = select_family::<F, Self>(plan, 1);
        Self::encode_prevalidated_unchecked(
            family,
            plan,
            selectors,
            slice::from_ref(message),
            None,
            slice::from_mut(codeword),
        );
        Ok(())
    }

    /// Builds the registers a [`BchEncodeWorkspace`] for `plan` holds: by
    /// default [`registers`](Self::registers) with the fold prepared under
    /// the active selectors.
    #[doc(hidden)]
    fn workspace_registers(plan: &SystematicPlan<'_, F>) -> EncodeRegisters<Self::Word> {
        let mut registers = Self::registers(plan);
        if Self::family_available(EncodeFamily::ClmulFold, plan) {
            Self::reset_family(
                EncodeFamily::ClmulFold,
                plan,
                active_encode_selectors(),
                &mut registers,
            );
        }
        registers
    }

    /// Encodes `messages` into `codewords` under the `family` `selectors`
    /// selected, over a workspace's registers or, given `None`, the call's.
    /// The caller has decided every length, symbol field and workspace code;
    /// the default panics on an input [`encode_batch_family`](Self::encode_batch_family)
    /// rejects after [`reset_family`](Self::reset_family).
    #[doc(hidden)]
    fn encode_prevalidated_unchecked(
        family: EncodeFamily,
        plan: &SystematicPlan<'_, F>,
        selectors: &EncodeSelectors,
        messages: &[Self],
        registers: Option<&mut EncodeRegisters<Self::Word>>,
        codewords: &mut [Self],
    ) {
        let mut owned;
        let registers = match registers {
            Some(registers) => registers,
            None => {
                owned = unsized_registers();
                Self::reset_registers(plan, &mut owned);
                &mut owned
            }
        };
        Self::reset_family(family, plan, selectors, registers);
        Self::encode_batch_family(family, plan, messages, registers, codewords)
            .expect("a validated batch encodes under its own plan");
    }
}

/// Encodes a batch one message at a time under `family`.
///
/// This is the granularity every family reduces at unless it overrides
/// [`SystematicKernel::encode_batch_family`], and the arm a lane-parallel
/// family falls back to for the families it does not implement, so both
/// reach it here rather than each writing the loop.
///
/// # Errors
///
/// The errors of [`SystematicKernel::encode_systematic_family`]. The first
/// rejected message decides, and a message already written stays written.
fn encode_each_message<F, S>(
    family: EncodeFamily,
    plan: &SystematicPlan<'_, F>,
    messages: &[S],
    registers: &mut EncodeRegisters<S::Word>,
    codewords: &mut [S],
) -> Result<(), CodeError>
where
    F: FieldIdentity,
    S: SystematicKernel<F>,
{
    for (message, codeword) in messages.iter().zip(codewords.iter_mut()) {
        S::encode_systematic_family(family, plan, message, registers, codeword)?;
    }
    Ok(())
}

/// The elements [`EncodeRegisters::scratch`] holds for the field-generic
/// recurrence: the negated feedback symbol and a product scratch.
const FIELD_SCRATCH_ELEMENTS: usize = 2;

/// Decides that a family's precomputed buffer holds the `expected` words
/// [`SystematicKernel::reset_family`] gives it for the plan being encoded
/// under.
///
/// Every family that reads precomputed state checks it here, so registers
/// prepared for another family are reported as
/// [`CodeError::BufferLengthMismatch`] before a codeword is written rather
/// than read as that family's own state.
fn validate_prepared(expected: usize, actual: usize) -> Result<(), CodeError> {
    if actual == expected {
        Ok(())
    } else {
        Err(CodeError::BufferLengthMismatch { expected, actual })
    }
}

/// Decides that both buffers of `registers` hold `words` entries, the length
/// [`SystematicKernel::registers`] gives them for the plan being encoded
/// under.
fn validate_registers<W>(words: usize, registers: &EncodeRegisters<W>) -> Result<(), CodeError> {
    for buffer in [&registers.register, &registers.low] {
        if buffer.len() != words {
            return Err(CodeError::BufferLengthMismatch {
                expected: words,
                actual: buffer.len(),
            });
        }
    }
    Ok(())
}

impl<F: FieldIdentity> SystematicKernel<F> for FieldVec<F> {
    type Word = F;

    fn reset_registers(plan: &SystematicPlan<'_, F>, registers: &mut EncodeRegisters<F>) {
        let redundancy = plan.redundancy();
        let zero = plan.symbol_zero();
        registers.register.resize_with(redundancy, || zero.clone());
        registers.low.resize_with(redundancy, || zero.clone());
        for (degree, slot) in registers.low.iter_mut().enumerate() {
            slot.clone_from(plan.low_coefficient(degree));
        }
        registers
            .scratch
            .resize_with(FIELD_SCRATCH_ELEMENTS, || zero.clone());
        // One multiply-add of zeros sizes the product scratch to its full
        // nested depth, so the first encode reaches no allocator either.
        let [feedback, product] = &mut registers.scratch[..] else {
            unreachable!("the scratch was just sized")
        };
        feedback.clone_from(zero);
        feedback.mul_add_assign(zero, zero, product);
    }

    /// Runs the shift-register recurrence over base-field elements.
    ///
    /// # Errors
    ///
    /// Returns [`CodeError::BufferLengthMismatch`] for a message, codeword,
    /// or register buffer of the wrong length.
    ///
    /// # Complexity
    ///
    /// $O(k r)$ field multiply-adds over the caller's $r$-element register,
    /// in place under the [module's allocation contract](self#allocation).
    fn encode_systematic_with(
        plan: &SystematicPlan<'_, F>,
        message: &Self,
        registers: &mut EncodeRegisters<F>,
        codeword: &mut Self,
    ) -> Result<(), CodeError> {
        plan.validate_lengths(message.len(), codeword.len())?;

        let redundancy = plan.redundancy();
        validate_registers(redundancy, registers)?;
        validate_prepared(FIELD_SCRATCH_ELEMENTS, registers.scratch.len())?;
        let EncodeRegisters {
            register,
            low,
            scratch,
            ..
        } = registers;
        let [negated_feedback, product] = &mut scratch[..] else {
            unreachable!("the scratch length was validated")
        };

        // Reduce x^r m(x) modulo g one message degree at a time, highest
        // first: R_i <- R_{i-1} - f g_i with f = R_{r-1} + a, written as a
        // move and a multiply-add by -f so no step builds a fresh element.
        let zero = plan.symbol_zero();
        if redundancy > 0 {
            for slot in register.iter_mut() {
                slot.clone_from(zero);
            }
            for degree in (0..plan.dimension()).rev() {
                let symbol = &message.as_slice()[plan.message_at(degree)];
                negated_feedback.clone_from(&register[redundancy - 1]);
                *negated_feedback += symbol;
                negated_feedback.neg_assign();
                register.rotate_right(1);
                register[0].clone_from(zero);
                for (slot, coefficient) in register.iter_mut().zip(low.iter()) {
                    slot.mul_add_assign(negated_feedback, coefficient, product);
                }
            }
        }

        let dimension = plan.dimension();
        let output = codeword.as_mut_slice();
        for (slot, symbol) in output.iter_mut().zip(message.as_slice()) {
            slot.clone_from(symbol);
        }
        for (user, slot) in output.iter_mut().enumerate().skip(dimension) {
            let parity = plan.internal_at(user);
            debug_assert!(
                parity < redundancy,
                "a systematic layout carries the coordinates above k onto the parity degrees"
            );
            slot.clone_from(&register[parity]);
            slot.neg_assign();
        }
        Ok(())
    }
}

impl SystematicKernel<Fp<2>> for BitVec {
    type Word = u64;

    fn reset_registers(plan: &SystematicPlan<'_, Fp<2>>, registers: &mut EncodeRegisters<u64>) {
        let words = plan.redundancy().div_ceil(64);
        registers.register.resize(words, 0);
        registers.low.clear();
        registers
            .low
            .extend_from_slice(plan.preparation.packed_low());
        debug_assert_eq!(registers.low.len(), words);
    }

    /// Runs the shift-register recurrence over packed `u64` words.
    ///
    /// Negation is the identity over `GF(2)`, so the register holds the
    /// parity itself rather than its negative.
    ///
    /// # Errors
    ///
    /// Returns [`CodeError::BufferLengthMismatch`] for a message, codeword,
    /// or register buffer of the wrong length.
    ///
    /// # Complexity
    ///
    /// $O(k \lceil r/64 \rceil)$ word operations and $O(n / 64)$ word writes
    /// over the caller's registers, with no allocation.
    fn encode_systematic_with(
        plan: &SystematicPlan<'_, Fp<2>>,
        message: &Self,
        registers: &mut EncodeRegisters<u64>,
        codeword: &mut Self,
    ) -> Result<(), CodeError> {
        plan.validate_lengths(message.len(), codeword.len())?;

        let redundancy = plan.redundancy();
        validate_registers(redundancy.div_ceil(64), registers)?;
        let EncodeRegisters { register, low, .. } = registers;

        if redundancy > 0 {
            packed_serial_reduce(plan, message, register, low);
        }
        packed_place_codeword(plan, message, register, codeword);
        Ok(())
    }

    /// The packed representation adds [`EncodeFamily::TableRemainder`] for
    /// every plan whose redundancy holds a whole
    /// [`TABLE_REMAINDER_BLOCK_BITS`]-bit block, which is what a step's
    /// shift-out is read from, and
    /// [`EncodeFamily::BitsliceInterleaved`] and
    /// [`EncodeFamily::ClmulFold`] for every plan that has parity to compute
    /// at all.
    ///
    /// No answer consults the host's processor features. The bit-sliced and
    /// fold families run the kernel bundle
    /// [`gf2_kernels_simd::bch_encode::detect`] publishes where the host has
    /// the features it names and
    /// [`gf2_kernels_simd::bch_encode::scalar`] where it does not, so both
    /// are available, and write the same bits, on every host.
    fn family_available(family: EncodeFamily, plan: &SystematicPlan<'_, Fp<2>>) -> bool {
        match family {
            EncodeFamily::PolyRemainderScalar => true,
            EncodeFamily::TableRemainder => plan.redundancy() >= TABLE_REMAINDER_BLOCK_BITS,
            EncodeFamily::BitsliceInterleaved | EncodeFamily::ClmulFold => plan.redundancy() > 0,
        }
    }

    /// Builds the reduction tables [`EncodeFamily::TableRemainder`] reads,
    /// the lane-group scratch [`EncodeFamily::BitsliceInterleaved`] reduces
    /// over, and the constants and message-block run
    /// [`EncodeFamily::ClmulFold`] folds through, for the accumulator count
    /// and run length `selectors` override or, without overrides, for
    /// [`clmul_fold_accumulators`] and [`clmul_fold_run_blocks`]. The block
    /// fold also prepares staging for [`clmul_fold_frames`] frames.
    ///
    /// Each buffer is cleared and resized rather than replaced, so preparing
    /// registers that already carry storage of this length reaches no
    /// allocator.
    ///
    /// # Complexity
    ///
    /// $O(\lceil r/64 \rceil)$ words per table entry, so
    /// $O(1024 \lceil r/64 \rceil)$ word writes per table preparation,
    /// against a batch's $O(m k \lceil r/64 \rceil)$ reduction, $O(r)$ words
    /// for the lane-group scratch, and $O(\lceil r/64 \rceil)$ word
    /// operations over 64 division steps for each Barrett constant plus one
    /// per degree up to $x^{64(2L-1)}$ and down to $x^{-(64L + r)}$ for the
    /// fold's chunk constants.
    fn reset_family(
        family: EncodeFamily,
        plan: &SystematicPlan<'_, Fp<2>>,
        selectors: &EncodeSelectors,
        registers: &mut EncodeRegisters<u64>,
    ) {
        let redundancy = plan.redundancy();
        match family {
            EncodeFamily::PolyRemainderScalar => {}
            EncodeFamily::TableRemainder if redundancy >= TABLE_REMAINDER_BLOCK_BITS => {
                let EncodeRegisters { low, tables, .. } = registers;
                packed_build_tables(plan.layout(), redundancy, low, tables);
            }
            EncodeFamily::TableRemainder => {}
            EncodeFamily::BitsliceInterleaved if redundancy > 0 => {
                let EncodeRegisters { low, lanes, .. } = registers;
                packed_build_lanes(redundancy, low, lanes);
            }
            EncodeFamily::BitsliceInterleaved => {}
            EncodeFamily::ClmulFold if redundancy > 0 => {
                let EncodeRegisters {
                    register,
                    low,
                    fold,
                    ..
                } = registers;
                let (accumulators, run_blocks, frames) = fold_geometry(plan, selectors);
                packed_build_fold(plan, accumulators, run_blocks, frames, low, register, fold);
            }
            EncodeFamily::ClmulFold => {}
        }
    }

    /// Runs `family`'s reduction over packed `u64` words.
    ///
    /// # Errors
    ///
    /// Returns [`CodeError::BufferLengthMismatch`] for a message, codeword,
    /// or register buffer of the wrong length, and for registers that
    /// [`reset_family`](Self::reset_family) has not prepared for a family
    /// that reduces through a table or a Barrett constant.
    ///
    /// # Complexity
    ///
    /// $O(k \lceil r/64 \rceil)$ word operations for
    /// [`EncodeFamily::REFERENCE`],
    /// $O((k / 32) \lceil r/64 \rceil)$ for
    /// [`EncodeFamily::TableRemainder`], and
    /// $O((k / 64 + L) \lceil r/64 \rceil)$ carry-less multiplies for
    /// [`EncodeFamily::ClmulFold`] with $L$ its accumulator count, each plus $O(n / 64)$ word writes, over
    /// the caller's registers and with no allocation.
    fn encode_systematic_family(
        family: EncodeFamily,
        plan: &SystematicPlan<'_, Fp<2>>,
        message: &Self,
        registers: &mut EncodeRegisters<u64>,
        codeword: &mut Self,
    ) -> Result<(), CodeError> {
        let redundancy = plan.redundancy();
        let words = redundancy.div_ceil(64);
        match family {
            EncodeFamily::TableRemainder if redundancy >= TABLE_REMAINDER_BLOCK_BITS => {
                plan.validate_lengths(message.len(), codeword.len())?;
                validate_registers(words, registers)?;
                validate_prepared(
                    prepared_len(table_body_words(words), words),
                    registers.tables.len(),
                )?;
                // Tables prepared for the other layout are re-derived in
                // place, at the same length.
                packed_build_tables(
                    plan.layout(),
                    redundancy,
                    &registers.low,
                    &mut registers.tables,
                );
                let EncodeRegisters {
                    register, tables, ..
                } = registers;
                match plan.layout() {
                    SystematicLayout::MessageParityAscending => {
                        packed_table_reduce(redundancy, message, register, tables);
                    }
                    SystematicLayout::MessageParityDescending => {
                        packed_reflected_table_reduce(plan, message, register, tables);
                    }
                }
                packed_place_parity_run(plan, message, register, codeword);
                Ok(())
            }
            EncodeFamily::ClmulFold if redundancy > 0 => {
                plan.validate_lengths(message.len(), codeword.len())?;
                validate_registers(words, registers)?;
                validate_fold_buffer(plan, &registers.fold)?;
                ensure_fold_layout(plan, registers);
                let EncodeRegisters {
                    register,
                    low,
                    fold,
                    ..
                } = registers;
                let (head, run) = split_fold_buffer(fold, words);
                let run = &mut run[..head[2] as usize];
                if plan.layout() == SystematicLayout::MessageParityDescending {
                    if head[1] > 0 {
                        packed_reflected_fold_reduce(plan, message, register, head, run);
                    } else {
                        let block_fold = ReflectedBlockFold {
                            fold: encode_kernels(plan).fold_reflected,
                            generator: &head[FOLD_HEADER_WORDS..],
                            inverse: head[0],
                        };
                        block_fold.reduce(plan, message, run, register);
                    }
                    packed_place_parity_run(plan, message, register, codeword);
                } else {
                    packed_fold_reduce(plan, message, register, low, head, run);
                    packed_place_codeword(plan, message, register, codeword);
                }
                Ok(())
            }
            _ => Self::encode_systematic_with(plan, message, registers, codeword),
        }
    }

    /// Runs [`EncodeFamily::BitsliceInterleaved`] over lane groups and the
    /// block fold over groups of independent frame remainders. Other routes
    /// encode one message at a time. Groups are cut from this partition; a
    /// partial group writes the same codewords as the reference.
    ///
    /// # Errors
    ///
    /// Returns [`CodeError::BufferLengthMismatch`] for a message, codeword,
    /// or register buffer of the wrong length, and for registers that
    /// [`reset_family`](Self::reset_family) has not prepared for a family
    /// that reduces in lanes. Every buffer is decided before the first
    /// codeword is written.
    ///
    /// # Complexity
    ///
    /// $O(k r)$ word operations per lane group of
    /// [`gf2_kernels_simd::bch_encode::BITSLICE_LANES`] frames, plus
    /// $O(k / 64 + \lceil r/64 \rceil)$ bit-block transposes per group.
    /// The block fold stages $O(k/64)$ words and performs
    /// $O((k/64)(1 + \lceil r/64 \rceil))$ carry-less products per frame.
    /// Both write $O(n/64)$ words per frame from reusable storage.
    fn encode_batch_family(
        family: EncodeFamily,
        plan: &SystematicPlan<'_, Fp<2>>,
        messages: &[Self],
        registers: &mut EncodeRegisters<u64>,
        codewords: &mut [Self],
    ) -> Result<(), CodeError> {
        let redundancy = plan.redundancy();
        let block_fold = family == EncodeFamily::ClmulFold && registers.fold.get(1) == Some(&0);
        if redundancy == 0 || (family != EncodeFamily::BitsliceInterleaved && !block_fold) {
            return encode_each_message::<Fp<2>, Self>(
                family, plan, messages, registers, codewords,
            );
        }

        for (message, codeword) in messages.iter().zip(codewords.iter()) {
            plan.validate_lengths(message.len(), codeword.len())?;
        }
        validate_registers(redundancy.div_ceil(64), registers)?;
        if block_fold {
            validate_fold_buffer(plan, &registers.fold)?;
            ensure_fold_layout(plan, registers);
            let (head, staging) = split_fold_buffer(&mut registers.fold, registers.low.len());
            packed_fold_frames(plan, messages, &registers.low, head, staging, codewords);
        } else {
            validate_prepared(
                bch_encode::bitslice_scratch_words(redundancy),
                registers.lanes.len(),
            )?;
            packed_bitslice_batch(plan, messages, &mut registers.lanes, codewords);
        }
        Ok(())
    }

    /// Sizes the register, lane masks and fold staging, and primes the
    /// code's fold constants for both kernel bundles and both layouts'
    /// reduction tables.
    fn workspace_registers(plan: &SystematicPlan<'_, Fp<2>>) -> EncodeRegisters<u64> {
        let mut registers = unsized_registers();
        Self::reset_registers(plan, &mut registers);
        let redundancy = plan.redundancy();
        if redundancy > 0 {
            packed_build_lanes(redundancy, &registers.low, &mut registers.lanes);
            // Clones of the code may run either bundle on one workspace.
            let portable = PlanKernels {
                fns: bch_encode::scalar(),
                choice: EncodeKernelChoice::Portable,
            };
            for kernels in [detected_encode_plan_kernels(), &portable] {
                let plan = SystematicPlan {
                    kernels,
                    ..plan.clone()
                };
                let staging =
                    fold_staging_words(&plan, plan.preparation.fold_head(&plan), usize::MAX);
                registers.fold.resize(registers.fold.len().max(staging), 0);
            }
        }
        if Self::family_available(EncodeFamily::TableRemainder, plan) {
            for &layout in LAYOUTS {
                plan.preparation.tables(layout, redundancy);
            }
        }
        registers
    }

    /// Reads constants and tables from the code's preparation; the block fold
    /// runs a batch in frame groups, and a single descending message whose
    /// blocks and remainder fit one word each straight from its word.
    fn encode_prevalidated_unchecked(
        family: EncodeFamily,
        plan: &SystematicPlan<'_, Fp<2>>,
        _selectors: &EncodeSelectors,
        messages: &[Self],
        registers: Option<&mut EncodeRegisters<u64>>,
        codewords: &mut [Self],
    ) {
        let redundancy = plan.redundancy();
        if messages.is_empty() {
            return;
        }
        if family == EncodeFamily::BitsliceInterleaved && redundancy > 0 {
            let words = bch_encode::bitslice_scratch_words(redundancy);
            let mut lanes = Vec::new();
            let lanes = match registers {
                Some(registers) if registers.lanes.len() == words => &mut registers.lanes,
                _ => {
                    packed_build_lanes(redundancy, plan.preparation.packed_low(), &mut lanes);
                    &mut lanes
                }
            };
            return packed_bitslice_batch(plan, messages, lanes, codewords);
        }
        let words = redundancy.div_ceil(64);
        let head = (family == EncodeFamily::ClmulFold && redundancy > 0)
            .then(|| plan.preparation.fold_head(plan));
        let descending = plan.layout() == SystematicLayout::MessageParityDescending;
        if let (Some(head), [message], [codeword]) = (head, messages, &mut *codewords) {
            if head[1] == 0 && descending && words == 1 && plan.dimension() <= 64 {
                let message = message.words().first().copied().unwrap_or(0);
                let parity = reflected_fold_word(plan, head, message);
                return packed_place_word_codeword(plan, message, parity, codeword);
            }
        }
        let staging = head.map_or(0, |head| fold_staging_words(plan, head, messages.len()));
        // A call-local chunk fold stages whole chunks of at most 256 words (2 KiB).
        let chunk = head.map_or(0, |head| head[1] as usize);
        let local = 256usize
            .checked_div(chunk)
            .map_or(staging, |n| staging.min(n * chunk));
        let low = plan.preparation.packed_low();
        let tables = (family == EncodeFamily::TableRemainder
            && redundancy >= TABLE_REMAINDER_BLOCK_BITS)
            .then(|| plan.preparation.tables(plan.layout(), redundancy));
        let encode = |register: &mut [u64], staging: &mut [u64]| {
            if let Some(head) = head.filter(|head| head[1] == 0) {
                return packed_fold_frames(plan, messages, low, head, staging, codewords);
            }
            for (message, codeword) in messages.iter().zip(codewords) {
                match (head, tables) {
                    (Some(head), _) if descending => {
                        packed_reflected_fold_reduce(plan, message, register, head, staging);
                    }
                    (Some(head), _) => {
                        packed_fold_reduce(plan, message, register, low, head, staging)
                    }
                    (None, Some(tables)) if descending => {
                        packed_reflected_table_reduce(plan, message, register, tables);
                    }
                    (None, Some(tables)) => {
                        packed_table_reduce(redundancy, message, register, tables)
                    }
                    (None, None) if redundancy > 0 => {
                        packed_serial_reduce(plan, message, register, low)
                    }
                    (None, None) => {}
                }
                // The table and fold reductions leave the parity in user order.
                if head.is_some() || tables.is_some() {
                    packed_place_parity_run(plan, message, register, codeword);
                } else {
                    packed_place_codeword(plan, message, register, codeword);
                }
            }
        };
        match registers {
            Some(registers)
                if registers.register.len() == words && registers.fold.len() >= staging =>
            {
                encode(&mut registers.register, &mut registers.fold[..staging]);
            }
            _ => with_call_scratch(words + local, |scratch| {
                let (register, staging) = scratch.split_at_mut(words);
                encode(register, staging);
            }),
        }
    }
}

/// The mask keeping a packed remainder of degree below `redundancy` clear
/// above its top coefficient.
fn packed_tail_mask(redundancy: usize) -> u64 {
    if redundancy.is_multiple_of(64) {
        u64::MAX
    } else {
        (1u64 << (redundancy % 64)) - 1
    }
}

/// Advances the packed remainder in `register` by one degree, injecting
/// `symbol` as the next message coefficient.
///
/// The shift moves the top coefficient out of the register, and masking
/// keeps the words above degree $r - 1$ clear so the next feedback bit reads
/// the top coefficient alone. With `symbol` false this is multiplication by
/// $x$ modulo the generator, which is how the reduction tables' powers are
/// derived.
fn packed_step(register: &mut [u64], low: &[u64], top: usize, tail: u64, symbol: bool) {
    let words = register.len();
    let feedback = ((register[top / 64] >> (top % 64)) & 1 == 1) != symbol;
    for word in (1..words).rev() {
        register[word] = (register[word] << 1) | (register[word - 1] >> 63);
    }
    register[0] <<= 1;
    register[words - 1] &= tail;
    if feedback {
        for (accumulator, coefficients) in register.iter_mut().zip(low.iter()) {
            *accumulator ^= *coefficients;
        }
    }
}

/// Multiplies the packed remainder in `register` by
/// $x^{\text{TABLE\_REMAINDER\_BLOCK\_BITS}}$, dropping the coefficients
/// that leave the register.
///
/// The caller reads those coefficients first and folds them back through the
/// reduction tables, which is what makes the drop exact rather than lossy.
fn packed_shift_block(register: &mut [u64], tail: u64) {
    let words = register.len();
    let block = TABLE_REMAINDER_BLOCK_BITS as u32;
    for word in (1..words).rev() {
        register[word] = (register[word] << block) | (register[word - 1] >> (64 - block));
    }
    register[0] <<= block;
    register[words - 1] &= tail;
}

/// Reads the [`TABLE_REMAINDER_BLOCK_BITS`] packed bits starting at `offset`,
/// bit $j$ of the result carrying the bit at `offset + j`.
fn packed_read_block(words: &[u64], offset: usize) -> u32 {
    (packed_window(words, offset) & u64::from(u32::MAX)) as u32
}

/// Reads the message coefficients of degrees `degree` to `degree + count`,
/// bit $j$ carrying the coefficient of $x^{degree + j}$ and the bits from
/// `count` up reading zero.
///
/// Both declared layouts carry those coefficients in one contiguous run of
/// user coordinates, ascending for
/// [`SystematicLayout::MessageParityAscending`] and descending for
/// [`SystematicLayout::MessageParityDescending`], so the window is one packed
/// read and, for the descending layout, one bit reversal.
///
/// # Panics
///
/// Panics when `count` is zero or above 64, or when
/// `degree + count` exceeds the plan's dimension.
fn packed_message_window(
    plan: &SystematicPlan<'_, Fp<2>>,
    message: &[u64],
    degree: usize,
    count: usize,
) -> u64 {
    debug_assert!(
        (1..=64).contains(&count) && degree + count <= plan.dimension(),
        "a message window covers 1 to 64 degrees below the dimension"
    );
    match plan.layout() {
        SystematicLayout::MessageParityAscending => {
            let raw = packed_window(message, degree);
            if count == 64 {
                raw
            } else {
                raw & ((1u64 << count) - 1)
            }
        }
        SystematicLayout::MessageParityDescending => {
            // Degree $d$ is user coordinate $k - 1 - d$, so the window's
            // degrees are one descending run of coordinates and reversing the
            // read puts them back in ascending degree order.
            let offset = plan.dimension() - degree - count;
            packed_window(message, offset).reverse_bits() >> (64 - count)
        }
    }
}

/// Reduces $x^r m(x)$ modulo the generator one message degree at a time,
/// highest first, leaving the remainder in `register`.
fn packed_serial_reduce(
    plan: &SystematicPlan<'_, Fp<2>>,
    message: &BitVec,
    register: &mut [u64],
    low: &[u64],
) {
    let redundancy = plan.redundancy();
    let top = redundancy - 1;
    let tail = packed_tail_mask(redundancy);
    register.fill(0);
    for degree in (0..plan.dimension()).rev() {
        let symbol = message.get(plan.message_at(degree));
        packed_step(register, low, top, tail, symbol);
    }
}

/// Reduces $x^r m(x)$ modulo the generator
/// [`TABLE_REMAINDER_BLOCK_BITS`] message degrees at a time, leaving the
/// remainder in `register`.
///
/// One step splits the register into the coefficients that survive the shift
/// and the block that leaves it, adds the next message block to the latter,
/// and folds the sum back through the tables: for a remainder
/// $s = s_L + s_H x^{r-w}$ and a message block $c$,
/// $s x^{w} + c x^{r} \equiv s_L x^{w} + (s_H + c) x^{r}$, and the tables
/// carry $v x^{r} \bmod g$ for every byte $v$ of that sum.
/// The highest nonzero block reads any missing high coefficients from
/// the message's zero tail padding.
fn packed_table_reduce(redundancy: usize, message: &BitVec, register: &mut [u64], tables: &[u64]) {
    let Some(last) = message.find_last_set() else {
        register.fill(0);
        return;
    };
    let blocks = last / TABLE_REMAINDER_BLOCK_BITS + 1;
    let coefficients = message.words();
    let incoming = (0..blocks).rev().map(|block| {
        // Each aligned block lies entirely within its message word.
        let degree = block * TABLE_REMAINDER_BLOCK_BITS;
        (coefficients[degree / 64] >> (degree % 64)) as u32
    });
    match register.len() {
        1 => ascending_table_words::<1>(redundancy, register, tables, incoming),
        2 => ascending_table_words::<2>(redundancy, register, tables, incoming),
        3 => ascending_table_words::<3>(redundancy, register, tables, incoming),
        4 => ascending_table_words::<4>(redundancy, register, tables, incoming),
        _ => ascending_table_slices(redundancy, register, tables, incoming),
    }
}

/// Keep both possible sources of the outgoing block at fixed indices so
/// the whole remainder can stay in registers, even when the block straddles words.
fn ascending_table_words<const W: usize>(
    redundancy: usize,
    register: &mut [u64],
    tables: &[u64],
    incoming: impl Iterator<Item = u32>,
) {
    let (entries, _) = tables.as_chunks::<W>();
    let entries = &entries[..TABLE_REMAINDER_TABLES * TABLE_REMAINDER_ENTRIES];
    let tail = packed_tail_mask(redundancy);
    let used = redundancy - 64 * (W - 1);
    let mut state = [0u64; W];
    for block in incoming {
        let leaving = if W > 1 && used < TABLE_REMAINDER_BLOCK_BITS {
            let shift = TABLE_REMAINDER_BLOCK_BITS - used;
            (state[W - 1] << shift) | (state[W - 2] >> (64 - shift))
        } else {
            state[W - 1] >> (used - TABLE_REMAINDER_BLOCK_BITS)
        };
        packed_shift_block(&mut state, tail);
        add_table_entries(&mut state, entries, leaving as u32 ^ block);
    }
    register.copy_from_slice(&state);
}

// An out-of-line call spills the four-word state on each block.
#[inline(always)]
fn add_table_entries<const W: usize>(state: &mut [u64; W], entries: &[[u64; W]], folded: u32) {
    for table in 0..TABLE_REMAINDER_TABLES {
        let slice =
            (folded >> (TABLE_REMAINDER_TABLE_BITS * table)) as usize % TABLE_REMAINDER_ENTRIES;
        let entry = &entries[table * TABLE_REMAINDER_ENTRIES + slice];
        for (accumulator, coefficients) in state.iter_mut().zip(entry) {
            *accumulator ^= *coefficients;
        }
    }
}

/// [`ascending_table_words`] over a remainder of any width in memory.
fn ascending_table_slices(
    redundancy: usize,
    register: &mut [u64],
    tables: &[u64],
    incoming: impl Iterator<Item = u32>,
) {
    let words = register.len();
    let tail = packed_tail_mask(redundancy);
    register.fill(0);
    for block in incoming {
        let leaving = packed_read_block(register, redundancy - TABLE_REMAINDER_BLOCK_BITS);
        let folded = leaving ^ block;
        packed_shift_block(register, tail);
        for table in 0..TABLE_REMAINDER_TABLES {
            let slice =
                (folded >> (TABLE_REMAINDER_TABLE_BITS * table)) as usize % TABLE_REMAINDER_ENTRIES;
            let entry = (table * TABLE_REMAINDER_ENTRIES + slice) * words;
            for (offset, accumulator) in register.iter_mut().enumerate() {
                *accumulator ^= tables[entry + offset];
            }
        }
    }
}

/// Reduces a [`SystematicLayout::MessageParityDescending`] message through
/// the reflected tables, leaving in `register` the parity in user order.
///
/// As for [`ReflectedBlockFold::reduce`], the stored message words are
/// $m^*$, the parity in user order is $m^* x^{-k} \bmod g^*$, and block $t$
/// reads user coordinates from $32t - d$ with
/// $d = 32 \lceil k/32 \rceil - k$. A step is
/// $S \leftarrow (S + c)\, x^{-32}$: the low 32 coefficients of $S + c$
/// index the tables and the rest shift down by 32. Blocks below the first
/// nonzero one are skipped.
fn packed_reflected_table_reduce(
    plan: &SystematicPlan<'_, Fp<2>>,
    message: &BitVec,
    register: &mut [u64],
    tables: &[u64],
) {
    register.fill(0);
    let Some(first) = message.find_first_set() else {
        return;
    };
    let dimension = plan.dimension();
    let shift = dimension.next_multiple_of(TABLE_REMAINDER_BLOCK_BITS) - dimension;
    let blocks = (dimension + shift) / TABLE_REMAINDER_BLOCK_BITS;
    let coefficients = message.words();
    let incoming = (first + shift) / TABLE_REMAINDER_BLOCK_BITS..blocks;
    let incoming = incoming.map(|block| {
        if block == 0 {
            coefficients[0] << shift
        } else {
            packed_window(coefficients, TABLE_REMAINDER_BLOCK_BITS * block - shift)
        }
    });
    match register.len() {
        1 => reflected_table_words::<1>(register, tables, incoming),
        2 => reflected_table_words::<2>(register, tables, incoming),
        3 => reflected_table_words::<3>(register, tables, incoming),
        4 => reflected_table_words::<4>(register, tables, incoming),
        _ => reflected_table_slices(register, tables, incoming),
    }
}

/// The reflected table step over a `W`-word remainder held in a local array
/// across the message, which keeps each step's table additions off the
/// store-to-load path a remainder in memory puts them on.
fn reflected_table_words<const W: usize>(
    register: &mut [u64],
    tables: &[u64],
    incoming: impl Iterator<Item = u64>,
) {
    let (entries, _) = tables.as_chunks::<W>();
    let mut state: [u64; W] = (&*register).try_into().expect("a W-word register");
    for block in incoming {
        let folded = (state[0] ^ block) as u32;
        let block_bits = TABLE_REMAINDER_BLOCK_BITS as u32;
        let mut next: [u64; W] = core::array::from_fn(|word| {
            let high = if word + 1 < W {
                state[word + 1] << (64 - block_bits)
            } else {
                0
            };
            (state[word] >> block_bits) | high
        });
        add_table_entries(&mut next, entries, folded);
        state = next;
    }
    register.copy_from_slice(&state);
}

/// [`reflected_table_words`] over a remainder of any width in memory.
fn reflected_table_slices(
    register: &mut [u64],
    tables: &[u64],
    incoming: impl Iterator<Item = u64>,
) {
    let words = register.len();
    let block_bits = TABLE_REMAINDER_BLOCK_BITS as u32;
    for block in incoming {
        let folded = (register[0] ^ block) as u32;
        for word in 0..words - 1 {
            register[word] =
                (register[word] >> block_bits) | (register[word + 1] << (64 - block_bits));
        }
        register[words - 1] >>= block_bits;
        for table in 0..TABLE_REMAINDER_TABLES {
            let slice =
                (folded >> (TABLE_REMAINDER_TABLE_BITS * table)) as usize % TABLE_REMAINDER_ENTRIES;
            let entry = (table * TABLE_REMAINDER_ENTRIES + slice) * words;
            for (offset, accumulator) in register.iter_mut().enumerate() {
                *accumulator ^= tables[entry + offset];
            }
        }
    }
}

/// Words the reduction tables take for a register of `words` words: one
/// orientation's tables and a trailing [`prepared_layout_tag`] naming the layout
/// they serve, the same under every layout so that a buffer keeps its shape
/// across layouts.
fn table_body_words(words: usize) -> usize {
    TABLE_REMAINDER_TABLES * TABLE_REMAINDER_ENTRIES * words + 1
}

/// Builds the reduction tables of [`EncodeFamily::TableRemainder`] for
/// `layout`: [`packed_build_ascending_tables`] or
/// [`packed_build_reflected_tables`].
fn packed_build_tables(
    layout: SystematicLayout,
    redundancy: usize,
    low: &[u64],
    tables: &mut Vec<u64>,
) {
    let words = low.len();
    let body = table_body_words(words);
    let tag = prepared_layout_tag(layout);
    if prepared_for(tables, body, redundancy, low) && tables[body - 1] == tag {
        return;
    }

    tables.clear();
    tables.resize(body, 0);
    let entries = &mut tables[..body - 1];
    match layout {
        SystematicLayout::MessageParityAscending => {
            packed_build_ascending_tables(redundancy, low, entries);
        }
        SystematicLayout::MessageParityDescending => {
            packed_build_reflected_tables(redundancy, low, entries);
        }
    }
    tables[body - 1] = tag;
    stamp_prepared(tables, body, redundancy, low);
}

/// Builds the ascending tables: entry $v$ of table $t$ is
/// $v x^{r + 8t} \bmod g$, packed like the register.
///
/// A power-of-two entry is the previous one multiplied by $x$, and
/// [`packed_fill_table`] writes the rest.
fn packed_build_ascending_tables(redundancy: usize, low: &[u64], tables: &mut [u64]) {
    let words = low.len();
    let top = redundancy - 1;
    let tail = packed_tail_mask(redundancy);
    for table in 0..TABLE_REMAINDER_TABLES {
        let base = table * TABLE_REMAINDER_ENTRIES * words;
        // The entry for value 1 carries x^{r + 8t}: that is x^r for the first
        // table, and for every later one the previous table's top-bit entry,
        // which carries x^{r + 8t - 1}, multiplied by x.
        if table == 0 {
            tables[base + words..base + 2 * words].copy_from_slice(low);
        } else {
            let top_bit_entry = TABLE_REMAINDER_ENTRIES / 2;
            let previous = base - (TABLE_REMAINDER_ENTRIES - top_bit_entry) * words;
            tables.copy_within(previous..previous + words, base + words);
            packed_step(
                &mut tables[base + words..base + 2 * words],
                low,
                top,
                tail,
                false,
            );
        }
        for bit in 1..TABLE_REMAINDER_TABLE_BITS {
            let source = base + (1 << (bit - 1)) * words;
            let target = base + (1 << bit) * words;
            tables.copy_within(source..source + words, target);
            packed_step(&mut tables[target..target + words], low, top, tail, false);
        }
        packed_fill_table(
            &mut tables[base..base + TABLE_REMAINDER_ENTRIES * words],
            words,
        );
    }
}

/// Writes every entry of one reduction table from its power-of-two entries:
/// the entries are linear in the byte value.
fn packed_fill_table(table: &mut [u64], words: usize) {
    for value in 2..TABLE_REMAINDER_ENTRIES {
        if value.is_power_of_two() {
            continue;
        }
        let target = value * words;
        let rest = (value & (value - 1)) * words;
        let lowest = (1 << value.trailing_zeros()) * words;
        for offset in 0..words {
            table[target + offset] = table[rest + offset] ^ table[lowest + offset];
        }
    }
}

/// Builds the reflected-domain tables of [`EncodeFamily::TableRemainder`]:
/// entry $v$ of table $t$ is $v x^{8t - 32} \bmod g^*$, packed like the
/// register, with $g^*(x) = x^r g(1/x)$. Its power-of-two entries are
/// $x^{-32}$ to $x^{-1}$, one [`packed_step_down`] apart.
fn packed_build_reflected_tables(redundancy: usize, low: &[u64], tables: &mut [u64]) {
    let words = low.len();
    let top = redundancy - 1;
    // Entry 0 of the first table is zero once built; it holds g*'s low
    // coefficients while the powers are stepped.
    let (reflected, entries) = tables.split_at_mut(words);
    packed_reflected_low(low, redundancy, reflected);
    let mut previous = None::<usize>;
    for exponent in 1..=TABLE_REMAINDER_BLOCK_BITS {
        // x^{-exponent} is bit 32 - exponent of the 32-bit block.
        let bit = TABLE_REMAINDER_BLOCK_BITS - exponent;
        let table = bit / TABLE_REMAINDER_TABLE_BITS;
        let value = 1usize << (bit % TABLE_REMAINDER_TABLE_BITS);
        let target = (table * TABLE_REMAINDER_ENTRIES + value) * words - words;
        match previous {
            None => entries[target] = 1,
            Some(source) => entries.copy_within(source..source + words, target),
        }
        packed_step_down(&mut entries[target..target + words], reflected, top);
        previous = Some(target);
    }
    reflected.fill(0);
    for table in tables.chunks_exact_mut(TABLE_REMAINDER_ENTRIES * words) {
        packed_fill_table(table, words);
    }
}

/// Sizes the lane-group scratch [`EncodeFamily::BitsliceInterleaved`]
/// reduces over and writes the generator masks into it.
///
/// The buffer is cleared and resized rather than replaced, so preparing
/// registers that already carry scratch of this length reaches no allocator.
/// Its length is [`gf2_kernels_simd::bch_encode::bitslice_scratch_words`] of
/// the redundancy, which is where the geometry the kernels read is defined.
fn packed_build_lanes(redundancy: usize, low: &[u64], lanes: &mut Vec<u64>) {
    lanes.clear();
    lanes.resize(bch_encode::bitslice_scratch_words(redundancy), 0);
    let parts = bch_encode::bitslice_split(lanes, redundancy);
    bch_encode::bitslice_masks(low, parts.masks);
}

/// Message blocks [`EncodeFamily::ClmulFold`] stages per fold kernel call by
/// default for a code of dimension `dimension`: every 64-degree block of the
/// message, and one for the zero-dimensional code.
///
/// A run of the whole message pays the kernel's dispatch and its per-call
/// accumulator load and store once per frame. The run is a copy of the
/// message's $\lceil k/64 \rceil$ blocks, so it occupies the cache footprint
/// the message it is read from already does. A chunk fold rounds the run up
/// to a whole number of chunks of its accumulator count.
/// [`EncodeSelectors::with_clmul_fold_run_blocks`] overrides it.
#[must_use]
pub const fn clmul_fold_run_blocks(dimension: usize) -> NonZeroUsize {
    match NonZeroUsize::new(dimension.div_ceil(64)) {
        Some(blocks) => blocks,
        None => NonZeroUsize::MIN,
    }
}

/// The run [`packed_fold_reduce`] stages `blocks` message blocks in for
/// `accumulators` accumulators: `blocks` rounded up to whole chunks, and
/// `blocks` itself for the fold that runs one block at a time.
fn fold_run_capacity(blocks: NonZeroUsize, accumulators: usize) -> usize {
    blocks.get().next_multiple_of(accumulators.max(1))
}

/// The structural frame-group size of the block fold.
///
/// A group's packed remainders and message blocks fit in L1 data cache when
/// possible, with at most [`BITSLICE_LANES`] frames and at least one.
/// [`EncodeSelectors::with_clmul_fold_frames`] overrides this size.
/// The first call can query host cache metadata; later calls are constant time.
///
/// This calculation accepts zero redundancy or dimension without panicking.
#[must_use]
pub fn clmul_fold_frames(redundancy: usize, dimension: usize) -> NonZeroUsize {
    let frame_words = (redundancy.div_ceil(64) + dimension.div_ceil(64)).max(1);
    let l1_words = gf2_core::compute::HostCaches::detect().l1d / size_of::<u64>();
    NonZeroUsize::new((l1_words / frame_words).clamp(1, BITSLICE_LANES))
        .expect("at least one frame")
}

fn fold_frame_group<F: FiniteField>(
    plan: &SystematicPlan<'_, F>,
    selectors: &EncodeSelectors,
) -> NonZeroUsize {
    selectors
        .clmul_fold_frames()
        .unwrap_or_else(|| clmul_fold_frames(plan.redundancy(), plan.dimension()))
}

/// The accumulator count, run in message blocks and block-fold frame group
/// `selectors` resolve for `plan`, the defaults where they override none.
fn fold_geometry(
    plan: &SystematicPlan<'_, Fp<2>>,
    selectors: &EncodeSelectors,
) -> (usize, NonZeroUsize, NonZeroUsize) {
    let accumulators = fold_accumulators_for(
        plan.redundancy(),
        plan.dimension(),
        selectors.clmul_fold_accumulators(),
        encode_kernels(plan).fold_in_flight,
    );
    let run_blocks = selectors
        .clmul_fold_run_blocks()
        .unwrap_or(clmul_fold_run_blocks(plan.dimension()));
    let frames = if accumulators == 0 {
        fold_frame_group(plan, selectors)
    } else {
        NonZeroUsize::MIN
    };
    (accumulators, run_blocks, frames)
}

/// Words a fold encode of `batch` messages writes beside the fold `head`:
/// the run, or for the block fold the remainders and runs of one frame group
/// and an assembled codeword.
fn fold_staging_words(plan: &SystematicPlan<'_, Fp<2>>, head: &[u64], batch: usize) -> usize {
    let (accumulators, run, frames) = (head[1] as usize, head[2] as usize, head[3] as usize);
    if accumulators == 0 {
        frames.min(batch) * (plan.redundancy().div_ceil(64) + run) + plan.length().div_ceil(64)
    } else {
        run
    }
}

fn fold_body_words(
    plan: &SystematicPlan<'_, Fp<2>>,
    accumulators: usize,
    run: usize,
    frames: usize,
) -> usize {
    let header = [0, accumulators as u64, run as u64, frames as u64];
    FOLD_HEADER_WORDS
        + fold_staging_words(plan, &header, usize::MAX)
        + fold_constant_words(accumulators, plan.redundancy().div_ceil(64))
}

/// Splits a prepared fold buffer over `words` remainder words into its header
/// with constants and the staging after them.
fn split_fold_buffer(fold: &mut [u64], words: usize) -> (&[u64], &mut [u64]) {
    let constants = fold_constant_words(fold[1] as usize, words);
    let (head, staging) = fold.split_at_mut(FOLD_HEADER_WORDS + constants);
    (head, staging)
}

/// The reduction constant, accumulator count, run length, frame-group size,
/// the dimension the constants are derived for, and the layout they serve,
/// [`prepared_layout_tag`]. The reduction constant is
/// [`fold_barrett_constant`](bch_encode::fold_barrett_constant) of $g$
/// under [`SystematicLayout::MessageParityAscending`]; under
/// [`SystematicLayout::MessageParityDescending`] it is that of $g^*$ for the
/// chunk fold and [`fold_reflected_inverse`](bch_encode::fold_reflected_inverse)
/// of $g^*$ for the block fold.
const FOLD_HEADER_WORDS: usize = 6;

/// The word naming the layout a prepared fold or table buffer serves.
fn prepared_layout_tag(layout: SystematicLayout) -> u64 {
    match layout {
        SystematicLayout::MessageParityAscending => 0,
        SystematicLayout::MessageParityDescending => 1,
    }
}

/// Words the fold's constant region takes after the header for
/// `accumulators` accumulators over `words` remainder words, the same under
/// every layout so that a buffer keeps its shape across layouts. The
/// descending layout fills it: the reflected step and finish constants and
/// the low coefficients of $g^*$ for the chunk fold, and $g^*$ whole in
/// `words + 1` words for the block fold. The ascending chunk fold uses its
/// first `accumulators * words` words for the
/// [`fold_chunk_constants`](bch_encode::fold_chunk_constants) of $g$, and
/// the ascending block fold none.
fn fold_constant_words(accumulators: usize, words: usize) -> usize {
    if accumulators == 0 {
        words + 1
    } else {
        (2 * accumulators + 1) * words
    }
}

/// Re-derives the fold constants in place when `fold` was prepared for the
/// other layout, keeping its geometry: the buffers have one shape under
/// every layout, so one set of registers serves them all without
/// allocating.
fn ensure_fold_layout(plan: &SystematicPlan<'_, Fp<2>>, registers: &mut EncodeRegisters<u64>) {
    let EncodeRegisters {
        register,
        low,
        fold,
        ..
    } = registers;
    if fold[5] != prepared_layout_tag(plan.layout()) {
        let accumulators = fold[1] as usize;
        let run = NonZeroUsize::new(fold[2] as usize).expect("a prepared run is positive");
        let frames = NonZeroUsize::new(fold[3] as usize).expect("a prepared group is positive");
        packed_build_fold(plan, accumulators, run, frames, low, register, fold);
    }
}

fn validate_fold_buffer(plan: &SystematicPlan<'_, Fp<2>>, fold: &[u64]) -> Result<(), CodeError> {
    let header = |index: usize| fold.get(index).map_or(0, |&word| word as usize);
    let body = fold_body_words(plan, header(1), header(2), header(3));
    validate_prepared(
        prepared_len(body, plan.redundancy().div_ceil(64)),
        fold.len(),
    )
}

/// The accumulator count [`EncodeFamily::ClmulFold`] prepares by default for
/// a code of redundancy $r$ and dimension $k$, zero where the fold runs one
/// block at a time.
///
/// The chunk fold's accumulator count $L$ is
/// [`bch_encode::fold_accumulators`] for the kernel bundle this process
/// encodes with: the larger of $W + 1$, the fewest accumulators that hold a
/// chunk's products unreduced, and $\lceil \text{in\_flight} / W \rceil$, the
/// fewest whose $L W$ independent products per chunk cover the multiplier's
/// latency, with $W = \lceil r/64 \rceil$ and `in_flight` the bundle's
/// [`fold_in_flight`](bch_encode::BchEncodeFns::fold_in_flight), its
/// multiply's latency times its issue rate. The fold runs one block at a time
/// above the [`FOLD_UNROLLED_WORDS`](bch_encode::FOLD_UNROLLED_WORDS)
/// remainder words the chunk fold unrolls, and wherever a message has fewer
/// blocks than accumulators, $\lceil k/64 \rceil < L$: such a message never
/// fills one chunk, so the chunk fold would pad it with zero blocks and pay
/// the accumulator's final reduction on top.
/// [`EncodeSelectors::with_clmul_fold_accumulators`] overrides it.
///
/// # Panics
///
/// Panics when `redundancy` is zero.
#[must_use]
pub fn clmul_fold_accumulators(redundancy: usize, dimension: usize) -> usize {
    fold_accumulators_for(
        redundancy,
        dimension,
        None,
        detected_encode_kernels().fold_in_flight,
    )
}

/// The chunk fold's accumulator count $L$ at `redundancy` for a bundle of
/// [`fold_in_flight`](bch_encode::BchEncodeFns::fold_in_flight) `in_flight`,
/// or `None` above the [`FOLD_UNROLLED_WORDS`](bch_encode::FOLD_UNROLLED_WORDS)
/// remainder words it unrolls.
///
/// # Panics
///
/// Panics when `redundancy` is zero.
fn fold_chunk_accumulators(redundancy: usize, in_flight: usize) -> Option<NonZeroUsize> {
    assert!(
        redundancy > 0,
        "a fold needs a generator of positive degree"
    );
    if redundancy.div_ceil(64) <= bch_encode::FOLD_UNROLLED_WORDS {
        NonZeroUsize::new(bch_encode::fold_accumulators(redundancy, in_flight))
    } else {
        None
    }
}

/// The accumulator count [`EncodeFamily::ClmulFold`] prepares at
/// `redundancy` and `dimension` under the caller's `requested` count: zero
/// for a request of zero, a positive request clamped to the admissible
/// $W + 1$ to [`FOLD_MAX_ACCUMULATORS`](bch_encode::FOLD_MAX_ACCUMULATORS),
/// [`clmul_fold_accumulators`] of a bundle of `in_flight` without a request,
/// and zero whatever the request above the widths the chunk fold unrolls.
/// Zero is the fold that runs one block at a time.
///
/// # Panics
///
/// Panics when `redundancy` is zero.
fn fold_accumulators_for(
    redundancy: usize,
    dimension: usize,
    requested: Option<usize>,
    in_flight: usize,
) -> usize {
    let Some(chunk) = fold_chunk_accumulators(redundancy, in_flight) else {
        return 0;
    };
    match requested {
        None if dimension.div_ceil(64) < chunk.get() => 0,
        None => chunk.get(),
        Some(0) => 0,
        Some(count) => count.clamp(
            redundancy.div_ceil(64) + 1,
            bch_encode::FOLD_MAX_ACCUMULATORS,
        ),
    }
}

/// Words a prepared buffer of `body` words holds with its [`prepared_for`]
/// stamp for a generator of `low_words` low words.
fn prepared_len(body: usize, low_words: usize) -> usize {
    body + 1 + low_words
}

/// Whether `buffer` holds `body` words prepared for the generator of
/// redundancy `redundancy` and low coefficients `low`: the words after the
/// body are that redundancy and those coefficients. The stamp lets the entry
/// points that own no workspace keep a family's preparation across encodes
/// of one code.
fn prepared_for(buffer: &[u64], body: usize, redundancy: usize, low: &[u64]) -> bool {
    buffer.len() == prepared_len(body, low.len())
        && buffer[body] == redundancy as u64
        && buffer[body + 1..] == *low
}

/// Writes the [`prepared_for`] stamp after the `body` words of `buffer`.
fn stamp_prepared(buffer: &mut Vec<u64>, body: usize, redundancy: usize, low: &[u64]) {
    buffer.truncate(body);
    buffer.push(redundancy as u64);
    buffer.extend_from_slice(low);
}

/// Derives the constants [`EncodeFamily::ClmulFold`] folds through for
/// `accumulators` accumulators, zero for the fold that runs one block at a
/// time, and sizes its run for `run_blocks` message blocks, unless `fold`
/// already holds them for this generator.
///
/// The buffer is cleared and resized rather than replaced, so preparing
/// registers that already carry the constants reaches no allocator. The
/// Barrett division runs over `register`, whose contents carry no meaning
/// outside an encode, so the constants cost no scratch of their own.
fn packed_build_fold(
    plan: &SystematicPlan<'_, Fp<2>>,
    accumulators: usize,
    run_blocks: NonZeroUsize,
    frames: NonZeroUsize,
    low: &[u64],
    register: &mut [u64],
    fold: &mut Vec<u64>,
) {
    let redundancy = plan.redundancy();
    let run = fold_run_capacity(run_blocks, accumulators);
    let frames = frames.get();
    let body = fold_body_words(plan, accumulators, run, frames);
    if prepared_for(fold, body, redundancy, low)
        && fold[1..FOLD_HEADER_WORDS]
            == [
                accumulators as u64,
                run as u64,
                frames as u64,
                plan.dimension() as u64,
                prepared_layout_tag(plan.layout()),
            ]
    {
        return;
    }
    fold.clear();
    fold.resize(body, 0);
    let words = low.len();
    let constants = &mut fold[FOLD_HEADER_WORDS..];
    let constant = match (plan.layout(), accumulators) {
        (SystematicLayout::MessageParityAscending, 0) => {
            bch_encode::fold_barrett_constant(low, redundancy, register)
        }
        (SystematicLayout::MessageParityAscending, _) => {
            let ascending = &mut constants[..accumulators * words];
            bch_encode::fold_chunk_constants(low, redundancy, accumulators, ascending);
            bch_encode::fold_barrett_constant(low, redundancy, register)
        }
        (SystematicLayout::MessageParityDescending, 0) => {
            let generator = &mut constants[..words + 1];
            packed_reflected_low(low, redundancy, &mut generator[..words]);
            // The x^r coefficient of g*.
            generator[redundancy / 64] |= 1 << (redundancy % 64);
            bch_encode::fold_reflected_inverse(generator[0])
        }
        (SystematicLayout::MessageParityDescending, _) => {
            let (steps, reflected) = constants.split_at_mut(2 * accumulators * words);
            let reflected = &mut reflected[..words];
            packed_reflected_low(low, redundancy, reflected);
            packed_reflected_fold_constants(reflected, redundancy, plan.dimension(), steps);
            bch_encode::fold_barrett_constant(reflected, redundancy, register)
        }
    };
    fold[..FOLD_HEADER_WORDS].copy_from_slice(&[
        constant,
        accumulators as u64,
        run as u64,
        frames as u64,
        plan.dimension() as u64,
        prepared_layout_tag(plan.layout()),
    ]);
    stamp_prepared(fold, body, redundancy, low);
}

/// Writes the low coefficients of the reflected generator
/// $g^*(x) = x^r g(1/x)$ for a generator `low` of degree `redundancy`, in the
/// packing of `low`.
///
/// The reflected paths need $g(0) = 1$, which every BCH generator has: its
/// roots are nonzero. For another generator their parity is unspecified.
fn packed_reflected_low(low: &[u64], redundancy: usize, reflected: &mut [u64]) {
    reflected.fill(0);
    // g*_0 is the monic leading coefficient of g.
    reflected[0] = 1;
    for degree in 1..redundancy {
        let source = redundancy - degree;
        reflected[degree / 64] |= ((low[source / 64] >> (source % 64)) & 1) << (degree % 64);
    }
}

/// Multiplies the packed remainder `running`, of degree below $r$ = `top` + 1,
/// by $x^{-1}$ modulo $g^*$, whose low coefficients are `reflected`:
/// $g^*(0) = 1$, so adding $g^*$ when the constant coefficient is set makes
/// the polynomial divisible by $x$.
fn packed_step_down(running: &mut [u64], reflected: &[u64], top: usize) {
    let words = running.len();
    let carry = running[0] & 1 == 1;
    if carry {
        for (slot, coefficient) in running.iter_mut().zip(reflected) {
            *slot ^= *coefficient;
        }
    }
    for word in 0..words - 1 {
        running[word] = (running[word] >> 1) | (running[word + 1] << 63);
    }
    running[words - 1] >>= 1;
    // The x^r term of g* lands at x^{r-1}.
    running[top / 64] |= u64::from(carry) << (top % 64);
}

/// Writes the constants the reflected chunk fold multiplies by for
/// `steps.len() / (2 W)` accumulators $L$, with $W$ the word count of
/// `reflected`: run $i$ of the first $L$ gets $x^{64(i-L)} \bmod g^*$, and
/// run $i$ of the second $L$ gets $x^{64(i-L) + d - r} \bmod g^*$ with
/// $d = 64 \lceil k/64 \rceil - k$, for $k$ the `dimension`.
///
/// $g^*(0) = 1$ makes $x$ invertible modulo $g^*$, and [`packed_step_down`]
/// steps the running power.
///
/// # Complexity
///
/// $O(\lceil r/64 \rceil)$ word operations per degree down to
/// $x^{-(64L + r)}$, paid once per generator.
fn packed_reflected_fold_constants(
    reflected: &[u64],
    redundancy: usize,
    dimension: usize,
    steps: &mut [u64],
) {
    let words = reflected.len();
    let accumulators = steps.len() / (2 * words);
    let shortfall = dimension.next_multiple_of(64) - dimension;
    let top = redundancy - 1;
    // (negated exponent, run index), visited in ascending order of the first.
    let mut targets = [(0usize, 0usize); 2 * bch_encode::FOLD_MAX_ACCUMULATORS];
    let targets = &mut targets[..2 * accumulators];
    for index in 0..accumulators {
        let step = 64 * (accumulators - index);
        targets[index] = (step, index);
        targets[accumulators + index] = (step + redundancy - shortfall, accumulators + index);
    }
    targets.sort_unstable();
    let mut running = [0u64; bch_encode::FOLD_UNROLLED_WORDS];
    let running = &mut running[..words];
    running[0] = 1;
    let mut exponent = 0;
    for &(target, index) in targets.iter() {
        while exponent < target {
            packed_step_down(running, reflected, top);
            exponent += 1;
        }
        steps[index * words..(index + 1) * words].copy_from_slice(running);
    }
}

/// Reduces $x^r m(x)$ modulo the generator 64 message degrees at a time,
/// leaving the remainder in `register`.
///
/// The blocks run from the highest degrees down, exactly 64 degrees apart,
/// and the top one is shorter than 64 degrees whenever the dimension is not a
/// multiple of 64; its missing coefficients read as zero, which is exact
/// because they sit above every coefficient of the message. With chunk
/// constants in `fold`, the blocks fold in chunks of its accumulator count
/// through [`gf2_kernels_simd::bch_encode::BchFoldChunksFn`], zero blocks
/// padding the top to a whole chunk, and the accumulator reduces once at the
/// end; without them each block folds into the remainder through
/// [`gf2_kernels_simd::bch_encode::BchFoldBlocksFn`]. `head` is the fold
/// header and constants, and the blocks are staged in `run`, whole chunks
/// long, and handed to the kernel a run at a time.
fn packed_fold_reduce(
    plan: &SystematicPlan<'_, Fp<2>>,
    message: &BitVec,
    register: &mut [u64],
    low: &[u64],
    head: &[u64],
    run: &mut [u64],
) {
    let redundancy = plan.redundancy();
    let fns = encode_kernels(plan);
    let coefficients = message.words();
    let barrett = head[0];
    let accumulators = head[1] as usize;
    let constants = &head[FOLD_HEADER_WORDS..][..accumulators * low.len()];
    register.fill(0);
    // A zero remainder stays zero through zero blocks, so the fold starts at
    // the block holding the highest nonzero coefficient; a shortened
    // message's removed coordinates are all above it.
    let Some(highest) = highest_message_degree(plan, message) else {
        return;
    };
    // Blocks start at the dimension's top partial block and run 64 degrees
    // apart; the first one folded is the one holding `highest`.
    let dimension = plan.dimension();
    let top = ((dimension - 1) % 64) + 1;
    let mut degree = if highest >= dimension - top {
        dimension
    } else {
        dimension - top - 64 * ((dimension - top - 1 - highest) / 64)
    };
    let mut state = [0u64; bch_encode::FOLD_MAX_ACCUMULATORS];
    let state = &mut state[..accumulators];
    let mut remaining = degree.div_ceil(64);
    let mut filled = if accumulators == 0 {
        0
    } else {
        (accumulators - remaining % accumulators) % accumulators
    };
    run[..filled].fill(0);
    while remaining > 0 {
        let take = (run.len() - filled).min(remaining);
        for slot in &mut run[filled..filled + take] {
            let count = ((degree - 1) % 64) + 1;
            degree -= count;
            *slot = packed_message_window(plan, coefficients, degree, count);
        }
        remaining -= take;
        let staged = &run[..filled + take];
        if accumulators == 0 {
            (fns.fold_blocks)(register, low, redundancy, barrett, staged);
        } else {
            (fns.fold_chunks)(state, constants, staged);
        }
        filled = 0;
    }
    if accumulators > 0 {
        bch_encode::fold_accumulator_finish(&fns, state, register, low, redundancy, barrett);
    }
}

/// Reduces a [`SystematicLayout::MessageParityDescending`] message through
/// the chunk fold in the reflected domain, leaving in `register` the parity
/// in user order: bit $j$ is user coordinate $k + j$.
///
/// The message words read as they are stored are the reflected polynomial
/// $m^*(x) = x^{k-1} m(1/x)$, and reflecting
/// $x^r m = q g + p$ gives $m^* = q^* g^* + x^k p^*$ with
/// $p^*(x) = x^{r-1} p(1/x)$, the parity in user order; so
/// $p^* = m^* x^{-k} \bmod g^*$. With $P_J$ the message words below $J$, the
/// accumulator holds $Z_J \equiv P_J x^{64(L-J)}$, and a chunk of the $L$
/// words from $J$ advances it as $Z_{J+L} = Z_J x^{-64L} + C$: the chunk
/// kernel's recurrence over the step constants of
/// [`packed_reflected_fold_constants`], with each chunk staged in reverse word
/// order, as the kernel takes its highest word first. After the last word,
/// one zero chunk over the finish constants multiplies by
/// $x^{d - 64L - r}$, and
/// [`fold_accumulator_finish`](bch_encode::fold_accumulator_finish) over
/// $g^*$ multiplies by $x^r$ and reduces. Words below the first nonzero one
/// leave the accumulator zero, so the chunks start at most $L - 1$ words
/// below it, those words reading as zero.
// Out of line: inlined into `encode_prevalidated_unchecked`, its staging loop
// measured about 2% slower on the DVB-T2 normal frame (indication).
#[inline(never)]
fn packed_reflected_fold_reduce(
    plan: &SystematicPlan<'_, Fp<2>>,
    message: &BitVec,
    register: &mut [u64],
    head: &[u64],
    run: &mut [u64],
) {
    let redundancy = plan.redundancy();
    let words = register.len();
    let fns = encode_kernels(plan);
    let accumulators = head[1] as usize;
    let barrett = head[0];
    let (steps, reflected) = head[FOLD_HEADER_WORDS..].split_at(accumulators * words);
    let (finish, reflected_low) = reflected.split_at(accumulators * words);
    register.fill(0);
    let Some(first) = message.find_first_set() else {
        return;
    };
    let coefficients = message.words();
    let first = first / 64;
    let staged = (coefficients.len() - first).next_multiple_of(accumulators);
    // Staged position `s` reads message word `first + s - pad`.
    let pad = staged - (coefficients.len() - first);
    let mut state = [0u64; bch_encode::FOLD_MAX_ACCUMULATORS];
    let state = &mut state[..accumulators];
    let mut position = 0;
    while position < staged {
        let take = run.len().min(staged - position);
        for chunk in run[..take].chunks_exact_mut(accumulators) {
            if position >= pad {
                let start = first + position - pad;
                let source = &coefficients[start..start + accumulators];
                for (slot, &word) in chunk.iter_mut().zip(source.iter().rev()) {
                    *slot = word;
                }
            } else {
                for (slot, offset) in chunk.iter_mut().zip((0..accumulators).rev()) {
                    *slot = (position + offset)
                        .checked_sub(pad)
                        .map_or(0, |index| coefficients[first + index]);
                }
            }
            position += accumulators;
        }
        (fns.fold_chunks)(state, steps, &run[..take]);
    }
    let zero = [0u64; bch_encode::FOLD_MAX_ACCUMULATORS];
    (fns.fold_chunks)(state, finish, &zero[..accumulators]);
    bch_encode::fold_accumulator_finish(&fns, state, register, reflected_low, redundancy, barrett);
}

/// The reflected block fold of a
/// [`SystematicLayout::MessageParityDescending`] message: `fold` over the
/// whole reflected generator $g^*$ in `generator` and its `inverse` modulo
/// $x^{64}$.
struct ReflectedBlockFold<'a> {
    fold: bch_encode::BchFoldReflectedFn,
    generator: &'a [u64],
    inverse: u64,
}

impl ReflectedBlockFold<'_> {
    /// Leaves in `register` the parity of `message` in user order, staging
    /// its blocks in `run`.
    ///
    /// The message words are $m^*(x) = x^{k-1} m(1/x)$, and the parity in
    /// user order is $p^* = m^* x^{-k} \bmod g^*$, as for
    /// [`packed_reflected_fold_reduce`]. Block $t$ reads user coordinates
    /// from $64t - d$, $d = 64 \lceil k/64 \rceil - k$, so the blocks are
    /// those of $m^* x^d$, of length $64 \lceil k/64 \rceil$, and the
    /// kernel's division by $x^{64}$ per block leaves $m^* x^{-k}$. Blocks
    /// below the first nonzero one leave the remainder zero and are skipped.
    fn reduce(
        &self,
        plan: &SystematicPlan<'_, Fp<2>>,
        message: &BitVec,
        run: &mut [u64],
        register: &mut [u64],
    ) {
        register.fill(0);
        let Some(first) = message.find_first_set() else {
            return;
        };
        let dimension = plan.dimension();
        let shift = dimension.next_multiple_of(64) - dimension;
        let blocks = (dimension + shift) / 64;
        let coefficients = message.words();
        let mut block = (first + shift) / 64;
        while block < blocks {
            let take = run.len().min(blocks - block);
            for (slot, index) in run[..take].iter_mut().zip(block..) {
                *slot = reflected_block(coefficients, index, shift);
            }
            (self.fold)(register, self.generator, self.inverse, &run[..take], 1);
            block += take;
        }
    }

    /// [`packed_fold_frames`] of messages of one block, in groups of as many
    /// frames as `remainders` holds: each block folds whole, unscanned, since
    /// a zero frame stays zero. Out of line, so the multi-block loop compiles
    /// without it.
    #[inline(never)]
    fn one_block_groups(
        &self,
        plan: &SystematicPlan<'_, Fp<2>>,
        messages: &[BitVec],
        remainders: &mut [u64],
        blocks: &mut [u64],
        assembled: &mut [u64],
        codewords: &mut [BitVec],
    ) {
        let words = self.generator.len() - 1;
        let shift = plan.dimension().wrapping_neg() % 64;
        let capacity = remainders.len() / words;
        for (messages, codewords) in messages
            .chunks(capacity)
            .zip(codewords.chunks_mut(capacity))
        {
            let frames = messages.len();
            let remainders = &mut remainders[..frames * words];
            remainders.fill(0);
            let blocks = &mut blocks[..frames];
            for (block, message) in blocks.iter_mut().zip(messages) {
                *block = message.words()[0] << shift;
            }
            (self.fold)(remainders, self.generator, self.inverse, blocks, frames);
            for ((message, codeword), remainder) in messages
                .iter()
                .zip(codewords)
                .zip(remainders.chunks_exact(words))
            {
                packed_place_fold_codeword(plan, message.words(), remainder, assembled, codeword);
            }
        }
    }
}

/// Block `index` of the reflected message words `coefficients` shifted up
/// by `shift` coordinates: user coordinates from `64 * index - shift`, those
/// below zero reading as zero.
fn reflected_block(coefficients: &[u64], index: usize, shift: usize) -> u64 {
    if index == 0 {
        coefficients[0] << shift
    } else {
        packed_window(coefficients, 64 * index - shift)
    }
}

/// The parity in user order of a message of at most 64 coordinates held in
/// `message`, under the descending block fold `head` of a one-word remainder:
/// the single block of [`ReflectedBlockFold::reduce`], read from the word.
fn reflected_fold_word(plan: &SystematicPlan<'_, Fp<2>>, head: &[u64], message: u64) -> u64 {
    let shift = plan.dimension().wrapping_neg() % 64;
    (encode_kernels(plan).fold_reflected_word)(
        head[FOLD_HEADER_WORDS],
        head[FOLD_HEADER_WORDS + 1],
        head[0],
        message << shift,
    )
}

/// Writes in one call the codeword of a message of at most 64 coordinates
/// held in `message` and its parity in user order held in `parity`.
fn packed_place_word_codeword(
    plan: &SystematicPlan<'_, Fp<2>>,
    message: u64,
    parity: u64,
    codeword: &mut BitVec,
) {
    let both = u128::from(message) | (u128::from(parity) << plan.dimension());
    codeword.write_bits(0, &[both as u64, (both >> 64) as u64], plan.length());
}

fn highest_message_degree(plan: &SystematicPlan<'_, Fp<2>>, message: &BitVec) -> Option<usize> {
    match plan.layout() {
        SystematicLayout::MessageParityAscending => message.find_last_set(),
        SystematicLayout::MessageParityDescending => message
            .find_first_set()
            .map(|user| plan.dimension() - 1 - user),
    }
}

/// The block fold of `messages` in frame groups of the fold `head`, over the
/// [`fold_staging_words`] of `staging`.
fn packed_fold_frames(
    plan: &SystematicPlan<'_, Fp<2>>,
    messages: &[BitVec],
    low: &[u64],
    head: &[u64],
    staging: &mut [u64],
    codewords: &mut [BitVec],
) {
    let redundancy = plan.redundancy();
    let dimension = plan.dimension();
    let words = low.len();
    let barrett = head[0];
    let run = head[2] as usize;
    let capacity = (head[3] as usize).min(messages.len()).max(1);
    let (remainders, scratch) = staging.split_at_mut(capacity * words);
    let (blocks, scratch) = scratch.split_at_mut(capacity * run);
    let assembled = &mut scratch[..plan.length().div_ceil(64)];
    if plan.layout() == SystematicLayout::MessageParityDescending {
        // The reflected block fold of [`ReflectedBlockFold::reduce`], a group
        // of frames in lockstep from the group's lowest nonzero block.
        let fold = encode_kernels(plan).fold_reflected;
        let generator = &head[FOLD_HEADER_WORDS..];
        let inverse = barrett;
        let shift = dimension.next_multiple_of(64) - dimension;
        let total = (dimension + shift) / 64;
        if total == 1 {
            let fold = ReflectedBlockFold {
                fold,
                generator,
                inverse,
            };
            return fold.one_block_groups(plan, messages, remainders, blocks, assembled, codewords);
        }
        for (messages, codewords) in messages
            .chunks(capacity)
            .zip(codewords.chunks_mut(capacity))
        {
            let frames = messages.len();
            let remainders = &mut remainders[..frames * words];
            remainders.fill(0);
            let mut block = messages
                .iter()
                .filter_map(BitVec::find_first_set)
                .min()
                .map_or(total, |first| (first + shift) / 64);
            while block < total {
                let take = run.min(total - block);
                let blocks = &mut blocks[..frames * take];
                for (frame, message) in blocks.chunks_exact_mut(take).zip(messages) {
                    for (slot, index) in frame.iter_mut().zip(block..) {
                        *slot = reflected_block(message.words(), index, shift);
                    }
                }
                fold(remainders, generator, inverse, blocks, frames);
                block += take;
            }
            for ((message, codeword), remainder) in messages
                .iter()
                .zip(codewords)
                .zip(remainders.chunks_exact(words))
            {
                packed_place_fold_codeword(plan, message.words(), remainder, assembled, codeword);
            }
        }
        return;
    }
    let kernel = encode_kernels(plan).fold_frames;

    for (messages, codewords) in messages
        .chunks(capacity)
        .zip(codewords.chunks_mut(capacity))
    {
        let frames = messages.len();
        let remainders = &mut remainders[..frames * words];
        remainders.fill(0);
        let mut remaining = dimension.div_ceil(64);
        if remaining == 1 {
            let blocks = &mut blocks[..frames];
            for (block, message) in blocks.iter_mut().zip(messages) {
                *block = message.words()[0];
            }
            kernel(remainders, low, redundancy, barrett, blocks, frames);
        } else {
            // Leading zeros for the whole group leave all registers unchanged.
            remaining = messages
                .iter()
                .filter_map(|message| highest_message_degree(plan, message))
                .max()
                .map_or(0, |degree| degree / 64 + 1);
            while remaining > 0 {
                let take = remaining.min(run);
                let blocks = &mut blocks[..frames * take];
                for (frame, message) in blocks.chunks_exact_mut(take).zip(messages) {
                    for (index, block) in frame.iter_mut().enumerate() {
                        let degree = 64 * (remaining - index - 1);
                        let count = (dimension - degree).min(64);
                        *block = packed_message_window(plan, message.words(), degree, count);
                    }
                }
                kernel(remainders, low, redundancy, barrett, blocks, frames);
                remaining -= take;
            }
        }
        for ((message, codeword), remainder) in messages
            .iter()
            .zip(codewords)
            .zip(remainders.chunks_exact(words))
        {
            packed_place_fold_codeword(plan, message.words(), remainder, assembled, codeword);
        }
    }
}

/// [`packed_place_parity_run`] assembled whole in `assembled` and written
/// once.
fn packed_place_fold_codeword(
    plan: &SystematicPlan<'_, Fp<2>>,
    message: &[u64],
    parity: &[u64],
    assembled: &mut [u64],
    codeword: &mut BitVec,
) {
    let dimension = plan.dimension();
    let shift = dimension % 64;
    if let ([message], [parity]) = (message, parity) {
        return packed_place_word_codeword(plan, *message, *parity, codeword);
    }

    let (prefix, suffix) = assembled.split_at_mut(dimension / 64);
    prefix.copy_from_slice(&message[..prefix.len()]);
    let mut carry = if shift == 0 { 0 } else { message[prefix.len()] };
    for (index, word) in suffix.iter_mut().enumerate() {
        let window = parity.get(index).copied().unwrap_or(0);
        *word = carry | (window << shift);
        carry = if shift == 0 {
            0
        } else {
            window >> (64 - shift)
        };
    }
    codeword.write_bits(0, assembled, plan.length());
}

fn reversed_parity_window(parity: &[u64], redundancy: usize, placed: usize) -> u64 {
    let count = (redundancy - placed).min(64);
    packed_window(parity, redundancy - placed - count).reverse_bits() >> (64 - count)
}

/// The kernel bundle `code`'s encodes run: the host's detected bundle unless
/// a test holds the code on the portable one.
///
/// Detection is one process-wide decision rather than a per-batch one: the
/// host's feature set does not change, and the two bundles compute the same
/// words, so which one runs is a question of speed alone.
fn code_kernels<X, S, M>(code: &BchCode<X, S, M>) -> &'static PlanKernels
where
    X: FieldExtension,
    S: SymbolSequence<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    #[cfg(any(test, feature = "test-support"))]
    if code.scalar_encode_kernels {
        return portable_plan_kernels();
    }
    let _ = code;
    detected_encode_plan_kernels()
}

/// The kernel bundle `plan`'s encodes run.
fn encode_kernels<F: FiniteField>(plan: &SystematicPlan<'_, F>) -> BchEncodeFns {
    plan.kernels.fns
}

fn detected_encode_kernels() -> BchEncodeFns {
    detected_encode_plan_kernels().fns
}

/// The portable bundle a test-forced code runs.
#[cfg(any(test, feature = "test-support"))]
fn portable_plan_kernels() -> &'static PlanKernels {
    static PORTABLE: OnceLock<PlanKernels> = OnceLock::new();
    PORTABLE.get_or_init(|| PlanKernels {
        fns: bch_encode::scalar(),
        choice: EncodeKernelChoice::Portable,
    })
}

fn detected_encode_plan_kernels() -> &'static PlanKernels {
    static DETECTED: OnceLock<PlanKernels> = OnceLock::new();
    DETECTED.get_or_init(|| match bch_encode::detect() {
        Some(fns) => PlanKernels {
            fns,
            choice: EncodeKernelChoice::Detected,
        },
        None => PlanKernels {
            fns: bch_encode::scalar(),
            choice: EncodeKernelChoice::Portable,
        },
    })
}

/// Whether `plan`'s encodes run the accelerated bundle.
fn encode_kernels_accelerated<F: FiniteField>(plan: &SystematicPlan<'_, F>) -> bool {
    plan.kernels.choice == EncodeKernelChoice::Detected
}

/// The name of the kernel bundle `code`'s encodes run.
///
/// Exposed to tests through [`crate::test_support`].
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn code_encode_kernels<X, S, M>(code: &BchCode<X, S, M>) -> &'static str
where
    X: FieldExtension,
    S: SymbolSequence<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    code_kernels(code).fns.name
}

/// The name of the kernel bundle the host's detection selects.
///
/// Exposed to tests through [`crate::test_support`].
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn selected_encode_kernels() -> &'static str {
    detected_encode_kernels().name
}

/// Reduces a whole batch in lane groups of
/// [`gf2_kernels_simd::bch_encode::BITSLICE_LANES`] frames and writes each
/// frame's codeword.
///
/// One group runs the message degrees from the highest down in blocks of at
/// most the lane width, bit-slicing each block through the kernel bundle's
/// transpose and advancing every lane of the group over it. The reduced
/// slices come back as one packed parity run per lane, which
/// [`packed_place_codeword`] then reads exactly as the per-frame families'
/// register.
///
/// A group shorter than the lane width leaves its unfilled lanes' windows
/// zero, so those lanes reduce the zero message and write nothing anyone
/// reads.
fn packed_bitslice_batch(
    plan: &SystematicPlan<'_, Fp<2>>,
    messages: &[BitVec],
    lanes: &mut [u64],
    codewords: &mut [BitVec],
) {
    let redundancy = plan.redundancy();
    let dimension = plan.dimension();
    let words = redundancy.div_ceil(64);
    let fns = encode_kernels(plan);

    for (group, frames) in messages.chunks(BITSLICE_LANES).enumerate() {
        // Splitting per group is what resets the register between groups.
        let parts = bch_encode::bitslice_split(lanes, redundancy);
        let mut degree = dimension;
        while degree > 0 {
            let count = ((degree - 1) % BITSLICE_LANES) + 1;
            degree -= count;
            let mut windows = [0u64; BITSLICE_LANES];
            for (window, message) in windows.iter_mut().zip(frames) {
                *window = packed_message_window(plan, message.words(), degree, count);
            }
            fns.absorb_block(parts.register, parts.masks, &windows, count);
        }
        fns.unpack_parity(parts.register, redundancy, parts.parity);

        let base = group * BITSLICE_LANES;
        for (lane, (message, codeword)) in
            frames.iter().zip(codewords[base..].iter_mut()).enumerate()
        {
            let parity = &parts.parity[lane * words..(lane + 1) * words];
            packed_place_codeword(plan, message, parity, codeword);
        }
    }
}

/// Writes the systematic codeword of `message` from the reduced `register`:
/// the message as one packed run at coordinate 0 and the parity as packed
/// runs from coordinate $k$, or in one call when message and parity fit one
/// word each.
///
/// The message occupies the first $k$ user coordinates under every declared
/// layout, and the layout decides which parity degree each remaining
/// coordinate carries.
fn packed_place_codeword(
    plan: &SystematicPlan<'_, Fp<2>>,
    message: &BitVec,
    register: &[u64],
    codeword: &mut BitVec,
) {
    let dimension = plan.dimension();
    let redundancy = plan.redundancy();
    match plan.layout() {
        SystematicLayout::MessageParityAscending => {
            packed_place_parity_run(plan, message, register, codeword);
        }
        SystematicLayout::MessageParityDescending if dimension <= 64 && redundancy <= 64 => {
            packed_place_short_codeword(plan, message, register, true, codeword);
        }
        SystematicLayout::MessageParityDescending => {
            codeword.write_bits(0, message.words(), dimension);
            // Coordinate $k + j$ carries parity degree $r - 1 - j$, so each
            // placed window is the register's matching window reversed.
            let mut placed = 0;
            while placed < redundancy {
                let count = (redundancy - placed).min(64);
                let window = reversed_parity_window(register, redundancy, placed);
                codeword.write_bits(dimension + placed, slice::from_ref(&window), count);
                placed += count;
            }
        }
    }
}

/// Writes the systematic codeword of `message` from `parity` held in user
/// order: bit $j$ of `parity` lands at user coordinate $k + j$. A codeword
/// whose message and parity fit one word each is written in one call.
fn packed_place_parity_run(
    plan: &SystematicPlan<'_, Fp<2>>,
    message: &BitVec,
    parity: &[u64],
    codeword: &mut BitVec,
) {
    let (dimension, redundancy) = (plan.dimension(), plan.redundancy());
    if dimension <= 64 && redundancy <= 64 {
        return packed_place_short_codeword(plan, message, parity, false, codeword);
    }
    codeword.write_bits(0, message.words(), dimension);
    codeword.write_bits(dimension, parity, redundancy);
}

/// [`packed_place_word_codeword`] of a codeword whose message and parity fit
/// one word each, from a parity register in user order or, given `reverse`,
/// in degree order. Out of line, so the long-codeword placements compile
/// without it.
#[inline(never)]
fn packed_place_short_codeword(
    plan: &SystematicPlan<'_, Fp<2>>,
    message: &BitVec,
    parity: &[u64],
    reverse: bool,
    codeword: &mut BitVec,
) {
    let redundancy = plan.redundancy();
    let parity = match redundancy {
        0 => 0,
        _ if reverse => reversed_parity_window(parity, redundancy, 0),
        _ => parity[0] & packed_tail_mask(redundancy),
    };
    let message = message.words().first().copied().unwrap_or(0);
    packed_place_word_codeword(plan, message, parity, codeword);
}

impl<X, S, M> BchCode<X, S, M>
where
    X: FieldExtension,
    S: SystematicKernel<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    /// Returns the encoding descriptor for this code under `layout`.
    ///
    /// The plan borrows the code's generator, so it cannot outlive the code
    /// and cannot disagree with it.
    pub fn systematic_plan(&self, layout: SystematicLayout) -> SystematicPlan<'_, X::Base> {
        SystematicPlan {
            generator: self.generator(),
            preparation: self.encode_preparation(),
            zero: self.symbol_zero_ref(),
            length: self.n(),
            dimension: self.k(),
            layout,
            kernels: code_kernels(self),
        }
    }

    /// Encodes `message` under `layout` into the caller's buffer.
    ///
    /// The codeword satisfies $g \mid c$ and carries `message` in the
    /// systematic coordinates the layout declares. Every coordinate of
    /// `codeword` is written.
    ///
    /// The encode runs over registers it owns for the call and keeps
    /// nothing afterwards, under the [module's allocation contract](self#allocation).
    ///
    /// # Errors
    ///
    /// - [`CodeError::BufferLengthMismatch`] when `message` does not hold
    ///   $k$ symbols or `codeword` does not hold $n$.
    /// - [`CodeError::FieldMismatch`] when the message symbols carry a
    ///   runtime field identity other than the code's. The check reads the
    ///   first symbol, which is the whole sequence's identity for a
    ///   well-formed message, and is skipped entirely for a symbol type whose
    ///   identity follows from the type.
    ///
    /// # Complexity
    ///
    /// That of the family [`selected_encode_family`](Self::selected_encode_family)
    /// reports for a batch of one, plus the $O(r)$ register setup and, on the
    /// first encode of this code and its clones, that family's preparation.
    /// [`encode_systematic_with`](Self::encode_systematic_with) pays neither.
    pub fn encode_systematic_into(
        &self,
        message: &S,
        layout: SystematicLayout,
        codeword: &mut S,
    ) -> Result<(), CodeError> {
        let plan = self.systematic_plan(layout);
        // Lengths first, so a message that is both wrong-length and foreign
        // reports the length; the kernel decides them again because it is a
        // public entry point of its own.
        plan.validate_lengths(message.len(), codeword.len())?;
        validate_symbol_field(plan.symbol_zero(), message)?;
        validate_symbol_field(plan.symbol_zero(), codeword)?;
        S::encode_systematic_into(&plan, message, codeword)
    }

    /// Encodes `message` under `layout` into a new symbol sequence.
    ///
    /// # Errors
    ///
    /// Propagates the [`CodeError`] returned by
    /// [`encode_systematic_into`](Self::encode_systematic_into).
    pub fn encode_systematic(&self, message: &S, layout: SystematicLayout) -> Result<S, CodeError> {
        let mut codeword = S::zeroed(self.n(), &BlockCode::symbol_zero(self));
        self.encode_systematic_into(message, layout, &mut codeword)?;
        Ok(codeword)
    }

    fn prepare_encode_workspace(&self, layout: SystematicLayout) -> BchEncodeWorkspace<S::Word> {
        BchEncodeWorkspace {
            fingerprint: self.fingerprint(),
            registers: S::workspace_registers(&self.systematic_plan(layout)),
        }
    }

    /// Encodes `message` under `layout` into the caller's buffer, reusing
    /// `workspace`.
    ///
    /// The codeword is the one
    /// [`encode_systematic_into`](Self::encode_systematic_into) writes, under
    /// the same family, [`selected_encode_family`](Self::selected_encode_family)
    /// for a batch of one; this path differs only in owning no buffers of its
    /// own, and the workspace arrives prepared for that family.
    ///
    /// The call is allocation-free: it makes zero heap allocations for the whole call, input
    /// validation included, on every call from the first, once the code, the
    /// workspace and the caller's symbols exist. Building those may allocate.
    /// The [module's allocation contract](self#allocation) lists the covered
    /// symbol fields.
    ///
    /// # Errors
    ///
    /// - [`BchError::WorkspaceMismatch`] when `workspace` was built by another
    ///   code, decided before any output symbol is written.
    /// - [`BchError::Code`] wrapping [`CodeError::BufferLengthMismatch`] when
    ///   `message` does not hold $k$ symbols or `codeword` does not hold $n$,
    ///   and [`CodeError::FieldMismatch`] when the message symbols carry a
    ///   runtime field identity other than this code's.
    ///
    /// # Complexity
    ///
    /// That of [`encode_systematic_into`](Self::encode_systematic_into),
    /// without its $O(r)$ register reset, plus a constant-time workspace identity
    /// comparison. Workspace construction prepares family storage, including
    /// installed fold overrides.
    pub fn encode_systematic_with(
        &self,
        message: &S,
        layout: SystematicLayout,
        workspace: &mut BchEncodeWorkspace<S::Word>,
        codeword: &mut S,
    ) -> Result<(), BchError> {
        self.validate_workspaces(slice::from_ref(workspace))?;
        let plan = self.systematic_plan(layout);
        plan.validate_lengths(message.len(), codeword.len())?;
        validate_symbol_field(plan.symbol_zero(), message)?;
        validate_symbol_field(plan.symbol_zero(), codeword)?;
        let (family, selectors) = select_family::<X::Base, S>(&plan, 1);
        S::encode_prevalidated_unchecked(
            family,
            &plan,
            selectors,
            slice::from_ref(message),
            Some(&mut workspace.registers),
            slice::from_mut(codeword),
        );
        Ok(())
    }

    fn preferred_encode_tile(&self, layout: SystematicLayout, cache_bytes: usize) -> NonZeroUsize {
        let plan = self.systematic_plan(layout);
        let available = S::family_available(EncodeFamily::BitsliceInterleaved, &plan);
        let group = NonZeroUsize::new(if available { BITSLICE_LANES } else { 1 })
            .expect("structural frame group is nonzero");
        let selectors = active_encode_selectors();
        let bytes = plan
            .dimension()
            .div_ceil(64)
            .saturating_add(plan.length().div_ceil(64))
            .saturating_mul(8);
        if S::family_available(EncodeFamily::ClmulFold, &plan)
            && fold_accumulators_for(
                plan.redundancy(),
                plan.dimension(),
                selectors.clmul_fold_accumulators(),
                encode_kernels(&plan).fold_in_flight,
            ) == 0
        {
            let fold_group = fold_frame_group(&plan, selectors);
            let tile = preferred_batch_tile(
                cache_bytes,
                bytes,
                fold_group,
                true,
                selectors.clmul_fold_min_batch(),
            );
            if select_family_resolved(
                selectors,
                plan.redundancy(),
                tile.get(),
                encode_kernels_accelerated(&plan),
                |family| S::family_available(family, &plan),
            ) == EncodeFamily::ClmulFold
            {
                return tile;
            }
        }
        preferred_batch_tile(
            cache_bytes,
            bytes,
            group,
            available,
            selectors.bitslice_interleaved_min_batch(),
        )
    }

    fn encode_batch_in_layout(
        &self,
        messages: &[S],
        layout: SystematicLayout,
        workspace: &mut BchEncodeWorkspace<S::Word>,
        codewords: &mut [S],
    ) -> Result<(), BchError> {
        self.validate_workspaces(slice::from_ref(workspace))?;
        let plan = self.systematic_plan(layout);
        validate_batch(&plan, messages, codewords)?;
        let (family, selectors) = select_family::<X::Base, S>(&plan, messages.len());
        S::encode_prevalidated_unchecked(
            family,
            &plan,
            selectors,
            messages,
            Some(&mut workspace.registers),
            codewords,
        );
        Ok(())
    }

    /// Reports whether `family` is available in the code's default layout.
    pub fn encode_family_available(&self, family: EncodeFamily) -> bool {
        S::family_available(family, &self.systematic_plan(SystematicLayout::default()))
    }

    /// Reports the selected family for `batch_len` in the code's default layout.
    pub fn selected_encode_family(&self, batch_len: usize) -> EncodeFamily {
        select_family::<X::Base, S>(
            &self.systematic_plan(SystematicLayout::default()),
            batch_len,
        )
        .0
    }

    // Inlined with both owning entries into their callers: a shortened code's
    // owning batch is a second call site, which otherwise keeps the chain out
    // of line for direct callers at about 35 instructions a call.
    #[inline(always)]
    fn encode_owned_in_layout(
        &self,
        messages: &[S],
        layout: SystematicLayout,
    ) -> Result<Vec<S>, BchError> {
        if messages.is_empty() {
            return Ok(Vec::new());
        }
        let plan = self.systematic_plan(layout);
        // A single frame moves its buffer into the vector; `vec![_; n]` would
        // spend a clone loop on it. The separate tail keeps the multi-frame
        // codegen unchanged; one shared tail costs it about 0.4 % instructions.
        if messages.len() == 1 {
            let mut codewords = vec![S::zeroed(plan.length(), plan.symbol_zero())];
            validate_batch(&plan, messages, &codewords)?;
            let (family, selectors) = select_family::<X::Base, S>(&plan, 1);
            S::encode_prevalidated_unchecked(
                family,
                &plan,
                selectors,
                messages,
                None,
                &mut codewords,
            );
            return Ok(codewords);
        }
        let mut codewords = vec![S::zeroed(plan.length(), plan.symbol_zero()); messages.len()];
        validate_batch(&plan, messages, &codewords)?;
        let (family, selectors) = select_family::<X::Base, S>(&plan, messages.len());
        S::encode_prevalidated_unchecked(family, &plan, selectors, messages, None, &mut codewords);
        Ok(codewords)
    }

    fn encode_parallel_in_layout(
        &self,
        messages: &[S],
        layout: SystematicLayout,
        workspaces: &mut [BchEncodeWorkspace<S::Word>],
        codewords: &mut [S],
    ) -> Result<(), BchError>
    where
        X::Base: Send + Sync,
        S: Send + Sync,
        BchEncodeWorkspace<S::Word>: Send,
    {
        if workspaces.is_empty() {
            return Err(CodeError::BufferLengthMismatch {
                expected: 1,
                actual: 0,
            }
            .into());
        }
        self.validate_workspaces(workspaces)?;
        let plan = self.systematic_plan(layout);
        validate_batch(&plan, messages, codewords)?;
        let (family, selectors) = select_family::<X::Base, S>(&plan, messages.len());
        encode_partitions(family, selectors, &plan, messages, workspaces, codewords);
        Ok(())
    }

    fn validate_workspaces(
        &self,
        workspaces: &[BchEncodeWorkspace<S::Word>],
    ) -> Result<(), BchError> {
        let expected_stamp = self.fingerprint();
        for workspace in workspaces {
            if workspace.fingerprint != expected_stamp {
                return Err(BchError::WorkspaceMismatch {
                    expected_stamp,
                    actual_stamp: workspace.fingerprint,
                });
            }
        }
        Ok(())
    }

    /// Reads the message back out of a codeword written under `layout`.
    ///
    /// The systematic coordinates of every declared layout are the first $k$,
    /// so this is a copy of that block; `layout` names the convention under
    /// which those symbols are the message, which is the round trip
    /// [`encode_systematic`](Self::encode_systematic) satisfies.
    ///
    /// The method reads a codeword's systematic coordinates and does not
    /// decide whether the argument is a codeword.
    ///
    /// # Errors
    ///
    /// Returns [`CodeError::BufferLengthMismatch`] when `codeword` does not
    /// hold $n$ symbols.
    ///
    /// # Complexity
    ///
    /// $O(k)$ symbol reads.
    pub fn systematic_message(
        &self,
        codeword: &S,
        layout: SystematicLayout,
    ) -> Result<S, CodeError> {
        let plan = self.systematic_plan(layout);
        if codeword.len() != plan.length() {
            return Err(CodeError::BufferLengthMismatch {
                expected: plan.length(),
                actual: codeword.len(),
            });
        }

        let mut message = S::zeroed(plan.dimension(), plan.symbol_zero());
        for user in 0..plan.dimension() {
            let symbol = codeword
                .get(user)
                .expect("a systematic coordinate of a validated codeword");
            message.set(user, symbol)?;
        }
        Ok(message)
    }
}

/// Decides that a whole batch is one this plan encodes, before any codeword
/// is written.
///
/// # Errors
///
/// [`CodeError::BufferLengthMismatch`] when `codewords` does not have one
/// entry per message, or when a message or codeword buffer has the wrong
/// length, and [`CodeError::FieldMismatch`] for a message whose symbols carry
/// a foreign field identity. The first rejected message decides. Whether the
/// symbol type carries its field identity is decided once for the batch.
fn validate_batch<F, S>(
    plan: &SystematicPlan<'_, F>,
    messages: &[S],
    codewords: &[S],
) -> Result<(), CodeError>
where
    F: FieldIdentity,
    S: SystematicKernel<F>,
{
    crate::traits::block::validate_batch_shape(
        plan.dimension(),
        plan.length(),
        plan.symbol_zero(),
        messages,
        codewords,
    )
}

/// Encodes `messages` into `codewords` across one contiguous partition per
/// workspace, every partition running the family the seam selected for the
/// whole batch.
///
/// [`for_each_partition`] places the partitions, so the output is in input
/// order and independent of both the workspace count and the order the
/// partitions happen to run in; workspaces beyond the batch length go unused.
/// The partitions reach the rayon pool only under this crate's `parallel`
/// feature, whatever features gf2-core carries.
fn encode_partitions<F, S>(
    family: EncodeFamily,
    selectors: &EncodeSelectors,
    plan: &SystematicPlan<'_, F>,
    messages: &[S],
    workspaces: &mut [BchEncodeWorkspace<S::Word>],
    codewords: &mut [S],
) where
    F: FieldIdentity + Send + Sync,
    S: SystematicKernel<F> + Send + Sync,
    BchEncodeWorkspace<S::Word>: Send,
{
    let dispatch = if cfg!(feature = "parallel") {
        PartitionDispatch::Pool
    } else {
        PartitionDispatch::CallingThread
    };
    for_each_partition(
        dispatch,
        codewords,
        workspaces,
        |workspace, items, codewords| {
            S::encode_prevalidated_unchecked(
                family,
                plan,
                selectors,
                &messages[items],
                Some(&mut workspace.registers),
                codewords,
            );
        },
    );
}

impl<X, S, M> BlockEncoder for BchCode<X, S, M>
where
    X: FieldExtension,
    S: SystematicKernel<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    /// Encodes under the default layout, `[message | parity]` in ascending
    /// degree order.
    ///
    /// The call writes the caller's `codeword` and runs the recurrence over
    /// registers it owns for the call.
    ///
    /// # Errors
    ///
    /// Propagates the [`CodeError`] returned by
    /// [`BchCode::encode_systematic_into`].
    fn encode_into(&self, message: &S, codeword: &mut S) -> Result<(), CodeError> {
        self.encode_systematic_into(message, SystematicLayout::default(), codeword)
    }
}

/// A BCH code presented under one declared [`SystematicLayout`].
///
/// [`BchCode`] answers the canonical block-code traits in the default layout.
/// A constructor whose standard transmits another layout declares it by
/// wrapping its code in this view: [`BlockCode`], [`BlockEncoder`],
/// [`GeneratorMatrixAccess`](crate::traits::block::GeneratorMatrixAccess) and
/// [`ParityCheckMatrixAccess`](crate::traits::block::ParityCheckMatrixAccess)
/// then all answer in the declared layout, so the encoder and both matrices
/// describe one coordinate order. Derived codes such as
/// [`Shortened`](crate::transform::Shortened) compose with the view as with
/// any other block code.
///
/// Every layout carries the message on user coordinates $0$ to $k - 1$, so
/// the view is systematic in the canonical message order whatever layout it
/// declares. The matrices are the default-layout ones with rows and columns
/// permuted by the correspondence between the two layouts; see
/// [`crate::bch::matrix`].
///
/// # Examples
///
/// ```
/// use gf2_coding::bch::encode::{LayoutView, SystematicLayout};
/// use gf2_coding::bch::spec::{BchSpec, BinaryBchCode, DesignedDistance};
/// use gf2_coding::traits::block::{BlockEncoder, GeneratorMatrixAccess};
/// use gf2_core::field::extension::BinaryPrimeExt;
/// use gf2_core::gf2m::Gf2mField;
/// use gf2_core::BitVec;
///
/// let code = BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
///     extension: BinaryPrimeExt::new(Gf2mField::new(4, 0b10011))?,
///     designed_distance: DesignedDistance::try_from(5)?,
/// })?;
/// let layout = SystematicLayout::MessageParityDescending;
/// let view = LayoutView::new(code.clone(), layout);
///
/// // The trait encoder writes the declared layout ...
/// let message = BitVec::random_seeded(7, 0xAE03_BCD0);
/// let codeword = view.encode(&message)?;
/// assert_eq!(codeword, code.encode_systematic(&message, layout)?);
///
/// // ... and the generator matrix is written in the same order.
/// let generator = view.generator_matrix()?;
/// let mut basis = BitVec::zeros(7);
/// basis.set(2, true);
/// let row = view.encode(&basis)?;
/// for column in 0..15 {
///     assert_eq!(generator.get(2, column), row.get(column));
/// }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct LayoutView<X, S, M>
where
    X: FieldExtension,
    S: SymbolSequence<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    code: BchCode<X, S, M>,
    layout: SystematicLayout,
}

impl<X, S, M> std::fmt::Debug for LayoutView<X, S, M>
where
    X: FieldExtension,
    S: SymbolSequence<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LayoutView")
            .field("code", &self.code)
            .field("layout", &self.layout)
            .finish()
    }
}

impl<X, S, M> LayoutView<X, S, M>
where
    X: FieldExtension,
    S: SymbolSequence<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    /// Presents `code` under `layout`.
    pub fn new(code: BchCode<X, S, M>, layout: SystematicLayout) -> Self {
        Self { code, layout }
    }

    /// Returns the wrapped code, which answers in the default layout.
    pub fn code(&self) -> &BchCode<X, S, M> {
        &self.code
    }

    /// Returns the wrapped code, dropping the layout declaration.
    pub fn into_code(self) -> BchCode<X, S, M> {
        self.code
    }

    /// Returns the declared layout.
    pub fn layout(&self) -> SystematicLayout {
        self.layout
    }

    /// Returns the code rate k/n.
    #[must_use]
    pub fn rate(&self) -> f64 {
        self.k() as f64 / self.n() as f64
    }

    /// Returns the wrapped code's encoding descriptor under the declared
    /// layout, which maps the view's coordinates to internal coordinates.
    pub fn plan(&self) -> SystematicPlan<'_, X::Base> {
        SystematicPlan {
            generator: self.code.generator(),
            preparation: self.code.encode_preparation(),
            zero: self.code.symbol_zero_ref(),
            length: self.code.n(),
            dimension: self.code.k(),
            layout: self.layout,
            kernels: code_kernels(&self.code),
        }
    }
}

impl<X, S, M> BlockCode for LayoutView<X, S, M>
where
    X: FieldExtension,
    S: SymbolSequence<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    type Symbol = X::Base;
    type Symbols = S;

    fn symbol_zero(&self) -> Self::Symbol {
        BlockCode::symbol_zero(&self.code)
    }

    fn k(&self) -> usize {
        self.code.k()
    }

    fn n(&self) -> usize {
        self.code.n()
    }
}

impl<X, S, M> BlockEncoder for LayoutView<X, S, M>
where
    X: FieldExtension,
    S: SystematicKernel<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    /// Encodes under the declared layout.
    ///
    /// # Errors
    ///
    /// Propagates the [`CodeError`] returned by
    /// [`BchCode::encode_systematic_into`].
    fn encode_into(&self, message: &S, codeword: &mut S) -> Result<(), CodeError> {
        self.code
            .encode_systematic_into(message, self.layout, codeword)
    }
}

/// Batch encoding uses the declared layout and content-compatible prepared
/// registers. Construction prepares all available structural families and
/// installed fold overrides. Reuse follows the
/// [module's allocation contract](self#allocation). Validation costs $O(b+w)$ for $b$ messages and $w$
/// workspaces; each encode has its selected family's arithmetic cost.
impl<X, S, M> BatchEncoder for BchCode<X, S, M>
where
    X: FieldExtension,
    S: SystematicKernel<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    type EncodeWorkspace = BchEncodeWorkspace<S::Word>;
    type EncodeError = BchError;

    fn encode_workspace(&self) -> Result<Self::EncodeWorkspace, BchError> {
        Ok(self.prepare_encode_workspace(SystematicLayout::default()))
    }

    fn encode_batch_granularity(&self) -> NonZeroUsize {
        self.preferred_encode_tile(
            SystematicLayout::default(),
            gf2_core::compute::HostCaches::detect().l2,
        )
    }

    /// Encodes `messages` over `workspace` in the default layout.
    ///
    /// The call is allocation-free: it makes zero heap allocations for the whole call, input
    /// validation included, on every call from the first, once the code, the
    /// workspace and the caller's symbols exist. Building those may allocate.
    /// The [module's allocation contract](self#allocation) lists the covered
    /// symbol fields.
    fn encode_batch_into(
        &self,
        messages: &[S],
        workspace: &mut Self::EncodeWorkspace,
        codewords: &mut [S],
    ) -> Result<(), BchError> {
        self.encode_batch_in_layout(messages, SystematicLayout::default(), workspace, codewords)
    }

    #[inline(always)]
    fn encode_batch(&self, messages: &[S]) -> Result<Vec<S>, BchError> {
        self.encode_owned_in_layout(messages, SystematicLayout::default())
    }

    fn encode_batch_parallel_into(
        &self,
        messages: &[S],
        workspaces: &mut [Self::EncodeWorkspace],
        codewords: &mut [S],
    ) -> Result<(), BchError>
    where
        Self: Sync,
        Self::Symbol: Send + Sync,
        Self::Symbols: Send + Sync,
        Self::EncodeWorkspace: Send,
        Self::EncodeError: Send,
    {
        self.encode_parallel_in_layout(messages, SystematicLayout::default(), workspaces, codewords)
    }
}

/// Batch encoding uses the declared layout and content-compatible prepared
/// registers. Construction prepares all available structural families and
/// installed fold overrides. Reuse follows the
/// [module's allocation contract](self#allocation). Validation costs $O(b+w)$ for $b$ messages and $w$
/// workspaces; each encode has its selected family's arithmetic cost.
impl<X, S, M> BatchEncoder for LayoutView<X, S, M>
where
    X: FieldExtension,
    S: SystematicKernel<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    type EncodeWorkspace = BchEncodeWorkspace<S::Word>;
    type EncodeError = BchError;

    fn encode_workspace(&self) -> Result<Self::EncodeWorkspace, BchError> {
        Ok(self.code.prepare_encode_workspace(self.layout))
    }

    fn encode_batch_granularity(&self) -> NonZeroUsize {
        self.code
            .preferred_encode_tile(self.layout, gf2_core::compute::HostCaches::detect().l2)
    }

    /// Encodes `messages` over `workspace` in the declared layout.
    ///
    /// The call is allocation-free: it makes zero heap allocations for the whole call, input
    /// validation included, on every call from the first, once the code, the
    /// workspace and the caller's symbols exist. Building those may allocate.
    /// The [module's allocation contract](self#allocation) lists the covered
    /// symbol fields.
    fn encode_batch_into(
        &self,
        messages: &[S],
        workspace: &mut Self::EncodeWorkspace,
        codewords: &mut [S],
    ) -> Result<(), BchError> {
        self.code
            .encode_batch_in_layout(messages, self.layout, workspace, codewords)
    }

    #[inline(always)]
    fn encode_batch(&self, messages: &[S]) -> Result<Vec<S>, BchError> {
        self.code.encode_owned_in_layout(messages, self.layout)
    }

    fn encode_batch_parallel_into(
        &self,
        messages: &[S],
        workspaces: &mut [Self::EncodeWorkspace],
        codewords: &mut [S],
    ) -> Result<(), BchError>
    where
        Self: Sync,
        Self::Symbol: Send + Sync,
        Self::Symbols: Send + Sync,
        Self::EncodeWorkspace: Send,
        Self::EncodeError: Send,
    {
        self.code
            .encode_parallel_in_layout(messages, self.layout, workspaces, codewords)
    }
}

impl<X, S, M> LayoutView<X, S, M>
where
    X: FieldExtension,
    S: SystematicKernel<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    /// Reports whether `family` is available in the declared layout.
    pub fn encode_family_available(&self, family: EncodeFamily) -> bool {
        S::family_available(family, &self.plan())
    }

    /// Reports the selected family for `batch_len` in the declared layout.
    pub fn selected_encode_family(&self, batch_len: usize) -> EncodeFamily {
        select_family::<X::Base, S>(&self.plan(), batch_len).0
    }
}

fn batch_tile_cap(cache_bytes: usize, staging_bytes: usize, group: NonZeroUsize) -> usize {
    group.get().max((cache_bytes / 2) / staging_bytes.max(1))
}

pub(crate) fn preferred_batch_tile(
    cache_bytes: usize,
    staging_bytes: usize,
    group: NonZeroUsize,
    available: bool,
    threshold: usize,
) -> NonZeroUsize {
    let cap = batch_tile_cap(cache_bytes, staging_bytes, group);
    let tile = if available && threshold != usize::MAX && threshold <= cap {
        group.get().max(threshold)
    } else {
        group.get()
    };
    NonZeroUsize::new(tile).expect("tile holds at least one structural group")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bch::dvb_t2::{dvb_t2_bch_code, FrameSize};
    use crate::bch::spec::{BchSpec, BinaryBchCode, DenseBchCode, DesignedDistance, RootExponent};
    use crate::test_support::force_scalar_encode_kernels;
    use crate::traits::block::conformance;
    use crate::CodeRate;
    use gf2_core::field::extension::BinaryPrimeExt;
    use gf2_core::field::modulus_select::select_modulus;
    use gf2_core::field::ConstField;
    use gf2_core::gf2m::Gf2mField;
    use gf2_core::gfp::Fp;
    use gf2_core::gfpn::{QuotientElement, QuotientField};
    use proptest::prelude::*;

    #[test]
    fn batch_contract_in_declared_bch_layouts() {
        let code = binary_narrow_sense(4, 0b10011, 3);
        let other = binary_narrow_sense(4, 0b10011, 5);
        conformance::batch_encoder_contract(
            &code,
            |i| BitVec::random_seeded(code.k(), i as u64),
            |m| code.encode(m).unwrap(),
            other.encode_workspace().unwrap(),
            None,
        );
        for layout in [
            SystematicLayout::MessageParityAscending,
            SystematicLayout::MessageParityDescending,
        ] {
            let view = LayoutView::new(code.clone(), layout);
            conformance::batch_encoder_contract(
                &view,
                |i| BitVec::random_seeded(code.k(), i as u64),
                |m| view.encode(m).unwrap(),
                other.encode_workspace().unwrap(),
                None,
            );
        }
    }

    #[test]
    fn plan_kernel_choice_is_identity_independent_of_reported_name() {
        if bch_encode::detect().is_none() {
            return;
        }

        let code = binary_narrow_sense(4, 0b10011, 3);
        let mut detected_plan = code.systematic_plan(SystematicLayout::MessageParityAscending);
        let forced_code = force_scalar_encode_kernels(code.clone(), true);
        let forced_plan = forced_code.systematic_plan(SystematicLayout::MessageParityAscending);

        assert!(encode_kernels_accelerated(&detected_plan));
        assert!(!encode_kernels_accelerated(&forced_plan));

        let renamed = PlanKernels {
            fns: BchEncodeFns {
                name: forced_plan.kernels.fns.name,
                ..detected_plan.kernels.fns
            },
            ..*detected_plan.kernels
        };
        detected_plan.kernels = &renamed;
        assert_eq!(detected_plan.kernels.fns.name, forced_plan.kernels.fns.name);
        assert_ne!(detected_plan, forced_plan);
        assert!(encode_kernels_accelerated(&detected_plan));
        assert!(!encode_kernels_accelerated(&forced_plan));
    }

    #[test]
    fn batch_contract_over_gf5() {
        let code = gf5_code(5);
        let other = gf5_code(3);
        let alphabet: Vec<_> = (0..5).map(Fp::<5>::new).collect();
        conformance::batch_encoder_contract(
            &code,
            |i| seeded_symbols(&alphabet, code.k(), i as u64),
            |m| code.encode(m).unwrap(),
            other.encode_workspace().unwrap(),
            None,
        );
    }

    #[test]
    fn batch_contract_on_short_frame_dvb_t2() {
        let code = dvb_t2_bch_code(FrameSize::Short, CodeRate::Rate1_2).unwrap();
        let other = dvb_t2_bch_code(FrameSize::Normal, CodeRate::Rate1_2).unwrap();
        conformance::batch_encoder_contract(
            &code,
            |i| BitVec::random_seeded(code.k(), i as u64),
            |m| code.encode(m).unwrap(),
            other.encode_workspace().unwrap(),
            None,
        );
    }

    #[test]
    fn single_frame_batch_on_normal_frame_dvb_t2() {
        let code = dvb_t2_bch_code(FrameSize::Normal, CodeRate::Rate1_2).unwrap();
        let messages: Vec<_> = (0..3).map(|i| BitVec::random_seeded(code.k(), i)).collect();
        conformance::single_frame_batch_contract(&code, &messages);
    }

    #[test]
    fn cache_tile_cap_honours_open_thresholds_only_within_the_cap() {
        let group = NonZeroUsize::new(BITSLICE_LANES).unwrap();
        let bytes = 128;
        let cache = 2 * bytes * (BITSLICE_LANES + 7);
        let cap = batch_tile_cap(cache, bytes, group);
        assert_eq!(cap, BITSLICE_LANES + 7);
        assert_eq!(
            preferred_batch_tile(cache, bytes, group, true, usize::MAX).get(),
            group.get()
        );
        assert_eq!(
            preferred_batch_tile(cache, bytes, group, true, cap).get(),
            cap
        );
        assert_eq!(
            preferred_batch_tile(cache, bytes, group, true, cap + 1).get(),
            group.get()
        );
        assert_eq!(
            preferred_batch_tile(cache, bytes, group, false, cap).get(),
            group.get()
        );
        assert_eq!(batch_tile_cap(0, 0, group), group.get());
    }

    /// The binary parameter points the construction suite pins, as
    /// `(m, primitive polynomial, n, k, t)`.
    const BINARY_POINTS: &[(usize, u64, usize, usize, usize)] = &[
        (3, 0b1011, 7, 4, 1),
        (4, 0b10011, 15, 11, 1),
        (4, 0b10011, 15, 7, 2),
        (5, 0b100101, 31, 26, 1),
        (6, 0b1000011, 63, 57, 1),
        (7, 0b10000011, 127, 64, 10),
    ];

    /// [`fold_accumulators_for`] under `plan`'s kernel bundle.
    fn plan_accumulators(plan: &SystematicPlan<'_, Fp<2>>, requested: Option<usize>) -> usize {
        let in_flight = encode_kernels(plan).fold_in_flight;
        fold_accumulators_for(plan.redundancy(), plan.dimension(), requested, in_flight)
    }

    /// [`fold_chunk_accumulators`] under `plan`'s kernel bundle.
    fn plan_chunk(plan: &SystematicPlan<'_, Fp<2>>) -> Option<NonZeroUsize> {
        fold_chunk_accumulators(plan.redundancy(), encode_kernels(plan).fold_in_flight)
    }

    fn binary_narrow_sense(m: usize, modulus: u64, designed_distance: u64) -> BinaryBchCode {
        let extension =
            BinaryPrimeExt::new(Gf2mField::new(m, modulus)).expect("a primitive modulus");
        BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension,
            designed_distance: DesignedDistance::try_from(designed_distance)
                .expect("a positive designed distance"),
        })
        .expect("a valid primitive narrow-sense spec")
    }

    fn dense_binary_narrow_sense(
        m: usize,
        modulus: u64,
        designed_distance: u64,
    ) -> DenseBchCode<BinaryPrimeExt> {
        let extension =
            BinaryPrimeExt::new(Gf2mField::new(m, modulus)).expect("a primitive modulus");
        DenseBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension,
            designed_distance: DesignedDistance::try_from(designed_distance)
                .expect("a positive designed distance"),
        })
        .expect("a valid primitive narrow-sense spec")
    }

    /// A binary primitive code whose consecutive roots start at `first_root`,
    /// the flavor that reaches redundancies the narrow-sense one skips.
    fn binary_first_root(
        m: usize,
        modulus: u64,
        first_root: u64,
        designed_distance: u64,
    ) -> BinaryBchCode {
        let extension =
            BinaryPrimeExt::new(Gf2mField::new(m, modulus)).expect("a primitive modulus");
        BinaryBchCode::construct(BchSpec::PrimitiveFirstRoot {
            extension,
            first_root: RootExponent::from(first_root),
            designed_distance: DesignedDistance::try_from(designed_distance)
                .expect("a positive designed distance"),
        })
        .expect("a valid primitive first-root spec")
    }

    /// GF(25) = GF(5)[x] / (x^2 + x + 1), splitting the length-24 GF(5) code.
    fn gf5_code(designed_distance: u64) -> DenseBchCode<QuotientField<Fp<5>>> {
        let modulus = FieldPoly::new(vec![Fp::<5>::new(1), Fp::new(1), Fp::new(1)]);
        let extension =
            QuotientField::new(Fp::<5>::zero(), modulus).expect("an irreducible modulus");
        DenseBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension,
            designed_distance: DesignedDistance::try_from(designed_distance).expect("positive"),
        })
        .expect("a valid GF(5) primitive spec")
    }

    /// GF(9) = GF(3)[x] / (selected modulus), the base field of the
    /// quotient-base code.
    fn gf9() -> QuotientField<Fp<3>> {
        let modulus = select_modulus(&Fp::<3>::zero(), 2).expect("a GF(9) modulus");
        QuotientField::new(Fp::<3>::zero(), modulus).expect("GF(9)")
    }

    /// GF(81) presented as a degree-two extension of GF(9), splitting the
    /// length-80 code over GF(9).
    fn gf9_base_code(
        designed_distance: u64,
    ) -> DenseBchCode<QuotientField<QuotientElement<Fp<3>>>> {
        let gf9_zero = gf9().ext_zero();
        let modulus = select_modulus(&gf9_zero, 2).expect("a relative GF(81) modulus");
        let extension = QuotientField::new(gf9_zero, modulus).expect("GF(81) over GF(9)");
        DenseBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension,
            designed_distance: DesignedDistance::try_from(designed_distance).expect("positive"),
        })
        .expect("a valid GF(9) primitive spec")
    }

    fn seeded_bits(len: usize, seed: u64) -> BitVec {
        BitVec::random_seeded(len, seed)
    }

    fn seeded_symbols<F: FiniteField>(alphabet: &[F], len: usize, seed: u64) -> FieldVec<F> {
        let mut state = seed | 1;
        let mut message = FieldVec::with_capacity(len);
        for _ in 0..len {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            message.push(alphabet[(state >> 33) as usize % alphabet.len()].clone());
        }
        message
    }

    fn internal_polynomial<X, S, M>(
        code: &BchCode<X, S, M>,
        codeword: &S,
        layout: SystematicLayout,
    ) -> FieldPoly<X::Base>
    where
        X: FieldExtension,
        S: SystematicKernel<X::Base>,
        M: SymbolMatrix<X::Base>,
    {
        let plan = code.systematic_plan(layout);
        let mut coefficients = vec![BlockCode::symbol_zero(code); code.n()];
        for user in 0..code.n() {
            let internal = plan.internal_coordinate(user).expect("a user coordinate");
            coefficients[internal] = codeword.get(user).expect("a codeword coordinate");
        }
        FieldPoly::new(coefficients)
    }

    fn assert_encodes_a_codeword<X, S, M>(
        code: &BchCode<X, S, M>,
        message: &S,
        layout: SystematicLayout,
    ) where
        X: FieldExtension,
        S: SystematicKernel<X::Base>,
        M: SymbolMatrix<X::Base>,
    {
        let codeword = code
            .encode_systematic(message, layout)
            .expect("a k-symbol message encodes");
        assert_eq!(codeword.len(), code.n(), "a codeword has n coordinates");

        let polynomial = internal_polynomial(code, &codeword, layout);
        let (_, remainder) = polynomial.div_rem(code.generator());
        assert!(remainder.is_zero(), "g must divide the codeword polynomial");

        let recovered = code
            .systematic_message(&codeword, layout)
            .expect("a codeword carries its message");
        assert_eq!(&recovered, message, "the message survives encoding");
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(16))]

        #[test]
        fn prop_binary_encoding_produces_codewords(
            point in 0usize..BINARY_POINTS.len(),
            seed: u64,
        ) {
            let (m, modulus, _, _, t) = BINARY_POINTS[point];
            let code = binary_narrow_sense(m, modulus, 2 * t as u64 + 1);
            let message = seeded_bits(code.k(), seed);
            for &layout in LAYOUTS {
                assert_encodes_a_codeword(&code, &message, layout);
            }
        }

        #[test]
        fn prop_prime_base_encoding_produces_codewords(
            designed_distance in 1u64..=6,
            seed: u64,
        ) {
            let code = gf5_code(designed_distance);
            let alphabet: Vec<Fp<5>> = (0..5).map(Fp::<5>::new).collect();
            let message = seeded_symbols(&alphabet, code.k(), seed);
            for &layout in LAYOUTS {
                assert_encodes_a_codeword(&code, &message, layout);
            }
        }

        #[test]
        fn prop_extension_base_encoding_produces_codewords(seed: u64) {
            let code = gf9_base_code(4);
            let alphabet = gf9().elements().expect("GF(9) is enumerable");
            let message = seeded_symbols(&alphabet, code.k(), seed);
            for &layout in LAYOUTS {
                assert_encodes_a_codeword(&code, &message, layout);
            }
        }
    }

    #[test]
    fn the_descending_layout_puts_the_highest_degree_first() {
        for &(m, modulus, n, k, t) in BINARY_POINTS {
            let code = binary_narrow_sense(m, modulus, 2 * t as u64 + 1);
            assert_eq!((code.n(), code.k()), (n, k));

            for seed in 0..4u64 {
                let message = seeded_bits(k, seed | 1);
                let codeword = code
                    .encode_systematic(&message, SystematicLayout::MessageParityDescending)
                    .expect("a k-bit message encodes");
                // Bit u carries the coefficient of x^{n-1-u}: the message
                // fills the top k degrees and the generator divides the word.
                let polynomial = FieldPoly::new(
                    (0..n)
                        .map(|degree| Fp::<2>::new(u64::from(codeword.get(n - 1 - degree))))
                        .collect(),
                );
                let (_, remainder) = polynomial.div_rem(code.generator());
                assert!(remainder.is_zero(), "BCH({n}, {k}, {t}) seed {seed}");
                for position in 0..k {
                    assert_eq!(
                        codeword.get(position),
                        message.get(position),
                        "BCH({n}, {k}, {t}) seed {seed} message bit {position}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_packed_path_agrees_with_the_field_generic_reference() {
        for &(m, modulus, _, _, t) in BINARY_POINTS {
            let designed_distance = 2 * t as u64 + 1;
            let packed = binary_narrow_sense(m, modulus, designed_distance);
            let reference = dense_binary_narrow_sense(m, modulus, designed_distance);
            assert_eq!((reference.n(), reference.k()), (packed.n(), packed.k()));

            let bits = seeded_bits(packed.k(), 29);
            let mut symbols = FieldVec::zeros_from(packed.k(), &Fp::<2>::new(0));
            for coordinate in 0..packed.k() {
                symbols.set(coordinate, Fp::<2>::new(u64::from(bits.get(coordinate))));
            }

            for &layout in LAYOUTS {
                let packed_codeword = packed
                    .encode_systematic(&bits, layout)
                    .expect("a k-bit message encodes");
                let reference_codeword = reference
                    .encode_systematic(&symbols, layout)
                    .expect("a k-symbol message encodes");
                for coordinate in 0..packed.n() {
                    assert_eq!(
                        Fp::<2>::new(u64::from(packed_codeword.get(coordinate))),
                        *reference_codeword.get(coordinate),
                        "the packed path must reproduce the reference at {coordinate}"
                    );
                }
            }
        }
    }

    /// Binary codes whose redundancies 0, 1, 63, 64, and 65 leave the packed
    /// register empty, one bit, one word short, exactly one word, and one bit
    /// into a second word.
    fn word_boundary_codes() -> [(BinaryBchCode, usize); 5] {
        let codes = [
            binary_narrow_sense(4, 0b10011, 1),
            binary_first_root(4, 0b10011, 0, 2),
            binary_narrow_sense(7, 0b10000011, 21),
            BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
                extension: BinaryPrimeExt::new(Gf2mField::gf256()).expect("a primitive modulus"),
                designed_distance: DesignedDistance::try_from(17).expect("positive"),
            })
            .expect("a valid GF(2^8) narrow-sense spec"),
            BinaryBchCode::construct(BchSpec::PrimitiveFirstRoot {
                extension: BinaryPrimeExt::new(Gf2mField::gf256()).expect("a primitive modulus"),
                first_root: RootExponent::from(0),
                designed_distance: DesignedDistance::try_from(18).expect("positive"),
            })
            .expect("a valid GF(2^8) first-root spec"),
        ];
        let cases = codes.map(|code| {
            let redundancy = BlockCode::redundancy(&code);
            (code, redundancy)
        });
        assert_eq!(
            cases.each_ref().map(|(_, redundancy)| *redundancy),
            [0, 1, 63, 64, 65],
            "each boundary case must exercise the redundancy it names"
        );
        cases
    }

    #[test]
    fn the_packed_path_holds_at_the_word_boundaries() {
        for (code, redundancy) in &word_boundary_codes() {
            let message = seeded_bits(code.k(), *redundancy as u64 + 1);
            for &layout in LAYOUTS {
                assert_encodes_a_codeword(code, &message, layout);
            }
        }
    }

    /// The coefficients below `redundancy` of `coefficients mod generator`.
    fn remainder_coefficients<F: FiniteField>(
        coefficients: Vec<F>,
        generator: &FieldPoly<F>,
        redundancy: usize,
        zero: &F,
    ) -> Vec<F> {
        let (_, remainder) = FieldPoly::new(coefficients).div_rem(generator);
        (0..redundancy)
            .map(|degree| remainder.coeff_or_zero(degree, zero))
            .collect()
    }

    /// The message coefficients in degree order, `m_d` at index `d`.
    fn message_by_degree<F: FiniteField>(plan: &SystematicPlan<'_, F>, user: &[F]) -> Vec<F> {
        (0..plan.dimension())
            .map(|degree| user[plan.message_at(degree)].clone())
            .collect()
    }

    /// A message whose recurrence ends in the state the full message's
    /// recurrence holds after `t` iterations.
    ///
    /// The loop runs from degree $k-1$ down, so the message $m$ shifted down
    /// by $k-t$ first feeds $k-t$ zero symbols, which keep the cleared
    /// register clear, and then exactly the symbols $m_{k-1}, \ldots, m_{k-t}$.
    fn prefix_message<F: FiniteField>(
        plan: &SystematicPlan<'_, F>,
        degrees: &[F],
        t: usize,
    ) -> Vec<F> {
        let k = plan.dimension();
        let mut user = vec![plan.symbol_zero().clone(); k];
        for degree in 0..t {
            user[plan.message_at(degree)] = degrees[degree + k - t].clone();
        }
        user
    }

    /// The state $s_{k-t} = x^r \sum_{i<t} m_{k-t+i} x^i \bmod g$.
    fn prefix_remainder<F: FiniteField>(
        plan: &SystematicPlan<'_, F>,
        degrees: &[F],
        t: usize,
    ) -> Vec<F> {
        let (k, redundancy, zero) = (plan.dimension(), plan.redundancy(), plan.symbol_zero());
        let mut coefficients = vec![zero.clone(); redundancy + t];
        coefficients[redundancy..].clone_from_slice(&degrees[k - t..]);
        remainder_coefficients(coefficients, plan.generator, redundancy, zero)
    }

    /// The coefficients of $(x s + x^r a) \bmod g$ for a state $s$ of degree
    /// below $r$.
    fn reduced_step<F: FiniteField>(
        plan: &SystematicPlan<'_, F>,
        state: &[F],
        symbol: &F,
    ) -> Vec<F> {
        let (redundancy, zero) = (plan.redundancy(), plan.symbol_zero());
        let mut coefficients = vec![zero.clone(); redundancy + 1];
        coefficients[1..].clone_from_slice(state);
        coefficients[redundancy] = coefficients[redundancy].clone() + symbol;
        remainder_coefficients(coefficients, plan.generator, redundancy, zero)
    }

    /// Decides the step and loop invariant of the field-generic recurrence:
    /// after every iteration `t` the production register holds $s_{k-t}$,
    /// and each iteration takes the closed-form update
    /// $R'_0 = -f g_0$, $R'_i = R_{i-1} - f g_i$ with $f = R_{r-1} + a$,
    /// which is the reduction of $x R + x^r a$.
    fn assert_field_register_follows_the_recurrence<F: FieldIdentity>(
        plan: &SystematicPlan<'_, F>,
        message: &FieldVec<F>,
    ) {
        let (k, redundancy, zero) = (plan.dimension(), plan.redundancy(), plan.symbol_zero());
        assert!(redundancy > 0, "the fixture must run the recurrence");
        let degrees = message_by_degree(plan, message.as_slice());
        let observe = |t: usize| {
            let mut prefix = FieldVec::with_capacity(k);
            for symbol in prefix_message(plan, &degrees, t) {
                prefix.push(symbol);
            }
            let mut registers = <FieldVec<F> as SystematicKernel<F>>::registers(plan);
            let mut codeword = <FieldVec<F> as SymbolSequence<F>>::zeroed(plan.length(), zero);
            <FieldVec<F> as SystematicKernel<F>>::encode_systematic_with(
                plan,
                &prefix,
                &mut registers,
                &mut codeword,
            )
            .expect("a k-symbol prefix encodes");
            registers.register
        };

        let mut previous = observe(0);
        assert!(
            previous.iter().all(|c| c.is_zero()),
            "the loop starts cleared"
        );
        for t in 1..=k {
            let register = observe(t);
            assert_eq!(
                register,
                prefix_remainder(plan, &degrees, t),
                "s_(k-t) at t = {t}"
            );

            let symbol = &degrees[k - t];
            let feedback = previous[redundancy - 1].clone() + symbol;
            let mut closed = vec![-(feedback.clone() * plan.low_coefficient(0))];
            for index in 1..redundancy {
                closed.push(
                    previous[index - 1].clone() - feedback.clone() * plan.low_coefficient(index),
                );
            }
            assert_eq!(register, closed, "the closed-form step at t = {t}");
            assert_eq!(
                register,
                reduced_step(plan, &previous, symbol),
                "x s + x^r a mod g at t = {t}"
            );
            previous = register;
        }
    }

    #[test]
    fn the_field_register_holds_each_prefix_remainder_over_each_base_field() {
        let binary: Vec<Fp<2>> = (0..2).map(Fp::<2>::new).collect();
        for code in [
            dense_binary_narrow_sense(4, 0b10011, 5),
            dense_binary_narrow_sense(7, 0b10000011, 21),
        ] {
            for &layout in LAYOUTS {
                let message = seeded_symbols(&binary, code.k(), code.n() as u64);
                assert_field_register_follows_the_recurrence(
                    &code.systematic_plan(layout),
                    &message,
                );
            }
        }

        let code = gf5_code(5);
        let alphabet: Vec<Fp<5>> = (0..5).map(Fp::<5>::new).collect();
        for &layout in LAYOUTS {
            let message = seeded_symbols(&alphabet, code.k(), 5);
            assert_field_register_follows_the_recurrence(&code.systematic_plan(layout), &message);
        }

        let code = gf9_base_code(4);
        let alphabet = gf9().elements().expect("GF(9) is enumerable");
        for &layout in LAYOUTS {
            let message = seeded_symbols(&alphabet, code.k(), 9);
            assert_field_register_follows_the_recurrence(&code.systematic_plan(layout), &message);
        }
    }

    fn packed_bit(register: &[u64], i: usize) -> bool {
        (register[i / 64] >> (i % 64)) & 1 == 1
    }

    #[test]
    fn the_packed_step_is_the_closed_form_update_at_the_word_boundaries() {
        for redundancy in 1..=130usize {
            let mask = packed_tail_mask(redundancy);
            for bit in 0..64 {
                let kept = redundancy % 64 == 0 || bit < redundancy % 64;
                assert_eq!(
                    mask >> bit & 1 == 1,
                    kept,
                    "tail mask bit {bit} at r = {redundancy}"
                );
            }
        }

        for (code, redundancy) in &word_boundary_codes() {
            let redundancy = *redundancy;
            if redundancy == 0 {
                continue;
            }
            let plan = code.systematic_plan(SystematicLayout::default());
            let registers = <BitVec as SystematicKernel<Fp<2>>>::registers(&plan);
            let words = redundancy.div_ceil(64);
            for seed in 0..8u64 {
                for symbol in [false, true] {
                    let before = BitVec::random_seeded(redundancy, seed).words().to_vec();
                    let mut after = before.clone();
                    packed_step(
                        &mut after,
                        &registers.low,
                        redundancy - 1,
                        packed_tail_mask(redundancy),
                        symbol,
                    );

                    let feedback = packed_bit(&before, redundancy - 1) != symbol;
                    for i in 0..64 * words {
                        let expected = i < redundancy
                            && ((i > 0 && packed_bit(&before, i - 1))
                                != (feedback && plan.low_coefficient(i).is_one()));
                        assert_eq!(
                            packed_bit(&after, i),
                            expected,
                            "bit {i} at r = {redundancy}, seed {seed}"
                        );
                    }

                    let state: Vec<Fp<2>> = (0..redundancy)
                        .map(|i| Fp::<2>::new(u64::from(packed_bit(&before, i))))
                        .collect();
                    let reduced = reduced_step(&plan, &state, &Fp::<2>::new(u64::from(symbol)));
                    for (i, coefficient) in reduced.iter().enumerate() {
                        assert_eq!(
                            packed_bit(&after, i),
                            coefficient.is_one(),
                            "x s + x^r a mod g bit {i}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_packed_register_holds_each_prefix_remainder_at_the_word_boundaries() {
        for (code, redundancy) in &word_boundary_codes() {
            let redundancy = *redundancy;
            for &layout in LAYOUTS {
                let plan = code.systematic_plan(layout);
                let message = seeded_bits(code.k(), redundancy as u64 + 3);
                let user: Vec<Fp<2>> = (0..code.k())
                    .map(|i| Fp::<2>::new(u64::from(message.get(i))))
                    .collect();
                let degrees = message_by_degree(&plan, &user);
                for t in 0..=code.k() {
                    let mut prefix = BitVec::zeros(code.k());
                    for (i, symbol) in prefix_message(&plan, &degrees, t).iter().enumerate() {
                        prefix.set(i, symbol.is_one());
                    }
                    let mut registers = <BitVec as SystematicKernel<Fp<2>>>::registers(&plan);
                    let mut codeword = BitVec::zeros(code.n());
                    <BitVec as SystematicKernel<Fp<2>>>::encode_systematic_with(
                        &plan,
                        &prefix,
                        &mut registers,
                        &mut codeword,
                    )
                    .expect("a k-bit prefix encodes");

                    let register = &registers.register;
                    assert_eq!(register.len(), redundancy.div_ceil(64));
                    let expected = prefix_remainder(&plan, &degrees, t);
                    for i in 0..64 * register.len() {
                        let bit = expected.get(i).is_some_and(|c| c.is_one());
                        assert_eq!(
                            packed_bit(register, i),
                            bit,
                            "bit {i} at t = {t}, r = {redundancy}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_layout_mapping_is_a_bijection_placing_the_message_first() {
        let code = binary_narrow_sense(4, 0b10011, 5);
        for &layout in LAYOUTS {
            let plan = code.systematic_plan(layout);
            let mut seen = vec![false; code.n()];
            for user in 0..code.n() {
                let internal = plan.internal_coordinate(user).expect("a user coordinate");
                assert!(!seen[internal], "the layout maps two users onto {internal}");
                seen[internal] = true;
                assert_eq!(plan.user_coordinate(internal), Ok(user), "inverse mapping");
                assert_eq!(
                    internal >= plan.redundancy(),
                    user < plan.dimension(),
                    "the systematic coordinates are the first k"
                );
            }
        }
    }

    #[test]
    fn out_of_range_coordinates_are_typed_errors() {
        let code = binary_narrow_sense(4, 0b10011, 5);
        let plan = code.systematic_plan(SystematicLayout::default());
        let expected = Err(CodeError::CoordinateOutOfRange {
            coordinate: 15,
            length: 15,
        });
        assert_eq!(plan.internal_coordinate(15), expected);
        assert_eq!(plan.user_coordinate(15), expected);
    }

    #[test]
    fn the_layout_materializes_as_a_coordinate_map() {
        let code = binary_narrow_sense(4, 0b10011, 5);
        for &layout in LAYOUTS {
            let plan = code.systematic_plan(layout);
            let map = plan.to_coordinate_map().expect("a bijection");
            assert_eq!(map.mother_len(), code.n());
            assert_eq!(map.derived_len(), code.n());
            for user in 0..code.n() {
                assert_eq!(
                    map.mother_position(user),
                    plan.internal_coordinate(user),
                    "the materialized map must agree with the arithmetic one"
                );
            }
        }
    }

    #[test]
    fn the_declared_layouts_present_one_internal_codeword() {
        let code = binary_narrow_sense(4, 0b10011, 5);
        let ascending = code.systematic_plan(SystematicLayout::MessageParityAscending);
        let descending = code.systematic_plan(SystematicLayout::MessageParityDescending);

        let message = seeded_bits(code.k(), 0xAE03_BCD0);
        let default_codeword = code
            .encode_systematic(&message, SystematicLayout::MessageParityAscending)
            .expect("a k-bit message encodes");

        // Reading the same internal codeword under the other layout permutes
        // the user coordinates by the composed map; the message block is what
        // the alternative layout must be given to reach that codeword.
        let composed = |user: usize| {
            ascending
                .user_coordinate(descending.internal_coordinate(user).expect("a coordinate"))
                .expect("a coordinate")
        };
        let mut alternative_message = BitVec::zeros(code.k());
        for user in 0..code.k() {
            alternative_message.set(user, default_codeword.get(composed(user)));
        }
        let alternative_codeword = code
            .encode_systematic(
                &alternative_message,
                SystematicLayout::MessageParityDescending,
            )
            .expect("a k-bit message encodes");

        for user in 0..code.n() {
            assert_eq!(
                alternative_codeword.get(user),
                default_codeword.get(composed(user)),
                "the two layouts must present one codeword through the composed map"
            );
        }
    }

    #[test]
    fn every_declared_layout_round_trips_over_each_base_field() {
        let binary = binary_narrow_sense(5, 0b100101, 7);
        let prime = gf5_code(5);
        for &layout in LAYOUTS {
            let message = seeded_bits(binary.k(), 7);
            let codeword = binary
                .encode_systematic(&message, layout)
                .expect("a k-bit message encodes");
            assert_eq!(binary.systematic_message(&codeword, layout), Ok(message));

            let alphabet: Vec<Fp<5>> = (0..5).map(Fp::<5>::new).collect();
            let message = seeded_symbols(&alphabet, prime.k(), 11);
            let codeword = prime
                .encode_systematic(&message, layout)
                .expect("a k-symbol message encodes");
            assert_eq!(prime.systematic_message(&codeword, layout), Ok(message));
        }
    }

    #[test]
    fn the_full_space_code_encodes_the_identity_under_the_default_layout() {
        let code = binary_narrow_sense(4, 0b10011, 1);
        assert_eq!((code.n(), code.k()), (15, 15));

        let message = seeded_bits(15, 3);
        let codeword = BlockEncoder::encode(&code, &message).expect("a 15-bit message encodes");
        assert_eq!(codeword, message, "k = n encodes the message unchanged");

        let prime = gf5_code(1);
        assert_eq!(prime.n(), prime.k());
        let alphabet: Vec<Fp<5>> = (0..5).map(Fp::<5>::new).collect();
        let message = seeded_symbols(&alphabet, prime.k(), 5);
        assert_eq!(BlockEncoder::encode(&prime, &message), Ok(message));
    }

    #[test]
    fn the_zero_dimensional_code_rejects_a_nonempty_message() {
        let code = binary_narrow_sense(4, 0b10011, 16);
        assert_eq!((code.n(), code.k()), (15, 0));

        let error = BlockEncoder::encode(&code, &BitVec::zeros(1))
            .expect_err("a zero-dimensional code has no one-symbol message");
        assert_eq!(
            error,
            CodeError::BufferLengthMismatch {
                expected: 0,
                actual: 1,
            }
        );

        let codeword = BlockEncoder::encode(&code, &BitVec::zeros(0))
            .expect("the empty message is the code's only message");
        assert_eq!(codeword, BitVec::zeros(15), "the only codeword is zero");
    }

    #[test]
    fn wrong_buffer_lengths_are_typed_errors() {
        let code = binary_narrow_sense(4, 0b10011, 5);
        let message = BitVec::zeros(code.k());

        assert_eq!(
            BlockEncoder::encode(&code, &BitVec::zeros(code.k() + 1)),
            Err(CodeError::BufferLengthMismatch {
                expected: 7,
                actual: 8,
            })
        );

        let mut codeword = BitVec::zeros(code.n() + 1);
        assert_eq!(
            BlockEncoder::encode_into(&code, &message, &mut codeword),
            Err(CodeError::BufferLengthMismatch {
                expected: 15,
                actual: 16,
            })
        );

        assert_eq!(
            code.systematic_message(&BitVec::zeros(code.n() - 1), SystematicLayout::default()),
            Err(CodeError::BufferLengthMismatch {
                expected: 15,
                actual: 14,
            })
        );
    }

    #[test]
    fn a_message_from_another_presentation_is_rejected() {
        let code = gf9_base_code(4);
        // A second GF(9), presented by another irreducible modulus: the same
        // field size under a different identity.
        let other_modulus = FieldPoly::new(vec![Fp::<3>::new(2), Fp::new(1), Fp::new(1)]);
        let other =
            QuotientField::new(Fp::<3>::zero(), other_modulus).expect("x^2 + x + 2 over GF(3)");
        let foreign = other.ext_zero();
        assert_ne!(
            BlockCode::symbol_zero(&code).field_id(),
            foreign.field_id(),
            "the two presentations must be distinguishable for the check to mean anything"
        );

        let mut message = FieldVec::zeros_from(code.k(), &BlockCode::symbol_zero(&code));
        message.set(0, foreign.clone());

        let error = BlockEncoder::encode(&code, &message)
            .expect_err("a symbol from another presentation is not a code symbol");
        assert_eq!(
            error,
            CodeError::FieldMismatch {
                expected: BlockCode::symbol_zero(&code).field_id(),
                found: foreign.field_id(),
            }
        );
    }

    #[test]
    fn a_dirty_codeword_buffer_is_overwritten() {
        let code = binary_narrow_sense(4, 0b10011, 5);
        let message = seeded_bits(code.k(), 13);
        let expected = BlockEncoder::encode(&code, &message).expect("a k-bit message encodes");

        let mut buffer = BitVec::ones(code.n());
        BlockEncoder::encode_into(&code, &message, &mut buffer).expect("a sized buffer accepts");
        assert_eq!(buffer, expected, "a dirty buffer is overwritten, not mixed");

        let prime = gf5_code(5);
        let alphabet: Vec<Fp<5>> = (0..5).map(Fp::<5>::new).collect();
        let message = seeded_symbols(&alphabet, prime.k(), 17);
        let expected = BlockEncoder::encode(&prime, &message).expect("a k-symbol message encodes");
        let mut buffer = FieldVec::zeros_from(prime.n(), &Fp::<5>::new(4));
        for index in 0..prime.n() {
            buffer.set(index, Fp::<5>::new(4));
        }
        BlockEncoder::encode_into(&prime, &message, &mut buffer).expect("a sized buffer accepts");
        assert_eq!(buffer, expected, "a dirty buffer is overwritten, not mixed");
    }

    /// The worker counts the determinism claim covers: one, two, and the
    /// widest this process supports.
    fn worker_counts() -> Vec<NonZeroUsize> {
        let mut counts = vec![
            NonZeroUsize::MIN,
            NonZeroUsize::new(2).expect("two is nonzero"),
            max_parallel_batch_workers(),
        ];
        counts.sort_unstable();
        counts.dedup();
        counts
    }

    /// A batch of `count` deterministic messages, pairwise distinct so that a
    /// reordered result is observable.
    fn seeded_bit_batch(dimension: usize, count: usize, seed: u64) -> Vec<BitVec> {
        (0..count)
            .map(|index| {
                seeded_bits(
                    dimension,
                    seed.wrapping_mul(0x9E37_79B9).wrapping_add(index as u64) | 1,
                )
            })
            .collect()
    }

    fn assert_every_path_agrees<X, S, M>(
        code: &BchCode<X, S, M>,
        messages: &[S],
        layout: SystematicLayout,
    ) where
        X: FieldExtension + Sync,
        X::Ext: Sync,
        X::Base: Send + Sync,
        S: SystematicKernel<X::Base> + Send + Sync,
        S::Word: Send,
        M: SymbolMatrix<X::Base>,
    {
        let zero = BlockCode::symbol_zero(code);
        let expected: Vec<S> = messages
            .iter()
            .map(|message| {
                code.encode_systematic(message, layout)
                    .expect("a k-symbol message encodes")
            })
            .collect();

        let mut workspace = code
            .encode_workspace()
            .expect("encode workspace preparation");
        let mut buffer = S::zeroed(code.n(), &zero);
        for (message, want) in messages.iter().zip(&expected) {
            code.encode_systematic_with(message, layout, &mut workspace, &mut buffer)
                .expect("a k-symbol message encodes with its own workspace");
            assert_eq!(
                &buffer, want,
                "the workspace path must match the allocating path"
            );

            if layout == SystematicLayout::default() {
                BlockEncoder::encode_into(code, message, &mut buffer)
                    .expect("a k-symbol message encodes");
                assert_eq!(
                    &buffer, want,
                    "the canonical encode_into must match the allocating path"
                );
            }
        }

        let mut codewords = vec![S::zeroed(code.n(), &zero); messages.len()];
        LayoutView::new(code.clone(), layout)
            .encode_batch_into(messages, &mut workspace, &mut codewords)
            .expect("a validated batch encodes");
        assert_eq!(
            codewords, expected,
            "the workspace batch must match message by message"
        );

        assert_eq!(
            LayoutView::new(code.clone(), layout)
                .encode_batch(messages)
                .expect("a validated batch encodes"),
            expected,
            "the allocating batch must match message by message"
        );

        for workers in worker_counts() {
            assert_eq!(
                LayoutView::new(code.clone(), layout)
                    .encode_batch_parallel(messages, workers)
                    .expect("a validated batch encodes"),
                expected,
                "the allocating parallel batch must match at {workers} workers"
            );

            let mut codewords = vec![S::zeroed(code.n(), &zero); messages.len()];
            let mut workspaces = code
                .encode_workspaces(workers)
                .expect("encode workspace preparation");
            LayoutView::new(code.clone(), layout)
                .encode_batch_parallel_into(messages, &mut workspaces, &mut codewords)
                .expect("a validated batch encodes");
            assert_eq!(
                codewords, expected,
                "the parallel batch must match at {workers} workers"
            );
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(8))]

        #[test]
        fn prop_every_binary_path_writes_one_codeword(
            point in 0usize..BINARY_POINTS.len(),
            seed: u64,
        ) {
            let (m, modulus, _, _, t) = BINARY_POINTS[point];
            let code = binary_narrow_sense(m, modulus, 2 * t as u64 + 1);
            let messages = seeded_bit_batch(code.k(), 9, seed);
            for &layout in LAYOUTS {
                assert_every_path_agrees(&code, &messages, layout);
            }
        }

        #[test]
        fn prop_every_prime_base_path_writes_one_codeword(
            designed_distance in 1u64..=6,
            seed: u64,
        ) {
            let code = gf5_code(designed_distance);
            let alphabet: Vec<Fp<5>> = (0..5).map(Fp::<5>::new).collect();
            let messages: Vec<FieldVec<Fp<5>>> = (0..9)
                .map(|index| seeded_symbols(&alphabet, code.k(), seed.wrapping_add(index) | 1))
                .collect();
            for &layout in LAYOUTS {
                assert_every_path_agrees(&code, &messages, layout);
            }
        }
    }

    #[test]
    fn the_extension_base_paths_write_one_codeword() {
        let code = gf9_base_code(4);
        let alphabet = gf9().elements().expect("GF(9) is enumerable");
        let messages: Vec<FieldVec<QuotientElement<Fp<3>>>> = (0..5)
            .map(|index| seeded_symbols(&alphabet, code.k(), index | 1))
            .collect();
        for &layout in LAYOUTS {
            assert_every_path_agrees(&code, &messages, layout);
        }
    }

    #[test]
    fn the_packed_workspace_path_holds_at_the_word_boundaries() {
        // The same redundancies 0, 1, 63, 64, and 65 the single-message
        // packed path pins: the register is empty, one bit, one word short,
        // exactly one word, and one bit into a second word.
        let codes = [
            binary_narrow_sense(4, 0b10011, 1),
            binary_first_root(4, 0b10011, 0, 2),
            binary_narrow_sense(7, 0b10000011, 21),
            BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
                extension: BinaryPrimeExt::new(Gf2mField::gf256()).expect("a primitive modulus"),
                designed_distance: DesignedDistance::try_from(17).expect("positive"),
            })
            .expect("a valid GF(2^8) narrow-sense spec"),
            BinaryBchCode::construct(BchSpec::PrimitiveFirstRoot {
                extension: BinaryPrimeExt::new(Gf2mField::gf256()).expect("a primitive modulus"),
                first_root: RootExponent::from(0),
                designed_distance: DesignedDistance::try_from(18).expect("positive"),
            })
            .expect("a valid GF(2^8) first-root spec"),
        ];

        for (code, redundancy) in codes.iter().zip([0usize, 1, 63, 64, 65]) {
            assert_eq!(BlockCode::redundancy(code), redundancy);
            let messages = seeded_bit_batch(code.k(), 4, redundancy as u64 + 1);
            for &layout in LAYOUTS {
                assert_every_path_agrees(code, &messages, layout);
            }
        }
    }

    /// One bit write per coordinate through the layout mapping: the
    /// reference [`packed_place_codeword`] is held to.
    fn bit_serial_codeword(
        plan: &SystematicPlan<'_, Fp<2>>,
        message: &BitVec,
        register: &[u64],
        codeword: &mut BitVec,
    ) {
        for user in 0..plan.dimension() {
            codeword.set(user, message.get(user));
        }
        for user in plan.dimension()..plan.length() {
            let parity = plan.internal_at(user);
            assert!(parity < plan.redundancy());
            codeword.set(user, (register[parity / 64] >> (parity % 64)) & 1 == 1);
        }
    }

    /// The serial reduction followed by [`bit_serial_codeword`], into buffers
    /// that hold ones: the reference every family's batch is held to.
    fn bit_serial_batch(
        code: &BinaryBchCode,
        messages: &[BitVec],
        layout: SystematicLayout,
    ) -> Vec<BitVec> {
        let plan = code.systematic_plan(layout);
        let mut registers = BitVec::registers(&plan);
        messages
            .iter()
            .map(|message| {
                if plan.redundancy() > 0 {
                    packed_serial_reduce(&plan, message, &mut registers.register, &registers.low);
                }
                let mut codeword = BitVec::ones(code.n());
                bit_serial_codeword(&plan, message, &registers.register, &mut codeword);
                codeword
            })
            .collect()
    }

    fn assert_zero_tail_padding(codeword: &BitVec) {
        let used = codeword.len() % 64;
        if used != 0 {
            let last = codeword.words().last().expect("a nonempty codeword");
            assert_eq!(last >> used, 0, "the bits above n must stay zero");
        }
    }

    #[test]
    fn the_assembly_places_the_bits_the_bit_serial_reference_writes() {
        // Dimensions and redundancies on both sides of a word and of two, so
        // the message run ends, and the parity run starts and ends, 1, 63, 64
        // and 65 bits into a word. The register carries bits above degree
        // r - 1, which the assembly must not read.
        let boundaries = [0usize, 1, 63, 64, 65, 127, 128, 129];
        let generator = FieldPoly::new(vec![Fp::<2>::new(1)]);
        for &dimension in &boundaries {
            for &redundancy in &boundaries {
                for &layout in LAYOUTS {
                    let preparation = BchEncodePreparation::new(&generator, redundancy);
                    let zero = Fp::<2>::new(0);
                    let plan = SystematicPlan {
                        generator: &generator,
                        preparation: &preparation,
                        zero: &zero,
                        length: dimension + redundancy,
                        dimension,
                        layout,
                        kernels: detected_encode_plan_kernels(),
                    };
                    let seed = (dimension * 1000 + redundancy) as u64;
                    let message = seeded_bits(dimension, seed);
                    let register = seeded_bits((redundancy.div_ceil(64) + 1) * 64, seed + 1);

                    let mut expected = seeded_bits(plan.length(), seed + 2);
                    let mut placed = expected.clone();
                    bit_serial_codeword(&plan, &message, register.words(), &mut expected);
                    packed_place_codeword(&plan, &message, register.words(), &mut placed);
                    assert_eq!(
                        placed.words(),
                        expected.words(),
                        "k = {dimension}, r = {redundancy}, under {layout:?}"
                    );
                    assert_zero_tail_padding(&placed);
                }
            }
        }
    }

    #[test]
    fn every_fold_run_length_writes_the_reference_codeword() {
        // The DVB-T2 mother codes fold in chunks (r = 168 and 192), the
        // GF(2^10) code of r = 295 one block at a time, and the r = 63 and 65
        // codes sit either side of a remainder word. Each message set holds a
        // shortened frame, whose leading coordinates are zero, and full ones.
        let mut codes: Vec<(BinaryBchCode, usize)> = [FrameSize::Short, FrameSize::Normal]
            .into_iter()
            .map(|frame| {
                let code = dvb_t2_bch_code(frame, CodeRate::Rate1_2).expect("a DVB-T2 code");
                let shortened = code.mother().k() - code.k();
                (code.mother().code().clone(), shortened)
            })
            .collect();
        codes.push((binary_narrow_sense(10, 0b100_0000_1001, 61), 0));
        codes.push((binary_narrow_sense(7, 0b10000011, 21), 0));
        codes.push((
            BinaryBchCode::construct(BchSpec::PrimitiveFirstRoot {
                extension: BinaryPrimeExt::new(Gf2mField::gf256()).expect("a primitive modulus"),
                first_root: RootExponent::from(0),
                designed_distance: DesignedDistance::try_from(18).expect("positive"),
            })
            .expect("a valid GF(2^8) first-root spec"),
            0,
        ));
        let redundancies: Vec<usize> = codes
            .iter()
            .map(|(code, _)| BlockCode::redundancy(code))
            .collect();
        assert_eq!(redundancies, [168, 192, 295, 63, 65]);

        for (code, shortened) in &codes {
            for &layout in LAYOUTS {
                let plan = code.systematic_plan(layout);
                let accumulators = plan_accumulators(&plan, None);
                assert_eq!(
                    accumulators == 0,
                    plan_chunk(&plan)
                        .is_none_or(|chunk| plan.dimension().div_ceil(64) < chunk.get())
                );
                let mut messages = seeded_bit_batch(code.k(), 3, plan.redundancy() as u64);
                let mut frame = seeded_bits(code.k(), 0x5EED);
                for user in 0..*shortened {
                    frame.set(user, false);
                }
                messages.push(frame);
                let expected = bit_serial_batch(code, &messages, layout);

                let default = clmul_fold_run_blocks(plan.dimension()).get();
                assert_eq!(default, plan.dimension().div_ceil(64));
                let chunk = accumulators.max(1);
                let mut runs = vec![1, 2, chunk - 1, chunk, chunk + 1, 7, 64];
                runs.extend([default - 1, default, default + 1, 2 * default + 3]);
                for run in runs.into_iter().filter(|&run| run > 0) {
                    let blocks = NonZeroUsize::new(run).expect("a positive run");
                    let mut registers = BitVec::registers(&plan);
                    {
                        let EncodeRegisters {
                            register,
                            low,
                            fold,
                            ..
                        } = &mut registers;
                        packed_build_fold(
                            &plan,
                            accumulators,
                            blocks,
                            NonZeroUsize::MIN,
                            low,
                            register,
                            fold,
                        );
                    }
                    assert_eq!(registers.fold[2] as usize, run.next_multiple_of(chunk));
                    for (message, expected) in messages.iter().zip(&expected) {
                        let mut codeword = BitVec::ones(code.n());
                        BitVec::encode_systematic_family(
                            EncodeFamily::ClmulFold,
                            &plan,
                            message,
                            &mut registers,
                            &mut codeword,
                        )
                        .expect("prepared registers encode a k-bit message");
                        assert_eq!(
                            &codeword,
                            expected,
                            "run {run} at r = {}, under {layout:?}",
                            plan.redundancy()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn every_admissible_fold_accumulator_count_writes_the_reference_codeword() {
        // One code per remainder width W = 1 to 4 the chunk fold unrolls; each
        // admits the counts W + 1 to FOLD_MAX_ACCUMULATORS.
        let codes = [
            binary_narrow_sense(7, 0b10000011, 21),
            BinaryBchCode::construct(BchSpec::PrimitiveFirstRoot {
                extension: BinaryPrimeExt::new(Gf2mField::gf256()).expect("a primitive modulus"),
                first_root: RootExponent::from(0),
                designed_distance: DesignedDistance::try_from(18).expect("positive"),
            })
            .expect("a valid GF(2^8) first-root spec"),
            binary_narrow_sense(10, 0b100_0000_1001, 35),
            binary_narrow_sense(10, 0b100_0000_1001, 45),
        ];
        let widths: Vec<usize> = codes
            .iter()
            .map(|code| BlockCode::redundancy(code).div_ceil(64))
            .collect();
        assert_eq!(widths, [1, 2, 3, 4]);

        for (code, words) in codes.iter().zip(widths) {
            for &layout in LAYOUTS {
                let plan = code.systematic_plan(layout);
                let structural = plan_chunk(&plan)
                    .expect("the chunk fold unrolls this width")
                    .get();
                assert!(structural > words && structural <= bch_encode::FOLD_MAX_ACCUMULATORS);
                let messages = seeded_bit_batch(code.k(), 4, plan.redundancy() as u64 + 3);
                let expected = bit_serial_batch(code, &messages, layout);
                let run = clmul_fold_run_blocks(plan.dimension());
                for count in words + 1..=bch_encode::FOLD_MAX_ACCUMULATORS {
                    let accumulators = plan_accumulators(&plan, Some(count));
                    assert_eq!(accumulators, count);
                    let mut registers = BitVec::registers(&plan);
                    {
                        let EncodeRegisters {
                            register,
                            low,
                            fold,
                            ..
                        } = &mut registers;
                        packed_build_fold(
                            &plan,
                            accumulators,
                            run,
                            NonZeroUsize::MIN,
                            low,
                            register,
                            fold,
                        );
                    }
                    assert_eq!(fold_run_shape(&registers).map(|shape| shape.0), Some(count));
                    for (message, expected) in messages.iter().zip(&expected) {
                        let mut codeword = BitVec::ones(code.n());
                        BitVec::encode_systematic_family(
                            EncodeFamily::ClmulFold,
                            &plan,
                            message,
                            &mut registers,
                            &mut codeword,
                        )
                        .expect("prepared registers encode a k-bit message");
                        assert_eq!(
                            &codeword,
                            expected,
                            "{count} accumulators at r = {}, under {layout:?}",
                            plan.redundancy()
                        );
                    }
                }
                // Positive counts outside the admissible range clamp onto it,
                // and zero selects the block fold.
                assert_eq!(plan_accumulators(&plan, Some(1)), words + 1);
                assert_eq!(
                    plan_accumulators(&plan, Some(usize::MAX)),
                    bch_encode::FOLD_MAX_ACCUMULATORS
                );
                assert_eq!(plan_accumulators(&plan, Some(0)), 0);
            }
        }
        // A width the chunk fold does not unroll folds one block at a time
        // whatever the request.
        let wide = binary_narrow_sense(10, 0b100_0000_1001, 61);
        assert_eq!(
            clmul_fold_accumulators(BlockCode::redundancy(&wide), wide.k()),
            0
        );
        assert_eq!(
            plan_accumulators(&wide.systematic_plan(SystematicLayout::default()), Some(8)),
            0
        );
    }

    /// The twelve DVB-T2 outer codes, short frames first.
    fn dvb_t2_codes() -> Vec<crate::bch::dvb_t2::DvbT2BchCode> {
        let rates = [
            CodeRate::Rate1_2,
            CodeRate::Rate3_5,
            CodeRate::Rate2_3,
            CodeRate::Rate3_4,
            CodeRate::Rate4_5,
            CodeRate::Rate5_6,
        ];
        [FrameSize::Short, FrameSize::Normal]
            .into_iter()
            .flat_map(|frame| {
                rates.map(|rate| dvb_t2_bch_code(frame, rate).expect("a DVB-T2 code"))
            })
            .collect()
    }

    /// Messages whose first set bit sits at, and on either side of, each word
    /// boundary and the last coordinate, beside seeded full messages and the
    /// zero message.
    fn boundary_messages(dimension: usize, seed: u64) -> Vec<BitVec> {
        let mut messages = seeded_bit_batch(dimension, 3, seed);
        messages.push(BitVec::zeros(dimension));
        let mut firsts = vec![dimension - 1, dimension.saturating_sub(2)];
        for boundary in (64..dimension).step_by(64).take(3) {
            firsts.extend([boundary - 1, boundary, boundary + 1]);
        }
        firsts.extend([dimension.saturating_sub(65), dimension.saturating_sub(64)]);
        for (index, first) in firsts
            .into_iter()
            .filter(|&first| first < dimension)
            .enumerate()
        {
            let mut message = seeded_bits(dimension, seed ^ (index as u64 + 1));
            for user in 0..first {
                message.set(user, false);
            }
            message.set(first, true);
            messages.push(message);
            let mut single = BitVec::zeros(dimension);
            single.set(first, true);
            messages.push(single);
        }
        messages
    }

    /// The fold family's codewords under registers prepared for
    /// `accumulators`, on the kernel bundle the caller selected.
    fn fold_codewords(
        plan: &SystematicPlan<'_, Fp<2>>,
        accumulators: usize,
        messages: &[BitVec],
    ) -> Vec<BitVec> {
        family_codewords(plan, EncodeFamily::ClmulFold, accumulators, messages)
    }

    /// `family`'s single-message codewords under structurally prepared
    /// registers, the fold's prepared for `accumulators`.
    fn family_codewords(
        plan: &SystematicPlan<'_, Fp<2>>,
        family: EncodeFamily,
        accumulators: usize,
        messages: &[BitVec],
    ) -> Vec<BitVec> {
        let mut registers = BitVec::registers(plan);
        if family == EncodeFamily::ClmulFold {
            let EncodeRegisters {
                register,
                low,
                fold,
                ..
            } = &mut registers;
            packed_build_fold(
                plan,
                accumulators,
                clmul_fold_run_blocks(plan.dimension()),
                NonZeroUsize::MIN,
                low,
                register,
                fold,
            );
        }
        messages
            .iter()
            .map(|message| {
                let mut codeword = BitVec::ones(plan.length());
                BitVec::encode_systematic_family(
                    family,
                    plan,
                    message,
                    &mut registers,
                    &mut codeword,
                )
                .expect("prepared registers encode a k-bit message");
                assert_zero_tail_padding(&codeword);
                codeword
            })
            .collect()
    }

    /// The bit-serial reference over `plan`.
    fn bit_serial_codewords(plan: &SystematicPlan<'_, Fp<2>>, messages: &[BitVec]) -> Vec<BitVec> {
        let mut registers = BitVec::registers(plan);
        messages
            .iter()
            .map(|message| {
                packed_serial_reduce(plan, message, &mut registers.register, &registers.low);
                let mut codeword = BitVec::ones(plan.length());
                bit_serial_codeword(plan, message, &registers.register, &mut codeword);
                codeword
            })
            .collect()
    }

    #[test]
    fn every_dvb_t2_code_encodes_the_bit_serial_codeword_on_every_bundle() {
        for forced in [false, true] {
            for detected in dvb_t2_codes() {
                let shortened = detected.mother().k() - detected.k();
                let code = crate::transform::Shortened::shorten_first(
                    LayoutView::new(
                        force_scalar_encode_kernels(detected.mother().code().clone(), forced),
                        SystematicLayout::MessageParityDescending,
                    ),
                    shortened,
                )
                .expect("the DVB-T2 shortening");
                let mother = code.mother();
                let plan = mother.plan();
                assert_eq!(plan.layout(), SystematicLayout::MessageParityDescending);
                let kernels = encode_kernels(&plan).name;
                assert_eq!(
                    kernels == "scalar",
                    forced || selected_encode_kernels() == "scalar"
                );
                let messages = boundary_messages(code.k(), code.k() as u64);
                let staged: Vec<BitVec> = messages
                    .iter()
                    .map(|message| {
                        let mut staged = BitVec::zeros(mother.k());
                        for user in 0..code.k() {
                            staged.set(shortened + user, message.get(user));
                        }
                        staged
                    })
                    .collect();
                let expected = bit_serial_codewords(&plan, &staged);
                let context = format!("n = {}, k = {}, {kernels} kernels", code.n(), code.k());

                let accumulators = plan_accumulators(&plan, None);
                assert!(accumulators > 0, "{context}");
                for count in [0, accumulators] {
                    assert_eq!(
                        fold_codewords(&plan, count, &staged),
                        expected,
                        "{count} accumulators, {context}"
                    );
                }
                assert_eq!(
                    family_codewords(&plan, EncodeFamily::TableRemainder, 0, &staged),
                    expected,
                    "table remainder, {context}"
                );
                let mut registers = BitVec::registers(&plan);
                {
                    let EncodeRegisters {
                        register,
                        low,
                        fold,
                        ..
                    } = &mut registers;
                    packed_build_fold(
                        &plan,
                        0,
                        NonZeroUsize::MIN,
                        NonZeroUsize::new(3).expect("positive"),
                        low,
                        register,
                        fold,
                    );
                }
                let mut batch = vec![BitVec::ones(plan.length()); staged.len()];
                BitVec::encode_batch_family(
                    EncodeFamily::ClmulFold,
                    &plan,
                    &staged,
                    &mut registers,
                    &mut batch,
                )
                .expect("prepared registers encode the batch");
                assert_eq!(batch, expected, "frames fold, {context}");
                for (message, mother_codeword) in messages.iter().zip(&expected) {
                    let codeword = code.encode(message).expect("a k-bit message encodes");
                    for user in 0..code.n() {
                        assert_eq!(
                            codeword.get(user),
                            mother_codeword.get(shortened + user),
                            "coordinate {user}, {context}"
                        );
                    }
                }
            }
        }
    }

    /// `value` multiplied by $x^{power}$ modulo the generator whose low
    /// coefficients are `low`.
    fn times_x_power(value: &[u64], low: &[u64], redundancy: usize, power: usize) -> Vec<u64> {
        let mut value = value.to_vec();
        for _ in 0..power {
            packed_step(
                &mut value,
                low,
                redundancy - 1,
                packed_tail_mask(redundancy),
                false,
            );
        }
        value
    }

    #[test]
    fn a_descending_plan_prepares_the_reflected_tables_and_fold_constants() {
        let dvb: Vec<BinaryBchCode> = [FrameSize::Short, FrameSize::Normal]
            .into_iter()
            .map(|frame| {
                let code = dvb_t2_bch_code(frame, CodeRate::Rate1_2).expect("a DVB-T2 code");
                code.mother().code().clone()
            })
            .collect();
        for code in dvb.iter().chain([&binary_narrow_sense(7, 0b10000011, 21)]) {
            let plan = code.systematic_plan(SystematicLayout::MessageParityDescending);
            let redundancy = plan.redundancy();
            let words = redundancy.div_ceil(64);
            let dimension = plan.dimension();
            // g*, read off the generator independently of the encoder.
            let mut coefficients: Vec<Fp<2>> = plan.generator().iter().cloned().collect();
            coefficients.reverse();
            let reflected = FieldPoly::new(coefficients);
            let reflected_low = packed_low_words(&reflected, redundancy);
            let mut one = vec![0u64; words];
            one[0] = 1;
            let context = format!("n = {}", plan.length());

            let registers = BitVec::registers(&plan);
            let ascending = BitVec::registers(&code.systematic_plan(SystematicLayout::default()));
            assert_ne!(registers.tables, ascending.tables, "{context}");
            let tables = &registers.tables;
            assert_eq!(tables[table_body_words(words) - 1], 1, "{context}");
            for table in 0..TABLE_REMAINDER_TABLES {
                for bit in 0..TABLE_REMAINDER_TABLE_BITS {
                    // Entry 2^bit of table t is x^{8t + bit - 32} mod g*.
                    let entry = (table * TABLE_REMAINDER_ENTRIES + (1 << bit)) * words;
                    let power =
                        TABLE_REMAINDER_BLOCK_BITS - TABLE_REMAINDER_TABLE_BITS * table - bit;
                    assert_eq!(
                        times_x_power(
                            &tables[entry..entry + words],
                            &reflected_low,
                            redundancy,
                            power
                        ),
                        one,
                        "table {table} bit {bit}, {context}"
                    );
                }
            }

            let fold = &registers.fold;
            let accumulators = fold[1] as usize;
            assert_eq!(fold[5], 1, "{context}");
            assert_ne!(fold[..5], ascending.fold[..5], "{context}");
            let constants = &fold[FOLD_HEADER_WORDS..];
            if accumulators == 0 {
                let mut generator = reflected_low.to_vec();
                generator.push(0);
                generator[redundancy / 64] |= 1 << (redundancy % 64);
                assert_eq!(constants[..words + 1], generator[..], "{context}");
                assert_eq!(
                    gf2_kernels_simd::clmul_u64_scalar(generator[0], fold[0]) as u64,
                    1,
                    "{context}"
                );
            } else {
                let shortfall = dimension.next_multiple_of(64) - dimension;
                let mut scratch = vec![0u64; words];
                assert_eq!(
                    fold[0],
                    bch_encode::fold_barrett_constant(&reflected_low, redundancy, &mut scratch),
                    "{context}"
                );
                for index in 0..accumulators {
                    let step = &constants[index * words..(index + 1) * words];
                    let finish = &constants[(accumulators + index) * words..][..words];
                    let power = 64 * (accumulators - index);
                    assert_eq!(times_x_power(step, &reflected_low, redundancy, power), one);
                    assert_eq!(
                        times_x_power(
                            finish,
                            &reflected_low,
                            redundancy,
                            power + redundancy - shortfall
                        ),
                        one,
                        "finish {index}, {context}"
                    );
                }
                let stored = &constants[2 * accumulators * words..][..words];
                assert_eq!(stored, &reflected_low[..], "{context}");
            }
        }
    }

    #[test]
    fn the_reflected_paths_hold_at_the_word_boundaries() {
        // Generators of every chunk-fold width and two wider ones, with a set
        // constant coefficient, at dimensions either side of a table block, a
        // word and a chunk, so the last message word carries 1, 31 to 33, 63
        // or 64 coordinates and the first chunk starts below word zero.
        let mut rng_state = 0x9D1C_580C_u64;
        let mut next = || {
            rng_state ^= rng_state << 13;
            rng_state ^= rng_state >> 7;
            rng_state ^= rng_state << 17;
            rng_state & 1 == 1
        };
        for forced in [false, true] {
            let kernels = if forced {
                portable_plan_kernels()
            } else {
                detected_encode_plan_kernels()
            };
            for redundancy in [
                1usize, 2, 31, 32, 33, 63, 64, 65, 128, 129, 192, 255, 256, 257, 320,
            ] {
                let mut coefficients: Vec<Fp<2>> = (0..=redundancy)
                    .map(|_| Fp::<2>::new(u64::from(next())))
                    .collect();
                coefficients[0] = Fp::<2>::new(1);
                coefficients[redundancy] = Fp::<2>::new(1);
                let generator = FieldPoly::new(coefficients);
                let preparation = BchEncodePreparation::new(&generator, redundancy);
                // Above four words only the block fold runs.
                let chunk = fold_chunk_accumulators(redundancy, kernels.fns.fold_in_flight)
                    .map(NonZeroUsize::get);
                let mut counts = vec![0];
                let mut dimensions = vec![1, 31, 32, 33, 63, 64, 65, 127, 128, 129, 1000];
                if let Some(chunk) = chunk {
                    counts.extend([chunk, bch_encode::FOLD_MAX_ACCUMULATORS]);
                    dimensions.extend([64 * chunk - 1, 64 * chunk, 64 * chunk + 1]);
                }
                for dimension in dimensions {
                    let plan = SystematicPlan {
                        generator: &generator,
                        preparation: &preparation,
                        zero: &Fp::<2>::new(0),
                        length: dimension + redundancy,
                        dimension,
                        layout: SystematicLayout::MessageParityDescending,
                        kernels,
                    };
                    let messages = boundary_messages(dimension, (dimension * redundancy) as u64);
                    let expected = bit_serial_codewords(&plan, &messages);
                    let context = format!(
                        "k = {dimension}, r = {redundancy}, {} kernels",
                        kernels.fns.name
                    );
                    for &count in &counts {
                        assert_eq!(
                            fold_codewords(&plan, count, &messages),
                            expected,
                            "{count} accumulators, {context}"
                        );
                    }
                    if redundancy >= TABLE_REMAINDER_BLOCK_BITS {
                        assert_eq!(
                            family_codewords(&plan, EncodeFamily::TableRemainder, 0, &messages),
                            expected,
                            "table remainder, {context}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_prepared_paths_hold_at_the_word_boundaries() {
        // Every family through the code's preparation, over call-local and
        // workspace registers, singly and batched, on both bundles.
        for (kernels, redundancy) in [detected_encode_plan_kernels(), portable_plan_kernels()]
            .into_iter()
            .flat_map(|kernels| {
                [1, 32, 63, 64, 65, 95, 96, 128, 129, 192, 193, 224, 256, 257].map(|r| (kernels, r))
            })
        {
            let generator = FieldPoly::new(
                (0..=redundancy)
                    .map(|degree| Fp::<2>::new(u64::from(degree % 3 != 1 || degree == redundancy)))
                    .collect(),
            );
            let preparation = BchEncodePreparation::new(&generator, redundancy);
            for (dimension, &layout) in [0, 1, 63, 64, 65, 127, 128, 129]
                .into_iter()
                .flat_map(|k| LAYOUTS.iter().map(move |l| (k, l)))
            {
                let plan = SystematicPlan {
                    generator: &generator,
                    preparation: &preparation,
                    zero: &Fp::<2>::new(0),
                    length: dimension + redundancy,
                    dimension,
                    layout,
                    kernels,
                };
                let messages = match dimension {
                    0 => vec![BitVec::zeros(0)],
                    _ => boundary_messages(dimension, (dimension * redundancy) as u64),
                };
                let expected = bit_serial_codewords(&plan, &messages);
                let mut workspace = BitVec::workspace_registers(&plan);
                for (&family, batch) in EncodeFamily::REGISTERED
                    .iter()
                    .flat_map(|f| [(f, 1), (f, messages.len())])
                {
                    for mut registers in [None, Some(&mut workspace)] {
                        let mut codewords = vec![BitVec::ones(plan.length()); messages.len()];
                        for (messages, codewords) in
                            messages.chunks(batch).zip(codewords.chunks_mut(batch))
                        {
                            let registers = registers.as_deref_mut();
                            BitVec::encode_prevalidated_unchecked(
                                family,
                                &plan,
                                STRUCTURAL_SELECTORS,
                                messages,
                                registers,
                                codewords,
                            );
                        }
                        let context = format!("{family}, k = {dimension}, r = {redundancy}, {layout:?}, batch {batch}");
                        assert_eq!(
                            codewords, expected,
                            "{context}, {} kernels",
                            kernels.fns.name
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_selectors_shape_the_fold_preparation() {
        let code = binary_narrow_sense(7, 0b10000011, 21);
        let plan = code.systematic_plan(SystematicLayout::default());
        let mut registers = BitVec::registers(&plan);
        let structural = fold_run_shape(&registers).expect("a prepared fold");
        let selectors = STRUCTURAL_SELECTORS
            .clone()
            .with_clmul_fold_accumulators(5)
            .with_clmul_fold_run_blocks(NonZeroUsize::new(11).expect("positive"));
        BitVec::reset_family(EncodeFamily::ClmulFold, &plan, &selectors, &mut registers);
        assert_eq!(fold_run_shape(&registers), Some((5, 15)));
        BitVec::reset_family(
            EncodeFamily::ClmulFold,
            &plan,
            STRUCTURAL_SELECTORS,
            &mut registers,
        );
        assert_eq!(fold_run_shape(&registers), Some(structural));
    }

    /// Codewords under `selectors`' fold preparation, with the accumulator
    /// count it prepared.
    fn fold_batch_under(
        plan: &SystematicPlan<'_, Fp<2>>,
        selectors: &EncodeSelectors,
        messages: &[BitVec],
    ) -> (usize, Vec<BitVec>) {
        let mut registers = BitVec::registers(plan);
        BitVec::reset_family(EncodeFamily::ClmulFold, plan, selectors, &mut registers);
        let accumulators = fold_run_shape(&registers).expect("a prepared fold").0;
        let codewords = messages
            .iter()
            .map(|message| {
                let mut codeword = BitVec::ones(plan.length());
                BitVec::encode_systematic_family(
                    EncodeFamily::ClmulFold,
                    plan,
                    message,
                    &mut registers,
                    &mut codeword,
                )
                .expect("prepared registers encode a k-bit message");
                codeword
            })
            .collect();
        (accumulators, codewords)
    }

    #[test]
    fn a_message_shorter_than_one_chunk_takes_the_block_fold() {
        // B1, BCH(15, 5), and B2, BCH(127, 64): one message block each,
        // fewer than the W + 1 accumulators any chunk holds.
        let codes = [
            binary_narrow_sense(4, 0b10011, 7),
            binary_narrow_sense(7, 0b10000011, 21),
        ];
        for forced in [false, true] {
            for code in &codes {
                for &layout in LAYOUTS {
                    let mut plan = code.systematic_plan(layout);
                    if forced {
                        plan.kernels = portable_plan_kernels();
                    }
                    let chunk = plan_chunk(&plan)
                        .expect("the chunk fold unrolls this width")
                        .get();
                    assert!(plan.dimension().div_ceil(64) < chunk);
                    let messages = seeded_bit_batch(code.k(), 65, plan.redundancy() as u64 + 11);
                    let (structural, structural_bytes) =
                        fold_batch_under(&plan, STRUCTURAL_SELECTORS, &messages);
                    let zero = STRUCTURAL_SELECTORS.clone().with_clmul_fold_accumulators(0);
                    let (zero_count, zero_bytes) = fold_batch_under(&plan, &zero, &messages);
                    let forced_chunk = STRUCTURAL_SELECTORS
                        .clone()
                        .with_clmul_fold_accumulators(chunk);
                    let (chunk_count, chunk_bytes) =
                        fold_batch_under(&plan, &forced_chunk, &messages);
                    let context = format!(
                        "n = {}, {layout:?}, {} kernels",
                        code.n(),
                        encode_kernels(&plan).name
                    );
                    assert_eq!(
                        (structural, zero_count, chunk_count),
                        (0, 0, chunk),
                        "{context}"
                    );
                    assert_eq!(structural_bytes, chunk_bytes, "{context}");
                    assert_eq!(zero_bytes, chunk_bytes, "{context}");
                    assert_eq!(
                        chunk_bytes,
                        bit_serial_batch(code, &messages, layout),
                        "{context}"
                    );
                }
            }
        }
    }

    #[test]
    fn one_word_codes_batch_the_bit_serial_codeword_at_every_batch_size() {
        // B1, BCH(15, 5), and B2, BCH(127, 64): message and parity fit one
        // word each. Singletons, partial groups and the whole batch write
        // dirty outputs over one workspace that alternates layouts.
        let codes = [
            binary_narrow_sense(4, 0b10011, 7),
            binary_narrow_sense(7, 0b10000011, 21),
        ];
        for forced in [false, true] {
            for code in &codes {
                let code = force_scalar_encode_kernels(code.clone(), forced);
                let mut workspace = code.encode_workspace().expect("a workspace");
                let messages = boundary_messages(code.k(), code.n() as u64);
                for batch in [1, 5, messages.len()] {
                    for &layout in LAYOUTS {
                        let expected = bit_serial_batch(&code, &messages, layout);
                        let view = LayoutView::new(code.clone(), layout);
                        let mut codewords = vec![BitVec::ones(code.n()); messages.len()];
                        for (messages, codewords) in
                            messages.chunks(batch).zip(codewords.chunks_mut(batch))
                        {
                            view.encode_batch_into(messages, &mut workspace, codewords)
                                .expect("a validated batch");
                        }
                        codewords.iter().for_each(assert_zero_tail_padding);
                        assert_eq!(
                            codewords,
                            expected,
                            "n = {}, batch {batch}, {layout:?}, {} kernels",
                            code.n(),
                            code_encode_kernels(&code)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn frame_group_overrides_preserve_codewords_and_reuse_scratch() {
        let short = binary_narrow_sense(7, 0b10000011, 21);
        let multi_block = binary_narrow_sense(9, 0b1000010001, 87);
        assert_eq!(multi_block.k(), 193);
        for forced in [false, true] {
            for code in [&short, &multi_block] {
                for &layout in LAYOUTS {
                    let mut plan = code.systematic_plan(layout);
                    if forced {
                        plan.kernels = portable_plan_kernels();
                    }
                    let messages = seeded_bit_batch(code.k(), 65, 17);
                    let expected = bit_serial_batch(code, &messages, layout);
                    for group in [1, 3, 17, 64, 65] {
                        let selectors = STRUCTURAL_SELECTORS
                            .clone()
                            .with_clmul_fold_frames(NonZeroUsize::new(group).unwrap())
                            .with_clmul_fold_run_blocks(NonZeroUsize::MIN);
                        assert_eq!(selectors.clmul_fold_frames().unwrap().get(), group);
                        let mut registers = BitVec::registers(&plan);
                        BitVec::reset_family(
                            EncodeFamily::ClmulFold,
                            &plan,
                            &selectors,
                            &mut registers,
                        );
                        let shape = register_shape(&registers);
                        assert_eq!(registers.fold[3] as usize, group);
                        let mut output = vec![BitVec::ones(code.n()); messages.len()];
                        BitVec::encode_batch_family(
                            EncodeFamily::ClmulFold,
                            &plan,
                            &messages,
                            &mut registers,
                            &mut output,
                        )
                        .unwrap();
                        assert_eq!(
                            output,
                            expected,
                            "k={}, group={group}, {layout:?}",
                            code.k()
                        );
                        BitVec::reset_family(
                            EncodeFamily::ClmulFold,
                            &plan,
                            &selectors,
                            &mut registers,
                        );
                        assert_eq!(register_shape(&registers), shape);
                    }
                }
            }
        }
        assert_eq!(clmul_fold_frames(63, 64).get(), BITSLICE_LANES);
        assert!(clmul_fold_frames(32768, 32768).get() < BITSLICE_LANES);
    }

    #[test]
    fn the_default_fold_run_is_the_whole_message() {
        let code = binary_narrow_sense(7, 0b10000011, 21);
        let layout = SystematicLayout::default();
        let plan = code.systematic_plan(layout);
        let registers = BitVec::registers(&plan);
        let chunk = plan_accumulators(&plan, None).max(1);
        assert_eq!(
            registers.fold[2] as usize,
            plan.dimension().div_ceil(64).next_multiple_of(chunk)
        );
        assert_eq!(clmul_fold_run_blocks(0), NonZeroUsize::MIN);
        assert_eq!(clmul_fold_run_blocks(64).get(), 1);
        assert_eq!(clmul_fold_run_blocks(65).get(), 2);
    }

    #[test]
    fn a_batch_keeps_its_input_order_at_every_worker_count() {
        let code = binary_narrow_sense(6, 0b1000011, 7);
        let messages = seeded_bit_batch(code.k(), 37, 0xAE03_BCD0);
        let reversed: Vec<BitVec> = messages.iter().rev().cloned().collect();
        let layout = SystematicLayout::default();

        let sequential = LayoutView::new(code.clone(), layout)
            .encode_batch(&messages)
            .expect("a validated batch encodes");

        for workers in worker_counts() {
            let parallel = LayoutView::new(code.clone(), layout)
                .encode_batch_parallel(&messages, workers)
                .expect("a validated batch encodes");
            assert_eq!(
                parallel, sequential,
                "byte equality must hold at {workers} workers"
            );

            let reversed_out = LayoutView::new(code.clone(), layout)
                .encode_batch_parallel(&reversed, workers)
                .expect("a validated batch encodes");
            let expected: Vec<BitVec> = sequential.iter().rev().cloned().collect();
            assert_eq!(
                reversed_out, expected,
                "position i must carry the codeword of message i at {workers} workers"
            );
        }
    }

    #[test]
    fn a_batch_beyond_the_worker_count_covers_every_message() {
        // A worker count above the batch length leaves the surplus workspaces
        // unused, and a batch shorter than the partition still covers every
        // message exactly once.
        let code = binary_narrow_sense(4, 0b10011, 5);
        let layout = SystematicLayout::default();
        for count in [0usize, 1, 2, 3, 5, 8, 13] {
            let messages = seeded_bit_batch(code.k(), count, count as u64 + 1);
            let expected = LayoutView::new(code.clone(), layout)
                .encode_batch(&messages)
                .expect("a validated batch encodes");
            assert_eq!(expected.len(), count);
            for workers in worker_counts()
                .into_iter()
                .chain([NonZeroUsize::new(16).expect("sixteen is nonzero")])
            {
                assert_eq!(
                    LayoutView::new(code.clone(), layout)
                        .encode_batch_parallel(&messages, workers)
                        .expect("a validated batch encodes"),
                    expected,
                    "a {count}-message batch at {workers} workers"
                );
            }
        }
    }

    #[test]
    fn batches_the_worker_count_does_not_divide_match_the_sequential_path() {
        // Batch lengths the worker count does not divide, so some workspaces
        // stay idle; gf2-core's partition tests own the placement.
        let code = binary_narrow_sense(6, 0b1000011, 7);
        let layout = SystematicLayout::default();

        for (count, workers) in [(6usize, 4usize), (7, 3), (37, 8), (5, 5), (9, 2), (13, 4)] {
            let messages = seeded_bit_batch(code.k(), count, count as u64 * 31 + workers as u64);
            let expected = LayoutView::new(code.clone(), layout)
                .encode_batch(&messages)
                .expect("a validated batch encodes");
            let workers = NonZeroUsize::new(workers).expect("a positive worker count");

            let mut workspaces = code
                .encode_workspaces(workers)
                .expect("encode workspace preparation");
            let mut codewords = vec![BitVec::zeros(code.n()); count];
            LayoutView::new(code.clone(), layout)
                .encode_batch_parallel_into(&messages, &mut workspaces, &mut codewords)
                .expect("a validated batch encodes");
            assert_eq!(
                codewords, expected,
                "a {count}-message batch at {workers} workers must match the sequential path"
            );
        }
    }

    #[test]
    fn the_full_space_code_batches_the_identity() {
        let code = binary_narrow_sense(4, 0b10011, 1);
        assert_eq!((code.n(), code.k()), (15, 15));
        let messages = seeded_bit_batch(code.k(), 4, 3);
        let layout = SystematicLayout::default();

        let codewords = LayoutView::new(code.clone(), layout)
            .encode_batch_parallel(&messages, NonZeroUsize::new(3).expect("three"))
            .expect("a validated batch encodes");
        assert_eq!(codewords, messages, "k = n batches the messages unchanged");
    }

    /// The address, length, and capacity of each register buffer, including
    /// the reduction tables an algorithm family reads. The code sizes them
    /// once and only overwrites them afterwards, so an unchanged snapshot
    /// witnesses that no buffer moved or grew, and therefore that the
    /// encodes between two reads reallocated nothing.
    fn register_shape<W>(registers: &EncodeRegisters<W>) -> Vec<(usize, usize, usize)> {
        crate::bch::encode::register_shape(registers)
    }

    fn buffer_shape<W>(workspace: &BchEncodeWorkspace<W>) -> Vec<(usize, usize, usize)> {
        register_shape(workspace.registers())
    }

    #[test]
    fn clones_and_views_share_one_preparation() {
        let code = binary_narrow_sense(7, 0b10000011, 21);
        let clone = code.clone();
        let view = LayoutView::new(code.clone(), SystematicLayout::MessageParityDescending);
        let portable = force_scalar_encode_kernels(code.clone(), true);
        let head = |code: &BinaryBchCode| {
            let plan = code.systematic_plan(SystematicLayout::default());
            plan.preparation.fold_head(&plan).as_ptr()
        };
        // The clone and the view read the constants the first encode built,
        // and a clone held on the portable bundle prepares that bundle's slot.
        assert!(head(&clone) == head(&code) && head(view.code()) == head(&code));
        let accelerated = encode_kernels_accelerated(&code.systematic_plan(Default::default()));
        assert_eq!(head(&portable) == head(&code), !accelerated);
        let message = seeded_bits(code.k(), 3);
        for &layout in LAYOUTS {
            let expected = code.encode_systematic(&message, layout).unwrap();
            assert_eq!(clone.encode_systematic(&message, layout).unwrap(), expected);
            assert_eq!(
                portable.encode_systematic(&message, layout).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn interleaved_codes_encode_from_their_own_preparation() {
        // Each code reads its own preparation, so an encode that read another
        // code's constants shows up as a wrong codeword here. The oracle is
        // the workspace path.
        let codes = [
            binary_narrow_sense(4, 0b10011, 5),
            binary_narrow_sense(7, 0b10000011, 21),
            binary_first_root(4, 0b10011, 0, 2),
        ];
        let layout = SystematicLayout::default();

        for round in 0..4u64 {
            for code in &codes {
                let message = seeded_bits(code.k(), round | 1);
                let mut workspace = code
                    .encode_workspace()
                    .expect("encode workspace preparation");
                let mut expected = BitVec::zeros(code.n());
                code.encode_systematic_with(&message, layout, &mut workspace, &mut expected)
                    .expect("a k-bit message encodes with its own workspace");

                let mut codeword = BitVec::zeros(code.n());
                BlockEncoder::encode_into(code, &message, &mut codeword)
                    .expect("a k-bit message encodes");
                assert_eq!(
                    codeword, expected,
                    "each code encodes from its own preparation"
                );
            }
        }
    }

    #[test]
    fn concurrent_encodes_without_a_workspace_agree() {
        // `encode_into` takes `&self`: threads share the code's preparation
        // and own their registers.
        let code = binary_narrow_sense(6, 0b1000011, 7);
        let messages = seeded_bit_batch(code.k(), 24, 0x8F68_699B);
        let expected = LayoutView::new(code.clone(), SystematicLayout::default())
            .encode_batch(&messages)
            .expect("a validated batch encodes");

        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let mut codeword = BitVec::zeros(code.n());
                    for (message, want) in messages.iter().zip(&expected) {
                        BlockEncoder::encode_into(&code, message, &mut codeword)
                            .expect("a k-bit message encodes");
                        assert_eq!(
                            &codeword, want,
                            "a concurrent encode_into writes the codeword of its own message"
                        );
                    }
                });
            }
        });
    }

    #[test]
    fn repeated_encodes_reuse_one_workspace() {
        let code = binary_narrow_sense(7, 0b10000011, 21);
        let mut workspace = code
            .encode_workspace()
            .expect("encode workspace preparation");
        let shape = buffer_shape(&workspace);
        let mut codeword = BitVec::zeros(code.n());

        for round in 0..64u64 {
            let message = seeded_bits(code.k(), round | 1);
            for &layout in LAYOUTS {
                code.encode_systematic_with(&message, layout, &mut workspace, &mut codeword)
                    .expect("a k-bit message encodes");
                assert_eq!(
                    buffer_shape(&workspace),
                    shape,
                    "no workspace buffer moved or grew during encoding"
                );
            }
        }

        let messages = seeded_bit_batch(code.k(), 16, 5);
        let mut codewords = vec![BitVec::zeros(code.n()); messages.len()];
        for &layout in LAYOUTS {
            LayoutView::new(code.clone(), layout)
                .encode_batch_into(&messages, &mut workspace, &mut codewords)
                .expect("a validated batch encodes");
            assert_eq!(
                buffer_shape(&workspace),
                shape,
                "no workspace buffer moved or grew during a batch"
            );
        }
    }

    #[test]
    fn a_workspace_without_a_second_family_carries_no_table_storage() {
        // The redundancy is below the block width the table family reduces
        // in, so the workspace pays no table storage for a family it cannot
        // run; the bit-sliced family it can run carries its own scratch.
        let code = binary_narrow_sense(4, 0b10011, 7);
        let layout = SystematicLayout::default();
        assert!(!LayoutView::new(code.clone(), layout)
            .encode_family_available(EncodeFamily::TableRemainder));
        assert!(LayoutView::new(code.clone(), layout)
            .encode_family_available(EncodeFamily::BitsliceInterleaved));
        let workspace = code
            .encode_workspace()
            .expect("encode workspace preparation");
        assert!(workspace.registers().tables.is_empty());
        assert!(!workspace.registers().lanes.is_empty());
    }

    #[test]
    fn a_table_family_rejects_registers_it_was_not_prepared_for() {
        // The kernel entry is public, so registers assembled without the
        // family's preparation reach it. That is caller error with a typed
        // answer, not a panic.
        let code = binary_narrow_sense(8, 0b100011101, 9);
        let plan = code.systematic_plan(SystematicLayout::default());
        let mut registers = EncodeRegisters::<u64> {
            register: Vec::new(),
            low: Vec::new(),
            tables: Vec::new(),
            lanes: Vec::new(),
            fold: Vec::new(),
            scratch: Vec::new(),
        };
        BitVec::reset_registers(&plan, &mut registers);

        let message = seeded_bits(plan.dimension(), 3);
        let mut codeword = BitVec::zeros(plan.length());
        let error = BitVec::encode_systematic_family(
            EncodeFamily::TableRemainder,
            &plan,
            &message,
            &mut registers,
            &mut codeword,
        )
        .expect_err("unprepared registers carry no reduction tables");
        assert!(matches!(
            error,
            CodeError::BufferLengthMismatch { actual: 0, .. }
        ));
    }

    #[test]
    fn the_cached_low_words_are_the_generator_coefficients() {
        for (m, modulus, distance) in [
            (4, 0b10011, 3),
            (8, 0b100011101, 9),
            (10, 0b10000001001, 21),
        ] {
            let code = binary_narrow_sense(m, modulus, distance);
            let plan = code.systematic_plan(SystematicLayout::default());
            let redundancy = plan.redundancy();
            assert_eq!(plan.preparation.packed_low().len(), redundancy.div_ceil(64));
            for degree in 0..redundancy.div_ceil(64) * 64 {
                let bit = (plan.preparation.packed_low()[degree / 64] >> (degree % 64)) & 1 == 1;
                let expected = degree < redundancy && plan.low_coefficient(degree).is_one();
                assert_eq!(bit, expected, "m={m} degree {degree}");
            }
        }
    }

    #[test]
    fn a_workspace_single_encode_reads_the_codes_preparation() {
        // The redundancy admits every family, so a batch of one selects one
        // that reads prepared state. A workspace stripped of its table and
        // fold buffers still encodes: the constants are the code's, and the
        // staging falls back to the call's own.
        let code = binary_narrow_sense(8, 0b100011101, 9);
        let layout = SystematicLayout::default();
        let family = LayoutView::new(code.clone(), layout).selected_encode_family(1);
        assert!(matches!(
            family,
            EncodeFamily::TableRemainder | EncodeFamily::ClmulFold
        ));

        let message = seeded_bits(code.k(), 5);
        let expected = code.encode_systematic(&message, layout).unwrap();
        let mut workspace = code
            .encode_workspace()
            .expect("encode workspace preparation");
        let mut codeword = BitVec::zeros(code.n());
        code.encode_systematic_with(&message, layout, &mut workspace, &mut codeword)
            .expect("a prepared workspace encodes");
        assert_eq!(codeword, expected);

        workspace.registers.tables.clear();
        workspace.registers.fold.clear();
        code.encode_systematic_with(&message, layout, &mut workspace, &mut codeword)
            .expect("the code's preparation serves the encode");
        assert_eq!(codeword, expected);
        assert!(workspace.registers.tables.is_empty() && workspace.registers.fold.is_empty());
    }

    #[test]
    fn a_field_generic_workspace_is_reused_too() {
        let code = gf5_code(5);
        let alphabet: Vec<Fp<5>> = (0..5).map(Fp::<5>::new).collect();
        let mut workspace = code
            .encode_workspace()
            .expect("encode workspace preparation");
        let shape = buffer_shape(&workspace);
        let mut codeword = FieldVec::zeros_from(code.n(), &Fp::<5>::new(0));

        for round in 0..32u64 {
            let message = seeded_symbols(&alphabet, code.k(), round | 1);
            code.encode_systematic_with(
                &message,
                SystematicLayout::MessageParityDescending,
                &mut workspace,
                &mut codeword,
            )
            .expect("a k-symbol message encodes");
            assert_eq!(buffer_shape(&workspace), shape, "no buffer moved or grew");
        }
    }

    #[test]
    fn equal_geometry_with_different_generators_rejects_workspace() {
        use crate::bch::spec::{BchLength, RootSelection};
        use gf2_core::field::FiniteFieldExt;
        let build = |root| {
            BinaryBchCode::construct(BchSpec::NonPrimitiveConsecutive {
                extension: BinaryPrimeExt::new(Gf2mField::new(11, 0b100000000101)).unwrap(),
                length: BchLength::try_from(23).unwrap(),
                root,
                first_root: RootExponent::from(1),
                designed_distance: DesignedDistance::try_from(5).unwrap(),
            })
            .unwrap()
        };
        let code = build(RootSelection::Canonical);
        let equal = build(RootSelection::Canonical);
        let other = build(RootSelection::Explicit(code.root().pow(5)));
        assert_eq!(code.defining_set(), other.defining_set());
        assert_ne!(code.generator(), other.generator());
        let mut workspace = code.encode_workspace().unwrap();
        let messages = vec![BitVec::random_seeded(code.k(), 1)];
        let mut outputs = vec![BitVec::zeros(code.n())];
        equal
            .encode_batch_into(&messages, &mut workspace, &mut outputs)
            .unwrap();
        assert_eq!(outputs, equal.encode_batch(&messages).unwrap());
        let unchanged = outputs.clone();
        assert!(other
            .encode_batch_into(&[], &mut workspace, &mut [])
            .is_err());
        assert!(other
            .encode_batch_into(&messages, &mut workspace, &mut outputs)
            .is_err());
        assert_eq!(outputs, unchanged);
    }

    #[test]
    fn a_foreign_encode_workspace_is_rejected() {
        // Two primitive presentations of GF(16). The codes share their
        // dimensions, their defining set, their base field, and their buffer
        // geometry, so the field presentation inside the stamp is the only
        // thing that can tell the two workspaces apart.
        let code_a = binary_narrow_sense(4, 0b10011, 3);
        let code_b = binary_narrow_sense(4, 0b11001, 3);
        assert_eq!((code_a.n(), code_a.k()), (code_b.n(), code_b.k()));
        assert_eq!(code_a.defining_set(), code_b.defining_set());

        let workspace_a = code_a
            .encode_workspace()
            .expect("encode workspace preparation");
        let mut foreign = code_b
            .encode_workspace()
            .expect("encode workspace preparation");
        assert_eq!(
            buffer_shape(&workspace_a)
                .iter()
                .map(|&(_, len, _)| len)
                .collect::<Vec<_>>(),
            buffer_shape(&foreign)
                .iter()
                .map(|&(_, len, _)| len)
                .collect::<Vec<_>>(),
            "matching buffer lengths must not be what rejects the foreign workspace"
        );

        let message = seeded_bits(code_a.k(), 7);
        let mut codeword = BitVec::zeros(code_a.n());
        let error = code_a
            .encode_systematic_with(
                &message,
                SystematicLayout::default(),
                &mut foreign,
                &mut codeword,
            )
            .expect_err("a workspace built for another code is not this code's");
        assert!(matches!(
            error,
            BchError::WorkspaceMismatch { expected_stamp, actual_stamp }
                if expected_stamp != actual_stamp
        ));

        assert!(code_a
            .encode_batch_into(&[], &mut foreign, &mut [])
            .is_err());
        let mut own = code_a
            .encode_workspace()
            .expect("encode workspace preparation");
        assert!(code_a
            .encode_systematic_with(
                &message,
                SystematicLayout::default(),
                &mut own,
                &mut codeword
            )
            .is_ok());

        let messages = vec![message];
        let mut codewords = vec![BitVec::zeros(code_a.n())];
        assert!(matches!(
            LayoutView::new(code_a.clone(), SystematicLayout::default()).encode_batch_into(
                &messages,
                &mut foreign,
                &mut codewords
            ),
            Err(BchError::WorkspaceMismatch { .. })
        ));
        let mut foreign_batch = code_b
            .encode_workspaces(NonZeroUsize::new(2).expect("two"))
            .expect("encode workspace preparation");
        assert!(matches!(
            LayoutView::new(code_a.clone(), SystematicLayout::default())
                .encode_batch_parallel_into(&messages, &mut foreign_batch, &mut codewords),
            Err(BchError::WorkspaceMismatch { .. })
        ));
        assert_eq!(
            codewords,
            vec![BitVec::zeros(code_a.n())],
            "a rejected batch writes nothing"
        );
    }

    #[test]
    fn wrong_buffer_lengths_are_typed_errors_on_every_batch_path() {
        let code = binary_narrow_sense(4, 0b10011, 5);
        let layout = SystematicLayout::default();
        let message = BitVec::zeros(code.k());
        let mut workspace = code
            .encode_workspace()
            .expect("encode workspace preparation");

        let mismatch = |expected, actual| CodeError::BufferLengthMismatch { expected, actual };

        let mut codeword = BitVec::zeros(code.n() + 1);
        assert_eq!(
            code.encode_systematic_with(&message, layout, &mut workspace, &mut codeword),
            Err(BchError::Code(mismatch(15, 16)))
        );
        let mut codeword = BitVec::zeros(code.n());
        assert_eq!(
            code.encode_systematic_with(
                &BitVec::zeros(code.k() + 1),
                layout,
                &mut workspace,
                &mut codeword
            ),
            Err(BchError::Code(mismatch(7, 8)))
        );

        let messages = vec![message.clone(), message.clone()];
        let mut codewords = vec![BitVec::zeros(code.n())];
        assert_eq!(
            LayoutView::new(code.clone(), layout).encode_batch_into(
                &messages,
                &mut workspace,
                &mut codewords
            ),
            Err(BchError::Code(mismatch(2, 1)))
        );
        assert_eq!(
            LayoutView::new(code.clone(), layout).encode_batch(&[BitVec::zeros(code.k() + 1)]),
            Err(BchError::Code(mismatch(7, 8)))
        );
        assert_eq!(
            LayoutView::new(code.clone(), layout).encode_batch_parallel(
                &[BitVec::zeros(code.k() + 1)],
                NonZeroUsize::new(2).expect("two")
            ),
            Err(BchError::Code(mismatch(7, 8)))
        );

        let mut codewords = vec![BitVec::zeros(code.n()); messages.len()];
        assert_eq!(
            LayoutView::new(code.clone(), layout).encode_batch_parallel_into(
                &messages,
                &mut [],
                &mut codewords
            ),
            Err(BchError::Code(mismatch(1, 0)))
        );

        let plan = code.systematic_plan(layout);
        let mut registers = BitVec::registers(&plan);
        registers.register.push(0);
        assert_eq!(
            BitVec::encode_systematic_with(&plan, &message, &mut registers, &mut codeword),
            Err(mismatch(1, 2))
        );
    }

    #[test]
    fn a_batch_message_from_another_presentation_is_rejected() {
        let code = gf9_base_code(4);
        let other_modulus = FieldPoly::new(vec![Fp::<3>::new(2), Fp::new(1), Fp::new(1)]);
        let other =
            QuotientField::new(Fp::<3>::zero(), other_modulus).expect("x^2 + x + 2 over GF(3)");
        let foreign = other.ext_zero();

        let mut message = FieldVec::zeros_from(code.k(), &BlockCode::symbol_zero(&code));
        message.set(0, foreign.clone());

        let expected = Err(BchError::Code(CodeError::FieldMismatch {
            expected: BlockCode::symbol_zero(&code).field_id(),
            found: foreign.field_id(),
        }));
        assert_eq!(
            LayoutView::new(code.clone(), SystematicLayout::default())
                .encode_batch(&[message.clone()]),
            expected
        );
        assert_eq!(
            LayoutView::new(code.clone(), SystematicLayout::default())
                .encode_batch_parallel(&[message], NonZeroUsize::new(2).expect("two")),
            expected
        );
    }

    #[test]
    fn the_empty_batch_encodes_to_the_empty_result() {
        let code = binary_narrow_sense(4, 0b10011, 5);
        let layout = SystematicLayout::default();
        let mut workspace = code
            .encode_workspace()
            .expect("encode workspace preparation");

        assert_eq!(
            LayoutView::new(code.clone(), layout).encode_batch(&[]),
            Ok(Vec::new())
        );
        for workers in worker_counts() {
            assert_eq!(
                LayoutView::new(code.clone(), layout).encode_batch_parallel(&[], workers),
                Ok(Vec::new())
            );
        }
        assert_eq!(
            LayoutView::new(code.clone(), layout).encode_batch_into(&[], &mut workspace, &mut []),
            Ok(())
        );
        let mut workspaces = code
            .encode_workspaces(NonZeroUsize::new(4).expect("four"))
            .expect("encode workspace preparation");
        assert_eq!(
            LayoutView::new(code.clone(), layout).encode_batch_parallel_into(
                &[],
                &mut workspaces,
                &mut []
            ),
            Ok(())
        );
    }

    #[test]
    fn the_supported_worker_count_is_positive() {
        let workers = max_parallel_batch_workers();
        assert!(
            workers.get() >= 1,
            "at least the calling thread is a worker"
        );
    }

    #[test]
    fn bch_codes_satisfy_the_block_encoder_contract() {
        let binary = binary_narrow_sense(4, 0b10011, 5);
        let message = seeded_bits(binary.k(), 19);
        conformance::block_encoder_contract(&binary, &message);
        conformance::block_encoder_contract(&binary, &message);

        let prime = gf5_code(5);
        let alphabet: Vec<Fp<5>> = (0..5).map(Fp::<5>::new).collect();
        let message = seeded_symbols(&alphabet, prime.k(), 23);
        conformance::block_encoder_contract(&prime, &message);
    }

    /// A selector bound no redundancy or batch length reaches.
    const CLOSED: usize = usize::MAX;

    /// Selectors admitting the table family from `redundancy` and `batch` up,
    /// with the bit-sliced family left excluded so the table arm is the
    /// subject.
    fn admitting(redundancy: usize, batch: usize) -> EncodeSelectors {
        EncodeSelectors::try_new(redundancy, batch, CLOSED, CLOSED)
            .expect("every bound is admissible")
    }

    /// Selectors admitting the bit-sliced family from `batch` up, with the
    /// table family left excluded so the bit-sliced arm is the subject.
    fn admitting_bitslice(batch: usize) -> EncodeSelectors {
        EncodeSelectors::try_new(CLOSED, CLOSED, batch, CLOSED).expect("every bound is admissible")
    }

    /// Selectors admitting the fold family from `batch` up, with the others
    /// left excluded so the fold arm is the subject.
    fn admitting_clmul(batch: usize) -> EncodeSelectors {
        EncodeSelectors::try_new(CLOSED, CLOSED, CLOSED, batch).expect("every bound is admissible")
    }

    fn everything_available(_: EncodeFamily) -> bool {
        true
    }

    #[test]
    fn the_default_selectors_select_the_cheapest_family_for_the_host() {
        let defaults = crate::tuning::CodingTuning::CONSERVATIVE;
        let select = |redundancy, batch, accelerated| {
            select_family_resolved(
                defaults.encode(),
                redundancy,
                batch,
                accelerated,
                everything_available,
            )
        };
        for batch in [1, 16, 64, 4096] {
            assert_eq!(
                select(192, batch, true),
                EncodeFamily::ClmulFold,
                "batch {batch}"
            );
            assert_eq!(
                select(192, batch, false),
                EncodeFamily::TableRemainder,
                "batch {batch}"
            );
        }
        assert_eq!(
            select(31, 63, false),
            EncodeFamily::ClmulFold,
            "below one table block"
        );
        assert_eq!(
            select(31, 64, false),
            EncodeFamily::BitsliceInterleaved,
            "a full lane group"
        );
        assert_eq!(
            select(192, 0, true),
            EncodeFamily::REFERENCE,
            "the empty batch"
        );
    }

    #[test]
    fn an_admitting_profile_moves_the_selection_off_the_reference() {
        let selectors = admitting(32, 16);
        assert_eq!(
            select_family_resolved(&selectors, 32, 16, true, everything_available),
            EncodeFamily::TableRemainder
        );
        assert_eq!(
            select_family_resolved(&selectors, 31, 16, true, everything_available),
            EncodeFamily::REFERENCE,
            "a redundancy below the bound stays on the reference"
        );
        assert_eq!(
            select_family_resolved(&selectors, 32, 15, true, everything_available),
            EncodeFamily::REFERENCE,
            "a batch below the bound stays on the reference"
        );
    }

    #[test]
    fn an_admitting_profile_reaches_the_bit_sliced_family() {
        let selectors = admitting_bitslice(64);
        assert_eq!(
            select_family_resolved(&selectors, 192, 64, true, everything_available),
            EncodeFamily::BitsliceInterleaved
        );
        assert_eq!(
            select_family_resolved(&selectors, 192, 63, true, everything_available),
            EncodeFamily::REFERENCE,
            "a batch below the bound stays on the reference"
        );
    }

    #[test]
    fn an_admitting_profile_reaches_the_fold_family() {
        let selectors = admitting_clmul(16);
        assert_eq!(
            select_family_resolved(&selectors, 192, 16, true, everything_available),
            EncodeFamily::ClmulFold
        );
        assert_eq!(
            select_family_resolved(&selectors, 192, 15, true, everything_available),
            EncodeFamily::REFERENCE,
            "a batch below the bound stays on the reference"
        );
    }

    #[test]
    fn the_preference_order_decides_among_families_a_profile_admits() {
        // Every bound open at once: the walk takes the first preferred
        // family, and the codewords are the same bytes whichever it reaches.
        let selectors =
            EncodeSelectors::try_new(32, 16, 16, 16).expect("every bound is admissible");
        let not = |excluded: &'static [EncodeFamily]| move |family| !excluded.contains(&family);
        for (accelerated, excluded, expected) in [
            (true, &[][..], EncodeFamily::ClmulFold),
            (
                true,
                &[EncodeFamily::ClmulFold][..],
                EncodeFamily::BitsliceInterleaved,
            ),
            (false, &[][..], EncodeFamily::TableRemainder),
            (
                false,
                &[EncodeFamily::TableRemainder][..],
                EncodeFamily::BitsliceInterleaved,
            ),
        ] {
            assert_eq!(
                select_family_resolved(&selectors, 192, 16, accelerated, not(excluded)),
                expected,
                "accelerated {accelerated}, excluding {excluded:?}"
            );
        }
    }

    #[test]
    fn availability_overrides_an_admitting_profile() {
        let selectors = admitting(0, 0);
        assert_eq!(
            select_family_resolved(&selectors, 192, 4096, true, |family| family
                == EncodeFamily::REFERENCE),
            EncodeFamily::REFERENCE,
            "a profile cannot select a family the representation does not implement"
        );
    }

    #[test]
    fn the_registry_ends_at_the_reference() {
        assert_eq!(
            EncodeFamily::REGISTERED.last().copied(),
            Some(EncodeFamily::REFERENCE),
            "the walk must terminate on the family every representation implements"
        );
        let mut sorted = EncodeFamily::REGISTERED.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            EncodeFamily::REGISTERED.len(),
            "a family is registered once"
        );
    }

    #[test]
    fn the_field_generic_representation_offers_only_the_reference() {
        let code = dense_binary_narrow_sense(8, 0b100011101, 9);
        let plan = code.systematic_plan(SystematicLayout::default());
        assert!(plan.redundancy() >= TABLE_REMAINDER_BLOCK_BITS);
        for &family in EncodeFamily::REGISTERED {
            assert_eq!(
                FieldVec::<Fp<2>>::family_available(family, &plan),
                family == EncodeFamily::REFERENCE,
                "{family} availability in the field-generic representation"
            );
        }
    }

    #[test]
    fn a_message_block_carries_the_coefficients_its_degrees_name() {
        // Both declared layouts run the message degrees over one contiguous
        // coordinate range, in opposite directions; the block read is where
        // that direction is resolved.
        let code = binary_narrow_sense(8, 0b100011101, 9);
        for &layout in LAYOUTS {
            let plan = code.systematic_plan(layout);
            let message = seeded_bits(plan.dimension(), 41);
            let coefficients = message.words();
            for block in 0..plan.dimension() / TABLE_REMAINDER_BLOCK_BITS {
                let degree = block * TABLE_REMAINDER_BLOCK_BITS;
                let packed =
                    packed_message_window(&plan, coefficients, degree, TABLE_REMAINDER_BLOCK_BITS);
                for offset in 0..TABLE_REMAINDER_BLOCK_BITS {
                    assert_eq!(
                        (packed >> offset) & 1 == 1,
                        message.get(plan.message_at(degree + offset)),
                        "{layout:?} degree {}",
                        degree + offset
                    );
                }
            }
        }
    }
}
