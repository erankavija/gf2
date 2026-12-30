//! Trait hierarchy for finite field arithmetic.

#[cfg(not(verify_lean))]
use super::{FlatPresentation, FlatShape};
use crate::reference::{Gf256Product, Routes};
use std::fmt::Debug;
use std::hash::Hash;
use std::ops::{Add, AddAssign, Div, Mul, MulAssign, Neg, Range, Sub, SubAssign};

/// Outcome of [`FiniteField::try_one_policy_rows_unchecked`].
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum RowsOutcome {
    /// No kernel exists for the field, or the two handles differ in field,
    /// policy or scalar request. Nothing was written.
    Declined,
    /// Every entry read agrees with `left` in field, policy and scalar
    /// request. The rows are valid.
    Matched,
    /// Some entry read does not. The rows are complete but not valid: the
    /// caller discards the rows of the whole product and takes the general
    /// route, which resolves the policies or panics on a foreign field.
    Mixed,
}

/// SIMD panel-kernel lane class of the panelized PLE base case, reported by
/// [`FiniteField::simd_ple_panel_lane`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlePanelLane {
    /// Panel arithmetic on byte-sized field residues.
    Byte,
    /// u16-lane AVX2 panel kernel (`Fp<P>` for `252 <= P < 65536`).
    U16,
}

/// Core trait for finite field elements.
///
/// Provides arithmetic operations, identity elements, and a wide accumulator type
/// for delayed-reduction dot products.
///
/// Elements are `'static`, so per-thread retained workspaces can hold any field's
/// matrices; a field defined at run time owns or shares its tables, as
/// [`QuotientElement`](crate::gfpn::QuotientElement) shares its parameters
/// through an `Arc`, instead of borrowing them. Elements are `Send` and `Sync`
/// because the workspace parts an elimination or a panel product lends hold
/// them and move to the Rayon workers that run its concurrent base products.
pub trait FiniteField:
    Sized
    + 'static
    + Send
    + Sync
    + Clone
    + PartialEq
    + Eq
    + Hash
    + Debug
    + Add<Output = Self>
    + for<'a> Add<&'a Self, Output = Self>
    + Sub<Output = Self>
    + for<'a> Sub<&'a Self, Output = Self>
    + Mul<Output = Self>
    + for<'a> Mul<&'a Self, Output = Self>
    + Div<Output = Self>
    + for<'a> Div<&'a Self, Output = Self>
    + Neg<Output = Self>
    + AddAssign
    + for<'a> AddAssign<&'a Self>
    + for<'a> SubAssign<&'a Self>
    + for<'a> MulAssign<&'a Self>
{
    /// Row-major storage for [field matrices](crate::field::matrix::FieldMatrix).
    /// Field implementations use [`FieldVec<Self>`](crate::field::FieldVec).
    type Cells: crate::field::matrix::CellStore<Self> + Send + Sync;

    /// The field characteristic (prime p such that p·1 = 0).
    type Characteristic: Clone + Debug + PartialEq + Eq;

    /// A wider type for accumulating sums of products without intermediate reduction.
    ///
    /// For binary fields, `Wide = Self` since XOR never overflows.
    /// For prime fields, this is typically a double-width integer (e.g., `u128` for `u64` elements).
    type Wide: Clone + Add<Output = Self::Wide> + AddAssign;

    /// The optional precomputation policy of this element.
    fn resource_policy(&self) -> super::resources::ResourcePolicy {
        super::resources::ResourcePolicy::Ordinary
    }

    /// Clones this value by default. Carriers that support rebinding adopt
    /// the witness's context for the same field. A foreign witness always
    /// leaves the value and context unchanged.
    #[must_use]
    fn rebind_like(&self, _witness: &Self) -> Self {
        self.clone()
    }

    /// Whether both elements hold the same context handle, which implies one
    /// field and one [`resource_policy`](Self::resource_policy). `false`, the
    /// default, claims nothing. The answer must not read the shared context,
    /// so that a policy scan over a common handle stays a pointer comparison.
    ///
    /// A carrier that overrides this promises that its `+`, `-` and `*`, with
    /// their assigning forms, panic for operands of different fields whatever
    /// their values, zeros included.
    #[doc(hidden)]
    #[inline(always)]
    fn shares_handle(&self, _other: &Self) -> bool {
        false
    }

    /// Prepares the admitted tables determined by this element on this
    /// thread. Has no effect under Prohibit or without applicable tables.
    /// See [`ResourcePolicy`](super::resources::ResourcePolicy) for costs.
    fn prepare_resources(&self) {}

    /// Returns the field characteristic.
    fn characteristic(&self) -> Self::Characteristic;

    /// Returns the extension degree [F : F_p].
    ///
    /// # Panics
    ///
    /// May panic if the extension degree is not statically known (e.g., runtime-configured fields).
    fn extension_degree(&self) -> usize;

    /// Returns `true` if this element is the additive identity (zero).
    fn is_zero(&self) -> bool;

    /// Returns `true` if this element is the multiplicative identity (one).
    fn is_one(&self) -> bool;

    /// Computes the multiplicative inverse, or `None` if this element is zero.
    fn inv(&self) -> Option<Self>;

    /// Returns the additive identity (zero) in the same field as `self`.
    fn zero_like(&self) -> Self;

    /// Returns the multiplicative identity (one) in the same field as `self`.
    fn one_like(&self) -> Self;

    /// Returns the additive identity when the type alone determines the field,
    /// as it does for every [`ConstField`] in this crate, and `None` otherwise.
    ///
    /// Lets a constructor fabricate a zero while holding neither an element nor
    /// a field descriptor, as in the product of an `m×0` and a `0×n` matrix.
    fn zero_hint() -> Option<Self> {
        None
    }

    /// Returns `floor(log2(|F|))` when the type alone determines the field
    /// cardinality, and `None` for runtime-context fields such as
    /// [`crate::gf2m::Gf2mElement`].
    ///
    /// An algorithm that branches on `|F|` takes a deterministic alternative
    /// on `None`.
    fn cardinality_log2_hint() -> Option<u32> {
        None
    }

    /// Selects a compiled flat presentation for a matrix operation on this carrier.
    #[cfg(not(verify_lean))]
    fn flat_presentation(_: FlatShape) -> Option<FlatPresentation<Self, impl FiniteField>> {
        None::<FlatPresentation<_, Self>>
    }

    /// Resolves the presentation identity and its constant-coefficient-first
    /// prime coordinates for this field witness. The answer depends only on
    /// the presentation, independently of the host, instruction set and tuning.
    /// Dispatch resolves it once per call path and reuses the result for all
    /// elements. Encoding and decoding cost O(absolute degree) digit operations.
    /// The default declines, selecting native arithmetic.
    #[cfg(not(verify_lean))]
    fn presentation_coordinates(
        &self,
    ) -> Option<impl crate::field::PresentationCoordinates<Self> + '_> {
        None::<std::convert::Infallible>
    }

    // Aeneas cannot translate a lifetime-parameterized opaque return type.
    // In the scalar extraction every carrier inherits the uninhabited codec.
    #[cfg(verify_lean)]
    #[allow(missing_docs)] // Documented on the signature above.
    fn presentation_coordinates(&self) -> Option<std::convert::Infallible> {
        None
    }

    /// Converts this element to the wide accumulator type.
    fn to_wide(&self) -> Self::Wide;

    /// Multiplies two elements and returns the result in the wide type (before reduction).
    ///
    /// The product is stored in `Wide` so that many such products can be summed
    /// (up to [`max_unreduced_additions`](Self::max_unreduced_additions) times)
    /// before a single [`reduce_wide`](Self::reduce_wide) call brings the accumulator
    /// back into the field.
    fn mul_to_wide(&self, rhs: &Self) -> Self::Wide;

    /// Multiplies two elements in the representation preferred by delayed
    /// product-sum kernels.
    ///
    /// The default implementation is the canonical unreduced product from
    /// [`mul_to_wide`](Self::mul_to_wide). Prime fields whose storage is not
    /// canonical (for example Montgomery-form [`crate::gfp::Fp`]) may override
    /// this to accumulate raw storage products instead, provided
    /// [`reduce_product_sum_wide`](Self::reduce_product_sum_wide) converts the
    /// accumulated representation back to a valid field element.
    ///
    /// # Correctness contract
    ///
    /// For prime fields, each product is at most `(p - 1)^2`, so summing at most
    /// [`max_unreduced_additions`](Self::max_unreduced_additions) such products
    /// cannot overflow `Self::Wide`.
    #[inline]
    fn mul_product_sum_wide(&self, rhs: &Self) -> Self::Wide {
        self.mul_to_wide(rhs)
    }

    /// Reduces a wide accumulator back to a field element.
    ///
    /// After accumulating up to [`max_unreduced_additions`](Self::max_unreduced_additions)
    /// wide products, call this to obtain the canonical field element.
    fn reduce_wide(wide: &Self::Wide) -> Self;

    /// Reduces a delayed product-sum accumulator back to a field element.
    ///
    /// This is paired with
    /// [`mul_product_sum_wide`](Self::mul_product_sum_wide). The default
    /// implementation reduces the same canonical accumulator as
    /// [`reduce_wide`](Self::reduce_wide). Implementations that accumulate a
    /// storage-domain product sum must override both methods together and
    /// document the representation-specific proof.
    #[inline]
    fn reduce_product_sum_wide(wide: &Self::Wide) -> Self {
        Self::reduce_wide(wide)
    }

    /// Hook for a dot product of `a` and `b` over one-word GF(2^m) that
    /// XORs the unreduced carry-less products and reduces once.
    ///
    /// `None` (the default) sends the caller to the generic
    /// [`mul_product_sum_wide`](Self::mul_product_sum_wide) path. `zero`
    /// supplies the field of an empty sum. The caller resolves the input
    /// policies for the whole operation before entering this inner kernel.
    #[doc(hidden)]
    #[inline]
    fn try_gf2m_word_dot_product(a: &[Self], b: &[Self], zero: &Self) -> Option<Self> {
        let _ = (a, b, zero);
        None
    }

    /// Whether a matrix product with this first left entry may start before
    /// its input policies are resolved. The whole-product hooks must then
    /// decline, before a table read, operands they do not find to share a
    /// field and a policy, and
    /// [`try_one_policy_products`](Self::try_one_policy_products) must have a
    /// kernel.
    #[doc(hidden)]
    #[inline]
    fn product_resolves_policy(&self) -> bool {
        false
    }

    /// The products of the rows `rows` of `a` with the rows `cols` of `b_t`,
    /// all of length `k > 0`, written into the cells `rows × cols` of `out`,
    /// whose rows are as long as `b_t` has rows. A table-free kernel compares
    /// the entries it reads with the first entries of `a` and `b_t`. It returns
    /// `false`, with those cells unspecified, unless the entries read there
    /// have one field, policy and scalar request, and `out` starts with the
    /// handle of `a`, which all its cells must carry.
    #[doc(hidden)]
    fn try_one_policy_products(
        a: &[Self],
        b_t: &[Self],
        k: usize,
        cells: (Range<usize>, Range<usize>),
        out: &mut [Self],
    ) -> bool {
        let _ = (a, b_t, k, cells, out);
        false
    }

    /// The dot product of nonempty `a` and `b` under the handle of `left` when
    /// a table-free kernel exists and `left`, `right` and all entries belong to
    /// one field under one policy. The kernel compares each entry of `a` with
    /// `left` and of `b` with `right` as it reads them, so operands of one
    /// handle each need no scan. `None` (the default) computes nothing
    /// observable and leaves the policy resolution and any field mismatch to
    /// the caller.
    #[doc(hidden)]
    #[inline]
    fn try_one_policy_dot_product(
        left: &Self,
        right: &Self,
        a: &[Self],
        b: &[Self],
    ) -> Option<Self> {
        let _ = (left, right, a, b);
        None
    }

    /// Computes `dst[i] += a · src[i]` when `dst`, `src` and `a` carry one
    /// handle each, of one field and one policy, and returns whether it did.
    /// Entries of `dst` keep their handle. `false` (the default) leaves `dst`
    /// unchanged and the policy resolution to the caller.
    #[doc(hidden)]
    #[inline]
    fn try_one_policy_axpy(dst: &mut [Self], a: &Self, src: &[Self]) -> bool {
        let _ = (dst, a, src);
        false
    }

    /// Adds `src` to `dst`, or subtracts it, over a prefix in which `dst` and
    /// `src` carry one handle each, of one field and one policy, and returns
    /// its length. Entries of `dst` keep their handle. The operands have equal
    /// length and the sums read no optional table. The caller resolves the
    /// policies of both whole operands before it finishes the rest. Zero (the
    /// default) leaves everything to the caller.
    #[doc(hidden)]
    #[inline]
    fn add_one_policy_prefix(dst: &mut [Self], src: &[Self], subtract: bool) -> usize {
        let _ = (dst, src, subtract);
        0
    }

    /// Hook for a SIMD dot product of `a` and `b` over a prime field.
    ///
    /// `None` (the default) sends the caller to the
    /// [`mul_product_sum_wide`](Self::mul_product_sum_wide) loop. An override
    /// clears the caller-owned packing buffers before use.
    #[doc(hidden)]
    #[inline]
    fn try_fp_simd_dot_product(
        a: &[Self],
        b: &[Self],
        scratch_a: &mut Vec<u16>,
        scratch_b: &mut Vec<u16>,
    ) -> Option<Self> {
        let _ = (a, b, scratch_a, scratch_b);
        None
    }

    /// Hook that packs `xs` into `out` as `u16` lanes for
    /// [`try_fp_simd_dot_packed_u16`](Self::try_fp_simd_dot_packed_u16),
    /// clearing `out` first. `None` (the default) means the field has no
    /// packed dot path.
    #[doc(hidden)]
    #[inline]
    fn try_pack_fp_medium_u16(xs: &[Self], out: &mut Vec<u16>) -> Option<()> {
        let _ = (xs, out);
        None
    }

    /// Dot product of two slices packed by
    /// [`try_pack_fp_medium_u16`](Self::try_pack_fp_medium_u16); `None` (the
    /// default) means the field has no packed dot path.
    #[doc(hidden)]
    #[inline]
    fn try_fp_simd_dot_packed_u16(a_packed: &[u16], b_packed: &[u16]) -> Option<Self> {
        let _ = (a_packed, b_packed);
        None
    }

    /// Hook for a SIMD dot product of same-length slices, returning the
    /// reduced sum; `None` (the default) sends the caller to the delayed
    /// reduction loop. A trait hook, so that generic callers need no
    /// `SimdVecOps` bound.
    #[doc(hidden)]
    #[inline]
    fn try_simd_dot_product(a: &[Self], b: &[Self]) -> Option<Self> {
        let _ = (a, b);
        None
    }

    /// Hook for a field that computes a whole matrix product itself.
    ///
    /// `a` is the `m × k` row-major left operand, `b_t` the `n × k` row-major
    /// transpose of the right operand, and `out` the `m × n` row-major
    /// destination. Returns `true` when `out` is populated and `false` (the
    /// default) when the caller should take the per-cell path. Declining
    /// leaves `out` untouched. `scratch` lends the caller's field buffers;
    /// `None` allocates the call's own, and callers that want the thread's
    /// retained buffers pass those through [`with_gemm_scratch`](Self::with_gemm_scratch).
    #[doc(hidden)]
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn try_simd_gemm_classical(
        _: Routes,
        a: &[Self],
        b_t: &[Self],
        m: usize,
        k: usize,
        n: usize,
        out: &mut [Self],
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    ) -> bool {
        let _ = (a, b_t, m, k, n, out, scratch);
        false
    }

    /// Updates the strided Schur complement `out ← out − a · b` and returns
    /// `true`. Returning `false` leaves `out` untouched for the caller's
    /// fallback. The default declines.
    ///
    /// The views bound all accesses and give exclusive access to the output.
    /// Implementations must check CPU support before calling a SIMD kernel.
    /// `scratch` is the caller's elimination workspace, from which an
    /// implementation takes its buffers.
    ///
    /// # Panics
    ///
    /// An implementation may panic unless `a` is `m × k`, `b` is `k × n`
    /// and `out` is `m × n`.
    #[doc(hidden)]
    #[cfg(not(verify_lean))]
    #[inline]
    fn try_simd_schur_update(
        _: Routes,
        a: &crate::field::matrix::MatView<'_, Self>,
        b: &crate::field::matrix::MatView<'_, Self>,
        out: &mut crate::field::matrix::MatViewMut<'_, Self>,
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    ) -> bool {
        let _ = (a, b, out, scratch);
        false
    }

    /// Solves the triangular leaf `a · x = b` in place of `b` and returns
    /// `true`; `a` is upper triangular when `UPPER` and lower triangular
    /// otherwise. An implicit unit diagonal ignores stored diagonal entries.
    /// Returning `false` leaves `b` untouched for the generic
    /// substitution loop. The default declines. `scratch` is as in
    /// [`try_simd_schur_update`](Self::try_simd_schur_update).
    ///
    /// # Panics
    ///
    /// An implementation may panic on a zero diagonal entry of `a`, or unless
    /// `a` is `m × m` and `b` has `m` rows.
    #[doc(hidden)]
    #[cfg(not(verify_lean))]
    #[inline]
    fn try_triangular_leaf<const UPPER: bool>(
        _: Routes,
        a: &crate::field::matrix::MatView<'_, Self>,
        b: &mut crate::field::matrix::MatViewMut<'_, Self>,
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
        diagonal: crate::field::matrix::UnitDiag,
    ) -> bool {
        let _ = (a, b, scratch, diagonal);
        false
    }

    /// Applies `op` to `b` with the triangle of `a` that `UPPER` selects,
    /// stored diagonal included: directly on the diagonal blocks that `blocks`
    /// leaves whole, and by packed products elsewhere. Returning `false` leaves `b`
    /// untouched. A field that chooses its parameters at run time declines,
    /// before it reads a table, unless every entry the operation reads belongs
    /// to one field under one policy and one scalar request. The caller therefore needs no policy
    /// scan. The default declines. `scratch` is as in
    /// [`try_simd_schur_update`](Self::try_simd_schur_update).
    #[doc(hidden)]
    #[cfg(not(verify_lean))]
    #[inline]
    fn try_packed_triangular<const UPPER: bool>(
        choice: Routes,
        op: crate::field::triangular::TriangularOp,
        a: &crate::field::matrix::MatView<'_, Self>,
        b: &mut crate::field::matrix::MatViewMut<'_, Self>,
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
        blocks: crate::field::triangular::TriangularBlocks,
    ) -> bool {
        let _ = (choice, op, a, b, scratch, blocks);
        false
    }

    /// Whole-product hook on row-major operands: writes `a · b` into `out`
    /// and returns `true`, or declines with `false`, leaving `out` untouched.
    /// `a` is `m × k`, `b` `k × n` and `out` `m × n`, all row-major.
    /// [`crate::field::matrix::gemm`] offers it before transposing `b` for
    /// [`try_simd_gemm_classical`](Self::try_simd_gemm_classical), so a field
    /// whose kernel reads `b` by rows skips both transposes. The default
    /// declines. `scratch` lends the caller's field buffers.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    fn try_simd_gemm_row_major(
        _: Routes,
        a: &[Self],
        b: &[Self],
        m: usize,
        k: usize,
        n: usize,
        out: &mut [Self],
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    ) -> bool {
        let _ = (a, b, m, k, n, out, scratch);
        false
    }

    /// Reports the structurally admitted panel route for a fused update with
    /// shape `m × k` by `k × n`. Fields without coefficient panels decline.
    #[doc(hidden)]
    #[cfg(not(verify_lean))]
    fn fused_panel_route(
        &self,
        _: Routes,
        _m: usize,
        _k: usize,
        _n: usize,
    ) -> crate::field::panel_gemm::PanelRoute {
        crate::field::panel_gemm::PanelRoute::Generic
    }

    /// Hook that computes `out ← alpha · a · b + beta · out` through
    /// base-field products of coefficient panels when
    /// [`crate::field::panel_gemm::panel_route`] selects them under
    /// `threshold`, returning `true`; the default declines with `false`,
    /// leaving `out` untouched. The four extension carriers enable it through
    /// [`crate::field::panel_gemm::PanelCarrier`]; builds under
    /// `cfg(verify_lean)` keep this default. `record_observations` propagates
    /// the caller's observation policy through the base products.
    #[doc(hidden)]
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn try_panel_gemm<A, B>(
        _: Routes,
        alpha: &Self,
        a: &A,
        b: &B,
        beta: &Self,
        out: &mut crate::field::matrix::MatViewMut<'_, Self>,
        threshold: crate::field::panel_gemm::PanelThreshold,
        record_observations: bool,
    ) -> bool
    where
        A: crate::matrix_like::MatrixLike<Self> + ?Sized,
        B: crate::matrix_like::MatrixLike<Self> + ?Sized,
    {
        let _ = (alpha, a, b, beta, out, threshold, record_observations);
        false
    }

    /// Offers an owned panel product into an output initialized from the input
    /// field's `zero`. A lent part supplies the immediate base's panel storage.
    /// The default delegates to the fused panel hook.
    ///
    /// # Panics
    ///
    /// A panel implementation may panic on a shape or field mismatch or
    /// if forced evaluation requires more prime-subfield points.
    #[doc(hidden)]
    #[cfg(not(verify_lean))]
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn try_panel_gemm_owned<A, B>(
        choice: Routes,
        a: &A,
        b: &B,
        zero: &Self,
        out: &mut crate::field::matrix::MatViewMut<'_, Self>,
        threshold: crate::field::panel_gemm::PanelThreshold,
        record_observations: bool,
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    ) -> bool
    where
        A: crate::matrix_like::MatrixLike<Self> + ?Sized,
        B: crate::matrix_like::MatrixLike<Self> + ?Sized,
    {
        let _ = scratch;
        Self::try_panel_gemm(
            choice,
            &zero.one_like(),
            a,
            b,
            zero,
            out,
            threshold,
            record_observations,
        )
    }

    crate::field::panel_gemm::elimination_panel_hook!(default);

    /// Supplies the buffers of the whole-product hooks for a call whose
    /// caller lends none; the hooks allocate their own for `None`. The
    /// default lends none, for fields whose hooks draw no buffers from a part.
    /// The binary fields lend the calling thread's bounded field part, kept
    /// only if a hook materializes it. `Fp` draws from the thread's prime GEMM
    /// scratch.
    #[doc(hidden)]
    #[inline]
    fn with_gemm_scratch<R>(
        f: impl FnOnce(Option<&mut crate::field::panel_gemm::WorkspacePart>) -> R,
    ) -> R {
        f(None)
    }

    /// Supplies scratch for a panel product over this immediate base field.
    /// The default shares the calling thread's idle panel buffers with
    /// elimination, and with ordinary panel products under an explicit
    /// positive retention bound.
    /// See [`crate::field::panel_gemm::release_thread_scratch`] for the
    /// capacity rule, tuning override, and idle memory bounds.
    #[cfg(not(verify_lean))]
    fn with_panel_workspace<R>(
        product: impl FnOnce(&mut crate::field::panel_gemm::PanelWorkspace<Self>) -> R,
    ) -> R {
        crate::field::panel_gemm::with_panel_parts::<Self, _>(product)
    }

    /// Runs independent matrix products over this base field in the caller's
    /// Rayon pool. With `parallel`, set this to
    /// `Some(gf2_core::reference::parallel_base_products)` to use the shared
    /// batch kernel with the caller's choices.
    #[doc(hidden)]
    #[cfg(not(verify_lean))]
    const CONCURRENT_PANEL_PRODUCTS: Option<crate::field::panel_gemm::PanelProductBatch<Self>> =
        None;

    /// Evaluates and folds the panels of a concurrent product in the caller's
    /// Rayon pool.
    #[doc(hidden)]
    #[cfg(not(verify_lean))]
    const CONCURRENT_PANEL_EVALUATION: Option<
        crate::field::panel_gemm::PanelEvaluationBatch<Self>,
    > = None;

    /// The byte residues and row-panel product of this field's whole product
    /// at shape `m × k` by `k × n`, when it is a byte-lane product of a prime
    /// field. Compact evaluation in [`crate::field::panel_gemm::panel_gemm`]
    /// runs on them. The default declines.
    #[doc(hidden)]
    #[cfg(not(verify_lean))]
    #[inline]
    fn compact_residues(
        _: Routes,
        m: usize,
        k: usize,
        n: usize,
    ) -> Option<crate::field::panel_gemm::CompactResidues<Self>> {
        let _ = (m, k, n);
        None
    }

    /// Non-allocating whole-product capability and lane width at shape
    /// `m × k` by `k × n`. Classical eligibility preserves the opt-in for
    /// contiguous scratch and blocked solves; panel eligibility offers the
    /// strided panel hook under its own caller-selected threshold. The lane
    /// width describes the owned product, including kernels that do not opt
    /// into the fused classical route. The default uses scalar per-cell work.
    #[doc(hidden)]
    #[inline]
    fn gemm_capability(
        _: Routes,
        m: usize,
        k: usize,
        n: usize,
    ) -> crate::field::panel_gemm::GemmCapability {
        let _ = (m, k, n);
        crate::field::panel_gemm::GemmCapability::PER_CELL
    }

    /// Resolves the capability for operands in this element's field context.
    /// Statically configured carriers use their type-level capability.
    #[doc(hidden)]
    #[inline]
    fn gemm_capability_for(
        &self,
        choice: Routes,
        m: usize,
        k: usize,
        n: usize,
    ) -> crate::field::panel_gemm::GemmCapability {
        Self::gemm_capability(choice, m, k, n)
    }

    /// Minimum right-hand-side width for automatic blocked triangular solves.
    /// A forced [`TriangularPanel`](crate::reference::TriangularPanel) blocks at any width.
    #[doc(hidden)]
    #[inline]
    fn trsm_blocked_min_rhs(&self) -> usize {
        1
    }

    /// Hook returning a reducer that holds packed basis columns and computes
    /// `(residual, coeffs)` with `residual = v − Σ coeffs[j]·basis[j]` for
    /// cyclic decomposition; `None` (the default) sends the caller to the
    /// scalar reduction. The reducer lives as long as `Self` does.
    /// The reducer stays on the calling thread. Pass the operation's
    /// [`Routes`] through to nested basis reduction and row updates.
    #[doc(hidden)]
    #[inline]
    fn try_make_basis_reducer<'a>(
        _: Routes,
        n: usize,
    ) -> Option<Box<dyn crate::field::matrix::BasisReducer<Self> + 'a>>
    where
        Self: 'a,
    {
        let _ = n;
        None
    }

    /// Hook returning a [`crate::field::matrix::ChainPolyArith`] handle for
    /// the chain-polynomial updates of cyclic decomposition; `None` (the
    /// default) sends the caller to the `FieldPoly` path. The handle lives as
    /// long as `Self` does.
    /// The handle stays on the calling thread. Implementations need no
    /// `Send` bound beyond that of the field elements. It keeps the table
    /// budget of the operation's [`Routes`].
    #[doc(hidden)]
    #[inline]
    fn try_make_chain_poly_arith<'a>(
        _: Routes,
        n: usize,
    ) -> Option<Box<dyn crate::field::matrix::ChainPolyArith<Self> + 'a>>
    where
        Self: 'a,
    {
        let _ = n;
        None
    }

    /// Non-allocating probe for
    /// [`try_make_chain_poly_arith`](Self::try_make_chain_poly_arith).
    /// Defaults to `false`.
    #[doc(hidden)]
    #[inline]
    fn chain_poly_arith_available() -> bool {
        false
    }

    /// Scales all entries of `y` in place by `a`. Return `true` after
    /// updating the slice, or leave it unchanged and return `false`.
    #[doc(hidden)]
    #[inline]
    fn try_simd_scale(_y: &mut [Self], _a: &Self) -> bool {
        false
    }

    /// Hook for an accelerated `y[i] += a · x[i]`. Returns `true` when `y` is
    /// updated and `false` (the default) when the caller should run the
    /// scalar loop. An override declines operands of differing
    /// [`resource_policy`](Self::resource_policy) before any optional table
    /// access, so the caller offers the update ahead of its policy scan.
    #[doc(hidden)]
    #[inline]
    fn try_simd_axpy(_: Routes, y: &mut [Self], a: &Self, x: &[Self]) -> bool {
        let _ = (y, a, x);
        false
    }

    /// The lent-workspace form of [`try_simd_axpy`](Self::try_simd_axpy):
    /// base-field products run on the lent part, and `None` draws
    /// [`with_gemm_scratch`](Self::with_gemm_scratch). The pairing follows
    /// [`try_panel_gemm_owned`](Self::try_panel_gemm_owned). A field whose
    /// axpy runs base-field products overrides this method and forwards
    /// `try_simd_axpy` to it with `None`; any other field overrides only
    /// `try_simd_axpy`, which the default here delegates to.
    #[doc(hidden)]
    #[inline]
    fn try_simd_axpy_with_workspace(
        choice: Routes,
        y: &mut [Self],
        a: &Self,
        x: &[Self],
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    ) -> bool {
        let _ = scratch;
        Self::try_simd_axpy(choice, y, a, x)
    }

    /// Packs the row-major `m × k` matrix `a` once and returns a
    /// handle for repeated matrix-vector products; `None` (the default)
    /// means the field has no packed path. The handle owns its packed copy
    /// and lives as long as `Self` does. The caller supplies exactly `m * k`
    /// entries. Use [`crate::field::matrix::PackedMatvec::matvec_with_route`]
    /// to select an alternate packed route when the handle supports it.
    /// The handle stays on the calling thread. Implementations need no
    /// `Send` bound beyond that of the field elements.
    #[inline]
    fn try_prepack_matvec<'a>(
        a: &[Self],
        m: usize,
        k: usize,
    ) -> Option<Box<dyn crate::field::matrix::PackedMatvec<Self> + 'a>>
    where
        Self: 'a,
    {
        let _ = (a, m, k);
        None
    }

    /// Hook for a whole matrix-vector product `out = A · x`, with `a` the
    /// `m × k` row-major matrix, `x` of length `k` and `out` of length `m`.
    /// Returns `true` when `out` is populated and `false` (the default) when
    /// the caller should take the per-row path. Only fields with a
    /// [`zero_hint`](Self::zero_hint) are offered a product.
    #[doc(hidden)]
    #[inline]
    fn try_simd_matvec(a: &[Self], x: &[Self], m: usize, k: usize, out: &mut [Self]) -> bool {
        let _ = (a, x, m, k, out);
        false
    }

    /// Computes the rows `rows` of the CSR matrix `A` times the row-major `rhs`
    /// of `width` columns with a table-free kernel, before the policies of all
    /// entries are known. `handles` are `left`, an entry of `A`, and `right`, an
    /// entry of `rhs`.
    ///
    /// The kernel accepts an entry of either operand under any handle that
    /// agrees with `left` in field, policy and scalar request; a separately
    /// constructed equal field does. Entries that share the handle of `left` or
    /// `right` cost a comparison each. It reads no optional table, slot or
    /// tuning, never panics on a foreign entry and always completes its rows.
    ///
    /// `csr` holds the row pointers, column indices and values of the whole
    /// matrix, in the shape of [`try_simd_spmm`](Self::try_simd_spmm). `out`
    /// holds the `rows.len() * width` cells of the wanted rows. An empty range
    /// reads no entry and tells whether a kernel exists for the handles.
    ///
    /// The caller must give every cell of `out` the handle of `left`, which marks the
    /// result whichever handles were accepted. The kernel writes only the
    /// values of the cells and touches no reference count, so a cell under
    /// another handle would keep it and present the value under that field and
    /// policy.
    ///
    /// A product computed in parts is valid when every part is
    /// [`Matched`](RowsOutcome::Matched).
    #[doc(hidden)]
    #[inline]
    fn try_one_policy_rows_unchecked(
        csr: (&[usize], &[usize], &[Self]),
        rhs: &[Self],
        width: usize,
        handles: (&Self, &Self),
        rows: Range<usize>,
        out: &mut [Self],
    ) -> RowsOutcome {
        let _ = (csr, rhs, width, handles, rows, out);
        RowsOutcome::Declined
    }

    /// Writes the linear combination `Σ factor · row` of `terms` to `out` with
    /// a table-free kernel, for terms whose policies all agree. Returns `false`
    /// without a kernel, when the policy has prepared a table for products, and
    /// when an entry differs from the first factor in field or scalar request;
    /// `out` then holds unspecified elements.
    ///
    /// # Panics
    ///
    /// May panic if a row differs in length from `out`.
    #[doc(hidden)]
    #[inline]
    fn try_one_policy_combination<const N: usize>(
        terms: [(&Self, &[Self]); N],
        out: &mut [Self],
    ) -> bool {
        let _ = (terms, out);
        false
    }

    /// Hook for a whole sparse matrix-vector product `out = A · x`, with `A`
    /// in CSR form as in [`try_simd_spmm`](Self::try_simd_spmm). Returns
    /// `true` when `out` is populated. Returning `false` (the default) leaves
    /// `out` unchanged: the per-row path of the caller then relies on the
    /// zeros it stored for the empty rows.
    #[doc(hidden)]
    #[inline]
    fn try_simd_spmv(
        csr: (&[usize], &[usize], &[Self]),
        x: &[Self],
        out: &mut [Self],
        strips: crate::reference::RowStrips,
    ) -> bool {
        let _ = (csr, x, out, strips);
        false
    }

    /// Hook for a whole sparse-times-dense product `out = A · B`, with `A` in
    /// CSR form (row offsets of length `m + 1`, column indices and entries
    /// of length `nnz`), `b` a row-major matrix of `n` columns and `out` the
    /// `m × n` row-major destination. Returns `true` when `out` is populated.
    /// After `false` (the default) `out` may hold any elements of the field:
    /// the per-row path of the caller sets every cell, those of empty rows
    /// included.
    #[doc(hidden)]
    #[inline]
    fn try_simd_spmm(
        csr: (&[usize], &[usize], &[Self]),
        b: &[Self],
        n: usize,
        out: &mut [Self],
        strips: crate::reference::RowStrips,
    ) -> bool {
        let _ = (csr, b, n, out, strips);
        false
    }

    /// Word products of one native multiplication, for the sparse row split.
    /// Unless the native basis is forced, include the upper bound for any
    /// configured flat presentation. Preflight rounds a capped estimate
    /// up so that only the selected route can reject a split in that case.
    /// This query reads only field and backend metadata.
    #[doc(hidden)]
    #[inline]
    fn product_units<const PREFLIGHT: bool>(
        &self,
        _tower: crate::reference::TowerPresentation,
    ) -> usize {
        1
    }

    /// Hook for the base-field minimal polynomial of the square matrix `a`,
    /// computed using extension-field Wiedemann projections. An override may
    /// return a monic divisor of the minimal polynomial once its degree equals
    /// `a.rows()` or it has been verified to annihilate `a`. Either condition
    /// proves equality. Returning `None` (the default) selects the base-field path.
    #[doc(hidden)]
    #[inline]
    fn try_extension_wiedemann_minpoly(
        _: Routes,
        a: &crate::field::matrix::FieldMatrix<Self>,
    ) -> Option<crate::field::poly::FieldPoly<Self>> {
        let _ = a;
        None
    }

    /// Maximum number of wide-type additions before reduction is required to avoid overflow.
    ///
    /// Returns `usize::MAX` if overflow is impossible (e.g., binary fields where addition is XOR).
    /// Dot-product implementations use this to chunk their work.
    fn max_unreduced_additions() -> usize;

    /// Hook for a panelized PLE base case on the column window
    /// `[col_lo, col_hi)` of the `m`-row, `parent_cols`-column row-major
    /// `matrix`.
    ///
    /// On `Some(rank)` the window holds the in-place PLE compact storage in
    /// the convention of `crate::field::ple::ple_base_direct`, row swaps are
    /// applied to whole rows of `matrix` and recorded in `perm` (length `m`),
    /// and absolute pivot column indices are pushed to `pivot_cols` left to
    /// right. `None` (the default) sends the caller to `ple_base_direct`.
    /// Unless the type fixes field and policy, the hook compares both over all
    /// entries of the window, and declines entries that differ, before it
    /// writes or reads an optional table.
    /// `scratch` is as in
    /// [`try_simd_schur_update`](Self::try_simd_schur_update).
    #[doc(hidden)]
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn try_simd_ple_panel_base(
        product: Gf256Product,
        matrix: &mut [Self],
        parent_cols: usize,
        m: usize,
        col_lo: usize,
        col_hi: usize,
        perm: &mut [usize],
        pivot_cols: &mut Vec<usize>,
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    ) -> Option<usize> {
        let _ = (
            product,
            matrix,
            parent_cols,
            m,
            col_lo,
            col_hi,
            perm,
            pivot_cols,
            scratch,
        );
        None
    }

    /// Returns the registered [panel lane](Self::try_simd_ple_panel_base)
    /// in constant time without allocation or panics, or `None` (the
    /// default) when there is none. A runtime field needs a sample element
    /// to identify its field.
    #[doc(hidden)]
    #[inline]
    fn simd_ple_panel_lane(_product: Gf256Product, _sample: Option<&Self>) -> Option<PlePanelLane> {
        None
    }

    /// Sets `self` to `self + a * b`.
    ///
    /// `scratch` is working storage. On return it holds unspecified contents,
    /// which a representation that owns heap storage may leave outside its
    /// element invariants, so it is a field value again only after it is
    /// assigned, for example through `clone_from`. Such a representation
    /// forms the product in it, so a loop that keeps one scratch element
    /// reaches no allocator once that element has served a call. The default
    /// ignores `scratch`.
    ///
    /// # Panics
    ///
    /// Wherever `+` and `*` panic for these operands.
    #[inline]
    fn mul_add_assign(&mut self, a: &Self, b: &Self, scratch: &mut Self) {
        let _ = scratch;
        *self += a.clone() * b;
    }

    /// Sets `self` to `-self`, in place for a representation that owns heap
    /// storage.
    #[inline]
    fn neg_assign(&mut self) {
        *self = -self.clone();
    }

    /// Adds the multiplicative identity to `self`, in place for a
    /// representation that owns heap storage.
    #[inline]
    fn add_one_assign(&mut self) {
        let one = self.one_like();
        *self += &one;
    }
}

/// Extension of [`FiniteField`] for types that are `Copy` and have zero-cost identity constructors.
///
/// This is appropriate for fields with compile-time-known parameters (const generics or
/// zero-sized config types), where elements don't carry runtime field context.
pub trait ConstField: FiniteField + Copy {
    /// Returns the additive identity (zero).
    fn zero() -> Self;

    /// Returns the multiplicative identity (one).
    fn one() -> Self;

    /// Returns the number of elements in the field.
    ///
    /// # Panics
    ///
    /// Impls are permitted to panic when the order exceeds `u128::MAX` —
    /// for example, `Gf2mWide<N, Cfg>` with `Cfg::M >= 128`. Callers that
    /// need a non-panicking width probe should use [`Self::order_log2`].
    fn order() -> u128;

    /// Returns `floor(log2(order))`.
    ///
    /// The default computes `Self::order().ilog2()` and panics when `order()`
    /// does; an impl whose order exceeds `u128::MAX` must override it.
    fn order_log2() -> u32 {
        Self::order().ilog2()
    }
}

/// Blanket-implemented convenience methods for all [`FiniteField`] types.
pub trait FiniteFieldExt: FiniteField {
    /// Computes `self * self`.
    fn square(&self) -> Self {
        self.clone() * self.clone()
    }

    /// Computes `self^exp` using square-and-multiply.
    ///
    /// # Complexity
    ///
    /// O(log exp) field multiplications.
    fn pow(&self, exp: u64) -> Self {
        if exp == 0 {
            return self.one_like();
        }

        let mut result = self.one_like();
        let mut base = self.clone();
        let mut e = exp;

        while e > 0 {
            if e & 1 == 1 {
                result = result * base.clone();
            }
            e >>= 1;
            if e > 0 {
                base = base.clone() * base.clone();
            }
        }

        result
    }

    /// Computes the k-th iterated Frobenius endomorphism: `self^(p^k)`.
    ///
    /// # Panics
    ///
    /// Panics if `p^k` overflows `u64`.
    fn frobenius(&self, k: usize) -> Self
    where
        Self::Characteristic: Into<u64>,
    {
        let p: u64 = self.characteristic().into();
        let mut exp = 1u64;
        for _ in 0..k {
            exp = exp.checked_mul(p).expect("Frobenius exponent overflow");
        }
        self.pow(exp)
    }
}

impl<T: FiniteField> FiniteFieldExt for T {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gf2m::Gf2mField;

    fn generic_field_test<F: FiniteField>(a: F, b: F) {
        assert_eq!(a.clone() + b.clone(), b.clone() + a.clone());
        assert_eq!(a.clone() * b.clone(), b.clone() * a.clone());

        let zero = a.zero_like();
        assert_eq!(a.clone() + zero.clone(), a);

        let one = a.one_like();
        assert_eq!(a.clone() * one.clone(), a);

        assert!((a.clone() - a.clone()).is_zero());

        if !a.is_zero() {
            let inv = a.inv().expect("non-zero element has inverse");
            assert!((a.clone() * inv).is_one());
        }

        assert!(zero.inv().is_none());
    }

    #[test]
    fn test_generic_field_gf16() {
        let field = Gf2mField::new(4, 0b10011);
        generic_field_test(field.element(5), field.element(3));
        generic_field_test(field.element(0), field.element(7));
        generic_field_test(field.element(1), field.element(15));
    }

    #[test]
    fn test_generic_field_gf256() {
        let field = Gf2mField::gf256();
        generic_field_test(field.element(0x53), field.element(0xCA));
    }

    // Expected values: `@/citation/SageMath2026`, GF(2^4) with modulus x^4+x+1.
    #[test]
    fn test_square_gf16() {
        let field = Gf2mField::new(4, 0b10011);

        assert_eq!(field.element(5).square(), field.element(2));
        assert_eq!(field.element(10).square(), field.element(8));
    }

    #[test]
    fn test_pow_gf16() {
        let field = Gf2mField::new(4, 0b10011);

        assert_eq!(field.element(3).pow(5), field.element(6));
        assert_eq!(field.element(7).pow(10), field.element(7));
        assert_eq!(field.element(9).pow(13), field.element(4));
        assert_eq!(field.element(13).pow(4), field.element(11));
        // Fermat: pow(6, 15) = 1
        assert_eq!(field.element(6).pow(15), field.element(1));
        assert_eq!(field.element(5).pow(0), field.element(1));
        assert_eq!(field.element(1).pow(0), field.element(1));
    }

    #[test]
    fn test_frobenius_gf16() {
        let field = Gf2mField::new(4, 0b10011);

        assert_eq!(field.element(5).frobenius(1), field.element(2));
        assert_eq!(field.element(5).frobenius(2), field.element(4));
        assert_eq!(field.element(7).frobenius(1), field.element(6));
        assert_eq!(field.element(10).frobenius(1), field.element(8));
    }

    #[test]
    fn test_gf256_inv() {
        let field = Gf2mField::gf256();
        let a = field.element(0x53);
        let inv = a.inv().unwrap();
        assert!((a * inv).is_one());
    }

    #[test]
    fn test_gf256_pow() {
        let field = Gf2mField::gf256();
        // Fermat: a^255 = 1 for any non-zero a
        assert!(field.element(0x53).pow(255).is_one());
        let a = field.element(0x53);
        let a2 = a.square();
        let a4 = a2.square();
        assert_eq!(a.pow(7), a.clone() * a2 * a4);
    }

    #[test]
    fn test_gf256_square() {
        let field = Gf2mField::gf256();
        let a = field.element(0x53);
        assert_eq!(a.square(), a.clone() * a);
    }

    #[test]
    fn test_characteristic_and_extension() {
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(5);
        assert_eq!(a.characteristic(), 2u64);
        assert_eq!(a.extension_degree(), 4);
    }

    #[test]
    fn test_wide_roundtrip() {
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(7);
        let wide = a.to_wide();
        let back = <crate::gf2m::Gf2mElement as FiniteField>::reduce_wide(&wide);
        assert_eq!(back, a);
    }

    #[test]
    fn test_addassign() {
        let field = Gf2mField::new(4, 0b10011);
        let mut a = field.element(5);
        let b = field.element(3);
        a += b;
        assert_eq!(a, field.element(5 ^ 3));
    }

    #[test]
    fn test_addassign_ref() {
        let field = Gf2mField::new(4, 0b10011);
        let mut a = field.element(5);
        let b = field.element(3);
        a += &b;
        assert_eq!(a, field.element(5 ^ 3));
        assert_eq!(b.value(), 3);
    }

    #[test]
    fn test_mixed_receiver_ops() {
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(5);
        let b = field.element(3);

        assert_eq!(a.clone() + &b, &a + &b);
        assert_eq!(a.clone() - &b, &a - &b);
        assert_eq!(a.clone() * &b, &a * &b);
        assert_eq!(a.clone() / &b, &a / &b);
    }
}
