//! Multi-word `GF(2^M)` elements backed by a fixed-size `[u64; N]` array:
//! [`Gf2mWide`] is the const-generic, stack-allocated analogue of
//! [`crate::gf2m::Gf2mElement_`]. Elements are `Copy` and carry their
//! configuration at the type level via a zero-sized [`Gf2mWideConfig`] marker.

use crate::field::resources::{
    Ordinary, Rebound, Resolution, ResourceMarker, ResourcePolicy, TablePermit,
};
use crate::field::FiniteField;
use gf2_kernels_simd::gf2m_wide::ClmulWideLane;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::ops::{Add, AddAssign, Div, Mul, MulAssign, Neg, Sub, SubAssign};

use super::barrett::BarrettReducerWide;
use super::newton_john::TypeWitness;
use super::wide_config::{scalar_dispatch, Gf2mWideConfig};

#[cfg(test)]
mod policy_tests;
#[cfg(test)]
mod product_tests;
mod split;
mod two_word;
#[cfg(not(verify_lean))]
pub(crate) use split::release_split_scratch;
#[cfg(feature = "test-support")]
pub use split::split_scratch_bytes;
pub use split::{
    clmul_slice, clmul_slice_overwrite, clmul_slice_overwrite_with, clmul_slice_with, ClmulSplit,
};

fn admits_padded_product(
    routes: crate::reference::Routes,
    m: usize,
    k: usize,
    n: usize,
    strip: usize,
) -> bool {
    use crate::tuning;
    m > 0
        && k > 0
        && n > 0
        && n < strip
        && tuning::admit_skinny_output(
            (m, k, n),
            tuning::skinny_output(routes),
            gf256_skinny_output_params(strip, k, m.saturating_mul(k)),
        )
}

fn gf256_skinny_output_params(
    strip: usize,
    inner: usize,
    left_len: usize,
) -> crate::tuning::SkinnyOutputParams {
    crate::tuning::SkinnyOutputParams {
        // The padding comparison in @/issue/e5797469 is the example.
        auto_enabled: true,
        min_rows: 1,
        min_inner: 1,
        // One padded vector pass costs the same for every live column count,
        // while the scalar tail pays per live column over the inner dimension.
        min_cols: 1,
        max_cols: strip - 1,
        cols_per_group: strip,
        bytes_per_group: strip,
        resident_depth: inner,
        padded_output: true,
        max_bytes: left_len,
    }
}

/// A fixed-width element of `GF(2^M)` stored as `N` little-endian `u64` words.
///
/// Bit `i` of the element lives at `words[i >> 6] >> (i & 63) & 1`. `Cfg`
/// encodes the extension degree and the defining polynomial as compile-time
/// constants; see [`Gf2mWideConfig`] for its contract.
///
/// By default, one-word fields of degrees 2 through 8 use indexed byte
/// tables for inversion and matrix operations. The trailing [`ResourceMarker`]
/// selects a [`ResourcePolicy`]. Use [`FiniteField::prepare_resources`]
/// to move shared setup before first use or [`Prohibited`](crate::field::resources::Prohibited)
/// to exclude these tables throughout generic operations.
///
/// Single-word dense products at degrees 2 through 8 share the byte carrier's
/// blocked product. Degrees 2 through 7 try Newton–John first. Degrees 9
/// through 64 use [sliced Karatsuba](crate::field::matrix::gemm) on eligible
/// shapes. The direct route at degrees 16 and 32 uses the panelized SIMD kernel
/// when available, with a scalar fallback. At eligible fused-update sizes, the word kernel
/// handles Schur products in blocked elimination. Two-word products
/// accumulate unreduced dots and reduce once per output element. So do dot
/// products, dense and sparse matrix-vector products and sparse-times-dense
/// products on one word, and sparse matrix-vector and sparse-times-dense
/// products on two words.
///
/// # Invariants
///
/// Bits at positions `>= Cfg::M` in the top word must be zero. This
/// module's constructors (except [`Gf2mWide::from_words_unchecked`]) and mutating
/// operators preserve this invariant automatically.
pub struct Gf2mWide<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker = Ordinary> {
    words: [u64; N],
    _marker: PhantomData<fn() -> (Cfg, R)>,
}

// `Copy` / `Clone` / `PartialEq` / `Hash` are written by hand to keep `Cfg`, a
// ZST marker, off their bounds.

impl<Cfg: Gf2mWideConfig<1>, From: ResourceMarker, To: ResourceMarker> Rebound<To>
    for Gf2mWide<1, Cfg, From>
{
    type Field = Gf2mWide<1, Cfg, To>;

    fn rebound(self) -> Self::Field {
        Gf2mWide::from_words_unchecked(self.words)
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Copy for Gf2mWide<N, Cfg, R> {}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Clone for Gf2mWide<N, Cfg, R> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> PartialEq for Gf2mWide<N, Cfg, R> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.words == other.words
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Eq for Gf2mWide<N, Cfg, R> {}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Hash for Gf2mWide<N, Cfg, R> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.words.hash(state);
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> fmt::Debug for Gf2mWide<N, Cfg, R> {
    /// Formats the element as `GF(2^M):0x<words in little-endian-limb order>`.
    ///
    /// Words are printed from `words[0]` (lowest-order limb) to `words[N-1]`
    /// (highest-order limb), separated by underscores. Within each word the
    /// hex is standard (high nibble first). The top word is not zero-padded
    /// when `M` is not a multiple of 64, so the width of the last group may
    /// vary.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_gf2m_wide(f, Cfg::M, &self.words)
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> fmt::Display
    for Gf2mWide<N, Cfg, R>
{
    /// Formats the element as `GF(2^M):0x<words in little-endian-limb order>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_gf2m_wide(f, Cfg::M, &self.words)
    }
}

/// Shared implementation for `Display` and `Debug` on `Gf2mWide<N, Cfg, R>`.
///
/// Writes `GF(2^m):0x<word[0]>_<word[1]>_..._<word[N-1]>`, words ordered low to
/// high. All words except the top one are zero-padded to 16 hex digits; the top
/// word is not, because `m` may not be a multiple of 64.
#[inline]
fn fmt_gf2m_wide(f: &mut fmt::Formatter<'_>, m: usize, words: &[u64]) -> fmt::Result {
    write!(f, "GF(2^{}):0x", m)?;
    let n = words.len();
    for (i, w) in words.iter().enumerate() {
        if i > 0 {
            write!(f, "_")?;
        }
        if i == n - 1 {
            write!(f, "{:x}", w)?;
        } else {
            write!(f, "{:016x}", w)?;
        }
    }
    Ok(())
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Gf2mWide<N, Cfg, R> {
    /// Constructs an element directly from tail-masked `words`.
    ///
    /// For fast paths that re-pack the output of an operation known to be
    /// tail-masked; [`Gf2mWide::new`] masks arbitrary input.
    ///
    /// # Precondition
    ///
    /// Every bit of `words` at position `>= Cfg::M` is zero. Debug builds
    /// check this; in release builds a violation gives unspecified
    /// mathematical results.
    ///
    /// # Panics
    ///
    /// In debug builds, panics if the precondition is violated.
    #[inline]
    pub const fn from_words_unchecked(words: [u64; N]) -> Self {
        // `tail_is_masked` keeps this check const-evaluable.
        debug_assert!(
            Self::tail_is_masked(&words),
            "Gf2mWide::from_words_unchecked: input has non-zero bits at positions >= M; \
             use Gf2mWide::new to mask the tail automatically"
        );
        Gf2mWide {
            words,
            _marker: PhantomData,
        }
    }

    /// Constructs an element from `words`, masking any bits at positions
    /// `>= Cfg::M` to zero.
    #[inline]
    pub fn new(mut words: [u64; N]) -> Self {
        Self::mask_tail_in_place(&mut words);
        Gf2mWide {
            words,
            _marker: PhantomData,
        }
    }

    /// Returns the additive identity (the zero polynomial).
    #[inline]
    pub const fn zero() -> Self {
        Gf2mWide {
            words: [0u64; N],
            _marker: PhantomData,
        }
    }

    /// Returns the multiplicative identity (the constant polynomial 1).
    ///
    /// # Panics
    ///
    /// Panics if `N == 0`.
    #[inline]
    pub fn one() -> Self {
        assert!(N >= 1, "Gf2mWide requires N >= 1");
        let mut words = [0u64; N];
        words[0] = 1;
        Gf2mWide {
            words,
            _marker: PhantomData,
        }
    }

    /// Constructs an element whose low word is `v` and all higher words
    /// are zero, with the tail above bit `M` masked off.
    #[inline]
    pub fn from_u64(v: u64) -> Self {
        let mut words = [0u64; N];
        if N >= 1 {
            words[0] = v;
        }
        // Tail-mask in case M < 64.
        Self::mask_tail_in_place(&mut words);
        Gf2mWide {
            words,
            _marker: PhantomData,
        }
    }

    /// Returns the underlying `[u64; N]` representation.
    ///
    /// Bit `i` of the element lives at `words[i >> 6] >> (i & 63) & 1`.
    #[inline]
    pub fn words(&self) -> &[u64; N] {
        &self.words
    }

    /// Returns the coefficient of `x^i` in the polynomial representation.
    ///
    /// # Panics
    ///
    /// Panics if `i >= Cfg::M`.
    #[inline]
    pub fn bit(&self, i: usize) -> bool {
        assert!(
            i < Cfg::M,
            "Gf2mWide::bit: index {} out of range for GF(2^{})",
            i,
            Cfg::M
        );
        (self.words[i >> 6] >> (i & 63)) & 1 == 1
    }

    /// Returns `true` iff every coefficient is zero.
    #[inline]
    pub fn is_zero(&self) -> bool {
        self.words.iter().all(|w| *w == 0)
    }

    /// Returns `true` iff the element equals the multiplicative identity.
    #[inline]
    pub fn is_one(&self) -> bool {
        if N == 0 {
            return false;
        }
        self.words[0] == 1 && self.words[1..].iter().all(|w| *w == 0)
    }

    /// Computes the mask that selects bits `[0, M - 64 * (N - 1))` of the
    /// top word. Bits above this mask are the "tail" that must always be
    /// zero in reduced elements.
    #[inline]
    const fn top_word_mask() -> u64 {
        let bits_in_top = Cfg::M - 64 * (N - 1);
        // `bits_in_top` lies in `1..=64` by the `64 * (N - 1) < M <= 64 * N`
        // contract; 64 takes the branch because `1u64 << 64` overflows.
        if bits_in_top >= 64 {
            u64::MAX
        } else {
            (1u64 << bits_in_top) - 1
        }
    }

    /// Zeros bits at positions `>= Cfg::M` in the top word in place.
    #[inline]
    fn mask_tail_in_place(words: &mut [u64; N]) {
        if N == 0 {
            return;
        }
        let top = N - 1;
        words[top] &= Self::top_word_mask();
    }

    /// Const-evaluable check that `words` has no bits at positions
    /// `>= Cfg::M`.
    ///
    /// Lets the `debug_assert!` in [`Gf2mWide::from_words_unchecked`] stay `const fn`.
    #[inline]
    const fn tail_is_masked(words: &[u64; N]) -> bool {
        if N == 0 {
            // An `N == 0` config is ill-formed; treat any tail as "masked"
            // rather than emitting a false positive panic here.
            return true;
        }
        let top = N - 1;
        (words[top] & !Self::top_word_mask()) == 0
    }
}

#[allow(clippy::suspicious_arithmetic_impl)]
impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Add for &Gf2mWide<N, Cfg, R> {
    type Output = Gf2mWide<N, Cfg, R>;

    #[inline]
    fn add(self, rhs: Self) -> Self::Output {
        let mut words = self.words;
        for (w, r) in words.iter_mut().zip(rhs.words.iter()) {
            *w ^= *r;
        }
        // XOR of two tail-masked operands is tail-masked; no need to
        // re-mask.
        Gf2mWide {
            words,
            _marker: PhantomData,
        }
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Add for Gf2mWide<N, Cfg, R> {
    type Output = Gf2mWide<N, Cfg, R>;

    #[inline]
    fn add(mut self, rhs: Self) -> Self::Output {
        self += &rhs;
        self
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Add<&Gf2mWide<N, Cfg, R>>
    for Gf2mWide<N, Cfg, R>
{
    type Output = Gf2mWide<N, Cfg, R>;

    #[inline]
    fn add(mut self, rhs: &Gf2mWide<N, Cfg, R>) -> Self::Output {
        self += rhs;
        self
    }
}

#[allow(clippy::suspicious_arithmetic_impl)]
impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Sub for &Gf2mWide<N, Cfg, R> {
    type Output = Gf2mWide<N, Cfg, R>;

    #[inline]
    fn sub(self, rhs: Self) -> Self::Output {
        self + rhs
    }
}

#[allow(clippy::suspicious_arithmetic_impl)]
impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Sub for Gf2mWide<N, Cfg, R> {
    type Output = Gf2mWide<N, Cfg, R>;

    #[inline]
    fn sub(mut self, rhs: Self) -> Self::Output {
        self -= &rhs;
        self
    }
}

#[allow(clippy::suspicious_arithmetic_impl)]
impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Sub<&Gf2mWide<N, Cfg, R>>
    for Gf2mWide<N, Cfg, R>
{
    type Output = Gf2mWide<N, Cfg, R>;

    #[inline]
    fn sub(mut self, rhs: &Gf2mWide<N, Cfg, R>) -> Self::Output {
        self -= rhs;
        self
    }
}

#[allow(clippy::suspicious_op_assign_impl)]
impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> AddAssign for Gf2mWide<N, Cfg, R> {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        for (w, r) in self.words.iter_mut().zip(rhs.words.iter()) {
            *w ^= *r;
        }
    }
}

#[allow(clippy::suspicious_op_assign_impl)]
impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> AddAssign<&Gf2mWide<N, Cfg, R>>
    for Gf2mWide<N, Cfg, R>
{
    #[inline]
    fn add_assign(&mut self, rhs: &Gf2mWide<N, Cfg, R>) {
        for (w, r) in self.words.iter_mut().zip(rhs.words.iter()) {
            *w ^= *r;
        }
    }
}

#[allow(clippy::suspicious_op_assign_impl)]
impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> SubAssign<&Gf2mWide<N, Cfg, R>>
    for Gf2mWide<N, Cfg, R>
{
    #[inline]
    fn sub_assign(&mut self, rhs: &Gf2mWide<N, Cfg, R>) {
        *self += rhs;
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Neg for &Gf2mWide<N, Cfg, R> {
    type Output = Gf2mWide<N, Cfg, R>;

    #[inline]
    fn neg(self) -> Self::Output {
        // In characteristic 2, negation is the identity.
        *self
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Neg for Gf2mWide<N, Cfg, R> {
    type Output = Gf2mWide<N, Cfg, R>;

    #[inline]
    fn neg(self) -> Self::Output {
        self
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Gf2mWide<N, Cfg, R> {
    /// Barrett constants of a one-word modulus.
    const WORD_MODULUS: Option<gf2_kernels_simd::gf2m::WordModulus> = if N == 1 {
        Some(gf2_kernels_simd::gf2m::WordModulus::new(
            Cfg::MODULUS[0],
            Cfg::M as u32,
        ))
    } else {
        None
    };

    /// Delayed-reduction sums over a one-word field.
    fn word_dot() -> Option<gf2_kernels_simd::gf2m::WordDot> {
        Some(super::word_dot(
            Self::WORD_MODULUS?,
            scalar_dispatch::<N, Cfg>(),
        ))
    }

    fn word_csr(
        (row_ptr, cols, values): (&[usize], &[usize], &[Self]),
        rhs: &[Self],
        width: usize,
        out: &mut [Self],
        strips: crate::reference::RowStrips,
    ) -> bool {
        let Some(dot) = Self::word_dot() else {
            if N == 2 && !scalar_dispatch::<N, Cfg>() && width > 0 {
                strips.fill_rows(
                    row_ptr,
                    width,
                    width.saturating_mul(3),
                    out,
                    |rows, cells| {
                        Self::two_word_csr(rows, cols, values, rhs, width, cells);
                    },
                );
                return true;
            }
            return false;
        };
        strips.fill_rows(row_ptr, width, width, out, |row_ptr, out| {
            dot.csr(
                row_ptr,
                cols,
                values,
                rhs,
                width,
                out,
                |_| {},
                |_, x| x.words[0],
                |cell, value| *cell = Self::from_u64(value),
            );
        });
        true
    }

    /// The Barrett reducer of `Cfg`, evaluated at compile time for each
    /// monomorphization; a `Cfg` that violates the degree or modulus contract
    /// of [`BarrettReducerWide::new`] fails to compile at its first product.
    const REDUCER: BarrettReducerWide<N> = BarrettReducerWide::new(Cfg::MODULUS, Cfg::M as u32);

    #[cfg(feature = "simd")]
    #[inline]
    fn word_barrett_parameters() -> (u64, u64) {
        // The one-word kernels take the leading bit of both polynomials explicitly.
        let leading = 1u64 << Cfg::M;
        (leading | Self::REDUCER.mu()[0], leading | Cfg::MODULUS[0])
    }

    /// Multiplies two field elements using carry-less multiplication and
    /// Barrett reduction.
    ///
    /// For one limb and degree below 64, a supported host runs the product and
    /// reduction in a single carry-less Barrett kernel unless the
    /// configuration keeps to scalar dispatch. Otherwise the products
    /// use wide carry-less dispatch, with a portable schoolbook fallback.
    /// The reducer is a per-`Cfg` constant and scratch lives on the stack.
    ///
    /// # Complexity
    ///
    /// One fused kernel call on the one-word path; otherwise three `N`-word
    /// carry-less products.
    #[inline]
    pub fn mul_ref(&self, rhs: &Self) -> Self {
        #[cfg(feature = "simd")]
        if N == 1 && Cfg::M < 64 && !scalar_dispatch::<N, Cfg>() {
            if let Some(product) = crate::simd::maybe_gf2m().and_then(|fns| fns.clmul_barrett_fn) {
                let (mu, modulus) = Self::word_barrett_parameters();
                return Self::from_u64(product(
                    self.words[0],
                    rhs.words[0],
                    mu,
                    modulus,
                    Cfg::M as u32,
                ));
            }
        }

        Gf2mWide::from_words_unchecked(mul_with_wide_reducer(
            &Self::REDUCER,
            &self.words,
            &rhs.words,
            scalar_dispatch::<N, Cfg>(),
        ))
    }

    pub(super) const BYTE_PERMIT: Option<TablePermit> = Resolution::of(R::POLICY)
        .admit(N == 1 && Cfg::M >= 2 && Cfg::M <= 8 && !scalar_dispatch::<N, Cfg>());
    pub(super) const BYTE_TABLES: bool = Self::BYTE_PERMIT.is_some();
}

/// The product of `a` and `b` reduced by `reducer`, its three carry-less
/// products held on the portable lanes when `scalar_only`.
#[inline]
pub(crate) fn mul_with_wide_reducer<const N: usize>(
    reducer: &BarrettReducerWide<N>,
    a: &[u64; N],
    b: &[u64; N],
    scalar_only: bool,
) -> [u64; N] {
    // Two rows flatten to the 2N-word product on stable Rust.
    let mut product = [[0u64; N]; 2];
    clmul_wide_dispatch(
        a,
        b,
        product.as_flattened_mut(),
        ProductWrite::Overwrite,
        scalar_only,
    );
    reducer.reduce_slice_routed(product.as_flattened(), scalar_only)
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Mul for &Gf2mWide<N, Cfg, R> {
    type Output = Gf2mWide<N, Cfg, R>;

    #[inline]
    fn mul(self, rhs: Self) -> Self::Output {
        self.mul_ref(rhs)
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Mul for Gf2mWide<N, Cfg, R> {
    type Output = Gf2mWide<N, Cfg, R>;

    #[inline]
    fn mul(self, rhs: Self) -> Self::Output {
        self.mul_ref(&rhs)
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Mul<&Gf2mWide<N, Cfg, R>>
    for Gf2mWide<N, Cfg, R>
{
    type Output = Gf2mWide<N, Cfg, R>;

    #[inline]
    fn mul(self, rhs: &Gf2mWide<N, Cfg, R>) -> Self::Output {
        self.mul_ref(rhs)
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Mul<Gf2mWide<N, Cfg, R>>
    for &Gf2mWide<N, Cfg, R>
{
    type Output = Gf2mWide<N, Cfg, R>;

    #[inline]
    fn mul(self, rhs: Gf2mWide<N, Cfg, R>) -> Self::Output {
        self.mul_ref(&rhs)
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> MulAssign<&Gf2mWide<N, Cfg, R>>
    for Gf2mWide<N, Cfg, R>
{
    #[inline]
    fn mul_assign(&mut self, rhs: &Gf2mWide<N, Cfg, R>) {
        *self = self.mul_ref(rhs);
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Div for &Gf2mWide<N, Cfg, R> {
    type Output = Gf2mWide<N, Cfg, R>;

    /// # Panics
    ///
    /// Panics if `rhs` is zero.
    #[inline]
    fn div(self, rhs: Self) -> Self::Output {
        let inv = rhs.inv().expect("division by zero in Gf2mWide");
        self.mul_ref(&inv)
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Div for Gf2mWide<N, Cfg, R> {
    type Output = Gf2mWide<N, Cfg, R>;

    /// # Panics
    ///
    /// Panics if `rhs` is zero.
    #[inline]
    fn div(self, rhs: Self) -> Self::Output {
        let inv = rhs.inv().expect("division by zero in Gf2mWide");
        self.mul_ref(&inv)
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Div<&Gf2mWide<N, Cfg, R>>
    for Gf2mWide<N, Cfg, R>
{
    type Output = Gf2mWide<N, Cfg, R>;

    /// # Panics
    ///
    /// Panics if `rhs` is zero.
    #[inline]
    fn div(self, rhs: &Gf2mWide<N, Cfg, R>) -> Self::Output {
        let inv = rhs.inv().expect("division by zero in Gf2mWide");
        self.mul_ref(&inv)
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Div<Gf2mWide<N, Cfg, R>>
    for &Gf2mWide<N, Cfg, R>
{
    type Output = Gf2mWide<N, Cfg, R>;

    /// # Panics
    ///
    /// Panics if `rhs` is zero.
    #[inline]
    fn div(self, rhs: Gf2mWide<N, Cfg, R>) -> Self::Output {
        let inv = rhs.inv().expect("division by zero in Gf2mWide");
        self.mul_ref(&inv)
    }
}

#[cfg(not(verify_lean))]
#[derive(Default)]
struct WordGemmWorkspace {
    buffers: [Vec<u64>; 3],
}

#[cfg(not(verify_lean))]
impl crate::field::panel_gemm::RetainedWorkspace for WordGemmWorkspace {
    fn idle_buffer_bytes(&mut self) -> usize {
        self.buffers.iter().map(Vec::capacity).sum::<usize>() * size_of::<u64>()
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> FiniteField
    for Gf2mWide<N, Cfg, R>
{
    type Cells = crate::field::FieldVec<Self>;
    type Characteristic = u64;

    #[inline]
    fn resource_policy(&self) -> ResourcePolicy {
        if N == 1 {
            R::POLICY
        } else {
            ResourcePolicy::Ordinary
        }
    }

    fn prepare_resources(&self) {
        if let Some(permit) = Self::BYTE_PERMIT {
            permit.bound_inverses(Cfg::M, Cfg::MODULUS[0] as u8);
        }
    }

    /// `Wide = Self` because XOR addition over GF(2) never overflows — no
    /// intermediate reduction is required when accumulating sums of products.
    type Wide = Self;

    #[cfg(not(verify_lean))]
    fn simd_ple_panel_lane(_sample: Option<&Self>) -> Option<crate::field::PlePanelLane> {
        super::elimination::panel_lane::<Self>()
    }

    #[cfg(not(verify_lean))]
    fn try_simd_ple_panel_base(
        matrix: &mut [Self],
        parent_cols: usize,
        m: usize,
        col_lo: usize,
        col_hi: usize,
        perm: &mut [usize],
        pivot_cols: &mut Vec<usize>,
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    ) -> Option<usize> {
        Self::simd_ple_panel_lane(None)?;
        assert_eq!(perm.len(), m);
        super::elimination::with_scratch(scratch, (), |(), s| {
            super::elimination::ple_panel(
                TypeWitness::new(),
                matrix,
                parent_cols,
                col_lo..col_hi,
                perm,
                pivot_cols,
                s,
            )
        })
    }

    #[cfg(not(verify_lean))]
    fn try_simd_schur_update(
        routes: crate::reference::Routes,
        a: &crate::field::matrix::MatView<'_, Self>,
        b: &crate::field::matrix::MatView<'_, Self>,
        out: &mut crate::field::matrix::MatViewMut<'_, Self>,
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    ) -> bool {
        if !Self::BYTE_TABLES {
            return false;
        }
        super::newton_john::try_schur(routes, TypeWitness::new(), a, b, out, scratch)
    }

    #[cfg(not(verify_lean))]
    fn try_triangular_leaf<const UPPER: bool>(
        choice: crate::reference::Routes,
        a: &crate::field::matrix::MatView<'_, Self>,
        b: &mut crate::field::matrix::MatViewMut<'_, Self>,
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
        diagonal: crate::field::matrix::UnitDiag,
    ) -> bool {
        if !Self::BYTE_TABLES {
            return false;
        }
        super::elimination::with_scratch(scratch, (), |(), s| {
            super::elimination::triangular::<_, UPPER>(choice.fused_admission, a, b, s, diagonal)
                .is_some()
        })
    }

    #[cfg(not(verify_lean))]
    fn presentation_coordinates(
        &self,
    ) -> Option<impl crate::field::PresentationCoordinates<Self> + '_> {
        Some(crate::field::coordinates::BinaryCoordinates {
            witness: self,
            compatible: |_: &Self, _: &Self| true,
            index: |v: &Self| v.words()[0] as u16,
        })
    }

    fn characteristic(&self) -> u64 {
        2
    }

    fn extension_degree(&self) -> usize {
        Cfg::M
    }

    fn is_zero(&self) -> bool {
        Gf2mWide::is_zero(self)
    }

    fn is_one(&self) -> bool {
        Gf2mWide::is_one(self)
    }

    /// Returns the multiplicative inverse, or `None` for zero.
    ///
    /// Eligible one-word fields use an indexed read after the bounded setup
    /// in [`ResourcePolicy`]. Other configurations compute `self^(2^M - 2)`
    /// with `M - 1` squarings and `M - 2` multiplications for `M >= 2`.
    ///
    /// # Examples
    ///
    /// ```
    /// use gf2_core::field::FiniteField;
    /// use gf2_core::gf2m::{Gf2mWide, Gf2mWideConfig};
    ///
    /// struct Gf2m256TestConfig;
    /// impl Gf2mWideConfig<4> for Gf2m256TestConfig {
    ///     const M: usize = 256;
    ///     const MODULUS: [u64; 4] = [0x425, 0, 0, 0];
    /// }
    ///
    /// // Zero has no inverse.
    /// assert!(Gf2mWide::<4, Gf2m256TestConfig>::zero().inv().is_none());
    ///
    /// // Non-zero element: a * a^(-1) = 1.
    /// let a = Gf2mWide::<4, Gf2m256TestConfig>::from_u64(42);
    /// let inv = a.inv().expect("non-zero element must have inverse");
    /// assert!((a * inv).is_one());
    /// ```
    fn inv(&self) -> Option<Self> {
        if self.is_zero() {
            return None;
        }

        if let Some(permit) = Self::BYTE_PERMIT {
            let inverses = permit.bound_inverses(Cfg::M, Cfg::MODULUS[0] as u8);
            return Some(Self::from_u64(u64::from(
                inverses[usize::from(self.words[0] as u8)],
            )));
        }

        // Left-to-right square-and-multiply for e = 2^M - 2, whose bits M-1..=1 are
        // set and bit 0 is clear. Processing bit M-1 gives `self`; bits M-2..=1
        // each square and multiply; bit 0 only squares.

        let m = Cfg::M;

        let mut result = *self;

        if m >= 2 {
            for _ in 0..m - 2 {
                result = result.mul_ref(&result);
                result = result.mul_ref(self);
            }
        }
        result = result.mul_ref(&result);

        debug_assert!(
            result.mul_ref(self).is_one(),
            "inverse postcondition: inv * self must be 1"
        );

        Some(result)
    }

    fn zero_like(&self) -> Self {
        Self::zero()
    }

    fn one_like(&self) -> Self {
        Self::one()
    }

    #[inline]
    fn zero_hint() -> Option<Self> {
        // Gf2mWide is always ConstField; delegate to the typed zero.
        Some(<Self as crate::field::ConstField>::zero())
    }

    /// Static cardinality hint: `M` (since `|GF(2^M)| = 2^M`). Always
    /// safe — never panics, even for `M >= 128` where
    /// [`crate::field::ConstField::order`] would. See
    /// [`crate::field::FiniteField::cardinality_log2_hint`].
    #[inline]
    fn cardinality_log2_hint() -> Option<u32> {
        Some(Cfg::M as u32)
    }

    fn to_wide(&self) -> Self::Wide {
        *self
    }

    fn mul_to_wide(&self, rhs: &Self) -> Self::Wide {
        self.mul_ref(rhs)
    }

    fn reduce_wide(wide: &Self::Wide) -> Self {
        *wide
    }

    /// XOR never overflows in `GF(2^M)`.
    fn max_unreduced_additions() -> usize {
        usize::MAX
    }

    /// Runs a GF(2^8) fused multiply-add in one pass over the elements through
    /// `crate::gf2m::byte_table::axpy_elements`; allocates nothing.
    ///
    /// `crate::gf2m::byte_table::gf256_table_dispatch` states the predicate
    /// that selects this lane; every other degree and every multi-word
    /// configuration declines and keeps the caller's scalar element loop.
    fn try_simd_axpy(_: crate::reference::Routes, y: &mut [Self], a: &Self, x: &[Self]) -> bool {
        let Some(table) = crate::gf2m::byte_table::gf256_table_dispatch(
            Cfg::M,
            N == 1,
            (Cfg::MODULUS.first().copied().unwrap_or(0) & 0xff) as u8,
            Self::BYTE_PERMIT,
            || true,
        ) else {
            return false;
        };
        debug_assert_eq!(N, 1, "the dispatch accepts only the single-word width");

        crate::gf2m::byte_table::axpy_elements(
            y,
            x,
            &table[usize::from(a.words[0] as u8)],
            |source| source.words[0] as u8,
            |destination, product| destination.words[0] ^= u64::from(product),
        );
        true
    }

    /// Reduces against the cyclic-decomposition basis with one reduction per
    /// residual entry and per pivot read.
    fn try_make_basis_reducer<'a>(
        choice: crate::reference::Routes,
        _n: usize,
    ) -> Option<Box<dyn crate::field::matrix::BasisReducer<Self> + 'a>>
    where
        Self: 'a,
    {
        Self::word_dot()?;
        Some(Box::new(super::word_basis::WordBasis::new(
            choice,
            super::word_basis::WordCarrier {
                dot: |_: &Self| Self::word_dot(),
                word: |x: &Self| x.words[0],
                element: |_, value| Self::from_u64(value),
            },
        )))
    }

    fn try_gf2m_word_dot_product(a: &[Self], b: &[Self], _zero: &Self) -> Option<Self> {
        let value = Self::word_dot()?.dot(a, b, |_, x| x.words[0]);
        Some(Self::from_u64(value))
    }

    fn product_units<const PREFLIGHT: bool>(
        &self,
        _tower: crate::reference::TowerPresentation,
    ) -> usize {
        split::sparse_units::<PREFLIGHT, { usize::BITS }>(N, scalar_dispatch::<N, Cfg>())
    }

    fn try_simd_spmv(
        csr: (&[usize], &[usize], &[Self]),
        x: &[Self],
        out: &mut [Self],
        strips: crate::reference::RowStrips,
    ) -> bool {
        Self::word_csr(csr, x, 1, out, strips)
    }

    fn try_simd_spmm(
        csr: (&[usize], &[usize], &[Self]),
        b: &[Self],
        n: usize,
        out: &mut [Self],
        strips: crate::reference::RowStrips,
    ) -> bool {
        Self::word_csr(csr, b, n, out, strips)
    }

    /// Before transposing the right operand, tries Newton–John for degrees
    /// 2 through 7, the padded byte product for degree 8 and sliced Karatsuba
    /// for larger one-word degrees. A decline leaves the destination untouched.
    fn try_simd_gemm_row_major(
        routes: crate::reference::Routes,
        a: &[Self],
        b: &[Self],
        m: usize,
        k: usize,
        n: usize,
        out: &mut [Self],
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    ) -> bool {
        let _ = scratch;
        use crate::gf2m::byte_table::{gemm_region_padded, gf256_table_dispatch, GemmShape};

        if N != 1 {
            return false;
        }
        match Cfg::M {
            2..=7 => {
                let accepted = Self::BYTE_TABLES
                    && super::newton_john::try_gemm(
                        routes,
                        TypeWitness::new(),
                        a,
                        b,
                        GemmShape { m, k, n },
                        out,
                    );
                #[cfg(any(test, feature = "test-support"))]
                super::newton_john::record_route(accepted);
                return accepted;
            }
            8 => {}
            _ => {
                let shape = GemmShape { m, k, n };
                if scalar_dispatch::<N, Cfg>() || !super::sliced::admitted(routes, Cfg::M, &shape) {
                    return false;
                }
                super::sliced::multiply(routes, TypeWitness::new(), shape, a, b, out);
                return true;
            }
        }
        let strip = crate::gf256_region(false).gemm_strip;
        if !admits_padded_product(routes, m, k, n, strip) {
            return false;
        }
        let Some(tables) = gf256_table_dispatch(
            Cfg::M,
            N == 1,
            Cfg::MODULUS[0] as u8,
            Self::BYTE_PERMIT,
            || true,
        ) else {
            return false;
        };
        gemm_region_padded(
            routes,
            a,
            b,
            &GemmShape { m, k, n },
            out,
            tables,
            strip,
            |source| source.words[0] as u8,
            |destination, product| destination.words[0] = u64::from(product),
        )
    }

    fn gemm_capability(
        routes: crate::reference::Routes,
        m: usize,
        k: usize,
        n: usize,
    ) -> crate::field::panel_gemm::GemmCapability {
        use crate::field::panel_gemm::GemmCapability;

        let mut capability = match (N, Cfg::M) {
            (2, _) if !scalar_dispatch::<N, Cfg>() => GemmCapability {
                classical: true,
                ..GemmCapability::PER_CELL
            },
            (1, 8) if Self::BYTE_TABLES => super::byte_table::classical_capability(true),
            (1, 8 | 16 | 32)
                if !scalar_dispatch::<N, Cfg>() && crate::simd::maybe_gf2m_gemm().is_some() =>
            {
                GemmCapability {
                    classical: true,
                    // One product per 128-bit lane in a YMM register.
                    lane_width: 2,
                    ..GemmCapability::PER_CELL
                }
            }
            _ => GemmCapability::PER_CELL,
        };
        capability.overwrite_transposed = N == 1
            && match Cfg::M {
                2..=7 => Self::BYTE_TABLES,
                8 if Self::BYTE_TABLES => capability.overwrite_transposed,
                8 | 16 | 32 => !scalar_dispatch::<N, Cfg>(),
                _ => false,
            };
        capability.row_major = N == 1
            && match Cfg::M {
                2..=7 => {
                    Self::BYTE_TABLES
                        && super::newton_john::admitted(
                            routes,
                            Cfg::M,
                            Cfg::MODULUS[0],
                            super::byte_table::GemmShape { m, k, n },
                            false,
                        )
                }
                8 => {
                    Self::BYTE_TABLES
                        && admits_padded_product(
                            routes,
                            m,
                            k,
                            n,
                            crate::gf256_region(false).gemm_strip,
                        )
                }
                _ => {
                    !scalar_dispatch::<N, Cfg>()
                        && super::sliced::admitted(
                            routes,
                            Cfg::M,
                            &super::byte_table::GemmShape { m, k, n },
                        )
                }
            };
        capability
    }

    /// The thread's bounded field part lends the whole-product buffers and
    /// the byte scratch for Schur and triangular hooks.
    fn with_gemm_scratch<T>(
        f: impl FnOnce(Option<&mut crate::field::panel_gemm::WorkspacePart>) -> T,
    ) -> T {
        crate::field::panel_gemm::with_gemm_field(|part| f(Some(part)))
    }

    /// Two-word elements use delayed reduction. Single-word elements
    /// at degrees 2 through 8 use the
    /// blocked byte kernel, packing the wide elements into byte buffers.
    ///
    /// Otherwise single-word GF(2^m) for `m` in {8, 16, 32} takes the
    /// `crate::simd::maybe_gf2m_gemm` kernel when the `simd` feature is on and
    /// the host provides it, and the scalar panelized fallback when not; every
    /// other configuration declines.
    fn try_simd_gemm_classical(
        routes: crate::reference::Routes,
        a: &[Self],
        b_t: &[Self],
        m: usize,
        k: usize,
        n: usize,
        out: &mut [Self],
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    ) -> bool {
        let reduction_low = Cfg::MODULUS.first().copied().unwrap_or(0) as u8;
        let scalar_only = scalar_dispatch::<N, Cfg>();
        if N == 2 && !scalar_only {
            Self::two_word_gemm(a, b_t, k, n, out, scratch);
            return true;
        }
        let tables = super::byte_table::gf256_table_dispatch(
            Cfg::M,
            N == 1,
            reduction_low,
            Self::BYTE_PERMIT,
            || true,
        )
        .or_else(|| {
            Self::BYTE_PERMIT
                .filter(|_| Cfg::M < 8)
                .map(|permit| permit.byte_products(Cfg::M, reduction_low))
        });
        if let Some(tables) = tables {
            crate::gf2m::byte_table::gemm_region(
                routes,
                a,
                b_t,
                &crate::gf2m::byte_table::GemmShape { m, k, n },
                out,
                tables,
                crate::gf2m::Gf256GemmBlocking::structural(),
                |source| source.words[0] as u8,
                |destination, product| destination.words[0] = u64::from(product),
                super::byte_table::lent_bytes::<Self>(scratch),
            );
            return true;
        }

        if N != 1 || !matches!(Cfg::M, 8 | 16 | 32) || scalar_only {
            return false;
        }

        #[cfg(feature = "simd")]
        {
            if let Some(fns) = crate::simd::maybe_gf2m_gemm() {
                let (mu, modulus) = Self::word_barrett_parameters();

                #[cfg(not(verify_lean))]
                let lent = if matches!(Cfg::M, 16 | 32) {
                    scratch.map(|part| &mut part.get::<WordGemmWorkspace>().buffers)
                } else {
                    None
                };
                #[cfg(verify_lean)]
                let lent = None;

                let mut local;
                let [a_flat, b_flat, out_flat] = match lent {
                    Some(buffers) => {
                        let [a_flat, b_flat, out_flat] = buffers;
                        a_flat.clear();
                        a_flat.reserve(m * k);
                        b_flat.resize(k * n, 0);
                        // The kernel XOR-accumulates into an initially zero output.
                        out_flat.clear();
                        out_flat.resize(m * n, 0);
                        buffers
                    }
                    None => {
                        local = [Vec::with_capacity(m * k), vec![0; k * n], vec![0; m * n]];
                        &mut local
                    }
                };
                a_flat.extend(a.iter().map(|e| e.words[0]));
                // Restore B to k×n row-major order.
                for j in 0..n {
                    for ki in 0..k {
                        b_flat[ki * n + j] = b_t[j * k + ki].words[0];
                    }
                }

                (fns.gemm_fn)(
                    a_flat,
                    b_flat,
                    out_flat,
                    m,
                    k,
                    n,
                    mu,
                    modulus,
                    Cfg::M as u32,
                );

                for (i, &val) in out_flat.iter().enumerate() {
                    out[i] = Self::from_u64(val);
                }

                return true;
            }
        }

        // Scalar panelized GEMM: the `simd` feature is off or no kernel is available.
        Self::scalar_panelized_gemm_fallback_inline(a, b_t, m, k, n, out);
        true
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> Gf2mWide<N, Cfg, R> {
    /// Body of the scalar panelized GEMM fallback, separate from
    /// `try_simd_gemm_classical` so tests reach it without runtime SIMD
    /// detection. Callers guarantee `N == 1` and `Cfg::M in {8, 16, 32}`
    /// (debug-asserted).
    fn scalar_panelized_gemm_fallback_inline(
        a: &[Self],
        b_t: &[Self],
        m: usize,
        k: usize,
        n: usize,
        out: &mut [Self],
    ) {
        debug_assert_eq!(N, 1);
        debug_assert!(matches!(Cfg::M, 8 | 16 | 32));
        let modulus = (1u64 << Cfg::M) | Cfg::MODULUS[0];

        let mut a_flat: Vec<u64> = Vec::with_capacity(m * k);
        for e in a.iter() {
            a_flat.push(e.words[0]);
        }

        // Re-transpose b_t (n*k) to b_flat (k*n).
        let mut b_flat: Vec<u64> = vec![0u64; k * n];
        for j in 0..n {
            for ki in 0..k {
                b_flat[ki * n + j] = b_t[j * k + ki].words[0];
            }
        }

        for e in out.iter_mut() {
            *e = <Self as crate::field::ConstField>::zero();
        }

        let degree = Cfg::M;
        for i in 0..m {
            let out_row = &mut out[i * n..(i + 1) * n];
            for ki in 0..k {
                let a_ik = a_flat[i * k + ki];
                if a_ik == 0 {
                    continue;
                }
                let b_row = &b_flat[ki * n..(ki + 1) * n];
                for (j, &b_kj) in b_row.iter().enumerate() {
                    if b_kj != 0 {
                        let p = crate::gf2m::mul_raw::gf2m_mul_raw(a_ik, b_kj, degree, modulus);
                        let cur = out_row[j].words[0];
                        out_row[j] = Self::from_u64(cur ^ p);
                    }
                }
            }
        }
    }

    /// Test entry point for the scalar fallback, bypassing the table and SIMD
    /// branches of `try_simd_gemm_classical`. Returns `false` without writing
    /// `out` unless `N == 1` and `Cfg::M in {8, 16, 32}`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn scalar_panelized_gemm_fallback_for_test(
        a: &[Self],
        b_t: &[Self],
        m: usize,
        k: usize,
        n: usize,
        out: &mut [Self],
    ) -> bool {
        if N == 1 && matches!(Cfg::M, 8 | 16 | 32) {
            Self::scalar_panelized_gemm_fallback_inline(a, b_t, m, k, n, out);
            true
        } else {
            false
        }
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: ResourceMarker> crate::field::ConstField
    for Gf2mWide<N, Cfg, R>
{
    fn zero() -> Self {
        Gf2mWide::zero()
    }

    fn one() -> Self {
        Gf2mWide::one()
    }

    /// Returns the number of elements in the field: `2^M`.
    ///
    /// # Panics
    ///
    /// Panics if `Cfg::M >= 128`, because `2^M` does not fit in a `u128`;
    /// [`order_log2`](crate::field::ConstField::order_log2) covers those fields.
    fn order() -> u128 {
        let m = Cfg::M;
        if m >= 128 {
            panic!("Gf2mWide::order exceeds u128 for M = {}", m);
        }
        1u128 << m
    }

    /// Returns `M`. Unlike [`order`](crate::field::ConstField::order), this does
    /// not panic for `M >= 128`.
    fn order_log2() -> u32 {
        Cfg::M as u32
    }
}

/// The path a carry-less product takes through the canonical dispatch.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum WideProductLane {
    /// The portable bit-by-bit schoolbook, which this crate runs itself.
    Portable,
    /// A capability-dispatched kernel.
    Kernel(ClmulWideLane),
}

impl WideProductLane {
    /// The tag that witness records carry.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Portable => "portable-scalar",
            Self::Kernel(lane) => lane.name(),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WideProductObservation {
    lane: WideProductLane,
    #[cfg(test)]
    kernel_words: usize,
}

/// Records the lane a carry-less product just ran on, for the conformance
/// suite's dispatch witness.
///
/// Compiled away outside test and `test-support` builds, where the recorder
/// is an empty inlined function.
#[cfg(any(test, feature = "test-support"))]
#[inline]
fn record_clmul_wide_lane(lane: WideProductLane, _kernel_words: usize) {
    LAST_CLMUL_WIDE_LANE.set(Some(WideProductObservation {
        lane,
        #[cfg(test)]
        kernel_words: _kernel_words,
    }));
}

#[cfg(not(any(test, feature = "test-support")))]
#[inline(always)]
fn record_clmul_wide_lane(_lane: WideProductLane, _kernel_words: usize) {}

#[cfg(any(test, feature = "test-support"))]
std::thread_local! {
    /// Lane of the most recent carry-less product on this thread.
    // Restored by field::matrix::observation_cells.
    pub(crate) static LAST_CLMUL_WIDE_LANE: std::cell::Cell<Option<WideProductObservation>> =
        const { std::cell::Cell::new(None) };
}

/// The lane the most recent carry-less wide product ran on in this thread.
///
/// The witness the shared carry-less product conformance suite reads to prove
/// which path a public call took. A thread that has run no product yet reports
/// [`WideProductLane::Portable`].
#[cfg(any(test, feature = "test-support"))]
pub fn last_clmul_wide_lane() -> WideProductLane {
    LAST_CLMUL_WIDE_LANE
        .get()
        .map_or(WideProductLane::Portable, |obs| obs.lane)
}

/// How a carry-less product reaches the caller's destination.
///
/// The dispatched kernels write a complete `2N`-word product, so they can fill
/// the destination directly for [`Self::Overwrite`]; [`Self::Accumulate`]
/// serves the callers that XOR a product into a running total and costs a
/// scratch buffer plus one XOR pass on a dispatched width.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProductWrite {
    /// Replace the destination with the product.
    Overwrite,
    /// XOR the product into the destination.
    Accumulate,
}

/// The canonical carry-less product dispatch: every wide product in the crate,
/// public or internal, selects its kernel here.
///
/// # Dispatch predicate
///
/// This is the authoritative statement of when a kernel runs; every other
/// mention of this dispatch (the public API, `Gf2mWide::mul_ref`, the module
/// docs of this module and [`crate::gf2m::barrett`]) cites it by name rather
/// than restate it.
///
/// Two words use a single term of the unreduced dot product. Four and nine
/// words run their exact-width multiplication kernels. These and the split's
/// basecase kernels run only when *all* of the following hold, exactly as
/// `gf2_kernels_simd::gf2m_wide::detect` evaluates them:
///
/// 1. The crate's `simd` feature is enabled.
/// 2. The target is `x86_64`.
/// 3. The runtime host reports, for the preferred YMM lane, **AVX2 and
///    VPCLMULQDQ and SSE4.1**; failing that, for the XMM lane, **PCLMULQDQ
///    and SSE4.1**. No other flag (no BMI, no AVX-512) is checked.
///
/// Every other width, every other target, a `simd`-disabled build, and a host
/// that clears neither flag set all run [`clmul_slice`]'s split at
/// [`ClmulSplit::structural`]: Karatsuba down to the widest of those kernels
/// the host has, each basecase zero-padded through the narrowest kernel that
/// holds it, or down to single-word products on the portable lane. Width is a compile-time question alone, since `N` is a const
/// parameter; the flag check is the only part decided at runtime.
///
/// `scalar_only` holds the call on the portable lane, split as on a host
/// with no kernel; only a test build's configuration sets it.
///
/// # Panics
///
/// Panics in debug builds if `out.len() != 2 * N`.
///
/// # Complexity
///
/// `O(N²)` word products in the kernel's vector lanes at a dispatched width;
/// `O(N^log2(3))` basecase products through the split otherwise, on at most
/// `10N` words of stack scratch. No lane allocates.
#[inline]
pub(crate) fn clmul_wide_dispatch<const N: usize>(
    a: &[u64; N],
    b: &[u64; N],
    out: &mut [u64],
    write: ProductWrite,
    scalar_only: bool,
) {
    debug_assert_eq!(out.len(), 2 * N);

    #[cfg(feature = "simd")]
    if !scalar_only {
        if N == 2 {
            if let Some(fns) = crate::simd::maybe_gf2m_wide() {
                record_clmul_wide_lane(WideProductLane::Kernel(fns.lane), N);
                let product = (fns.dot128_fn)(a.as_chunks::<2>().0, b.as_chunks::<2>().0);
                match write {
                    ProductWrite::Overwrite => out.copy_from_slice(&product),
                    ProductWrite::Accumulate => xor_into(out, &product),
                }
                return;
            }
        } else if N == 4 {
            if let Some(fns) = crate::simd::maybe_gf2m_wide256() {
                let a_arr: &[u64; 4] = (&a[..])
                    .try_into()
                    .expect("N == 4 guarantees a 4-limb slice");
                let b_arr: &[u64; 4] = (&b[..])
                    .try_into()
                    .expect("N == 4 guarantees a 4-limb slice");
                record_clmul_wide_lane(WideProductLane::Kernel(fns.lane), N);
                match write {
                    ProductWrite::Overwrite => {
                        let out_arr: &mut [u64; 8] = out
                            .try_into()
                            .expect("2 * N == 8 guarantees an 8-limb slice");
                        (fns.clmul_fn)(a_arr, b_arr, out_arr);
                    }
                    ProductWrite::Accumulate => {
                        let mut scratch = [0u64; 8];
                        (fns.clmul_fn)(a_arr, b_arr, &mut scratch);
                        xor_into(out, &scratch);
                    }
                }
                return;
            }
        } else if N == 9 {
            if let Some(fns) = crate::simd::maybe_gf2m_wide571() {
                let a_arr: &[u64; 9] = (&a[..])
                    .try_into()
                    .expect("N == 9 guarantees a 9-limb slice");
                let b_arr: &[u64; 9] = (&b[..])
                    .try_into()
                    .expect("N == 9 guarantees a 9-limb slice");
                record_clmul_wide_lane(WideProductLane::Kernel(fns.lane), N);
                match write {
                    ProductWrite::Overwrite => {
                        let out_arr: &mut [u64; 18] = out
                            .try_into()
                            .expect("2 * N == 18 guarantees an 18-limb slice");
                        (fns.clmul_fn)(a_arr, b_arr, out_arr);
                    }
                    ProductWrite::Accumulate => {
                        let mut scratch = [0u64; 18];
                        (fns.clmul_fn)(a_arr, b_arr, &mut scratch);
                        xor_into(out, &scratch);
                    }
                }
                return;
            }
            // Without the hint rustc 1.100.1 inlines the dispatch differently in
            // a `test-support` build, and the nine-word field product of the
            // `gf2m_wide_mul` bench costs 15 % more cycles on an AMD Ryzen 9 5900X.
            #[cfg(not(kani))]
            std::hint::cold_path();
        }
    }

    split::clmul_array_into(a, b, out, ClmulSplit::structural_for(scalar_only), write);
}

/// XOR-folds a kernel's scratch product into the caller's destination.
#[inline]
#[cfg_attr(not(feature = "simd"), allow(dead_code))]
fn xor_into(out: &mut [u64], scratch: &[u64]) {
    for (destination, word) in out.iter_mut().zip(scratch) {
        *destination ^= word;
    }
}

/// Carry-less multiplication of two `N`-word GF(2)-polynomial operands,
/// producing an unreduced `M`-word result where `M == 2 * N`.
///
/// The result is **unreduced** — no modular reduction with respect to an
/// irreducible polynomial is applied. Reduction back to `N` words is
/// performed by [`crate::gf2m::barrett::BarrettReducerWide::reduce_slice`];
/// see [`Gf2mWide::mul_ref`] for the combined clmul + Barrett path.
///
/// # Mechanism
///
/// The product runs through `clmul_wide_dispatch`, the canonical selection
/// this crate's wide arithmetic shares; see its rustdoc for the exact
/// dispatch predicate. Every case the predicate does not satisfy runs the
/// split [`clmul_slice`] describes.
///
/// # Stable-Rust caveat: why two const parameters?
///
/// On stable Rust the compiler cannot evaluate `2 * N` in an array-length
/// position (`[u64; 2 * N]` is rejected). This function therefore takes a
/// second const parameter `M` and asserts `M == 2 * N` at compile time. Pass
/// the double manually: `clmul_wide::<N, {2 * N}>(a, b)`.
///
/// # Panics
///
/// Fails to compile if `M != 2 * N`.
///
/// # Complexity
///
/// As `clmul_wide_dispatch` states.
pub fn clmul_wide<const N: usize, const M: usize>(a: &[u64; N], b: &[u64; N]) -> [u64; M] {
    const { assert!(M == 2 * N, "clmul_wide: M must equal 2 * N") }
    let mut out = [0u64; M];
    clmul_wide_dispatch::<N>(a, b, &mut out, ProductWrite::Overwrite, false);
    out
}

/// Slice-taking variant of [`clmul_wide`] for callers that cannot produce a
/// `[u64; 2 * N]` output array under stable-Rust generics.
///
/// `out` must have length exactly `2 * N`. The function XOR-accumulates the
/// carry-less product `a * b` into `out`; callers are responsible for
/// zero-initialising `out` before the call if they want the raw product.
///
/// The product runs through `clmul_wide_dispatch` as [`clmul_wide`] does. On a
/// dispatched width, accumulating costs a scratch product and one XOR pass,
/// which [`clmul_wide`] avoids.
///
/// # Panics
///
/// Panics in debug builds if `out.len() != 2 * N`; a release build with a
/// shorter `out` panics on an out-of-range index or drops the high words.
///
/// # Complexity
///
/// As [`clmul_wide`], plus one `O(N)` XOR pass.
#[inline]
pub fn clmul_wide_slice<const N: usize>(a: &[u64; N], b: &[u64; N], out: &mut [u64]) {
    clmul_wide_dispatch::<N>(a, b, out, ProductWrite::Accumulate, false);
}

/// [`clmul_wide_slice`] when `accumulate`, otherwise the product
/// [`clmul_wide`] writes over `out`, held for this call on the portable lane
/// when `scalar_only`.
#[cfg(any(test, feature = "test-support"))]
pub fn clmul_wide_slice_with_choice<const N: usize>(
    a: &[u64; N],
    b: &[u64; N],
    out: &mut [u64],
    accumulate: bool,
    scalar_only: bool,
) {
    let write = if accumulate {
        ProductWrite::Accumulate
    } else {
        ProductWrite::Overwrite
    };
    clmul_wide_dispatch::<N>(a, b, out, write, scalar_only);
}

/// The portable bit-by-bit schoolbook carry-less product: the reference every
/// dispatched lane and the split are checked against.
///
/// XOR-accumulates `a * b` into `out`, which must have length exactly
/// `2 * N`. It reaches no capability dispatch, so a caller that wants the
/// portable path whatever the host offers calls it directly.
///
/// # Panics
///
/// Panics in debug builds if `out.len() != 2 * N`.
///
/// # Complexity
///
/// `O(N²)` carry-less-multiply-plus-XOR operations, each `clmul` walking the
/// set bits of its operand.
#[inline]
pub fn clmul_wide_slice_portable<const N: usize>(a: &[u64; N], b: &[u64; N], out: &mut [u64]) {
    debug_assert_eq!(out.len(), 2 * N);
    record_clmul_wide_lane(WideProductLane::Portable, 1);
    for i in 0..N {
        for j in 0..N {
            let product: u128 = super::barrett::clmul(a[i], b[j]);
            out[i + j] ^= product as u64;
            out[i + j + 1] ^= (product >> 64) as u64;
        }
    }
}

#[cfg(test)]
#[allow(clippy::op_ref)]
mod tests {
    use super::*;
    use crate::gf2m::Poly11b;

    #[test]
    fn gf256_skinny_output_auto_admission_inventory() {
        use crate::tuning::{admit_skinny_output, SkinnyOutputGemm};

        // One AVX2 vector of bytes, even on hosts without AVX2.
        let strip = (256 / u8::BITS) as usize;
        // Distinct GF(2^8) shapes in field_matrix_gemm, fieldmatrix_gemm,
        // fieldmatrix_gf2m_batch_gemm and strassen_threshold.
        for ((m, k, n), expected) in [
            ((64, 64, 64), false),
            ((256, 256, 256), false),
            ((512, 512, 512), false),
            ((1024, 1024, 1024), false),
            ((2048, 2048, 2048), false),
            ((4096, 4096, 4096), false),
            ((128, 8, 128), false),
            ((128, 32, 128), false),
            ((1024, 1024, 32), false),
            // Admitted benchmark cell guarded by @/issue/e5797469.
            ((1024, 1024, 8), true),
        ] {
            assert_eq!(
                admit_skinny_output(
                    (m, k, n),
                    SkinnyOutputGemm::default(),
                    gf256_skinny_output_params(strip, k, m * k)
                ),
                expected,
                "shape ({m}, {k}, {n})"
            );
        }
    }

    #[test]
    fn newton_john_auto_admission_inventory() {
        use crate::gf2m::newton_john::skinny_output_params;
        use crate::tuning::{self, admit_skinny_output, SkinnyOutputGemm};

        let caches = tuning::host_caches();
        // @/issue/a6610fce uses these quartic rectangles from the reference
        // window's fieldmatrix_gemm harness. The in-tree benchmarks have no
        // additional GEMM cells over one-word degrees 2 through 7.
        for degree in 2..=7 {
            for shape in [(1024, 1024, 32), (1024, 1024, 8)] {
                assert!(
                    admit_skinny_output(
                        shape,
                        SkinnyOutputGemm::default(),
                        skinny_output_params(degree, caches),
                    ),
                    "degree {degree}, shape {shape:?}"
                );
            }
        }
    }

    /// One marker type implementing `Gf2mWideConfig<N>` for two `N`: each
    /// instantiation must reduce by its own modulus.
    struct Gf2mMultiNConfig;
    impl Gf2mWideConfig<1> for Gf2mMultiNConfig {
        // GF(2^64): x^64 + x^4 + x^3 + x + 1 (low bits only; implicit high bit).
        const M: usize = 64;
        const MODULUS: [u64; 1] = [0x1b];
    }
    impl Gf2mWideConfig<2> for Gf2mMultiNConfig {
        // GF(2^128): x^128 + x^7 + x^2 + x + 1 (low bits only; implicit high bit).
        const M: usize = 128;
        const MODULUS: [u64; 2] = [0x87, 0];
    }

    struct ScalarFallbackGf2m32Cfg;
    impl Gf2mWideConfig<1> for ScalarFallbackGf2m32Cfg {
        const M: usize = 32;
        const MODULUS: [u64; 1] = [0x0000_8299];
    }

    /// Transpose `b` from row-major `(k, n)` to row-major `(n, k)` —
    /// the form `try_simd_gemm_classical` and the scalar fallback
    /// expect for the right-hand operand.
    fn transpose_for_gemm<Cfg: Gf2mWideConfig<1>>(
        b: &[Gf2mWide<1, Cfg>],
        k: usize,
        n: usize,
    ) -> Vec<Gf2mWide<1, Cfg>> {
        let mut b_t = vec![<Gf2mWide<1, Cfg> as crate::field::ConstField>::zero(); n * k];
        for ki in 0..k {
            for j in 0..n {
                b_t[j * k + ki] = b[ki * n + j];
            }
        }
        b_t
    }

    fn check_panelized_product<Cfg: Gf2mWideConfig<1>>(
        (m, k, n): (usize, usize, usize),
        simd: Option<&gf2_kernels_simd::gf2m_gemm::Gf2mGemmFns>,
        left: &[u32],
        right: &[u32],
    ) {
        use crate::gf2m::barrett::{clmul, naive_reduce};
        let degree = Cfg::M;
        let modulus = (1u64 << degree) | Cfg::MODULUS[0];
        let elements = |input: &[u32]| -> Vec<_> {
            input
                .iter()
                .map(|&x| Gf2mWide::<1, Cfg>::from_u64(u64::from(x)))
                .collect()
        };
        let a = elements(left);
        let b = elements(right);
        let mut expected = vec![0u64; m * n];
        for i in 0..m {
            for j in 0..n {
                for ki in 0..k {
                    expected[i * n + j] ^= naive_reduce(
                        clmul(a[i * k + ki].words[0], b[ki * n + j].words[0]),
                        modulus.into(),
                        degree as u32,
                    );
                }
            }
        }

        let b_t = transpose_for_gemm(&b, k, n);
        let mut scalar = vec![Gf2mWide::<1, Cfg>::zero(); m * n];
        assert!(Gf2mWide::scalar_panelized_gemm_fallback_for_test(
            &a,
            &b_t,
            m,
            k,
            n,
            &mut scalar
        ));
        let scalar: Vec<_> = scalar.iter().map(|x| x.words[0]).collect();
        assert_eq!(scalar, expected, "scalar degree {degree}, {m} x {k} x {n}");

        if let Some(fns) = simd {
            let a: Vec<_> = a.iter().map(|x| x.words[0]).collect();
            let b: Vec<_> = b.iter().map(|x| x.words[0]).collect();
            let mu = crate::gf2m::barrett::BarrettReducer::new(modulus.into(), degree as u32).mu()
                as u64;
            let mut product = vec![0; m * n];
            (fns.gemm_fn)(&a, &b, &mut product, m, k, n, mu, modulus, degree as u32);
            assert!(product.iter().all(|&x| x < 1 << degree));
            assert_eq!(product, expected, "SIMD degree {degree}, {m} x {k} x {n}");
        }
    }

    #[test]
    fn prop_panelized_gemm_matches_scalar_dot_products() {
        use proptest::prelude::*;

        #[cfg(feature = "simd")]
        let simd = Some(gf2_kernels_simd::contract::require_detected(
            "avx2+vpclmulqdq+pclmulqdq+sse4.1",
            crate::simd::maybe_gf2m_gemm(),
        ));
        #[cfg(not(feature = "simd"))]
        let simd: Option<&gf2_kernels_simd::gf2m_gemm::Gf2mGemmFns> = None;

        println!("implementation: scalar panelized GEMM");
        if simd.is_some() {
            println!("implementation: SIMD panelized GEMM");
        }
        let check = |shape, left: &[u32], right: &[u32]| {
            check_panelized_product::<Poly11b>(shape, simd, left, right);
            check_panelized_product::<crate::gf2m::DvbT2Degree16>(shape, simd, left, right);
            check_panelized_product::<ScalarFallbackGf2m32Cfg>(shape, simd, left, right);
        };
        let mut rng = crate::rng::Lcg::new(0x1234_5678);
        let mut words = |len: usize| (0..len).map(|_| rng.next_u32()).collect::<Vec<_>>();
        for (m, k, n) in [(4, 4, 4), (8, 16, 8), (5, 7, 4), (4, 7, 5), (13, 7, 11)] {
            check((m, k, n), &words(m * k), &words(k * n));
        }

        let cases = (0usize..=13, 0usize..=16, 0usize..=13).prop_flat_map(|(m, k, n)| {
            (
                Just((m, k, n)),
                proptest::collection::vec(any::<u32>(), m * k),
                proptest::collection::vec(any::<u32>(), k * n),
            )
        });
        proptest!(ProptestConfig::with_cases(64), |((shape, left, right) in cases)| {
            check(shape, &left, &right);
        });
    }

    #[test]
    fn test_scalar_panelized_gemm_fallback_zero_input_zero_output() {
        type Cfg = Poly11b;
        let m = 4;
        let k = 4;
        let n = 4;
        let zero = <Gf2mWide<1, Cfg> as crate::field::ConstField>::zero();
        let a = vec![zero; m * k];
        let b_t = vec![zero; n * k];
        let mut got = vec![<Gf2mWide<1, Cfg>>::from_u64(0xFF); m * n];
        let used = Gf2mWide::<1, Cfg>::scalar_panelized_gemm_fallback_for_test(
            &a, &b_t, m, k, n, &mut got,
        );
        assert!(used, "scalar fallback should run for the all-zero case");
        for cell in got.iter() {
            assert_eq!(*cell, zero, "zero inputs must produce zero output");
        }
    }

    #[test]
    fn test_reducer_distinguishes_n_for_same_cfg_type() {
        // x^63 * x = x^64 = x^4 + x^3 + x + 1 in the N = 1 field.
        let c1 = Gf2mWide::<1, Gf2mMultiNConfig>::from_u64(1 << 63)
            * Gf2mWide::<1, Gf2mMultiNConfig>::from_u64(2);
        assert_eq!(c1.words(), &[0x1b], "GF(2^64) reduces by its own modulus");

        // x^127 * x = x^128 = x^7 + x^2 + x + 1 in the N = 2 field.
        let c2 = Gf2mWide::<2, Gf2mMultiNConfig>::new([0, 1 << 63])
            * Gf2mWide::<2, Gf2mMultiNConfig>::from_u64(2);
        assert_eq!(
            c2.words(),
            &[0x87, 0],
            "GF(2^128) reduces by its own modulus"
        );
    }

    include!("../../tests/support/gf2m_wide_configs.rs");

    #[test]
    fn test_config_default_name() {
        assert_eq!(Gf2m250TestConfig::NAME, "Gf2mWide");
    }

    #[test]
    fn test_zero_is_zero() {
        let z = Gf2mWide::<4, Gf2m256TestConfig>::zero();
        assert!(z.is_zero());
        assert_eq!(z.words(), &[0u64; 4]);
    }

    #[test]
    fn test_one_is_one() {
        let o = Gf2mWide::<4, Gf2m256TestConfig>::one();
        assert!(o.is_one());
        assert_eq!(o.words(), &[1, 0, 0, 0]);
    }

    #[test]
    fn test_zero_and_one_distinct() {
        assert_ne!(
            Gf2mWide::<4, Gf2m256TestConfig>::zero(),
            Gf2mWide::<4, Gf2m256TestConfig>::one()
        );
    }

    #[test]
    fn test_from_u64_low_word() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::from_u64(0xdead_beef);
        assert_eq!(a.words(), &[0xdead_beef, 0, 0, 0]);
    }

    #[test]
    fn test_bit_accessor() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::from_u64(0b1010);
        assert!(!a.bit(0));
        assert!(a.bit(1));
        assert!(!a.bit(2));
        assert!(a.bit(3));
        assert!(!a.bit(100));
        assert!(!a.bit(255));
    }

    #[test]
    #[should_panic]
    fn test_bit_accessor_out_of_range_panics() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::zero();
        let _ = a.bit(256);
    }

    #[test]
    fn test_add_zero_identity() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::new([0x1234, 0xabcd, 0xfeed, 0xbeef]);
        let z = Gf2mWide::<4, Gf2m256TestConfig>::zero();
        assert_eq!(&a + &z, a);
        assert_eq!(&z + &a, a);
    }

    #[test]
    fn test_add_commutative() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::new([0x1111, 0x2222, 0x3333, 0x4444]);
        let b = Gf2mWide::<4, Gf2m256TestConfig>::new([0xaaaa, 0xbbbb, 0xcccc, 0xdddd]);
        assert_eq!(&a + &b, &b + &a);
    }

    #[test]
    fn test_add_associative() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::new([0x1111, 0x2222, 0x3333, 0x4444]);
        let b = Gf2mWide::<4, Gf2m256TestConfig>::new([0xaaaa, 0xbbbb, 0xcccc, 0xdddd]);
        let c = Gf2mWide::<4, Gf2m256TestConfig>::new([0xdead, 0xbeef, 0xcafe, 0xf00d]);
        assert_eq!(&(&a + &b) + &c, &a + &(&b + &c));
    }

    #[test]
    fn test_add_self_is_zero_char2() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::new([0x1234, 0xabcd, 0xfeed, 0xbeef]);
        let sum = &a + &a;
        assert!(sum.is_zero());
    }

    #[test]
    fn test_sub_eq_add_char2() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::new([0x1234, 0xabcd, 0xfeed, 0xbeef]);
        let b = Gf2mWide::<4, Gf2m256TestConfig>::new([0x5555, 0x6666, 0x7777, 0x8888]);
        assert_eq!(&a - &b, &a + &b);
    }

    #[test]
    fn test_sub_self_is_zero() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::new([0x1234, 0xabcd, 0xfeed, 0xbeef]);
        assert!((&a - &a).is_zero());
    }

    #[test]
    fn test_add_owned_and_mixed_receivers() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::new([0x11, 0x22, 0x33, 0x44]);
        let b = Gf2mWide::<4, Gf2m256TestConfig>::new([0xaa, 0xbb, 0xcc, 0xdd]);
        let ref_sum = &a + &b;
        assert_eq!(a + b, ref_sum);
        assert_eq!(a + &b, ref_sum);
    }

    #[test]
    fn test_add_assign() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::new([0x11, 0x22, 0x33, 0x44]);
        let b = Gf2mWide::<4, Gf2m256TestConfig>::new([0xaa, 0xbb, 0xcc, 0xdd]);
        let mut acc = a;
        acc += b;
        assert_eq!(acc, &a + &b);
        let mut acc2 = a;
        acc2 += &b;
        assert_eq!(acc2, &a + &b);
    }

    #[test]
    fn test_sub_assign() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::new([0x11, 0x22, 0x33, 0x44]);
        let b = Gf2mWide::<4, Gf2m256TestConfig>::new([0xaa, 0xbb, 0xcc, 0xdd]);
        let mut acc = a;
        acc -= &b;
        assert_eq!(acc, &a + &b); // In char 2, a - b == a + b.
    }

    #[test]
    fn test_neg_is_identity_char2() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::new([0x11, 0x22, 0x33, 0x44]);
        assert_eq!(-a, a);
        assert_eq!(-&a, a);
    }

    #[test]
    fn test_new_tail_masking_m256_fills_top_word() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::new([u64::MAX; 4]);
        assert_eq!(a.words()[3], u64::MAX);
        // `1u64 << 64` would overflow; the constructor takes the
        // `bits_in_top >= 64` branch instead.
        let shift = 256 - 64 * 3;
        assert_eq!(shift, 64);
    }

    #[test]
    fn test_new_tail_masking_m250_zeroes_top_6_bits() {
        let a = Gf2mWide::<4, Gf2m250TestConfig>::new([u64::MAX; 4]);
        assert_eq!(a.words()[0], u64::MAX);
        assert_eq!(a.words()[1], u64::MAX);
        assert_eq!(a.words()[2], u64::MAX);
        assert_eq!(a.words()[3], (1u64 << 58) - 1);
        for bit_offset in 0..6 {
            assert_eq!((a.words()[3] >> (58 + bit_offset)) & 1, 0);
        }
    }

    #[test]
    fn test_from_u64_masks_when_m_small() {
        struct TinyCfg;
        impl Gf2mWideConfig<1> for TinyCfg {
            const M: usize = 7;
            const MODULUS: [u64; 1] = [0b11]; // unused by this test
        }
        let a = Gf2mWide::<1, TinyCfg>::from_u64(u64::MAX);
        assert_eq!(a.words()[0], 0b0111_1111);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "Gf2mWide::from_words_unchecked")]
    fn test_from_words_unchecked_debug_asserts_unmasked_tail() {
        // With M = 250, bit 250 must be zero; set bit 250 to trigger the
        // debug_assert. Bit 250 in word 3 is at local offset 250 - 192 = 58.
        let mut words = [0u64; 4];
        words[3] = 1u64 << 58;
        let _ = Gf2mWide::<4, Gf2m250TestConfig>::from_words_unchecked(words);
    }

    #[test]
    fn test_from_words_unchecked_accepts_masked_input() {
        let mut words = [0u64; 4];
        words[3] = (1u64 << 58) - 1; // legal for M = 250
        let a = Gf2mWide::<4, Gf2m250TestConfig>::from_words_unchecked(words);
        assert_eq!(a.words(), &words);
    }

    #[test]
    fn test_copy_clone_eq_hash() {
        use std::collections::HashSet;
        let a = Gf2mWide::<4, Gf2m256TestConfig>::new([0x11, 0x22, 0x33, 0x44]);
        let b = a;
        assert_eq!(a, b);
        #[allow(clippy::clone_on_copy)]
        let c = a.clone();
        assert_eq!(a, c);
        let mut set = HashSet::new();
        set.insert(a);
        assert!(set.contains(&b));
    }

    #[test]
    fn test_debug_contains_name_and_degree() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::one();
        let s = format!("{:?}", a);
        assert!(s.starts_with("GF(2^256):0x"), "got: {}", s);
        assert!(s.contains("0000000000000001"), "got: {}", s);
        let display = format!("{}", a);
        assert_eq!(s, display, "Debug and Display must be identical");
    }

    /// `M = 1`: the single-bit field, the low extreme of the
    /// `64 * (N - 1) < M <= 64 * N` range. `MODULUS = [0x1]` is `x + 1`.
    struct Gf2m1TestConfig;

    impl Gf2mWideConfig<1> for Gf2m1TestConfig {
        const M: usize = 1;
        const MODULUS: [u64; 1] = [0x1];
    }

    #[test]
    fn test_boundary_m1_degenerate_field() {
        let zero = Gf2mWide::<1, Gf2m1TestConfig>::new([0x0]);
        let one = Gf2mWide::<1, Gf2m1TestConfig>::new([0x1]);
        let all_ones = Gf2mWide::<1, Gf2m1TestConfig>::new([u64::MAX]);

        assert_eq!(zero.words()[0], 0);
        assert_eq!(one.words()[0], 1);
        assert_eq!(all_ones.words()[0], 1);

        assert!(zero.is_zero());
        assert!(one.is_one());
        assert_eq!((one + one).words()[0], 0);
        assert_eq!((one + zero).words()[0], 1);
        assert_eq!((zero + zero).words()[0], 0);

        assert_eq!((-one).words()[0], 1);
        assert_eq!((-zero).words()[0], 0);
    }

    #[test]
    fn test_boundary_m63_tail_masking() {
        let a = Gf2mWide::<1, Gf2m63TestConfig>::new([u64::MAX]);
        assert_eq!(a.words()[0], (1u64 << 63) - 1);
        let b = Gf2mWide::<1, Gf2m63TestConfig>::from_u64(u64::MAX);
        assert_eq!(b.words()[0], (1u64 << 63) - 1);
        assert!(Gf2mWide::<1, Gf2m63TestConfig>::zero().is_zero());
        assert!(Gf2mWide::<1, Gf2m63TestConfig>::one().is_one());
        let x = Gf2mWide::<1, Gf2m63TestConfig>::new([0x12_3456_789a]);
        assert!((x + x).is_zero());
    }

    #[test]
    fn test_boundary_m64_tail_masking() {
        let a = Gf2mWide::<1, Gf2m64TestConfig>::new([u64::MAX]);
        assert_eq!(a.words()[0], u64::MAX);
        let b = Gf2mWide::<1, Gf2m64TestConfig>::from_u64(u64::MAX);
        assert_eq!(b.words()[0], u64::MAX);
        assert!(Gf2mWide::<1, Gf2m64TestConfig>::zero().is_zero());
        assert!(Gf2mWide::<1, Gf2m64TestConfig>::one().is_one());
        let x = Gf2mWide::<1, Gf2m64TestConfig>::new([0xdead_beef_cafe_f00d]);
        assert!((x + x).is_zero());
    }

    #[test]
    fn test_boundary_m65_tail_masking() {
        let a = Gf2mWide::<2, Gf2m65TestConfig>::new([u64::MAX; 2]);
        assert_eq!(a.words()[0], u64::MAX);
        assert_eq!(a.words()[1], 1);
        let b = Gf2mWide::<2, Gf2m65TestConfig>::from_u64(u64::MAX);
        assert_eq!(b.words(), &[u64::MAX, 0]);
        assert!(Gf2mWide::<2, Gf2m65TestConfig>::zero().is_zero());
        assert!(Gf2mWide::<2, Gf2m65TestConfig>::one().is_one());
        let x = Gf2mWide::<2, Gf2m65TestConfig>::new([0xfeed_face, 1]);
        assert!((x + x).is_zero());
    }

    mod clmul_wide_tests {
        use super::super::clmul_wide;

        #[test]
        fn test_clmul_wide_one_times_one() {
            let out = clmul_wide::<1, 2>(&[1u64], &[1u64]);
            assert_eq!(out, [1u64, 0u64]);
        }

        #[test]
        fn test_clmul_wide_x_times_x() {
            let out = clmul_wide::<1, 2>(&[0b10u64], &[0b10u64]);
            assert_eq!(out[0], 0b100);
            assert_eq!(out[1], 0);
        }

        #[test]
        fn test_clmul_wide_x_plus_one_squared() {
            let out = clmul_wide::<1, 2>(&[0b11u64], &[0b11u64]);
            assert_eq!(out[0], 0b101);
            assert_eq!(out[1], 0);
        }

        /// `(sum_{i=0}^{63} x^i)² = sum_{i=0}^{63} x^{2i}` (even powers).
        #[test]
        fn test_clmul_wide_all_ones_squared_n1() {
            let a = [u64::MAX];
            let out = clmul_wide::<1, 2>(&a, &a);
            let expected_word0: u64 = 0x5555_5555_5555_5555u64;
            let expected_word1: u64 = 0x5555_5555_5555_5555u64;
            assert_eq!(
                out[0], expected_word0,
                "word 0 mismatch for all-ones squared"
            );
            assert_eq!(
                out[1], expected_word1,
                "word 1 mismatch for all-ones squared"
            );
        }

        /// Bit `i` of the input lands at bit `2i` of the output, and the
        /// cross-terms `a[0]*a[1]` and `a[1]*a[0]` cancel, so every output word
        /// is `0x5555_5555_5555_5555`.
        #[test]
        fn test_clmul_wide_all_ones_squared_n2() {
            let a = [u64::MAX, u64::MAX];
            let out = clmul_wide::<2, 4>(&a, &a);
            let even = 0x5555_5555_5555_5555u64;
            assert_eq!(out[0], even, "word 0");
            assert_eq!(out[1], even, "word 1");
            assert_eq!(out[2], even, "word 2");
            assert_eq!(out[3], even, "word 3");
        }
    }

    /// GF(2^128) config using x^128 + x^7 + x^2 + x + 1; `MODULUS = 0x87`
    /// encodes the low terms. M = 128 is the smallest degree whose order
    /// exceeds `u128`.
    pub(super) struct Gf2m128TestConfig;

    impl Gf2mWideConfig<2> for Gf2m128TestConfig {
        const M: usize = 128;
        const MODULUS: [u64; 2] = [0x87, 0];
        const NAME: &'static str = "Gf2m128TestConfig";
    }

    /// GF(2^127) using x^127 + x + 1 (primitive trinomial); its order `2^127`
    /// fits in `u128`.
    pub(super) struct Gf2m127TestConfig;

    impl Gf2mWideConfig<2> for Gf2m127TestConfig {
        const M: usize = 127;
        const MODULUS: [u64; 2] = [3, 0];
        const NAME: &'static str = "Gf2m127TestConfig";
    }

    #[test]
    fn two_word_gemm_matches_individually_reduced_products() {
        use crate::field::FiniteField;
        fn check<C: Gf2mWideConfig<2>>() {
            type F<T> = Gf2mWide<2, T>;
            let mut state = 0x8723_4456_0778_efacu64;
            let mut next = || crate::rng::splitmix64(&mut state);
            let mut empty = [F::<C>::one(); 2];
            assert!(F::<C>::try_simd_gemm_classical(
                crate::reference::Routes::AUTOMATIC,
                &[],
                &[],
                1,
                0,
                2,
                &mut empty,
                None
            ));
            assert_eq!(empty, [F::<C>::zero(); 2]);
            for k in [1, 2, 3, 63, 64, 65] {
                let (m, n) = (17, 13);
                let mut values = || F::<C>::new([next(), next()]);
                let a: Vec<_> = (0..m * k).map(|_| values()).collect();
                let bt: Vec<_> = (0..n * k).map(|_| values()).collect();
                let mut result = vec![F::<C>::one(); m * n];
                assert!(F::<C>::try_simd_gemm_classical(
                    crate::reference::Routes::AUTOMATIC,
                    &a,
                    &bt,
                    m,
                    k,
                    n,
                    &mut result,
                    None
                ));
                for (i, x) in a.chunks_exact(k).enumerate() {
                    for (j, y) in bt.chunks_exact(k).enumerate() {
                        let expected = x
                            .iter()
                            .zip(y)
                            .fold(F::<C>::zero(), |acc, (l, r)| acc + l.mul_ref(r));
                        assert_eq!(result[i * n + j], expected);
                    }
                }
            }
        }
        check::<Gf2m128TestConfig>();
        check::<Gf2m127TestConfig>();
    }

    #[test]
    fn test_mul_identity_m256() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::new([0x1234_5678, 0xabcd, 0, 0]);
        let one = Gf2mWide::<4, Gf2m256TestConfig>::one();
        assert_eq!(a * one, a, "right identity failed");
        assert_eq!(one * a, a, "left identity failed");
    }

    #[test]
    fn test_mul_zero_annihilation_m256() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::new([0xdead_beef, 0xcafe, 0, 0]);
        let zero = Gf2mWide::<4, Gf2m256TestConfig>::zero();
        assert!((a * zero).is_zero(), "a * 0 must be zero");
        assert!((zero * a).is_zero(), "0 * a must be zero");
    }

    #[test]
    fn test_mul_commutativity_m256() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::from_u64(0x1234_5678);
        let b = Gf2mWide::<4, Gf2m256TestConfig>::from_u64(0xabcd_ef01);
        assert_eq!(a * b, b * a, "multiplication must be commutative");
    }

    #[test]
    fn test_mul_distributivity_m256() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::from_u64(7);
        let b = Gf2mWide::<4, Gf2m256TestConfig>::from_u64(11);
        let c = Gf2mWide::<4, Gf2m256TestConfig>::from_u64(13);
        assert_eq!(a * (b + c), (a * b) + (a * c));
    }

    #[test]
    fn test_mul_one_squared_is_one_m256() {
        let one = Gf2mWide::<4, Gf2m256TestConfig>::one();
        assert!((one * one).is_one(), "1 * 1 = 1");
    }

    #[test]
    fn test_mul_ref_variants_agree_m256() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::from_u64(0xfeed_face);
        let b = Gf2mWide::<4, Gf2m256TestConfig>::from_u64(0xdead_beef);
        let ref_ref = &a * &b;
        assert_eq!(a * b, ref_ref, "owned × owned != &a * &b");
        assert_eq!(a * &b, ref_ref, "owned × &ref != &a * &b");
        assert_eq!(&a * b, ref_ref, "&ref × owned != &a * &b");
    }

    #[test]
    fn test_mul_m571_matches_scalar_reference() {
        let a = Gf2mWide::<9, Gf2m571TestConfig>::new([
            0xDEAD_BEEF_CAFE_BABE,
            0x0123_4567_89AB_CDEF,
            0xFEDC_BA98_7654_3210,
            0xAAAA_5555_AAAA_5555,
            0x1357_9BDF_2468_ACE0,
            0x0F0F_F0F0_3333_CCCC,
            0xFFFF_0000_FFFF_0000,
            0x1111_2222_3333_4444,
            0x07FF_FFFF_FFFF_FFFF,
        ]);
        let b = Gf2mWide::<9, Gf2m571TestConfig>::new([
            0x5555_AAAA_5555_AAAA,
            0x1122_3344_5566_7788,
            0xFFFF_FFFF_0000_0000,
            0x0F0F_F0F0_0F0F_F0F0,
            0x2468_ACE0_1357_9BDF,
            0x3333_CCCC_0F0F_F0F0,
            0x0000_FFFF_0000_FFFF,
            0x4444_3333_2222_1111,
            0x03FF_FFFF_FFFF_FFFF,
        ]);
        let got = a * b;
        let mut product = [0u64; 18];
        clmul_wide_slice_portable::<9>(a.words(), b.words(), &mut product);
        let reduced = crate::gf2m::barrett::reference_reduce_wide::<9, 18>(
            &product,
            &Gf2m571TestConfig::MODULUS,
            571,
        );
        let expected = Gf2mWide::<9, Gf2m571TestConfig>::from_words_unchecked(reduced);
        assert_eq!(got, expected);
    }

    #[test]
    fn test_mul_assign_m256() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::from_u64(5);
        let b = Gf2mWide::<4, Gf2m256TestConfig>::from_u64(9);
        let expected = a * b;
        let mut actual = a;
        actual *= &b;
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_inverse_zero_returns_none_m256() {
        let z = Gf2mWide::<4, Gf2m256TestConfig>::zero();
        assert!(z.inv().is_none(), "zero has no inverse");
    }

    #[test]
    fn test_inverse_one_is_one_m256() {
        let one = Gf2mWide::<4, Gf2m256TestConfig>::one();
        let inv = one.inv().unwrap();
        assert!(inv.is_one(), "1^(-1) = 1");
    }

    #[test]
    fn test_inverse_roundtrip_small_m256() {
        for v in [2u64, 3, 5, 7, 11, 13, 0xdead_beef, 0x1_0000_0000] {
            let a = Gf2mWide::<4, Gf2m256TestConfig>::from_u64(v);
            let inv = a.inv().expect("non-zero element must have inverse");
            assert!(
                (a * inv).is_one(),
                "inverse roundtrip failed for v={:#x}",
                v
            );
        }
    }

    #[test]
    fn test_inverse_roundtrip_m127() {
        for v in [2u64, 3, 100, 0xffff, 0xdead_beef] {
            let a = Gf2mWide::<2, Gf2m127TestConfig>::from_u64(v);
            let inv = a.inv().expect("non-zero element must have inverse");
            assert!(
                (a * inv).is_one(),
                "m=127 inverse roundtrip failed for v={:#x}",
                v
            );
        }
    }

    #[test]
    fn test_div_undoes_mul_m256() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::from_u64(7);
        let b = Gf2mWide::<4, Gf2m256TestConfig>::from_u64(3);
        assert_eq!((a / b) * b, a);
        assert!((a / a).is_one());
    }

    #[test]
    fn test_finite_field_characteristic_m256() {
        use crate::field::FiniteField;
        let a = Gf2mWide::<4, Gf2m256TestConfig>::one();
        assert_eq!(a.characteristic(), 2u64);
    }

    #[test]
    fn test_finite_field_extension_degree_m256() {
        use crate::field::FiniteField;
        let a = Gf2mWide::<4, Gf2m256TestConfig>::one();
        assert_eq!(a.extension_degree(), 256);
    }

    #[test]
    fn test_finite_field_inv_m256() {
        use crate::field::FiniteField;
        let a = Gf2mWide::<4, Gf2m256TestConfig>::from_u64(5);
        let inv = FiniteField::inv(&a).unwrap();
        assert!((a * inv).is_one());
        let z = Gf2mWide::<4, Gf2m256TestConfig>::zero();
        assert!(FiniteField::inv(&z).is_none());
    }

    #[test]
    fn test_finite_field_zero_one_like_m256() {
        use crate::field::FiniteField;
        let a = Gf2mWide::<4, Gf2m256TestConfig>::from_u64(42);
        assert!(a.zero_like().is_zero());
        assert!(a.one_like().is_one());
    }

    #[test]
    fn test_finite_field_wide_roundtrip_m256() {
        use crate::field::FiniteField;
        let a = Gf2mWide::<4, Gf2m256TestConfig>::from_u64(9999);
        let wide = a.to_wide();
        let back = Gf2mWide::<4, Gf2m256TestConfig>::reduce_wide(&wide);
        assert_eq!(back, a);
    }

    #[test]
    fn test_finite_field_max_unreduced_additions_m256() {
        use crate::field::FiniteField;
        assert_eq!(
            <Gf2mWide::<4, Gf2m256TestConfig> as FiniteField>::max_unreduced_additions(),
            usize::MAX
        );
    }

    #[test]
    fn test_const_field_zero_one_m127() {
        use crate::field::ConstField;
        assert!(<Gf2mWide<2, Gf2m127TestConfig> as ConstField>::zero().is_zero());
        assert!(<Gf2mWide<2, Gf2m127TestConfig> as ConstField>::one().is_one());
    }

    #[test]
    fn test_const_field_order_m127() {
        use crate::field::ConstField;
        assert_eq!(
            <Gf2mWide<2, Gf2m127TestConfig> as ConstField>::order(),
            1u128 << 127
        );
    }

    #[test]
    fn test_const_field_order_m128() {
        use crate::field::ConstField;
        type F = Gf2mWide<2, Gf2m128TestConfig>;
        assert_eq!(F::order_log2(), 128);
        assert_eq!(F::cardinality_log2_hint(), Some(128));
        let result = std::panic::catch_unwind(<F as ConstField>::order);
        assert!(result.is_err(), "order() must panic for M = 128");
        let msg = result.unwrap_err();
        let s = msg
            .downcast_ref::<String>()
            .map(|s| s.as_str())
            .or_else(|| msg.downcast_ref::<&str>().copied())
            .unwrap_or("");
        assert!(
            s.contains("Gf2mWide::order exceeds u128 for M = 128"),
            "panic message mismatch: {:?}",
            s
        );
    }

    #[test]
    #[should_panic(expected = "Gf2mWide::order exceeds u128 for M = 256")]
    fn test_const_field_order_m256_panics() {
        use crate::field::ConstField;
        let _ = <Gf2mWide<4, Gf2m256TestConfig> as ConstField>::order();
    }

    #[test]
    fn test_display_format_one_m256() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::one();
        let s = format!("{}", a);
        assert!(s.starts_with("GF(2^256):0x"), "got: {}", s);
        assert!(s.contains("0000000000000001"), "got: {}", s);
        assert!(s.ends_with("_0"), "got: {}", s);
    }

    #[test]
    fn test_display_format_zero_m256() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::zero();
        let s = format!("{}", a);
        assert!(s.starts_with("GF(2^256):0x"), "got: {}", s);
        assert!(s.ends_with("_0"), "got: {}", s);
    }

    #[test]
    fn test_debug_equals_display_m256() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::from_u64(0xdead_beef);
        assert_eq!(format!("{:?}", a), format!("{}", a));
    }

    #[test]
    fn test_display_format_known_vector_m256() {
        let a = Gf2mWide::<4, Gf2m256TestConfig>::from_u64(0xdead_beef_cafe_f00d);
        let s = format!("{}", a);
        assert!(s.contains("deadbeefcafef00d"), "got: {}", s);
    }

    #[test]
    fn test_display_format_m127() {
        let a = Gf2mWide::<2, Gf2m127TestConfig>::one();
        let s = format!("{}", a);
        assert!(s.starts_with("GF(2^127):0x"), "got: {}", s);
        assert_eq!(s, "GF(2^127):0x0000000000000001_0", "got: {}", s);
    }
}
