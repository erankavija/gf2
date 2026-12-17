//! One-byte binary extension fields with a compile-time modulus.

use super::byte_table::{
    gemm_bytes_aligning, gemm_transposed_bytes, GemmShape, Gf256GemmBlocking, Gf256SplitTables,
};
use super::newton_john::TypeWitness;
use super::wide_config::scalar_dispatch;
use super::{Gf2mWide, Gf2mWideConfig};
use crate::field::resources::{Resolution, TablePermit};
use core::fmt;
use core::hash::{Hash, Hasher};
use core::marker::PhantomData;
use core::ops::{Add, AddAssign, Div, DivAssign, Mul, MulAssign, Neg, Sub, SubAssign};

/// A polynomial-basis element of GF(2^m) stored in one byte. Bit `i` is
/// the coefficient of `x^i`. Constructors require `2 <= Cfg::M <= 8`
/// at compile time. Matrix and vector storage uses one byte per element.
///
/// # Examples
///
/// Systematic erasure coding with a Cauchy matrix: four data symbols give
/// four parity symbols, and the parity alone recovers the data.
///
/// ```
/// use gf2_core::field::matrix::FieldMatrix;
/// use gf2_core::field::FieldVec;
/// use gf2_core::gf2m::{Gf256, Poly11d};
///
/// // Entry (i, j) is 1 / (x_i + y_j) with x = 0..4 and y = 4..8.
/// let cauchy = FieldMatrix::<Gf256<Poly11d>>::from_rows(
///     (0..4u8)
///         .map(|i| {
///             (4..8u8)
///                 .map(|j| (Gf256::new(i) + Gf256::new(j)).inverse().unwrap())
///                 .collect()
///         })
///         .collect(),
/// );
/// let data: FieldVec<_> = [0x12, 0x34, 0x56, 0x78].map(Gf256::new).into_iter().collect();
/// let parity = &cauchy * &data;
/// assert_eq!(cauchy.solve(&parity), Some(data));
/// ```
#[repr(transparent)]
pub struct Gf2mByte<Cfg: Gf2mWideConfig<1>> {
    value: u8,
    _config: PhantomData<fn() -> Cfg>,
}

/// The degree-eight byte carrier, conventionally used with [`super::Poly11b`]
/// or [`super::Poly11d`]. Supplying a degree-two through degree-seven
/// configuration names that degree's byte carrier. Such use of the alias
/// is unchecked caller error.
pub type Gf256<Cfg> = Gf2mByte<Cfg>;

impl<Cfg: Gf2mWideConfig<1>> Gf2mByte<Cfg> {
    const DEGREE: usize = {
        assert!(
            Cfg::M >= 2 && Cfg::M <= 8,
            "Gf2mByte requires degree 2 through 8"
        );
        Cfg::M
    };
    pub(super) const MASK: u8 = ((1u16 << Self::DEGREE) - 1) as u8;

    /// The element whose coefficients are the low `Cfg::M` bits of `value`.
    #[must_use]
    pub const fn new(value: u8) -> Self {
        Self {
            value: value & Self::MASK,
            _config: PhantomData,
        }
    }

    /// The polynomial-basis coefficients of the element.
    #[must_use]
    pub const fn value(self) -> u8 {
        self.value
    }

    /// The additive identity.
    #[must_use]
    pub const fn zero() -> Self {
        Self::new(0)
    }

    /// The multiplicative identity.
    #[must_use]
    pub const fn one() -> Self {
        Self::new(1)
    }

    /// The multiplicative inverse, `None` for zero. One indexed read after
    /// the first use builds product and inverse tables for this modulus.
    #[must_use]
    pub fn inverse(self) -> Option<Self> {
        if self.value == 0 {
            return None;
        }
        let inverses = Self::table_permit().byte_inverses(Self::DEGREE, Cfg::MODULUS[0] as u8);
        Some(Self::new(inverses[usize::from(self.value)]))
    }

    fn table_permit() -> TablePermit {
        Resolution::of(crate::field::FiniteField::resource_policy(&Self::zero()))
            .byte_tables(true)
            .expect("byte arithmetic uses indexed tables")
    }

    pub(crate) fn tables() -> &'static Gf256SplitTables {
        Self::table_permit().byte_products(Self::DEGREE, Cfg::MODULUS[0] as u8)
    }

    fn product(self, rhs: Self) -> Self {
        Self::new(Self::tables()[usize::from(self.value)].apply(rhs.value))
    }
}

impl<Cfg: Gf2mWideConfig<1>> From<Gf2mWide<1, Cfg>> for Gf2mByte<Cfg> {
    fn from(value: Gf2mWide<1, Cfg>) -> Self {
        Self::new(value.words()[0] as u8)
    }
}

impl<Cfg: Gf2mWideConfig<1>> From<Gf2mByte<Cfg>> for Gf2mWide<1, Cfg> {
    fn from(value: Gf2mByte<Cfg>) -> Self {
        Gf2mWide::from_u64(u64::from(value.value))
    }
}

impl<Cfg: Gf2mWideConfig<1>> Clone for Gf2mByte<Cfg> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<Cfg: Gf2mWideConfig<1>> Copy for Gf2mByte<Cfg> {}

impl<Cfg: Gf2mWideConfig<1>> PartialEq for Gf2mByte<Cfg> {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl<Cfg: Gf2mWideConfig<1>> Eq for Gf2mByte<Cfg> {}

impl<Cfg: Gf2mWideConfig<1>> Hash for Gf2mByte<Cfg> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.value.hash(state);
    }
}

impl<Cfg: Gf2mWideConfig<1>> fmt::Debug for Gf2mByte<Cfg> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Writes `GF(2^m):0x<value>`, the form of `Gf2mWide`.
impl<Cfg: Gf2mWideConfig<1>> fmt::Display for Gf2mByte<Cfg> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GF(2^{}):0x{:x}", Cfg::M, self.value)
    }
}

macro_rules! by_value_and_reference {
    ($trait:ident, $method:ident, $assign_trait:ident, $assign_method:ident, $op:expr) => {
        impl<Cfg: Gf2mWideConfig<1>> $trait for Gf2mByte<Cfg> {
            type Output = Self;
            fn $method(self, rhs: Self) -> Self {
                $op(self, rhs)
            }
        }

        impl<Cfg: Gf2mWideConfig<1>> $trait<&Gf2mByte<Cfg>> for Gf2mByte<Cfg> {
            type Output = Self;
            fn $method(self, rhs: &Self) -> Self {
                $op(self, *rhs)
            }
        }

        impl<Cfg: Gf2mWideConfig<1>> $assign_trait for Gf2mByte<Cfg> {
            fn $assign_method(&mut self, rhs: Self) {
                *self = $op(*self, rhs);
            }
        }

        impl<Cfg: Gf2mWideConfig<1>> $assign_trait<&Gf2mByte<Cfg>> for Gf2mByte<Cfg> {
            fn $assign_method(&mut self, rhs: &Self) {
                *self = $op(*self, *rhs);
            }
        }
    };
}

fn xor<Cfg: Gf2mWideConfig<1>>(a: Gf2mByte<Cfg>, b: Gf2mByte<Cfg>) -> Gf2mByte<Cfg> {
    Gf2mByte::new(a.value ^ b.value)
}

/// # Panics
///
/// Panics when `b` is zero.
fn quotient<Cfg: Gf2mWideConfig<1>>(a: Gf2mByte<Cfg>, b: Gf2mByte<Cfg>) -> Gf2mByte<Cfg> {
    a.product(
        b.inverse()
            .expect("division by zero in binary extension field"),
    )
}

by_value_and_reference!(Add, add, AddAssign, add_assign, xor);
by_value_and_reference!(Sub, sub, SubAssign, sub_assign, xor);
by_value_and_reference!(Mul, mul, MulAssign, mul_assign, Gf2mByte::product);
by_value_and_reference!(Div, div, DivAssign, div_assign, quotient);

impl<Cfg: Gf2mWideConfig<1>> Neg for Gf2mByte<Cfg> {
    type Output = Self;
    fn neg(self) -> Self {
        self
    }
}

impl<Cfg: Gf2mWideConfig<1>> crate::field::FiniteField for Gf2mByte<Cfg> {
    type Characteristic = u64;

    /// XOR addition never overflows, so sums of products need no reduction.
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
        _: crate::reference::Routes,
        a: &crate::field::matrix::MatView<'_, Self>,
        b: &crate::field::matrix::MatView<'_, Self>,
        out: &mut crate::field::matrix::MatViewMut<'_, Self>,
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    ) -> bool {
        if scalar_dispatch::<1, Cfg>() {
            return false;
        }
        super::newton_john::try_schur(TypeWitness::new(), a, b, out, scratch)
    }

    #[cfg(not(verify_lean))]
    fn try_triangular_leaf<const UPPER: bool>(
        a: &crate::field::matrix::MatView<'_, Self>,
        b: &mut crate::field::matrix::MatViewMut<'_, Self>,
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
        diagonal: crate::field::matrix::UnitDiag,
    ) -> bool {
        super::elimination::with_scratch(scratch, (), |(), s| {
            super::elimination::triangular::<_, UPPER>(a, b, s, diagonal).is_some()
        })
    }

    #[cfg(not(verify_lean))]
    fn presentation_coordinates(
        &self,
    ) -> Option<impl crate::field::PresentationCoordinates<Self> + '_> {
        Some(crate::field::coordinates::BinaryCoordinates {
            witness: self,
            compatible: |_: &Self, _: &Self| true,
            index: |v: &Self| v.value() as u16,
        })
    }

    fn characteristic(&self) -> u64 {
        2
    }

    fn extension_degree(&self) -> usize {
        Self::DEGREE
    }

    fn is_zero(&self) -> bool {
        self.value == 0
    }

    fn is_one(&self) -> bool {
        self.value == 1
    }

    fn inv(&self) -> Option<Self> {
        self.inverse()
    }

    fn zero_like(&self) -> Self {
        Self::zero()
    }

    fn one_like(&self) -> Self {
        Self::one()
    }

    #[inline]
    fn zero_hint() -> Option<Self> {
        Some(Self::zero())
    }

    #[inline]
    fn cardinality_log2_hint() -> Option<u32> {
        Some(Self::DEGREE as u32)
    }

    fn to_wide(&self) -> Self {
        *self
    }

    fn mul_to_wide(&self, rhs: &Self) -> Self {
        self.product(*rhs)
    }

    fn reduce_wide(wide: &Self) -> Self {
        *wide
    }

    fn max_unreduced_additions() -> usize {
        usize::MAX
    }

    /// One table lookup per term, the tables fetched once.
    fn try_simd_dot_product(a: &[Self], b: &[Self]) -> Option<Self> {
        if scalar_dispatch::<1, Cfg>() {
            return None;
        }
        let tables = Self::tables();
        let sum = a.iter().zip(b).fold(0u8, |sum, (x, y)| {
            sum ^ tables[usize::from(x.value)].apply(y.value)
        });
        Some(Self::new(sum))
    }

    fn try_simd_scale(y: &mut [Self], a: &Self) -> bool {
        if scalar_dispatch::<1, Cfg>() {
            return false;
        }
        let table = &Self::tables()[usize::from(a.value)];
        (crate::gf256_region(false).scale)(table, Self::as_byte_slice_mut_unchecked(y));
        true
    }

    /// Runs the byte-region kernel on the element storage itself; a call
    /// allocates nothing.
    fn try_simd_axpy(_: crate::reference::Routes, y: &mut [Self], a: &Self, x: &[Self]) -> bool {
        if scalar_dispatch::<1, Cfg>() {
            return false;
        }
        let table = &Self::tables()[usize::from(a.value)];
        (crate::gf256_region(false).mul_add)(
            table,
            Self::as_byte_slice(x),
            Self::as_byte_slice_mut_unchecked(y),
        );
        true
    }

    /// Reports the bit-sliced Karatsuba product of [`Self::try_simd_gemm_row_major`]
    /// as subcubic.
    fn gemm_capability(
        _: crate::reference::Routes,
        m: usize,
        k: usize,
        n: usize,
    ) -> crate::field::panel_gemm::GemmCapability {
        crate::field::panel_gemm::GemmCapability {
            subcubic: Self::DEGREE == 8
                && !scalar_dispatch::<1, Cfg>()
                && super::gf256_karatsuba::takes_bit_sliced_route(
                    &GemmShape { m, k, n },
                    Gf256GemmBlocking::structural(),
                ),
            ..crate::field::panel_gemm::GemmCapability::PER_CELL
        }
    }

    /// Tries Newton–John below degree eight and bit-sliced Karatsuba on
    /// large degree-eight squares. All routes read the right operand
    /// in row order, including the blocked byte product.
    fn try_simd_gemm_row_major(
        _: crate::reference::Routes,
        a: &[Self],
        b: &[Self],
        m: usize,
        k: usize,
        n: usize,
        out: &mut [Self],
        mut scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    ) -> bool {
        if super::newton_john::try_byte_gemm(
            TypeWitness::new(),
            a,
            b,
            GemmShape { m, k, n },
            out,
            scratch.as_deref_mut(),
        ) {
            return true;
        }
        if scalar_dispatch::<1, Cfg>() {
            return false;
        }
        let shape = GemmShape { m, k, n };
        let blocking = Gf256GemmBlocking::structural();
        let a = Self::as_byte_slice(a);
        let b = Self::as_byte_slice(b);
        let out = Self::as_byte_slice_mut_unchecked(out);
        if Self::DEGREE == 8
            && super::gf256_karatsuba::try_multiply(
                &shape,
                blocking,
                a,
                b,
                Cfg::MODULUS[0] as u8,
                out,
            )
        {
            return true;
        }
        // An unaligned right operand is copied into the lent buffer.
        gemm_bytes_aligning(
            Self::tables(),
            &shape,
            blocking,
            a,
            b,
            out,
            false,
            super::byte_table::lent_bytes::<Self>(scratch).map(|[_, right, _]| right),
        );
        true
    }

    /// The thread's bounded field part lends the byte buffers of the whole-product,
    /// Schur and triangular hooks.
    fn with_gemm_scratch<R>(
        f: impl FnOnce(Option<&mut crate::field::panel_gemm::WorkspacePart>) -> R,
    ) -> R {
        crate::field::panel_gemm::with_gemm_field(|part| f(Some(part)))
    }

    /// Runs the blocked byte product on the element storage of `a` and
    /// `out`; only the right operand, which this hook receives transposed, is
    /// copied back into row order.
    fn try_simd_gemm_classical(
        _: crate::reference::Routes,
        a: &[Self],
        b_t: &[Self],
        m: usize,
        k: usize,
        n: usize,
        out: &mut [Self],
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    ) -> bool {
        if scalar_dispatch::<1, Cfg>() {
            return false;
        }
        gemm_transposed_bytes(
            Self::tables(),
            &GemmShape { m, k, n },
            Gf256GemmBlocking::structural(),
            Self::as_byte_slice(a),
            Self::as_byte_slice(b_t),
            Self::as_byte_slice_mut_unchecked(out),
            false,
            super::byte_table::lent_bytes::<Self>(scratch).map(|[_, right, _]| right),
        );
        true
    }
}

impl<Cfg: Gf2mWideConfig<1>> crate::field::ConstField for Gf2mByte<Cfg> {
    fn zero() -> Self {
        Gf2mByte::zero()
    }

    fn one() -> Self {
        Gf2mByte::one()
    }

    fn order() -> u128 {
        u128::from(Self::MASK) + 1
    }

    fn order_log2() -> u32 {
        Self::DEGREE as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gf2m::Poly11d;

    #[test]
    fn an_element_is_one_byte() {
        assert_eq!(core::mem::size_of::<Gf256<Poly11d>>(), 1);
    }

    #[test]
    fn every_product_and_inverse_matches_the_wide_representation() {
        for a in 0..=255u8 {
            let (narrow, wide) = (
                Gf256::<Poly11d>::new(a),
                Gf2mWide::<1, Poly11d>::from_u64(a.into()),
            );
            assert_eq!(narrow.inverse().map(Gf2mWide::from), wide.inverse());
            for b in 0..=255u8 {
                let product = narrow * Gf256::new(b);
                assert_eq!(Gf2mWide::from(product), wide * Gf2mWide::from_u64(b.into()));
            }
        }
    }

    #[test]
    #[should_panic(expected = "division by zero")]
    fn division_by_zero_panics() {
        let _ = Gf256::<Poly11d>::one() / Gf256::zero();
    }
}
