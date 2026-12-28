//! Selection and preparation of optional field tables.

use super::{ConstField, FiniteField};
use crate::matrix_like::MatrixLike;
use std::slice;

mod byte;
#[cfg(all(test, feature = "parallel"))]
mod conformance;
#[cfg(test)]
mod observation;
mod powers;
mod prime;
#[cfg(all(test, feature = "parallel"))]
pub(crate) use observation::TABLE_OBSERVATIONS;
#[cfg(test)]
pub(crate) use observation::{take_table_observations, TableCounts, TableKind, TableObservations};
pub use powers::PackedPowersSlot;
#[cfg(not(verify_lean))]
pub(crate) use powers::StoredTable;
pub(crate) use powers::{PackedPowersHome, PackedTable};
pub(crate) use prime::SmallPrimeTables;

/// The optional precomputation allowed for operations on a field element.
///
/// Read the policy with [`FiniteField::resource_policy`] and invoke preparation
/// with [`FiniteField::prepare_resources`].
/// Selecting a marker on a compile-time field costs no storage or setup.
///
/// # Runtime [`Gf2mField_`](crate::gf2m::Gf2mField_)
///
/// Ordinary uses arithmetic for scalar products and inverses. Selecting
/// Prepare with [`with_resources`](crate::gf2m::Gf2mField_::with_resources)
/// builds logarithms and powers at degrees up to 16. For order `q` this takes
/// at most `(q - 1)²` field multiplications and retains `4q - 2` bytes of
/// entries until the last handle drops. Every thread shares these tables
/// without synchronization. Mixed arithmetic takes the more restrictive
/// handle, left on ties. Only two Prepare operands can use logarithms.
/// Bulk operations scan the participating runtime handles before the
/// first optional access. Mixed inputs can require a temporary copy
/// linear in the number of entries to carry the resolved handle.
/// When all entries and scalars of a matrix or vector operation carry equal
/// policies, each result entry carries the handle of one of them. Which one
/// is unspecified, and it depends only on the expression and its inputs.
/// These include explicit dispatch choices. Warming a table or scheduling
/// the same operation on another worker does not change the tie result.
///
/// At degree eight with `u64` storage, Ordinary and Prepare also admit the
/// shared split product record described below. Explicit preparation or
/// the first eligible bulk operation requests it. Each bulk call binds
/// the record once outside the arithmetic loop. Prohibit and forced
/// scalar dispatch skip the record even when it is already published.
/// Prohibit also excludes logarithms, including in mixed operations.
///
/// # Binary fields of degree 2 through 8
///
/// [`Gf2mByte`](crate::gf2m::Gf2mByte) and one-word [`Gf2mWide`](crate::gf2m::Gf2mWide)
/// share a product and inverse record per modulus.
///
/// Ordinary and Prepare use the same routes. Explicit preparation, the
/// first nonzero inverse or the first scalar byte multiplication binds
/// a reference on this thread. Bulk
/// operations can also obtain the shared record once before an inner loop.
/// The first request per monic modulus builds up to 256 split product rows
/// and computes inverses with three table products per nonzero residue.
/// Concurrent requests for that modulus wait for publication. The registry
/// reserves 512 slots of 8,448 payload bytes plus metadata for the lifetime
/// of the process. Each thread reserves 512 pointers. After binding,
/// byte products and both carriers' inverses use thread-local reads
/// without further synchronization.
///
/// Quartic elimination panels and triangular leaves build 16 split tables
/// (512 stack bytes) per call. Eligible quartic and degree-eight triangular
/// leaves decode 256 elements on first use of their workspace. The resulting
/// 256 bytes for byte elements or 2,048 bytes for word elements remain
/// within the [thread scratch limit](super::panel_gemm::release_thread_scratch).
/// Explicit preparation does not allocate these operation-specific tables.
///
/// Prohibit skips even previously published or bound records, uses
/// one-word products and exponentiation for inversion, and declines
/// matrix hooks requiring those tables. Other degrees of the wide carrier
/// have no optional tables.
///
/// Byte matrix products can still use Newton–John rows and M4RM Gray
/// tables derived from the operands as scratch. The tower basis maps,
/// CRT projections, weights and binary expansion tables, and bit-sliced
/// Karatsuba spread table are compile-time constants.
///
/// # [`Fp`](crate::gfp::Fp), primes 3 through 65535
///
/// Ordinary and Prepare use the same routes. Primes up to 251 share one
/// record per prime for the routes that convert between storage words and
/// canonical bytes or `f32` values by lookup, or look up pivot inverses. The
/// record holds these conversions and inverses in `1280 + 9P` payload bytes
/// for the lifetime of the process. With `simd` on a host with the `u16`
/// panel kernel, larger primes below 2^16 share a pivot inverse table of `2P`
/// payload bytes for elimination with `u16` panels, in a registry of 65,536
/// reserved slots. On 64-bit targets the registry occupies about 1.5 MiB of
/// initialized static data in a binary that links it, even when no table is
/// built, because an empty [`OnceLock`](std::sync::OnceLock) is not all zero
/// bytes. The first request per prime or explicit preparation builds its table
/// with up to `P − 1` exponentiations. Concurrent requests for that prime wait
/// for publication; later reads take no lock.
///
/// Prohibit skips even published tables and inverts pivots by exponentiation.
/// Matrix products, batches and fused Schur updates keep their kernel choices,
/// converting right operands arithmetically where the storage scale differs
/// from one. Panels that require pivot inverse tables decline.
/// Other primes have no optional tables.
///
/// # Extension fields
///
/// [`QuadraticExt`](crate::gfpn::QuadraticExt),
/// [`CubicExt`](crate::gfpn::CubicExt) and
/// [`ConstQuotient`](crate::gfpn::ConstQuotient) take the policy of their
/// base recursively. [`QuotientElement`](crate::gfpn::QuotientElement) takes
/// the policy of the base witness that constructed its field, and mixed
/// arithmetic takes the more restrictive descriptor, left on ties. Explicit
/// preparation covers each level down to the prime or binary base.
///
/// A field of order `q` up to 65536 and absolute degree 2 through 16 has one
/// table of logarithms and packed powers with `18q - 16` bytes of entries.
/// Small matrix products, sparse products, eliminations and basis reductions
/// can read it. Ordinary admits a table that fits the private L2 cache and
/// Prepare admits each of these fields.
///
/// The table of a type-fixed field is published once per presentation and
/// lives as long as the process, so a program retains one table for each
/// distinct presentation that it uses. With `n` published presentations an
/// operation finds its table without a lock in at most `n + 1` probes. The
/// table of a `QuotientElement` field lives with the descriptor that its
/// elements share, and descriptors constructed separately build their own.
/// Concurrent first requests for one table wait for a single construction.
///
/// A dense elimination inverts its pivots through the admitted table. Its
/// workspace keeps two buffers of `u32` logarithms per operand entry of the
/// largest packed update within the
/// [thread scratch limit](super::panel_gemm::release_thread_scratch).
///
/// A [`SpFieldMatrix`](super::sparse_matrix::SpFieldMatrix) retains
/// what its products derive from it: one `u16` logarithm per stored entry, or
/// 16 bytes per stored entry for forward products by polynomial convolution.
/// [Preparing the matrix](super::sparse_matrix::SpFieldMatrix::prepare_resources)
/// builds the ordinary packing and lets sparse products disregard its cost,
/// as they do for every matrix over a Prepare field. A
/// [reference budget](crate::reference::Routes::with_table_budget) can
/// cause the matrix to retain both packings. Earlier calls affect the cost
/// of an operation and never its route.
///
/// Prohibit skips a table that another value published and declines these
/// packings. A sparse-times-sparse product can still convolve directly,
/// with no retained packing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ResourcePolicy {
    /// Build the tables selected by the default route on first use.
    #[default]
    Ordinary,
    /// Admit optional tables and allow explicit preparation before first use.
    Prepare,
    /// Neither construct nor read optional tables, even during preparation.
    /// An operation frees the buffers of its panel products before it returns.
    Prohibit,
}

impl ResourcePolicy {
    /// The more restrictive choice. Prepare survives only unanimous requests.
    #[must_use]
    pub const fn meet(self, other: Self) -> Self {
        use ResourcePolicy::*;
        match (self, other) {
            (Prohibit, _) | (_, Prohibit) => Prohibit,
            (Ordinary, _) | (_, Ordinary) => Ordinary,
            (Prepare, Prepare) => Prepare,
        }
    }
}

/// A compile-time choice of [`ResourcePolicy`].
pub trait ResourceMarker:
    'static + Send + Sync + Copy + Eq + core::hash::Hash + core::fmt::Debug + Default
{
    /// The choice carried by this marker.
    const POLICY: ResourcePolicy;
}

/// Selects [`ResourcePolicy::Ordinary`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Ordinary;
impl ResourceMarker for Ordinary {
    const POLICY: ResourcePolicy = ResourcePolicy::Ordinary;
}

/// Selects [`ResourcePolicy::Prepare`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Prepare;
impl ResourceMarker for Prepare {
    const POLICY: ResourcePolicy = ResourcePolicy::Prepare;
}

/// Selects [`ResourcePolicy::Prohibit`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Prohibit;
impl ResourceMarker for Prohibit {
    const POLICY: ResourcePolicy = ResourcePolicy::Prohibit;
}

/// A compile-time field that can replace its resource marker.
pub trait Rebound<R: ResourceMarker>: ConstField {
    /// The same field and representation under `R`.
    type Field: ConstField;

    /// Changes only the marker, without arithmetic or preparation.
    #[must_use]
    fn rebound(self) -> Self::Field;
}

/// The carrier `F` with its resource marker replaced by `R`.
pub type Resourced<F, R> = <F as Rebound<R>>::Field;
/// The carrier `F` with [`Prohibit`].
pub type Prohibited<F> = Resourced<F, Prohibit>;
/// The carrier `F` with [`Prepare`].
pub type Prepared<F> = Resourced<F, Prepare>;

/// Only a resolved policy may admit a table access.
#[derive(Clone, Copy)]
pub(crate) struct TablePermit(());

pub(crate) struct Resolution(ResourcePolicy);

impl Resolution {
    pub(crate) const fn of(policy: ResourcePolicy) -> Self {
        Self(policy)
    }

    pub(crate) const fn admit(self, eligible: bool) -> Option<TablePermit> {
        if eligible && !matches!(self.0, ResourcePolicy::Prohibit) {
            Some(TablePermit(()))
        } else {
            None
        }
    }
}

/// Returns the first most restrictive witness only when policies differ.
/// Compile-time carriers have a constant policy and need no scan.
#[inline]
pub(crate) fn mixed_witness<'a, F: FiniteField>(
    values: impl IntoIterator<Item = &'a F>,
) -> Option<&'a F> {
    if F::zero_hint().is_some() {
        return None;
    }
    let mut values = values.into_iter();
    let first = values.next()?;
    // Entries usually share one handle, which settles the scan by itself.
    let other = values.find(|v| !first.shares_handle(v))?;
    let mut witness = PolicyWitness::new();
    witness.push::<F>(first);
    witness.push::<F>(other);
    // A run of entries that share a handle reads its policy once.
    let mut last = other;
    values.for_each(|v| {
        if !last.shares_handle(v) {
            witness.push::<F>(v);
            last = v;
        }
    });
    witness.mixed()
}

/// Participating entries of one operand, stored as slices.
pub(crate) trait StoredEntries<'a, F: FiniteField>: Copy {
    fn first(self) -> Option<&'a F>;

    /// Whether every entry shares the handle of `first`.
    fn share_handle(self, first: &F) -> bool;

    fn entries(self) -> impl Iterator<Item = &'a F>;
}

impl<'a, F: FiniteField> StoredEntries<'a, F> for &'a [F] {
    #[inline]
    fn first(self) -> Option<&'a F> {
        <[F]>::first(self)
    }

    #[inline]
    fn share_handle(self, first: &F) -> bool {
        one_handle(first, self)
    }

    fn entries(self) -> impl Iterator<Item = &'a F> {
        self.iter()
    }
}

/// [`mixed_witness`] over the entries of `parts` in order. Operands of one
/// handle each are settled by their first entries.
#[inline(always)]
pub(crate) fn mixed_operands<'a, F: FiniteField, S: StoredEntries<'a, F>, const N: usize>(
    parts: [S; N],
) -> Option<&'a F> {
    #[cold]
    #[inline(never)]
    fn scan<'a, F: FiniteField, S: StoredEntries<'a, F>, const N: usize>(
        parts: [S; N],
    ) -> Option<&'a F> {
        mixed_witness(parts.into_iter().flat_map(S::entries))
    }

    if F::zero_hint().is_some() {
        return None;
    }
    let uniform = |part: &S| part.first().is_none_or(|first| part.share_handle(first));
    if parts.iter().all(uniform) {
        let mut witness = PolicyWitness::new();
        for first in parts.into_iter().filter_map(S::first) {
            witness.push::<F>(first);
        }
        return witness.mixed();
    }
    scan(parts)
}

/// [`mixed_operands`] of operands stored contiguously.
#[inline(always)]
pub(crate) fn mixed_slices<F: FiniteField, const N: usize>(parts: [&[F]; N]) -> Option<&F> {
    mixed_operands(parts)
}

/// Whether every entry shares the handle of `first`. Comparing whole blocks
/// before branching lets the loop vectorize.
#[inline]
pub(crate) fn one_handle<F: FiniteField>(first: &F, values: &[F]) -> bool {
    let (blocks, tail) = values.as_chunks::<8>();
    blocks.iter().all(|block| {
        block
            .iter()
            .fold(true, |same, v| same & first.shares_handle(v))
    }) && tail.iter().all(|v| first.shares_handle(v))
}

/// Panics as addition does unless `values` lie in the field of `first`, for
/// steps whose value needs no arithmetic. Values on the handle of `first` cost
/// a pointer comparison each. Constant fields have nothing to check.
#[inline(always)]
pub(crate) fn assert_one_field<F: FiniteField>(first: &F, values: &[F]) {
    #[cold]
    fn check_distinct<F: FiniteField>(first: &F, values: &[F]) {
        let mut sum = first.zero_like();
        for v in values {
            sum += v;
        }
    }

    if F::zero_hint().is_none() && !one_handle(first, values) {
        check_distinct(first, values);
    }
}

/// The entries whose policies decide for `values`: the first alone when all
/// share its handle.
#[inline]
pub(crate) fn representatives<F: FiniteField>(values: &[F]) -> &[F] {
    match values.first() {
        Some(first) if one_handle(first, values) => slice::from_ref(first),
        _ => values,
    }
}

/// Streams borrowed operands or by-value leaves of a lazy expression.
/// No arithmetic happens until every participating handle has been seen.
pub(crate) struct PolicyWitness<T> {
    winner: Option<T>,
    mixed: bool,
}

impl<T> PolicyWitness<T> {
    pub(crate) fn new() -> Self {
        Self {
            winner: None,
            mixed: false,
        }
    }

    #[inline]
    pub(crate) fn push<F: FiniteField>(&mut self, value: T)
    where
        T: std::borrow::Borrow<F>,
    {
        if self.superseded_by::<F>(value.borrow()) {
            self.winner = Some(value);
        }
    }

    /// Records the policy of `value` and tells whether it is the new winner.
    #[inline]
    fn superseded_by<F: FiniteField>(&mut self, value: &F) -> bool
    where
        T: std::borrow::Borrow<F>,
    {
        let Some(winner) = self.winner.as_ref().map(T::borrow) else {
            return true;
        };
        // One handle has one policy, so its repetition changes nothing.
        if winner.shares_handle(value) {
            return false;
        }
        let policy = winner.resource_policy();
        let other = value.resource_policy();
        self.mixed |= policy != other;
        policy.meet(other) != policy
    }

    pub(crate) fn winner(&self) -> Option<&T> {
        self.winner.as_ref()
    }

    pub(crate) fn mixed(self) -> Option<T> {
        self.winner.filter(|_| self.mixed)
    }
}

impl<F: FiniteField> PolicyWitness<F> {
    /// Observes entries in order, cloning only a new winner.
    #[inline]
    pub(crate) fn observe_slice(&mut self, values: &[F]) {
        for value in representatives(values) {
            if self.superseded_by(value) {
                self.winner = Some(value.clone());
            }
        }
    }

    pub(crate) fn observe_cell(
        &mut self,
        matrix: &(impl MatrixLike<F> + ?Sized),
        row: usize,
        col: usize,
    ) {
        matrix.get_with(row, col, &mut |v| {
            self.push::<F>(v);
            None
        });
    }

    /// Observes a whole operand in written order; see
    /// [`MatrixLike::visit_leaves`].
    #[inline]
    pub(crate) fn observe_matrix(&mut self, matrix: &(impl MatrixLike<F> + ?Sized)) {
        if F::zero_hint().is_none() {
            matrix.visit_leaves(&mut |run| self.observe_slice(run));
        }
    }
}

/// Evaluate a resolved cell, including any expression leaves. A uniform
/// runtime input keeps its original handles and needs no further scan.
#[inline]
pub(crate) fn resolved_get<F: FiniteField>(
    matrix: &(impl MatrixLike<F> + ?Sized),
    row: usize,
    col: usize,
    witness: Option<&F>,
) -> F {
    if F::zero_hint().is_some() {
        return matrix.get(row, col);
    }
    let Some(witness) = witness else {
        return matrix.get_one_policy_unchecked(row, col);
    };
    matrix
        .get_with(row, col, &mut |v| Some(v.rebind_like(witness)))
        .expect("all expression leaves supplied")
}

/// Resolve a heterogeneous operation before its first arithmetic step.
pub(crate) fn rebind_all<F: FiniteField>(values: &mut [F], witness: &F) {
    for value in values {
        *value = value.rebind_like(witness);
    }
}

pub(crate) fn resolve_in_place<F: FiniteField>(values: &mut [F]) {
    if let Some(witness) = mixed_slices([values]).cloned() {
        rebind_all(values, &witness);
    }
}

/// Logarithms and powers belong to the parameter object that selected Prepare.
pub(crate) struct BinaryLogs(Vec<u16>, Vec<u16>);

impl Resolution {
    pub(crate) fn binary_logs(self, degree: usize) -> Option<TablePermit> {
        (self.0 == ResourcePolicy::Prepare && degree <= 16).then_some(TablePermit(()))
    }
}

impl TablePermit {
    pub(crate) fn build_binary_logs(
        &self,
        build: impl FnOnce() -> (Vec<u16>, Vec<u16>),
    ) -> BinaryLogs {
        #[cfg(test)]
        TableKind::BinaryLogs.record(|counts| counts.build += 1);
        let (log, exp) = build();
        BinaryLogs(log, exp)
    }

    #[inline]
    pub(crate) fn binary_logs<'a>(&self, tables: &'a BinaryLogs) -> (&'a [u16], &'a [u16]) {
        #[cfg(test)]
        TableKind::BinaryLogs.record(|counts| counts.local += 1);
        (&tables.0, &tables.1)
    }
}
