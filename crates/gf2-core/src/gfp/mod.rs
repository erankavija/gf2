//! GF(p) prime-field arithmetic: [`Fp`] is a prime field over a
//! const-generic modulus `P ≤ 2^63`, and [`specialized::GoldilocksFp`] carries
//! the Goldilocks prime `2^64 − 2^32 + 1`, which exceeds that bound.

#[cfg(not(verify_lean))]
mod block_gemm;
mod montgomery;
pub mod simd_ops;
pub mod specialized;

pub use simd_ops::SimdVecOps;

use montgomery::{from_mont, mod_pow_mont, mont_add, mont_sub, redc, to_mont, MontConsts};
use specialized::{
    canonical_add, canonical_sub, classify, mersenne_reduce, mersenne_reduce_u64, proth_reduce_u64,
    PrimeShape,
};

use std::fmt;
use std::marker::PhantomData;
use std::ops::{Add, AddAssign, Div, Mul, MulAssign, Neg, Sub, SubAssign};

use crate::field::resources::{Ordinary, ResourceMarker};
#[cfg(not(verify_lean))]
use crate::field::resources::{Rebound, ResourcePolicy};
#[cfg(not(verify_lean))]
use crate::field::PlePanelLane;
use crate::field::{ConstField, FiniteField};

/// Compile-time flag indicating whether `Fp<P>` uses canonical storage
/// with a specialized reduction instead of Montgomery form.
const fn use_specialized_storage(p: u64) -> bool {
    if p == 2 {
        return false;
    }
    match classify(p) {
        PrimeShape::Mersenne { n } => n >= 31,
        // The threshold covers the BabyBear (n=27) and KoalaBear (n=24)
        // primes.
        PrimeShape::Proth { n, .. } => n >= 24,
        // Goldilocks is handled by the dedicated `GoldilocksFp` type.
        PrimeShape::Goldilocks => false,
        PrimeShape::Generic => false,
    }
}

/// An element of the prime field GF(P) for a compile-time-known prime `P`.
///
/// The public API operates on canonical values in `[0, P)`. The internal
/// storage form is chosen at compile time via `use_specialized_storage`:
///
/// - **Canonical form** (value in `[0, P)`) for Mersenne `2^n − 1` with
///   `n ≥ 31` and Proth `k·2^n + 1` with `n ≥ 24`. Multiplication
///   dispatches into the reducers in [`specialized`].
/// - **Montgomery form** (`aR mod P` with `R = 2^64`) for all other
///   primes with `P > 2`. `new`/`value` perform `to_mont`/`from_mont`;
///   multiplication uses REDC.
/// - **Canonical form with bitwise multiplication** for `P = 2`, because
///   Montgomery form requires an odd modulus.
///
/// The type parameter `P` must be prime with `1 < P <= 2^63`; primality is not
/// checked at compile time but is required for correctness. The trailing
/// [`ResourceMarker`] selects the [`ResourcePolicy`] of the optional tables
/// of primes below 2^16, for example
/// [`Prohibited<Fp<251>>`](crate::field::resources::Prohibited).
///
/// # Panics
///
/// Construction panics (via const assertion) if `P < 2` or `P > 2^63`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fp<const P: u64, M: ResourceMarker = Ordinary>(u64, PhantomData<M>);

impl<const P: u64, M: ResourceMarker> fmt::Debug for Fp<P, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Fp<{}>({})", P, self.value())
    }
}

impl<const P: u64, M: ResourceMarker> Fp<P, M> {
    const VALIDATED: () = {
        assert!(P > 1, "Fp<P>: P must be > 1");
        assert!(
            P <= (1u64 << 63),
            "Fp<P>: P must be <= 2^63 for overflow-safe addition"
        );
    };

    /// Creates a new element from a representative value, reduced modulo `P`.
    #[inline]
    pub const fn new(value: u64) -> Self {
        #[allow(clippy::let_unit_value)]
        let _ = Self::VALIDATED;
        let reduced = value % P;
        if P == 2 || use_specialized_storage(P) {
            Self(reduced, PhantomData)
        } else {
            Self(to_mont::<P>(reduced), PhantomData)
        }
    }

    /// Returns the inner representative value in `[0, P)`.
    #[inline]
    pub const fn value(self) -> u64 {
        if P == 2 || use_specialized_storage(P) {
            self.0
        } else {
            from_mont::<P>(self.0)
        }
    }

    /// Returns the raw internal storage word.
    ///
    /// For primes where [`use_specialized_storage`] is `true` or for
    /// `P = 2`, the internal word already holds the canonical value
    /// in `[0, P)`. For Montgomery-stored primes the word holds
    /// `a · R mod P` — which coincides with the canonical value only
    /// when `R ≡ 1 (mod P)` (for instance `P = 65537`, since
    /// `R = 2^64 ≡ 1 (mod P)`).
    #[inline]
    #[allow(dead_code)]
    pub(crate) const fn raw_storage(self) -> u64 {
        self.0
    }

    /// Constructs an `Fp<P>` directly from a raw storage word.
    ///
    /// `raw` must already be in the storage form of `P` described at
    /// [`Self::raw_storage`]; any other word produces silently wrong
    /// arithmetic.
    #[inline]
    #[allow(dead_code)]
    pub(crate) const fn from_raw_storage(raw: u64) -> Self {
        Self(raw, PhantomData)
    }
}

#[cfg(not(verify_lean))]
impl<const P: u64, From: ResourceMarker, To: ResourceMarker> Rebound<To> for Fp<P, From> {
    type Field = Fp<P, To>;

    fn rebound(self) -> Self::Field {
        Fp(self.0, PhantomData)
    }
}

/// Canonical-form modular multiplication for a `P` with recognised
/// structure. Only called from code paths guarded by
/// `use_specialized_storage(P) == true`.
#[inline(always)]
fn specialized_mul<const P: u64>(a: u64, b: u64) -> u64 {
    match classify(P) {
        PrimeShape::Mersenne { n } => {
            // Dispatch on the exponent so the reducer sees a const-generic `N`.
            dispatch_mersenne_mul(n, a, b)
        }
        PrimeShape::Proth { k, n } => dispatch_proth_mul(k, n, a, b),
        PrimeShape::Goldilocks | PrimeShape::Generic => {
            // Unreachable when use_specialized_storage(P) is true.
            ((a as u128 * b as u128) % P as u128) as u64
        }
    }
}

/// Dispatch a Mersenne multiplication to the appropriate const-generic
/// instantiation of `mersenne_reduce`. Each arm is monomorphised separately
/// so the `N` is a true compile-time constant inside the reducer.
#[inline(always)]
fn dispatch_mersenne_mul(n: u32, a: u64, b: u64) -> u64 {
    match n {
        // The product of two values below 2^31 fits in u64.
        31 => mersenne_reduce_u64::<31>(a.wrapping_mul(b)),
        61 => mersenne_reduce::<61>((a as u128) * (b as u128)),
        _ => {
            let wide = (a as u128) * (b as u128);
            (wide % ((1u128 << n) - 1)) as u64
        }
    }
}

#[inline(always)]
fn dispatch_proth_mul(k: u64, n: u32, a: u64, b: u64) -> u64 {
    // For Proth primes P < 2^32 (such as BabyBear and KoalaBear), the
    // product a*b fits in u64.
    let p = (k as u128) * (1u128 << n) + 1;
    let p32 = p as u64;
    if p < (1u128 << 32) {
        let prod = a.wrapping_mul(b);
        match (k, n) {
            (15, 27) => proth_reduce_u64::<15, 27>(prod),
            (127, 24) => proth_reduce_u64::<127, 24>(prod),
            _ => prod % p32,
        }
    } else {
        let wide = (a as u128) * (b as u128);
        (wide % p) as u64
    }
}

impl<const P: u64, M: ResourceMarker> fmt::Display for Fp<P, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.value())
    }
}

impl<const P: u64, M: ResourceMarker> Add for Fp<P, M> {
    type Output = Self;

    /// Branchless modular addition.
    #[inline]
    fn add(self, rhs: Self) -> Self {
        if use_specialized_storage(P) {
            Self(canonical_add::<P>(self.0, rhs.0), PhantomData)
        } else {
            Self(mont_add::<P>(self.0, rhs.0), PhantomData)
        }
    }
}

impl<const P: u64, M: ResourceMarker> Sub for Fp<P, M> {
    type Output = Self;

    /// Branchless modular subtraction.
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        if use_specialized_storage(P) {
            Self(canonical_sub::<P>(self.0, rhs.0), PhantomData)
        } else {
            Self(mont_sub::<P>(self.0, rhs.0), PhantomData)
        }
    }
}

impl<const P: u64, M: ResourceMarker> Mul for Fp<P, M> {
    type Output = Self;

    /// Modular multiplication in the storage form of `P`.
    #[inline]
    fn mul(self, rhs: Self) -> Self {
        if P == 2 {
            Self(self.0 & rhs.0, PhantomData)
        } else if use_specialized_storage(P) {
            Self(specialized_mul::<P>(self.0, rhs.0), PhantomData)
        } else {
            Self(redc::<P>(self.0 as u128 * rhs.0 as u128), PhantomData)
        }
    }
}

impl<const P: u64, M: ResourceMarker> Neg for Fp<P, M> {
    type Output = Self;

    /// Additive inverse; `P - self.0` holds in both the Montgomery and
    /// the canonical storage form.
    #[inline]
    fn neg(self) -> Self {
        if self.0 == 0 {
            self
        } else {
            Self(P - self.0, PhantomData)
        }
    }
}

impl<const P: u64, M: ResourceMarker> Div for Fp<P, M> {
    type Output = Self;

    /// Division via multiplicative inverse.
    ///
    /// # Panics
    ///
    /// Panics if `rhs` is zero.
    ///
    /// # Complexity
    ///
    /// O(log P) (inverse via Fermat's little theorem).
    #[inline]
    #[allow(clippy::suspicious_arithmetic_impl)]
    fn div(self, rhs: Self) -> Self {
        self * rhs.inv().expect("division by zero in Fp")
    }
}

impl<const P: u64, M: ResourceMarker> AddAssign for Fp<P, M> {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        *self = *self + rhs;
    }
}

impl<const P: u64, M: ResourceMarker> AddAssign<&Self> for Fp<P, M> {
    #[inline]
    fn add_assign(&mut self, rhs: &Self) {
        *self = *self + *rhs;
    }
}

impl<const P: u64, M: ResourceMarker> SubAssign<&Self> for Fp<P, M> {
    #[inline]
    fn sub_assign(&mut self, rhs: &Self) {
        *self = *self - *rhs;
    }
}

impl<const P: u64, M: ResourceMarker> MulAssign<&Self> for Fp<P, M> {
    #[inline]
    fn mul_assign(&mut self, rhs: &Self) {
        *self = *self * *rhs;
    }
}

impl<const P: u64, M: ResourceMarker> Add<&Fp<P, M>> for Fp<P, M> {
    type Output = Fp<P, M>;
    #[inline]
    fn add(self, rhs: &Fp<P, M>) -> Fp<P, M> {
        self + *rhs
    }
}

impl<const P: u64, M: ResourceMarker> Add for &Fp<P, M> {
    type Output = Fp<P, M>;
    #[inline]
    fn add(self, rhs: Self) -> Fp<P, M> {
        *self + *rhs
    }
}

impl<const P: u64, M: ResourceMarker> Sub<&Fp<P, M>> for Fp<P, M> {
    type Output = Fp<P, M>;
    #[inline]
    fn sub(self, rhs: &Fp<P, M>) -> Fp<P, M> {
        self - *rhs
    }
}

impl<const P: u64, M: ResourceMarker> Sub for &Fp<P, M> {
    type Output = Fp<P, M>;
    #[inline]
    fn sub(self, rhs: Self) -> Fp<P, M> {
        *self - *rhs
    }
}

impl<const P: u64, M: ResourceMarker> Mul<&Fp<P, M>> for Fp<P, M> {
    type Output = Fp<P, M>;
    #[inline]
    fn mul(self, rhs: &Fp<P, M>) -> Fp<P, M> {
        self * *rhs
    }
}

impl<const P: u64, M: ResourceMarker> Mul for &Fp<P, M> {
    type Output = Fp<P, M>;
    #[inline]
    fn mul(self, rhs: Self) -> Fp<P, M> {
        *self * *rhs
    }
}

impl<const P: u64, M: ResourceMarker> Div<&Fp<P, M>> for Fp<P, M> {
    type Output = Fp<P, M>;
    #[inline]
    fn div(self, rhs: &Fp<P, M>) -> Fp<P, M> {
        self / *rhs
    }
}

impl<const P: u64, M: ResourceMarker> Div for &Fp<P, M> {
    type Output = Fp<P, M>;
    #[inline]
    fn div(self, rhs: Self) -> Fp<P, M> {
        *self / *rhs
    }
}

impl<const P: u64, M: ResourceMarker> Neg for &Fp<P, M> {
    type Output = Fp<P, M>;
    #[inline]
    fn neg(self) -> Fp<P, M> {
        -(*self)
    }
}

#[cfg(not(verify_lean))]
struct PrimeCoordinates<const P: u64>;

#[cfg(not(verify_lean))]
impl<const P: u64, M: ResourceMarker> crate::field::PresentationCoordinates<Fp<P, M>>
    for PrimeCoordinates<P>
{
    fn field_id(&self) -> crate::field::FieldId {
        crate::field::FieldId::prime(P).expect("valid Fp characteristic")
    }
    fn degree(&self) -> usize {
        1
    }
    fn characteristic(&self) -> u64 {
        P
    }
    fn layout(&self) -> crate::field::CoordinateLayout {
        crate::field::CoordinateLayout::Prime
    }
    fn encode(&self, value: &Fp<P, M>, digits: &mut [u64]) -> Option<()> {
        digits[0] = value.value();
        Some(())
    }
    #[inline]
    fn encode_prime<const Q: u64, const D: usize>(
        &self,
        value: &Fp<P, M>,
        out: &mut [Fp<Q>],
    ) -> Option<()> {
        assert_eq!(P, Q);
        out[0] = Fp::from_raw_storage(value.raw_storage());
        Some(())
    }

    #[inline]
    fn decode_prime<const Q: u64>(&self, value: &mut Fp<P, M>, digits: &[Fp<Q>]) {
        assert_eq!(P, Q);
        *value = Fp::from_raw_storage(digits[0].raw_storage());
    }

    #[inline]
    fn encode_u16_unchecked(&self, value: &Fp<P, M>) -> Option<u16> {
        let scale = const { Fp::<P, M>::new(1).raw_storage() };
        if scale == 1 {
            return Some(value.raw_storage() as u16);
        }
        if P <= 256 {
            let inverse = const { from_mont::<P>(1) as u32 };
            return Some(((value.raw_storage() as u32 * inverse) % P as u32) as u16);
        }
        Some(value.value() as u16)
    }
    #[inline]
    fn decode(&self, value: &mut Fp<P, M>, digits: &[u64]) {
        let [digit] = digits else {
            panic!("a prime element takes one coordinate")
        };
        assert!(*digit < P, "noncanonical prime coordinate");
        *value = if const { Fp::<P, M>::new(1).raw_storage() == 1 } {
            Fp::from_raw_storage(*digit)
        } else {
            Fp::new(*digit)
        };
    }

    #[inline]
    fn decode_residues(&self, value: &mut Fp<P, M>, digit: impl Fn(usize) -> u64) {
        let sum = digit(0);
        let scale = const { Fp::<P, M>::new(1).raw_storage() };
        if P <= 256 && sum <= u64::from(u32::MAX) {
            *value = Fp::from_raw_storage(sum * scale % P);
        } else {
            *value = Fp::new(sum);
        }
    }
}

impl<const P: u64, M: ResourceMarker> FiniteField for Fp<P, M> {
    type Cells = crate::field::FieldVec<Self>;
    #[cfg(all(feature = "parallel", not(verify_lean)))]
    const CONCURRENT_PANEL_PRODUCTS: Option<crate::field::panel_gemm::PanelProductBatch<Self>> =
        Some(simd_ops::fp_base_products::<P, M>);

    #[cfg(all(feature = "parallel", not(verify_lean)))]
    const CONCURRENT_PANEL_EVALUATION: Option<
        crate::field::panel_gemm::PanelEvaluationBatch<Self>,
    > = Some(crate::field::panel_gemm::parallel_evaluation_product);

    type Characteristic = u64;
    type Wide = u128;

    #[cfg(not(verify_lean))]
    #[inline]
    fn resource_policy(&self) -> ResourcePolicy {
        M::POLICY
    }

    #[cfg(not(verify_lean))]
    fn prepare_resources(&self) {
        simd_ops::prepare_prime_tables::<P, M>();
    }

    #[cfg(not(verify_lean))]
    fn presentation_coordinates(
        &self,
    ) -> Option<impl crate::field::PresentationCoordinates<Self> + '_> {
        Some(PrimeCoordinates::<P>)
    }

    #[inline]
    fn characteristic(&self) -> u64 {
        P
    }

    #[inline]
    fn extension_degree(&self) -> usize {
        1
    }

    #[inline]
    fn is_zero(&self) -> bool {
        self.0 == 0
    }

    #[inline]
    fn is_one(&self) -> bool {
        if P == 2 || use_specialized_storage(P) {
            self.0 == 1
        } else {
            self.0 == MontConsts::<P>::R_MOD_P
        }
    }

    /// Multiplicative inverse via Fermat's little theorem: `a^(P-2) mod P`.
    ///
    /// # Complexity
    ///
    /// O(log P) multiplications.
    fn inv(&self) -> Option<Self> {
        if self.0 == 0 {
            None
        } else if P == 2 {
            Some(Self(1, PhantomData))
        } else if use_specialized_storage(P) {
            let mut result: u64 = 1;
            let mut base: u64 = self.0;
            let mut e = P - 2;
            while e > 0 {
                if e & 1 == 1 {
                    result = specialized_mul::<P>(result, base);
                }
                e >>= 1;
                if e > 0 {
                    base = specialized_mul::<P>(base, base);
                }
            }
            Some(Self(result, PhantomData))
        } else {
            Some(Self(mod_pow_mont::<P>(self.0, P - 2), PhantomData))
        }
    }

    #[inline]
    fn zero_like(&self) -> Self {
        Self(0, PhantomData)
    }

    #[inline]
    fn one_like(&self) -> Self {
        if P == 2 || use_specialized_storage(P) {
            Self(1, PhantomData)
        } else {
            Self(MontConsts::<P>::R_MOD_P, PhantomData)
        }
    }

    #[inline]
    fn zero_hint() -> Option<Self> {
        Some(Self(0, PhantomData))
    }

    /// Static cardinality hint: `floor(log2(P))`. See
    /// [`FiniteField::cardinality_log2_hint`].
    #[inline]
    fn cardinality_log2_hint() -> Option<u32> {
        Some(u64::BITS - 1 - P.leading_zeros())
    }

    #[inline]
    fn to_wide(&self) -> u128 {
        self.value() as u128
    }

    #[inline]
    fn mul_to_wide(&self, rhs: &Self) -> u128 {
        self.value() as u128 * rhs.value() as u128
    }

    /// Storage-domain product for delayed prime-field dot products.
    ///
    /// Bound proof: every `Fp<P>` storage word is in `[0, P)`, both in
    /// canonical form and in Montgomery form (`aR mod P`). Therefore each raw
    /// product is `< (P - 1)^2`, exactly the bound used by
    /// [`FiniteField::max_unreduced_additions`]. A chunk of at most `kmax`
    /// products fits in `u128` without wrapping.
    ///
    /// Representation proof:
    ///
    /// - canonical/specialized storage (`P = 2`, Mersenne, Proth):
    ///   `Σ raw(aᵢ) raw(bᵢ) = Σ aᵢbᵢ`, so reducing modulo `P` is enough.
    /// - Montgomery storage: `raw(a) = aR` and `raw(b) = bR`, hence the chunk
    ///   accumulator is `R² Σ aᵢbᵢ (mod P)`. Bringing it below `P · R` by
    ///   the same residue (the high word modulo `P`) and applying one REDC
    ///   multiplies by `R⁻¹`, yielding `R Σ aᵢbᵢ`, the correct Montgomery
    ///   storage of the dot product.
    #[inline]
    fn mul_product_sum_wide(&self, rhs: &Self) -> u128 {
        self.0 as u128 * rhs.0 as u128
    }

    #[inline]
    fn reduce_wide(wide: &u128) -> Self {
        Self::new((*wide % P as u128) as u64)
    }

    #[inline]
    fn reduce_product_sum_wide(wide: &u128) -> Self {
        if P == 2 || use_specialized_storage(P) {
            Self((*wide % P as u128) as u64, PhantomData)
        } else {
            // `hi mod P` keeps the residue and brings the input below
            // `P · 2^64`, which REDC accepts without overflow because a prime
            // `P <= 2^63` is below `2^63`; this avoids a 128-bit remainder.
            let high = ((*wide >> 64) as u64) % P;
            Self(
                redc::<P>(((high as u128) << 64) | (*wide as u64 as u128)),
                PhantomData,
            )
        }
    }

    /// Routes the dot to the AVX2 16-lane u16 Barrett kernel for
    /// medium primes (`P ∈ (251, 65536)`); other primes return `None` and
    /// the caller continues through the generic delayed-reduction path
    /// driven by [`mul_product_sum_wide`](Self::mul_product_sum_wide).
    #[cfg(not(verify_lean))]
    #[inline]
    fn try_fp_simd_dot_product(
        a: &[Self],
        b: &[Self],
        scratch_a: &mut Vec<u16>,
        scratch_b: &mut Vec<u16>,
    ) -> Option<Self> {
        crate::gfp::simd_ops::fp_medium_try_dot_product::<P, M>(a, b, scratch_a, scratch_b)
    }

    #[cfg(not(verify_lean))]
    #[inline]
    fn try_pack_fp_medium_u16(xs: &[Self], out: &mut Vec<u16>) -> Option<()> {
        crate::gfp::simd_ops::fp_medium_try_pack_u16::<P, M>(xs, out)
    }

    #[cfg(not(verify_lean))]
    #[inline]
    fn try_fp_simd_dot_packed_u16(a_packed: &[u16], b_packed: &[u16]) -> Option<Self> {
        crate::gfp::simd_ops::fp_medium_try_dot_packed::<P, M>(a_packed, b_packed)
    }

    fn max_unreduced_additions() -> usize {
        let max_product = (P as u128 - 1) * (P as u128 - 1);
        if max_product == 0 {
            return usize::MAX;
        }
        let k = u128::MAX / max_product;
        if k > usize::MAX as u128 {
            usize::MAX
        } else {
            k as usize
        }
    }

    /// Routes the small-prime AVX2 byte-lane dot kernel for
    /// `Fp<P>` with `P ≤ 251`. Returns `None` for primes outside that
    /// range (the chunked-Wide loop in
    /// [`crate::field::vec::dot_product_slices`] handles them
    /// correctly).
    #[cfg(not(verify_lean))]
    #[inline]
    fn try_simd_dot_product(a: &[Self], b: &[Self]) -> Option<Self> {
        <Self as simd_ops::SimdVecOps>::try_simd_dot_vec(a, b)
    }

    #[cfg(not(verify_lean))]
    fn with_gemm_scratch<R>(
        f: impl FnOnce(Option<&mut crate::field::panel_gemm::WorkspacePart>) -> R,
    ) -> R {
        simd_ops::with_prime_gemm_store(f)
    }

    #[cfg(not(verify_lean))]
    #[inline]
    fn try_simd_gemm_row_major(
        choice: crate::reference::Routes,
        a: &[Self],
        b: &[Self],
        m: usize,
        k: usize,
        n: usize,
        out: &mut [Self],
        #[cfg_attr(not(feature = "simd"), allow(unused_mut))] mut scratch: Option<
            &mut crate::field::panel_gemm::WorkspacePart,
        >,
    ) -> bool {
        #[cfg(feature = "simd")]
        if simd_ops::fp_m31_try_gemm(
            choice,
            a,
            simd_ops::RightOperand::RowMajor(b),
            (m, k, n),
            out,
            scratch.as_deref_mut(),
        ) {
            return true;
        }
        simd_ops::fp_small_try_gemm(
            choice,
            a,
            simd_ops::RightOperand::RowMajor(b),
            (m, k, n),
            out,
            scratch,
        )
    }

    #[cfg(all(feature = "simd", not(verify_lean)))]
    fn try_triangular_leaf<const UPPER: bool>(
        _: crate::reference::Routes,
        a: &crate::field::matrix::MatView<'_, Self>,
        b: &mut crate::field::matrix::MatViewMut<'_, Self>,
        _scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
        diagonal: crate::field::matrix::UnitDiag,
    ) -> bool {
        !UPPER && simd_ops::fp_try_lower_leaf(a, b, diagonal)
    }

    #[cfg(all(feature = "simd", not(verify_lean)))]
    fn try_simd_schur_update(
        choice: crate::reference::Routes,
        a: &crate::field::matrix::MatView<'_, Self>,
        b: &crate::field::matrix::MatView<'_, Self>,
        out: &mut crate::field::matrix::MatViewMut<'_, Self>,
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    ) -> bool {
        simd_ops::fp_try_schur_update(choice, a, b, out, scratch)
    }

    /// Dispatches to the Mersenne31, byte-lane or medium-prime kernels first.
    /// Byte primes without vector byte kernels use packed scalar dots.
    /// [`crate::reference::BytePrimeKernel::PortableRegisterBlock`]
    /// selects the portable integer block for these products.
    /// Other Montgomery products use exact binary64 digit products on
    /// eligible AVX2/FMA shapes, or the portable blocked integer product.
    /// [`crate::reference::MontgomeryProduct`] controls wide-product selection.
    /// Returns false when the selected backend declines the shape or storage.
    #[cfg(not(verify_lean))]
    #[inline]
    fn try_simd_gemm_classical(
        choice: crate::reference::Routes,
        a: &[Self],
        b_t: &[Self],
        m: usize,
        k: usize,
        n: usize,
        out: &mut [Self],
        mut scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    ) -> bool {
        #[cfg(feature = "simd")]
        if simd_ops::fp_m31_try_gemm(
            choice,
            a,
            simd_ops::RightOperand::Transposed(b_t),
            (m, k, n),
            out,
            scratch.as_deref_mut(),
        ) {
            return true;
        }
        if simd_ops::fp_m31_try_gemm_classical::<P, M>(a, b_t, m, k, n, out, scratch.as_deref_mut())
        {
            return true;
        }
        if simd_ops::fp_small_try_gemm_classical::<P, M>(
            choice,
            a,
            b_t,
            (m, k, n),
            out,
            scratch.as_deref_mut(),
        ) {
            return true;
        }
        if simd_ops::fp_medium_try_gemm_panel::<P, M>(
            choice,
            a,
            b_t,
            (m, k, n),
            out,
            scratch.as_deref_mut(),
        ) {
            return true;
        }
        block_gemm::try_gemm::<P, M>(choice, a, b_t, (m, k, n), out, scratch)
    }

    /// Reports the whole-product arm of
    /// [`try_simd_gemm_classical`](Self::try_simd_gemm_classical). The lane
    /// width is the arm's vector lanes, one for packed scalar byte dots, or
    /// the output cells of one register block. The block's chunk length comes
    /// from [`Self::max_unreduced_additions`]. The block width sets the extension
    /// panel route's structural threshold
    /// ([`crate::field::panel_gemm::structural_min_volume`]), overridable through
    /// [`crate::field::matrix::gemm_with_panel_threshold`].
    #[cfg(not(verify_lean))]
    #[inline]
    fn gemm_capability(
        choice: crate::reference::Routes,
        m: usize,
        k: usize,
        n: usize,
    ) -> crate::field::panel_gemm::GemmCapability {
        #[cfg(feature = "simd")]
        if let Some(plan) = block_gemm::digit_plan::<P>(choice, m, k, n) {
            return crate::field::panel_gemm::GemmCapability {
                classical: true,
                lane_width: plan.route().lane_width(),
                ..crate::field::panel_gemm::GemmCapability::PER_CELL
            };
        }
        let mersenne = simd_ops::fp_m31_gemm_classical_available::<P>();
        let classical = mersenne || simd_ops::fp_small_gemm_classical_available::<P>(choice);
        let register_block = m > 0 && k > 0 && n > 0 && block_gemm::serves::<P>(choice);
        crate::field::panel_gemm::GemmCapability {
            classical,
            overwrite_transposed: register_block,
            row_major: mersenne || (classical && simd_ops::fp_small_enabled::<P>()),
            panels: false,
            lane_width: if register_block {
                block_gemm::BLOCK_COLS
            } else {
                simd_ops::fp_gemm_lane_width::<P>(choice, m, k, n)
            },
            ..crate::field::panel_gemm::GemmCapability::PER_CELL
        }
    }

    #[cfg(not(verify_lean))]
    #[inline]
    fn compact_residues(
        choice: crate::reference::Routes,
        m: usize,
        k: usize,
        n: usize,
    ) -> Option<crate::field::panel_gemm::CompactResidues<Self>> {
        simd_ops::fp_compact_residues::<P, M>(choice, m, k, n)
    }

    /// Constructs a packed basis reducer for the cyclic-decomposition
    /// reduce loop. Returns `None` when no SIMD fast path is available.
    #[cfg(not(verify_lean))]
    #[inline]
    fn try_make_basis_reducer<'a>(
        _: crate::reference::Routes,
        n: usize,
    ) -> Option<Box<dyn crate::field::matrix::BasisReducer<Self> + 'a>>
    where
        Self: 'a,
    {
        simd_ops::fp_try_make_basis_reducer::<P, M>(n)
    }

    /// Constructs a packed chain-polynomial arithmetic handle for the
    /// `cyclic_decomposition` Krylov-step polynomial bookkeeping.
    /// Outside the byte-prime range or without AVX2 the caller uses
    /// the scalar `FieldPoly` path.
    #[cfg(not(verify_lean))]
    #[inline]
    fn try_make_chain_poly_arith<'a>(
        _: crate::reference::Routes,
        n: usize,
    ) -> Option<Box<dyn crate::field::matrix::ChainPolyArith<Self> + 'a>>
    where
        Self: 'a,
    {
        simd_ops::fp_try_make_chain_poly_arith::<P, M>(n)
    }

    /// Non-allocating availability probe for `try_make_chain_poly_arith`.
    #[cfg(not(verify_lean))]
    #[inline]
    fn chain_poly_arith_available() -> bool {
        simd_ops::fp_chain_poly_arith_available::<P>()
    }

    /// SIMD-accelerated `axpy` (`y[i] += a · x[i]`) for `Fp<P>` with
    /// `P ≤ 65521`. Routes through the AVX2 byte-lane (`P ≤ 251`) or
    /// u16-lane (`252 ≤ P < 65536`) `batch_mul` + `batch_add` kernels with
    /// the scalar `a` broadcast across the whole vector. Returns `false`
    /// for `P > 65535` or when the `simd` feature / AVX2 are unavailable.
    #[cfg(not(verify_lean))]
    #[inline]
    fn try_simd_axpy(_: crate::reference::Routes, y: &mut [Self], a: &Self, x: &[Self]) -> bool {
        simd_ops::fp_try_axpy::<P, M>(y, a, x)
    }

    /// Whole-matvec fast path for `Fp<P>` with `P ≤ 65521`. Routes
    /// through the AVX2 byte-lane row-panel kernel for `P ≤ 251` or the
    /// u16-lane batch-dot kernel for `252 ≤ P < 65536`.
    ///
    /// Returns `false` for `P > 65535` or when the `simd` feature is
    /// disabled / AVX2 is unavailable, in which case the caller (the
    /// public [`crate::field::matrix::FieldMatrix::matvec`]) falls back
    /// to the per-row scalar `dot_product_slices` chain.
    #[cfg(not(verify_lean))]
    #[inline]
    fn try_simd_matvec(a: &[Self], x: &[Self], m: usize, k: usize, out: &mut [Self]) -> bool {
        simd_ops::fp_try_matvec::<P, M>(a, x, m, k, out)
    }

    /// Pre-packs an `m × k` matrix into the AVX2 Montgomery-storage byte
    /// (`P ≤ 251`), storage-`u16` (`252 ≤ P < 65536`) or centred storage-`i32`
    /// (`65536 ≤ P < 2^32`, exact binary64 FMA) layout used by the matvec
    /// kernel. Returns `None` when the field is out of range or the SIMD path
    /// is unavailable. The iterative drivers in
    /// [`crate::field::charpoly`] (`cyclic_decomposition`,
    /// `wiedemann_minpoly_attempt`) reuse the pack across their matvecs.
    #[cfg(not(verify_lean))]
    #[inline]
    fn try_prepack_matvec<'a>(
        a: &[Self],
        m: usize,
        k: usize,
    ) -> Option<Box<dyn crate::field::matrix::PackedMatvec<Self> + 'a>>
    where
        Self: 'a,
    {
        simd_ops::fp_try_prepack_matvec::<P, M>(a, m, k)
    }

    /// Sparse-times-dense whole-matmat hook. Routes to the AVX2
    /// byte-lane SpMM kernel for `P ≤ 251` (Candidate C small-prime
    /// path) or the AVX2 16-bit-lane SpMM kernel for `P ∈ (251,
    /// 65535]` (medium-prime path). Returns `false` for `P > 65535` or
    /// when the `simd` feature is disabled / AVX2 is unavailable, in
    /// which case the caller falls back to the generic
    /// Wide-accumulator scatter path.
    #[cfg(not(verify_lean))]
    #[inline]
    fn try_simd_spmm(
        csr: (&[usize], &[usize], &[Self]),
        b: &[Self],
        n: usize,
        out: &mut [Self],
        strips: crate::reference::RowStrips,
    ) -> bool {
        simd_ops::fp_try_spmm::<P, M>(csr, b, n, out, strips)
    }

    /// Routes to the extension-field scalar Wiedemann minimal-polynomial
    /// path for `P ∈ {7, 251}`; other primes fall through to the default
    /// `None`.
    #[cfg(not(verify_lean))]
    #[inline]
    fn try_extension_wiedemann_minpoly(
        choice: crate::reference::Routes,
        a: &crate::field::matrix::FieldMatrix<Self>,
    ) -> Option<crate::field::poly::FieldPoly<Self>> {
        crate::field::extension_wiedemann::try_extension_wiedemann_fp_dispatch::<P, M>(choice, a)
    }

    /// Panelized PLE base-case fast path for `Fp<P>`.
    ///
    /// Routes by `P`:
    /// * `P <= 251` — AVX2 byte-lane panel kernel via
    ///   [`crate::simd::maybe_fp_small_ple`], row-major axpy Schur
    ///   update over canonical-byte panel rows.
    /// * `252 <= P < 65536` — AVX2 u16-lane panel kernel via
    ///   [`crate::simd::maybe_fp_medium_ple`], row-major axpy Schur
    ///   update over canonical u16 panel rows.
    /// * Otherwise, or when `M` prohibits the prime's tables: returns `None`
    ///   and the caller falls back to scalar `ple_base_direct`.
    #[cfg(not(verify_lean))]
    #[inline]
    fn try_simd_ple_panel_base(
        _product: crate::reference::Gf256Product,
        matrix: &mut [Self],
        parent_cols: usize,
        m: usize,
        col_lo: usize,
        col_hi: usize,
        perm: &mut [usize],
        pivot_cols: &mut Vec<usize>,
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    ) -> Option<usize> {
        simd_ops::fp_try_ple_panel_base::<P, M>(
            matrix,
            parent_cols,
            m,
            col_lo,
            col_hi,
            perm,
            pivot_cols,
            scratch,
        )
    }

    /// Non-allocating lane-class probe for
    /// [`try_simd_ple_panel_base`](Self::try_simd_ple_panel_base).
    /// Returns `Some(PlePanelLane::Byte)` when `P <= 251` and the
    /// small-prime PLE panel kernel is registered, or
    /// `Some(PlePanelLane::U16)` when `252 <= P < 65536` and the
    /// medium-prime PLE panel kernel is registered.
    /// Both require the `simd` feature, runtime-detected AVX2 and a marker
    /// that admits the prime's tables. Returns `None` otherwise.
    #[cfg(not(verify_lean))]
    #[inline]
    fn simd_ple_panel_lane(
        _product: crate::reference::Gf256Product,
        _sample: Option<&Self>,
    ) -> Option<PlePanelLane> {
        simd_ops::fp_ple_panel_lane::<P, M>()
    }
}

impl<const P: u64, M: ResourceMarker> ConstField for Fp<P, M> {
    #[inline]
    fn zero() -> Self {
        #[allow(clippy::let_unit_value)]
        let _ = Self::VALIDATED;
        Self(0, PhantomData)
    }

    #[inline]
    fn one() -> Self {
        #[allow(clippy::let_unit_value)]
        let _ = Self::VALIDATED;
        if P == 2 || use_specialized_storage(P) {
            Self(1, PhantomData)
        } else {
            Self(MontConsts::<P>::R_MOD_P, PhantomData)
        }
    }

    #[inline]
    fn order() -> u128 {
        P as u128
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::{ConstField, FiniteField, FiniteFieldExt};

    #[test]
    fn prime_coordinates_cover_storage_forms() {
        use crate::field::PresentationCoordinates;
        fn check<const P: u64>() {
            let zero = Fp::<P>::zero();
            let codec = zero.presentation_coordinates().unwrap();
            for d in [0, 1, P - 1] {
                let mut x = zero;
                codec.decode(&mut x, &[d]);
                assert_eq!(x, Fp::new(d));
                let mut digits = [0];
                assert_eq!(codec.encode(&x, &mut digits), Some(()));
                assert_eq!(digits, [d]);
                if codec.small_order().is_some() {
                    assert_eq!(codec.encode_u16_unchecked(&x), Some(d as u16));
                }
            }
        }
        check::<3>();
        check::<5>();
        check::<65537>();
        check::<7>();
    }

    #[test]
    fn test_new_reduces_mod_p() {
        assert_eq!(Fp::<7>::new(10).value(), 3);
        assert_eq!(Fp::<7>::new(7).value(), 0);
        assert_eq!(Fp::<7>::new(0).value(), 0);
        assert_eq!(Fp::<7>::new(6).value(), 6);
    }

    #[test]
    fn test_zero_and_one() {
        assert!(Fp::<5>::zero().is_zero());
        assert!(Fp::<5>::one().is_one());
        assert!(!Fp::<5>::zero().is_one());
        assert!(!Fp::<5>::one().is_zero());
    }

    #[test]
    fn test_display() {
        assert_eq!(format!("{}", Fp::<7>::new(5)), "5");
        assert_eq!(format!("{}", Fp::<7>::new(0)), "0");
    }

    #[test]
    fn test_add_gf7() {
        assert_eq!(Fp::<7>::new(3) + Fp::<7>::new(5), Fp::<7>::new(1));
        assert_eq!(Fp::<7>::new(0) + Fp::<7>::new(4), Fp::<7>::new(4));
        assert_eq!(Fp::<7>::new(6) + Fp::<7>::new(6), Fp::<7>::new(5));
    }

    #[test]
    fn test_sub_gf7() {
        assert_eq!(Fp::<7>::new(5) - Fp::<7>::new(3), Fp::<7>::new(2));
        assert_eq!(Fp::<7>::new(3) - Fp::<7>::new(5), Fp::<7>::new(5));
        assert_eq!(Fp::<7>::new(0) - Fp::<7>::new(1), Fp::<7>::new(6));
    }

    #[test]
    fn test_mul_gf7() {
        assert_eq!(Fp::<7>::new(3) * Fp::<7>::new(5), Fp::<7>::new(1));
        assert_eq!(Fp::<7>::new(4) * Fp::<7>::new(0), Fp::<7>::new(0));
        assert_eq!(Fp::<7>::new(6) * Fp::<7>::new(6), Fp::<7>::new(1));
    }

    #[test]
    fn test_neg_gf7() {
        assert_eq!(-Fp::<7>::new(3), Fp::<7>::new(4));
        assert_eq!(-Fp::<7>::new(0), Fp::<7>::new(0));
        assert_eq!(-Fp::<7>::new(1), Fp::<7>::new(6));
    }

    #[test]
    fn test_fp2_is_gf2() {
        type F2 = Fp<2>;
        assert_eq!(F2::new(0) + F2::new(0), F2::new(0));
        assert_eq!(F2::new(1) + F2::new(1), F2::new(0));
        assert_eq!(F2::new(1) * F2::new(1), F2::new(1));
        assert_eq!(F2::new(1).inv(), Some(F2::new(1)));
    }

    #[test]
    fn test_inv_gf7() {
        assert_eq!(Fp::<7>::new(3).inv(), Some(Fp::<7>::new(5)));
        assert_eq!(Fp::<7>::new(0).inv(), None);
        assert_eq!(Fp::<7>::new(1).inv(), Some(Fp::<7>::new(1)));
    }

    #[test]
    fn test_div_gf7() {
        assert_eq!(Fp::<7>::new(6) / Fp::<7>::new(3), Fp::<7>::new(2));
    }

    #[test]
    fn test_fermat_little_theorem() {
        for v in 1..7u64 {
            assert!(Fp::<7>::new(v).pow(6).is_one());
        }
    }

    #[test]
    #[allow(clippy::op_ref)]
    fn test_ref_operators() {
        let a = Fp::<7>::new(3);
        let b = Fp::<7>::new(5);
        assert_eq!(a + b, Fp::<7>::new(1));
        assert_eq!(&a + &b, Fp::<7>::new(1));
        assert_eq!(a + &b, Fp::<7>::new(1));
        assert_eq!(&a - &b, Fp::<7>::new(5));
        assert_eq!(&a * &b, Fp::<7>::new(1));
        assert_eq!(&a / &b, a * b.inv().unwrap());
        assert_eq!(-&a, Fp::<7>::new(4));
    }

    #[test]
    fn test_add_assign() {
        let mut a = Fp::<7>::new(3);
        a += Fp::<7>::new(5);
        assert_eq!(a, Fp::<7>::new(1));
    }

    #[test]
    fn test_add_assign_ref() {
        let mut a = Fp::<7>::new(3);
        let b = Fp::<7>::new(5);
        a += &b;
        assert_eq!(a, Fp::<7>::new(1));
        assert_eq!(b.value(), 5);
    }

    #[test]
    fn test_characteristic_and_extension() {
        let a = Fp::<5>::new(3);
        assert_eq!(a.characteristic(), 5u64);
        assert_eq!(a.extension_degree(), 1);
    }

    #[test]
    fn test_wide_accumulator() {
        let a = Fp::<7>::new(5);
        let wide = a.to_wide();
        assert_eq!(wide, 5u128);
        let back = Fp::<7>::reduce_wide(&wide);
        assert_eq!(back, a);
    }

    #[test]
    fn test_mul_to_wide() {
        let a = Fp::<7>::new(5);
        let b = Fp::<7>::new(6);
        let wide = a.mul_to_wide(&b);
        assert_eq!(wide, 30u128);
        assert_eq!(Fp::<7>::reduce_wide(&wide), Fp::<7>::new(2));
    }

    #[test]
    fn test_storage_domain_product_sum_matches_canonical_dot() {
        fn check<const P: u64>(xs: &[u64], ys: &[u64]) {
            let mut storage_acc = 0u128;
            let mut canonical_acc = 0u128;
            for (&x, &y) in xs.iter().zip(ys.iter()) {
                let a = Fp::<P>::new(x);
                let b = Fp::<P>::new(y);
                storage_acc += a.mul_product_sum_wide(&b);
                canonical_acc += a.mul_to_wide(&b);
            }
            assert_eq!(
                Fp::<P>::reduce_product_sum_wide(&storage_acc),
                Fp::<P>::reduce_wide(&canonical_acc),
                "P={P}"
            );
        }

        let xs = [0, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89];
        let ys = [1, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89];
        check::<2>(&xs, &ys);
        check::<7>(&xs, &ys);
        check::<251>(&xs, &ys);
        check::<65521>(&xs, &ys);
        check::<2_147_483_647>(&xs, &ys);
    }

    #[test]
    fn test_montgomery_product_sum_reduction_bounds() {
        fn check<const P: u64>() {
            fn check_products<const P: u64>(products: &[(u64, u64)], expected_high: Option<u64>) {
                let mut wide = 0u128;
                let mut canonical_sum = 0u128;
                for &(raw_a, raw_b) in products {
                    let a = Fp::<P>::from_raw_storage(raw_a);
                    let b = Fp::<P>::from_raw_storage(raw_b);
                    wide += a.mul_product_sum_wide(&b);
                    let canonical_product = a.value() as u128 * b.value() as u128 % P as u128;
                    canonical_sum = (canonical_sum + canonical_product) % P as u128;
                }

                if let Some(high) = expected_high {
                    assert_eq!((wide >> 64) as u64, high, "P={P}");
                }
                assert_eq!(
                    Fp::<P>::reduce_product_sum_wide(&wide).value(),
                    canonical_sum as u64,
                    "P={P}, wide={wide}"
                );
            }

            assert!(!use_specialized_storage(P));

            // One product of small raw storage words keeps the high word zero.
            check_products::<P>(&[(1, 1)], Some(0));

            // Four maximal products plus (P - 1) * 232 land at high word P - 1.
            let mut near_limit = vec![(P - 1, P - 1); 4];
            near_limit.push((P - 1, 232));
            check_products::<P>(&near_limit, Some(P - 1));

            let kmax = Fp::<P>::max_unreduced_additions();
            let at_budget = vec![(P - 1, P - 1); kmax];
            check_products::<P>(&at_budget, None);
        }

        // 4611686018427387847 is prime and classifies as Generic, so storage is Montgomery.
        check::<4_611_686_018_427_387_847>();
    }

    #[test]
    fn test_montgomery_dot_product_chunk_boundaries() {
        fn check<const P: u64>() {
            let kmax = Fp::<P>::max_unreduced_additions();
            for len in [kmax - 1, kmax, kmax + 1] {
                let values = vec![Fp::<P>::new(P - 1); len];
                let vector = crate::field::FieldVec::from(values);
                let mut reference = 0u128;
                for _ in 0..len {
                    let product = (P - 1) as u128 * (P - 1) as u128 % P as u128;
                    reference = (reference + product) % P as u128;
                }
                assert_eq!(
                    vector.dot(&vector).value(),
                    reference as u64,
                    "P={P}, len={len}"
                );
            }
        }

        check::<4_611_686_018_427_387_847>();
    }

    #[test]
    fn test_max_unreduced_additions() {
        let k = Fp::<7>::max_unreduced_additions();
        assert!(k > 0);
        let max_product = 6u128 * 6u128;
        assert!(k as u128 <= u128::MAX / max_product);
    }

    #[test]
    fn test_mersenne_61_basic() {
        type M61 = Fp<2305843009213693951>;
        let a = M61::new(123456789);
        let b = M61::new(987654321);
        let sum = a + b;
        assert_eq!(sum.value(), 123456789 + 987654321);

        let inv = a.inv().unwrap();
        assert!((a * inv).is_one());
    }

    #[test]
    fn test_const_field_order() {
        assert_eq!(Fp::<7>::order(), 7u128);
        assert_eq!(Fp::<65537>::order(), 65537u128);
    }

    #[test]
    fn test_montgomery_cross_verify_gf3_exhaustive() {
        for a in 0..3u64 {
            for b in 0..3u64 {
                let fa = Fp::<3>::new(a);
                let fb = Fp::<3>::new(b);
                assert_eq!((fa + fb).value(), (a + b) % 3, "3: {a}+{b}");
                assert_eq!((fa - fb).value(), (a + 3 - b) % 3, "3: {a}-{b}");
                assert_eq!((fa * fb).value(), (a * b) % 3, "3: {a}*{b}");
            }
        }
    }

    #[test]
    fn test_montgomery_cross_verify_gf5_exhaustive() {
        for a in 0..5u64 {
            for b in 0..5u64 {
                let fa = Fp::<5>::new(a);
                let fb = Fp::<5>::new(b);
                assert_eq!((fa + fb).value(), (a + b) % 5, "5: {a}+{b}");
                assert_eq!((fa - fb).value(), (a + 5 - b) % 5, "5: {a}-{b}");
                assert_eq!((fa * fb).value(), (a * b) % 5, "5: {a}*{b}");
            }
            if a > 0 {
                let inv = Fp::<5>::new(a).inv().unwrap();
                assert!((Fp::<5>::new(a) * inv).is_one(), "5: inv({a})");
            }
        }
    }

    #[test]
    fn test_montgomery_cross_verify_gf7_exhaustive() {
        for a in 0..7u64 {
            for b in 0..7u64 {
                let fa = Fp::<7>::new(a);
                let fb = Fp::<7>::new(b);
                assert_eq!((fa + fb).value(), (a + b) % 7, "7: {a}+{b}");
                assert_eq!((fa - fb).value(), (a + 7 - b) % 7, "7: {a}-{b}");
                assert_eq!(
                    (fa * fb).value(),
                    ((a as u128 * b as u128) % 7) as u64,
                    "7: {a}*{b}"
                );
            }
            if a > 0 {
                let inv = Fp::<7>::new(a).inv().unwrap();
                assert!((Fp::<7>::new(a) * inv).is_one(), "7: inv({a})");
                assert_eq!((-Fp::<7>::new(a)).value(), 7 - a, "7: neg({a})");
            }
        }
    }
}
