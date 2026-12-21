//! # GF(2^m) - Binary Extension Field Arithmetic
//!
//! An **irreducible** defining polynomial of degree m defines GF(2^m) and is
//! all that field arithmetic requires. A **primitive** polynomial is an
//! irreducible polynomial whose root generates the full multiplicative group;
//! [`crate::primitive_polys::PrimitivePolynomialDatabase`] states which of its
//! accessors guarantee which property.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::{Add, AddAssign, Div, Mul, MulAssign, Neg, Sub, SubAssign};
use std::sync::{Arc, OnceLock};

#[cfg(feature = "simd")]
use gf2_kernels_simd::gf2m as simd_gf2m;
use gf2_kernels_simd::gf2m as simd_word;

use super::barrett::{BarrettReducer, BarrettReducerWide};
use super::uint_ext::UintExt;
use super::wide::mul_with_wide_reducer;
use crate::field::extension::FieldId;
use crate::field::resources::{Resolution, ResourcePolicy};

/// Builds inverse discrete-log and generator-power maps for a dense encoding
/// of a field of order `2..=65536`, with zero and one encoded as 0 and 1.
/// The first generator in encoding order determines both maps.
pub(crate) fn small_field_log_tables<F>(
    q: usize,
    mut decode: impl FnMut(u16) -> F,
    mut encode: impl FnMut(&F) -> u16,
    multiply: impl Fn(F, &F) -> F,
) -> Option<(Vec<u16>, Vec<u16>)> {
    let order = q.checked_sub(1)?;
    let last = u16::try_from(order).ok()?;
    let mut powers = Vec::with_capacity(order);
    let first = if q == 2 { 1 } else { 2 };
    for index in first..=last {
        let generator = decode(index);
        let mut value = decode(1);
        let mut code = 1;
        powers.clear();
        for _ in 0..order {
            powers.push(code);
            value = multiply(value, &generator);
            code = encode(&value);
            if code == 1 {
                if powers.len() == order {
                    let mut logs = vec![0; q];
                    for (exponent, &element) in powers.iter().enumerate() {
                        logs[usize::from(element)] = exponent as u16;
                    }
                    return Some((logs, powers));
                }
                break;
            }
        }
    }
    None
}

/// A binary extension field GF(2^m) with a specified defining polynomial.
///
/// The defining polynomial must be **irreducible** over GF(2) of degree `m`.
/// See [`crate::primitive_polys::PrimitivePolynomialDatabase`] for which
/// catalog accessors guarantee irreducibility and which primitivity.
///
/// `V` is the integer representation of field elements; [`Gf2mField`] is the
/// `u64` case. A `u128`-backed field can carry degree 128. Elements are
/// created via [`Self::element`].
///
/// At degree 8 with `u64` storage, [`FieldMatrix`](crate::field::matrix::FieldMatrix)
/// elimination sends Schur updates and PLE panels to the packed GF(2^8)
/// kernels when every element involved belongs to one field, as ordinary
/// arithmetic decides it; an element of another field sends the operation to
/// the generic path, whose arithmetic panics on it.
///
/// `Debug` reports the degree and defining polynomial without formatting any
/// precomputed lookup tables.
#[derive(Clone)]
pub struct Gf2mField_<V: UintExt = u64> {
    params: Arc<FieldParams_<V>>,
}

/// Convenience alias: `Gf2mField` is `Gf2mField_<u64>`.
pub type Gf2mField = Gf2mField_<u64>;

impl<V: UintExt> fmt::Debug for Gf2mField_<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.params.fmt_named(f, "Gf2mField")
    }
}

impl<V: UintExt> PartialEq for Gf2mField_<V> {
    fn eq(&self, other: &Self) -> bool {
        // Fields are equal if they have the same m and primitive polynomial
        *self.params == *other.params
    }
}

impl<V: UintExt> Eq for Gf2mField_<V> {}

struct FieldParams_<V: UintExt = u64> {
    m: usize,
    // At full width the monic term is implicit.
    primitive_poly: V,
    // Log/antilog tables (m ≤ 16)
    log_table: Option<Vec<u16>>, // log_table[α^i] = i
    exp_table: Option<Vec<u16>>, // exp_table[i] = α^i
    // SIMD multiplication function (if available) — combined mul+reduce path
    #[cfg(feature = "simd")]
    simd_mul_fn: Option<simd_gf2m::Gf2mMulFn>,
    // Raw SIMD carry-less multiply for the split path: PCLMULQDQ product, then
    // Barrett reduction.
    #[cfg(feature = "simd")]
    clmul_fn: Option<simd_gf2m::ClmulFn>,
    // All-in-one PCLMULQDQ + Barrett reduce kernel; preferred over the split path
    // when present.
    #[cfg(feature = "simd")]
    clmul_barrett_fn: Option<simd_gf2m::ClmulBarrettFn>,
    barrett_reducer: Option<BarrettReducer>,
    wide_reducer: Option<BarrettReducerWide<2>>,
    /// Barrett constants of a one-word modulus with its degree-`m` term.
    word_modulus: Option<gf2_kernels_simd::gf2m::WordModulus>,
    /// The field's [`FieldId`], built when the descriptor is constructed so
    /// no identity lookup allocates. It stays empty only for a defining
    /// polynomial without its degree-`m` term, whose lookup then panics.
    field_id: OnceLock<FieldId>,
    /// Keeps calls over this field off every accelerated kernel; set by
    /// [`Gf2mField_::with_scalar_dispatch`].
    #[cfg(any(test, feature = "test-support"))]
    scalar_dispatch: bool,
}

impl<V: UintExt> fmt::Debug for FieldParams_<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.fmt_named(f, "FieldParams")
    }
}

impl<V: UintExt> FieldParams_<V> {
    /// Whether calls over this field run no accelerated kernel; `false`
    /// outside test builds.
    fn scalar_dispatch(&self) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        {
            self.scalar_dispatch
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            false
        }
    }

    fn fmt_named(&self, f: &mut fmt::Formatter<'_>, name: &str) -> fmt::Result {
        let polynomial = if self.m == V::BITS as usize {
            "modulus_tail"
        } else {
            "primitive_poly"
        };
        f.debug_struct(name)
            .field("m", &self.m)
            .field(polynomial, &self.primitive_poly)
            .finish()
    }
}

impl<V: UintExt> PartialEq for FieldParams_<V> {
    fn eq(&self, other: &Self) -> bool {
        self.m == other.m && self.primitive_poly == other.primitive_poly
    }
}

impl<V: UintExt> Eq for FieldParams_<V> {}

/// An element of a binary extension field GF(2^m).
///
/// Elements are represented as polynomials over GF(2) with degree < m,
/// encoded as binary integers where bit i represents the coefficient of x^i.
///
/// The type parameter `V` controls the underlying integer representation.
/// Use [`Gf2mElement`] (alias for `Gf2mElement_<u64>`) for the common case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gf2mElement_<V: UintExt = u64> {
    value: V,
    params: Arc<FieldParams_<V>>,
}

/// Convenience alias: `Gf2mElement` is `Gf2mElement_<u64>`.
pub type Gf2mElement = Gf2mElement_<u64>;

#[cold]
#[inline(never)]
fn same_params<V: UintExt>(left: &FieldParams_<V>, right: &FieldParams_<V>) -> bool {
    left == right
}

impl<V: UintExt> Gf2mField_<V> {
    /// Largest extension degree supported by this run-time field carrier.
    pub const MAX_DEGREE: usize = if V::BITS == u128::BITS {
        u128::BITS as usize
    } else {
        (V::BITS - 1) as usize
    };

    /// Creates a new GF(2^m) field with the specified defining polynomial.
    ///
    /// `primitive_poly` is the defining polynomial of degree `m`, with its
    /// leading coefficient explicit at bit `m`. It must be **irreducible**;
    /// primitivity is not required, since [`Self::with_tables`] builds its
    /// tables from a generator found by search.
    ///
    /// # Panics
    ///
    /// Panics if `m == 0` or `m >= V::BITS` (the polynomial is stored with its
    /// leading coefficient explicit at bit `m`, which must fit in `V`).
    pub fn new(m: usize, primitive_poly: V) -> Self {
        assert!(m > 0, "Extension degree m must be positive");
        assert!(
            m < V::BITS as usize,
            "Extension degree m={} must be strictly less than {} bits for this integer type",
            m,
            V::BITS
        );

        Self::from_modulus_repr(m, primitive_poly)
    }

    /// Constructs GF(2^m) with the irreducible modulus `x^m + tail`.
    ///
    /// Bit `i` of `tail` is the coefficient of `x^i`. The monic coefficient
    /// is implicit, so `u128` supports degree 128.
    ///
    /// # Panics
    ///
    /// Panics if `m` is outside `1..=MAX_DEGREE` or `tail` has bits at or
    /// above `m`. Irreducibility is the caller's contract, as in [`Self::new`].
    pub(crate) fn from_modulus_tail(m: usize, tail: V) -> Self {
        assert!(
            (1..=Self::MAX_DEGREE).contains(&m),
            "Unsupported degree {m}"
        );
        if m == V::BITS as usize {
            return Self::from_modulus_repr(m, tail);
        }
        assert!(
            (tail >> m as u32).is_zero(),
            "Modulus tail exceeds degree {m}"
        );
        Self::from_modulus_repr(m, (V::ONE << m as u32) | tail)
    }

    fn from_modulus_repr(m: usize, primitive_poly: V) -> Self {
        #[cfg(feature = "simd")]
        let (simd_mul_fn, clmul_fn, clmul_barrett_fn) = if V::IS_U64 {
            let fns = crate::simd::maybe_gf2m();
            (
                fns.map(|f| f.mul_fn),
                fns.and_then(|f| f.clmul_fn),
                fns.and_then(|f| f.clmul_barrett_fn),
            )
        } else {
            (None, None, None)
        };

        // Create Barrett reducer when SIMD clmul is available (for the split
        // PCLMULQDQ + Barrett path). Only create when the polynomial is valid:
        // leading bit must be at position m.
        #[cfg(feature = "simd")]
        let barrett_reducer = if clmul_fn.is_some()
            && (m as u32) <= 63
            && m > 0
            && (primitive_poly.as_u64_truncated() >> (m as u32)) == 1
        {
            Some(BarrettReducer::new(
                primitive_poly.as_u64_truncated() as u128,
                m as u32,
            ))
        } else {
            None
        };

        #[cfg(not(feature = "simd"))]
        let barrett_reducer = None;

        let wide_reducer = if m > u64::BITS as usize
            && (m == V::BITS as usize || (primitive_poly >> m as u32) == V::ONE)
        {
            let tail = primitive_poly & V::low_mask(m as u32);
            Some(BarrettReducerWide::new(wide_words(tail), m as u32))
        } else {
            None
        };

        let word_modulus = (V::IS_U64
            && (1..u64::BITS as usize).contains(&m)
            && (primitive_poly >> m as u32) == V::ONE)
            .then(|| {
                gf2_kernels_simd::gf2m::WordModulus::new(
                    primitive_poly.as_u64_truncated() ^ (1 << m),
                    m as u32,
                )
            });

        Gf2mField_ {
            params: Arc::new(FieldParams_ {
                m,
                primitive_poly,
                log_table: None,
                exp_table: None,
                #[cfg(feature = "simd")]
                simd_mul_fn,
                #[cfg(feature = "simd")]
                clmul_fn,
                #[cfg(feature = "simd")]
                clmul_barrett_fn,
                barrett_reducer,
                wide_reducer,
                word_modulus,
                field_id: OnceLock::new(),
                #[cfg(any(test, feature = "test-support"))]
                scalar_dispatch: false,
            }),
        }
        .with_cached_field_id()
    }

    /// This field with no SIMD, vector or carry-less-instruction kernel run by
    /// any operation over it when `scalar_only`, so every accelerated hook
    /// declines and every product takes the portable path, or on the
    /// dispatched lanes otherwise. Its elements carry the choice, so each call
    /// reads it from its operands, on whichever thread runs it; elements of
    /// another field keep their own.
    ///
    /// The returned field has new parameters, so its elements fail the
    /// pointer comparison the table lane makes against elements of `self`.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn with_scalar_dispatch(self, scalar_only: bool) -> Self {
        let tables = self.has_tables();
        let mut field = Self::from_modulus_repr(self.params.m, self.params.primitive_poly);
        if tables {
            field = field.with_tables();
        }
        let params = Arc::get_mut(&mut field.params)
            .expect("a field built here holds its only parameter handle");
        params.scalar_dispatch = scalar_only;
        #[cfg(feature = "simd")]
        if scalar_only {
            params.simd_mul_fn = None;
            params.clmul_fn = None;
            params.clmul_barrett_fn = None;
            params.barrett_reducer = None;
        }
        field
    }

    fn with_cached_field_id(self) -> Self {
        if let Ok(id) = crate::field::extension::gf2m_field_id(&self) {
            let _ = self.params.field_id.set(id);
        }
        self
    }

    /// Returns the extension degree m.
    pub fn degree(&self) -> usize {
        self.params.m
    }

    /// Returns the number of nonzero elements, `2^m - 1`.
    pub fn unit_group_order(&self) -> V {
        V::low_mask(self.degree() as u32)
    }

    /// Returns the tail of the defining polynomial `x^m + tail(x)`.
    /// Bit `i` represents the coefficient of `x^i`, with the monic term implicit.
    pub fn modulus_tail(&self) -> V {
        self.modulus_repr() & self.unit_group_order()
    }

    /// Returns the stored polynomial, whose monic term is implicit at full width.
    pub(crate) fn modulus_repr(&self) -> V {
        self.params.primitive_poly
    }

    /// Whether this field keeps its calls off the accelerated kernels; see
    /// [`Self::with_scalar_dispatch`].
    pub(super) fn scalar_dispatch(&self) -> bool {
        self.params.scalar_dispatch()
    }

    /// Creates a field element from a binary representation: bit i of `value` is
    /// the coefficient of x^i.
    ///
    /// # Panics
    ///
    /// Panics if value has bits set beyond degree m-1.
    pub fn element(&self, value: V) -> Gf2mElement_<V> {
        assert!(
            self.params.m == V::BITS as usize || (value >> (self.params.m as u32)).is_zero(),
            "Element value exceeds field size"
        );
        Gf2mElement_ {
            value,
            params: Arc::clone(&self.params),
        }
    }

    /// Returns the additive identity (zero) of the field.
    pub fn zero(&self) -> Gf2mElement_<V> {
        Gf2mElement_ {
            value: V::ZERO,
            params: Arc::clone(&self.params),
        }
    }

    /// Returns the multiplicative identity (one) of the field.
    pub fn one(&self) -> Gf2mElement_<V> {
        Gf2mElement_ {
            value: V::ONE,
            params: Arc::clone(&self.params),
        }
    }

    /// Eagerly prepares log and antilog tables for multiplication and inversion.
    ///
    /// For a field of order `q = 2^m` with `m ≤ 16`, the tables hold
    /// `4q - 2` bytes of entries. Setup takes at most `(q - 1)^2` field multiplications.
    /// A larger field is returned unchanged.
    ///
    /// # Panics
    /// Panics if generator search fails for an invalid defining polynomial.
    pub fn with_tables(self) -> Self {
        if self.params.m > 16 {
            return self;
        }

        let (log_table, exp_table) =
            Self::generate_tables(self.params.m, self.params.primitive_poly);

        #[cfg(feature = "simd")]
        let simd_mul_fn = self.params.simd_mul_fn;
        #[cfg(feature = "simd")]
        let clmul_fn = self.params.clmul_fn;
        #[cfg(feature = "simd")]
        let clmul_barrett_fn = self.params.clmul_barrett_fn;
        let barrett_reducer = self
            .params
            .barrett_reducer
            .as_ref()
            .map(|r| BarrettReducer::new(r.modulus(), r.degree()));

        Gf2mField_ {
            params: Arc::new(FieldParams_ {
                m: self.params.m,
                primitive_poly: self.params.primitive_poly,
                log_table: Some(log_table),
                exp_table: Some(exp_table),
                #[cfg(feature = "simd")]
                simd_mul_fn,
                #[cfg(feature = "simd")]
                clmul_fn,
                #[cfg(feature = "simd")]
                clmul_barrett_fn,
                barrett_reducer,
                wide_reducer: None,
                word_modulus: self.params.word_modulus,
                field_id: self.params.field_id.clone(),
                #[cfg(any(test, feature = "test-support"))]
                scalar_dispatch: self.params.scalar_dispatch,
            }),
        }
    }

    /// Returns true if this field has precomputed log/antilog tables.
    pub fn has_tables(&self) -> bool {
        self.params.log_table.is_some() && self.params.exp_table.is_some()
    }

    /// Returns the primitive element (generator) used for table generation, if tables exist.
    pub fn primitive_element(&self) -> Option<Gf2mElement_<V>> {
        self.exp_value(1)
    }

    /// Returns the discrete logarithm of an element (if tables exist).
    ///
    /// Returns the value i such that α^i = element, where α is the primitive element.
    /// Returns None for zero or if tables don't exist.
    pub fn discrete_log(&self, element: &Gf2mElement_<V>) -> Option<u16> {
        if element.is_zero() || !self.has_tables() {
            return None;
        }

        self.params
            .log_table
            .as_ref()
            .map(|log| log[element.value().to_usize()])
    }

    /// Returns the raw antilog (`exp`) table, if precomputed.
    ///
    /// `exp_table[i] = α^i` (as a field-element value) for
    /// `i = 0..2^m - 1`, where `α` is the primitive element. The table has
    /// exactly `order = 2^m - 1` entries. Returns `None` for fields without
    /// tables (`m > 16` or constructed via [`Gf2mField::new`] rather than
    /// [`with_tables`](Self::with_tables)).
    ///
    /// This is the exact device-upload source for the GPU `gf_mul` kernel
    /// (`gf2-kernels-hip`): handing the *live* table to the device guarantees
    /// the GPU multiply is bit-identical to the CPU table path
    /// ([`Gf2mField`] `Mul`), with no on-device table regeneration.
    pub fn exp_table(&self) -> Option<&[u16]> {
        self.params.exp_table.as_deref()
    }

    /// Returns the raw discrete-log (`log`) table, if precomputed.
    ///
    /// `log_table[v]` is the discrete log of the field-element value `v`
    /// (i.e. `α^log_table[v] = v`) for `v = 1..2^m - 1`; `log_table[0]` is a
    /// don't-care `0` (zero has no log). The table has exactly `2^m` entries.
    /// Returns `None` for fields without tables (see [`exp_table`](Self::exp_table)).
    ///
    /// Paired with [`exp_table`](Self::exp_table), this is the exact
    /// device-upload source for the GPU `gf_mul` kernel.
    pub fn log_table(&self) -> Option<&[u16]> {
        self.params.log_table.as_deref()
    }

    /// Returns α^i where α is the primitive element (if tables exist).
    pub fn exp_value(&self, i: usize) -> Option<Gf2mElement_<V>> {
        if !self.has_tables() {
            return None;
        }

        self.params.exp_table.as_ref().map(|exp| {
            let order = (1 << self.params.m) - 1;
            let idx = i % order;
            self.element(V::from_u16(exp[idx]))
        })
    }

    /// Generates log and exp tables for a field.
    ///
    /// Only called when m ≤ 16 (guarded by `with_tables()`), so `1usize << m`
    /// and u16 table indices are safe for any backing type V.
    fn generate_tables(m: usize, primitive_poly: V) -> (Vec<u16>, Vec<u16>) {
        small_field_log_tables(
            1 << m,
            V::from_u16,
            |v| v.to_usize() as u16,
            |a, b| Self::mul_raw(a, *b, m, primitive_poly),
        )
        .expect("an irreducible modulus defines a cyclic multiplicative group")
    }

    /// Raw multiplication without tables (used during table generation).
    pub(crate) fn mul_raw(a: V, b: V, m: usize, primitive_poly: V) -> V {
        if a.is_zero() || b.is_zero() {
            return V::ZERO;
        }

        let mut result = V::ZERO;
        let mut temp = a;

        for i in 0..m {
            if b.bit(i as u32) {
                result ^= temp;
            }

            let will_overflow = temp.bit((m - 1) as u32);
            temp = temp << 1;

            if will_overflow {
                temp ^= primitive_poly;
            }
        }

        result & V::low_mask(m as u32)
    }
}

impl Gf2mField_ {
    /// Returns the number of elements in the field (2^m).
    ///
    /// Returns `u64` to avoid overflow on 32-bit targets where `usize` is only 32 bits.
    pub fn order(&self) -> u64 {
        1u64 << self.params.m
    }

    /// Verifies that the defining polynomial is primitive: irreducible, with
    /// `x` of multiplicative order 2^m - 1.
    ///
    /// Uses [`crate::primitive_polys::is_primitive_u128`] and its tabulated
    /// order factors, with O((k + 1)m²) word operations for k distinct
    /// prime factors of 2^m - 1 and O(1) auxiliary space.
    pub fn verify_primitive(&self) -> bool {
        crate::primitive_polys::is_primitive_u128(self.params.primitive_poly.into())
    }

    // Candidates can be reducible, outside the contract of Gf2mField::new.
    #[cfg(test)]
    pub(crate) fn candidate(polynomial: u64) -> Self {
        assert!(polynomial > 1);
        let degree = 63 - polynomial.leading_zeros();
        Self::from_modulus_repr(degree as usize, polynomial)
    }

    /// Tests irreducibility over GF(2) by Rabin's criterion (`@/citation/Rabin1980`).
    ///
    /// Uses O(m²) word operations and O(1) auxiliary space.
    pub fn is_irreducible_rabin(&self) -> bool {
        crate::primitive_polys::is_irreducible_u128(
            self.params.primitive_poly.into(),
            self.params.m as u32,
        )
    }

    /// Creates the GF(2^8) field of [`Poly11d`](crate::gf2m::Poly11d), with
    /// primitive polynomial x^8 + x^4 + x^3 + x^2 + 1 (0x11D).
    ///
    /// This is not the AES polynomial 0x11B (`@/citation/Nist2001` Section 4.2)
    /// of [`Poly11b`](crate::gf2m::Poly11b).
    pub fn gf256() -> Self {
        Gf2mField::new(8, crate::gf2m::POLY_11D)
    }

    /// Creates the GF(2^16) field of the DVB-T2 BCH code
    /// (`@/citation/Etsi2015`), with primitive polynomial
    /// x^16 + x^5 + x^3 + x^2 + 1, the degree-16 entry of
    /// [`PrimitivePolynomialDatabase::standard`](crate::primitive_polys::PrimitivePolynomialDatabase::standard).
    pub fn gf65536() -> Self {
        Gf2mField::new(16, crate::gf2m::POLY_DVB_T2_16)
    }

    /// `y[i] += c · x[i]` over byte-coded elements of this GF(2^8) field, as
    /// erasure codes multiply a region by a constant.
    ///
    /// The bytes are the field's elements in its polynomial basis. The call
    /// runs the dispatched byte-region kernel over the field's cached split
    /// tables: two `vpshufb` nibble lookups per 32 bytes with the `simd`
    /// feature on AVX2 hosts, table lookups otherwise; both write the same
    /// bytes. Takes O(`x.len()`) time and allocates nothing after the field's
    /// first byte-region call initializes the modulus's 8 KiB of product
    /// tables and 256-byte inverse table if needed.
    ///
    /// # Panics
    ///
    /// Panics unless the field has degree 8 and `x.len() == y.len()`.
    pub fn gf256_axpy(&self, c: u8, x: &[u8], y: &mut [u8]) {
        let axpy = self.resolve_gf256_axpy();
        assert_eq!(x.len(), y.len(), "gf256_axpy: region lengths differ");
        axpy(c, x, y);
    }

    /// Binds the kernel and split tables of [`Self::gf256_axpy`] once.
    /// Each call `axpy(c, x, y)` takes linear time and may use a different
    /// coefficient and region length.
    ///
    /// # Panics
    ///
    /// Panics unless the field has degree 8. The returned function panics
    /// if the lengths of `x` and `y` differ.
    #[inline]
    pub fn resolve_gf256_axpy(&self) -> impl Fn(u8, &[u8], &mut [u8]) + Copy {
        let tables = self.gf256_split_tables();
        let mul_add = crate::gf256_region(self.params.scalar_dispatch()).mul_add;
        move |c, x, y| mul_add(&tables[usize::from(c)], x, y)
    }

    /// Multiplies every byte-coded element of `y` by `c` in place.
    /// Takes O(`y.len()`) time and shares the cached split tables of
    /// [`Self::gf256_axpy`].
    ///
    /// # Panics
    ///
    /// Panics unless the field has degree 8.
    pub fn gf256_scale(&self, c: u8, y: &mut [u8]) {
        let tables = self.gf256_split_tables();
        (crate::gf256_region(self.params.scalar_dispatch()).scale)(&tables[usize::from(c)], y);
    }

    /// `c = a · b` over byte-coded elements of this GF(2^8) field: `a` is
    /// `m × k`, `b` `k × n` and `c` `m × n`, all row-major, and `c` is
    /// overwritten.
    ///
    /// The product runs in the cache blocks of
    /// [`Gf256GemmBlocking::structural`](crate::gf2m::Gf256GemmBlocking::structural)
    /// through the dispatched byte kernel, which holds four rows of `c` in
    /// registers across each block's inner dimension. The product takes
    /// O(`m · k · n`) work. Alignment or cache-set padding can require
    /// O(`k · n`) scratch bytes for a shared copy of `b`. With `parallel`,
    /// large products split output rows across the caller's Rayon pool.
    ///
    /// # Panics
    ///
    /// Panics unless the field has degree 8 and the slices hold `m · k`,
    /// `k · n` and `m · n` bytes.
    pub fn gf256_gemm(&self, m: usize, k: usize, n: usize, a: &[u8], b: &[u8], c: &mut [u8]) {
        self.gf256_gemm_with(
            m,
            k,
            n,
            a,
            b,
            c,
            crate::gf2m::Gf256GemmBlocking::structural(),
        );
    }

    /// [`Self::gf256_gemm`] in the caller's cache blocks.
    ///
    /// # Panics
    ///
    /// As [`Self::gf256_gemm`].
    #[allow(clippy::too_many_arguments)]
    pub fn gf256_gemm_with(
        &self,
        m: usize,
        k: usize,
        n: usize,
        a: &[u8],
        b: &[u8],
        c: &mut [u8],
        blocking: crate::gf2m::Gf256GemmBlocking,
    ) {
        let tables = self.gf256_split_tables();
        assert_eq!(a.len(), m * k, "gf256_gemm: a holds m * k bytes");
        assert_eq!(b.len(), k * n, "gf256_gemm: b holds k * n bytes");
        assert_eq!(c.len(), m * n, "gf256_gemm: c holds m * n bytes");
        crate::gf2m::byte_table::gemm_bytes(
            tables,
            &crate::gf2m::byte_table::GemmShape { m, k, n },
            blocking,
            a,
            b,
            c,
            self.params.scalar_dispatch(),
        );
    }

    /// `c = a · b` over byte-coded elements of this GF(2^8) field with `b`
    /// given transposed: `a` is `m × k`, `b_t` `n × k` and `c` `m × n`, all
    /// row-major, and `c` is overwritten.
    ///
    /// Restores `b` to row order in square tiles, `O(k · n)` byte moves,
    /// then runs [`Self::gf256_gemm`]'s product, in the blocks and tiles of
    /// [`Gf256GemmBlocking::structural`](crate::gf2m::Gf256GemmBlocking::structural).
    /// Allocates the `k · n` bytes of the restored operand.
    ///
    /// # Panics
    ///
    /// Panics unless the field has degree 8 and the slices hold `m · k`,
    /// `n · k` and `m · n` bytes.
    pub fn gf256_gemm_transposed(
        &self,
        m: usize,
        k: usize,
        n: usize,
        a: &[u8],
        b_t: &[u8],
        c: &mut [u8],
    ) {
        self.gf256_gemm_transposed_with(
            m,
            k,
            n,
            a,
            b_t,
            c,
            crate::gf2m::Gf256GemmBlocking::structural(),
        );
    }

    /// [`Self::gf256_gemm_transposed`] in the caller's blocks and tiles.
    ///
    /// # Panics
    ///
    /// As [`Self::gf256_gemm_transposed`].
    #[allow(clippy::too_many_arguments)]
    pub fn gf256_gemm_transposed_with(
        &self,
        m: usize,
        k: usize,
        n: usize,
        a: &[u8],
        b_t: &[u8],
        c: &mut [u8],
        blocking: crate::gf2m::Gf256GemmBlocking,
    ) {
        let tables = self.gf256_split_tables();
        assert_eq!(a.len(), m * k, "gf256_gemm: a holds m * k bytes");
        assert_eq!(b_t.len(), n * k, "gf256_gemm: b_t holds n * k bytes");
        assert_eq!(c.len(), m * n, "gf256_gemm: c holds m * n bytes");
        crate::gf2m::byte_table::gemm_transposed_bytes(
            tables,
            &crate::gf2m::byte_table::GemmShape { m, k, n },
            blocking,
            a,
            b_t,
            c,
            self.params.scalar_dispatch(),
            None,
        );
    }

    fn gf256_split_tables(&self) -> &'static crate::gf2m::byte_table::Gf256SplitTables {
        assert_eq!(
            self.params.m, 8,
            "byte-region operations need a GF(2^8) field"
        );
        Resolution::of(ResourcePolicy::Ordinary)
            .byte_tables(true)
            .expect("byte region uses indexed tables")
            .byte_products(8, (self.params.primitive_poly & 0xff) as u8)
    }
}

impl<V: UintExt> Gf2mElement_<V> {
    /// Decides whether `rhs` belongs to this element's field. Descriptors are
    /// compared by pointer first; separately constructed descriptors of one
    /// field pass on their degree and defining polynomial.
    #[inline(always)]
    fn same_field(&self, rhs: &Self) -> bool {
        Arc::ptr_eq(&self.params, &rhs.params) || same_params(&self.params, &rhs.params)
    }

    /// The cell caching this element's field identity, shared by every
    /// element and descriptor of the field.
    pub(crate) fn field_id_cell(&self) -> &OnceLock<FieldId> {
        &self.params.field_id
    }

    /// Returns the binary representation of this element.
    pub fn value(&self) -> V {
        self.value
    }

    /// Returns the field this element belongs to.
    ///
    /// # Complexity
    ///
    /// `O(1)`: the returned field clones the shared `Arc` holding the
    /// parameters, so the call is one reference-count bump and copies neither
    /// the defining polynomial nor the log and exponential tables.
    pub fn field(&self) -> Gf2mField_<V> {
        Gf2mField_ {
            params: Arc::clone(&self.params),
        }
    }

    /// Returns the Barrett reducer, if available (crate-internal).
    #[cfg(feature = "simd")]
    pub(crate) fn barrett_reducer(&self) -> Option<&BarrettReducer> {
        self.params.barrett_reducer.as_ref()
    }

    /// Returns the SIMD batch carry-less multiplication function, if available (crate-internal).
    #[cfg(feature = "simd")]
    pub(crate) fn clmul_batch_fn(&self) -> Option<simd_gf2m::ClmulBatchFn> {
        if self.params.scalar_dispatch() {
            return None;
        }
        crate::simd::maybe_gf2m().and_then(|f| f.clmul_batch_fn)
    }

    /// Returns the SIMD single carry-less multiplication function, if available (crate-internal).
    #[cfg(feature = "simd")]
    pub(crate) fn clmul_fn(&self) -> Option<simd_gf2m::ClmulFn> {
        self.params.clmul_fn
    }

    /// Creates an element with the given raw value in the same field as `self` (crate-internal).
    ///
    /// The caller must ensure `value` is already reduced (fits in m bits).
    pub(crate) fn with_raw_value(&self, value: V) -> Self {
        Gf2mElement_ {
            value,
            params: Arc::clone(&self.params),
        }
    }

    /// Returns true if this is the zero element.
    pub fn is_zero(&self) -> bool {
        self.value == V::ZERO
    }

    /// Returns true if this is the multiplicative identity (one).
    pub fn is_one(&self) -> bool {
        self.value == V::ONE
    }

    /// Returns the multiplicative inverse, or `None` for zero.
    ///
    /// A [table-backed field](Gf2mField_::with_tables) uses at most two
    /// lookups. Without tables, inversion uses O(m) field multiplications.
    pub fn inverse(&self) -> Option<Gf2mElement_<V>> {
        if self.is_zero() {
            return None;
        }

        if self.is_one() {
            return Some(self.clone());
        }

        if let (Some(log), Some(exp)) = (&self.params.log_table, &self.params.exp_table) {
            // The log is nonzero for every remaining input.
            let k = usize::from(log[self.value.to_usize()]);
            return Some(self.with_raw_value(V::from_u16(exp[exp.len() - k])));
        }

        // a^(2^m - 1) = 1 for all non-zero a, so a^(-1) = a^(2^m - 2).
        let m = self.params.m;
        // 2^m - 2 = (2^m - 1) XOR 1
        let exp = V::low_mask(m as u32) ^ V::ONE;

        let mut result = Gf2mElement_ {
            value: V::ONE,
            params: Arc::clone(&self.params),
        };
        let mut base = self.clone();
        let mut e = exp;

        let mut bit_pos = 0u32;
        while bit_pos < V::BITS {
            if e.bit(0) {
                result = &result * &base;
            }
            base = &base * &base;
            e = e >> 1;
            bit_pos += 1;
            if e.is_zero() {
                break;
            }
        }

        Some(result)
    }

    /// Computes the minimal polynomial of this field element over GF(2): the
    /// product of (x - c) over the conjugates c ∈ {α, α^2, α^4, ..., α^(2^(d-1))},
    /// of degree d dividing m. The minimal polynomial of zero is x.
    ///
    /// # Complexity
    ///
    /// `O(d)` GF(2^m) multiplications to collect the conjugate orbit
    /// (`d = degree of the minimal polynomial, with d | m`), plus `O(d^2)`
    /// base-field operations to build the product polynomial. In practice
    /// `d ≤ m`, so total work is bounded by `O(m^2)` GF(2^m) operations.
    pub fn minimal_polynomial(&self) -> Gf2mPoly_<V> {
        // Special case: minimal polynomial of 0 is x
        if self.is_zero() {
            return Gf2mPoly_::new(vec![
                Gf2mElement_ {
                    value: V::ZERO,
                    params: Arc::clone(&self.params),
                },
                Gf2mElement_ {
                    value: V::ONE,
                    params: Arc::clone(&self.params),
                },
            ]);
        }

        // Find all conjugates: α, α^2, α^4, α^8, ... until we cycle back
        let mut conjugates = Vec::new();
        let mut current = self.clone();

        loop {
            if conjugates
                .iter()
                .any(|c: &Gf2mElement_<V>| c.value == current.value)
            {
                break;
            }
            conjugates.push(current.clone());
            current = &current * &current;
        }

        let one = Gf2mElement_ {
            value: V::ONE,
            params: Arc::clone(&self.params),
        };
        let mut result = Gf2mPoly_::constant(one);

        for conjugate in conjugates {
            let term = Gf2mPoly_::new(vec![
                conjugate,
                Gf2mElement_ {
                    value: V::ONE,
                    params: Arc::clone(&self.params),
                },
            ]);
            result = &result * &term;
        }

        result
    }
}

impl<V: UintExt> Add for &Gf2mElement_<V> {
    type Output = Gf2mElement_<V>;

    /// Adds by XOR; the sum carries the left operand's descriptor.
    ///
    /// # Panics
    ///
    /// Panics when the operands belong to different fields.
    fn add(self, rhs: Self) -> Self::Output {
        assert!(
            self.same_field(rhs),
            "Cannot add elements from different fields"
        );
        Gf2mElement_ {
            value: self.value ^ rhs.value,
            params: Arc::clone(&self.params),
        }
    }
}

impl<V: UintExt> Add for Gf2mElement_<V> {
    type Output = Gf2mElement_<V>;

    fn add(self, rhs: Self) -> Self::Output {
        &self + &rhs
    }
}

impl<V: UintExt> Mul for &Gf2mElement_<V> {
    type Output = Gf2mElement_<V>;

    /// Multiplies through the left operand's descriptor, which the product
    /// carries.
    ///
    /// # Panics
    ///
    /// Panics when the operands belong to different fields.
    fn mul(self, rhs: Self) -> Self::Output {
        assert!(
            self.same_field(rhs),
            "Cannot multiply elements from different fields"
        );

        if self.value.is_zero() || rhs.value.is_zero() {
            return Gf2mElement_ {
                value: V::ZERO,
                params: Arc::clone(&self.params),
            };
        }

        // Priority 1: table-based multiplication.
        if let (Some(log_table), Some(exp_table)) = (
            self.params.log_table.as_ref(),
            self.params.exp_table.as_ref(),
        ) {
            let log_a = log_table[self.value.to_usize()] as usize;
            let log_b = log_table[rhs.value.to_usize()] as usize;
            let order = (1 << self.params.m) - 1;
            let log_result = (log_a + log_b) % order;

            return Gf2mElement_ {
                value: V::from_u16(exp_table[log_result]),
                params: Arc::clone(&self.params),
            };
        }

        // Priority 2a: all-in-one PCLMULQDQ + Barrett kernel (3 clmul ops in one
        // target_feature scope).
        #[cfg(feature = "simd")]
        if let (Some(clmul_barrett_fn), Some(barrett)) = (
            self.params.clmul_barrett_fn,
            self.params.barrett_reducer.as_ref(),
        ) {
            let result = clmul_barrett_fn(
                self.value.as_u64_truncated(),
                rhs.value.as_u64_truncated(),
                barrett.mu() as u64,
                barrett.modulus() as u64,
                barrett.degree(),
            );
            return Gf2mElement_ {
                value: V::from_u64(result),
                params: Arc::clone(&self.params),
            };
        }

        // Priority 2b: Split PCLMULQDQ raw clmul + Barrett reduction (fallback
        // when the all-in-one kernel is unavailable).
        #[cfg(feature = "simd")]
        if let (Some(clmul_fn), Some(barrett)) =
            (self.params.clmul_fn, self.params.barrett_reducer.as_ref())
        {
            let product = clmul_fn(self.value.as_u64_truncated(), rhs.value.as_u64_truncated());
            let result = barrett.reduce_with_clmul(product, clmul_fn);
            return Gf2mElement_ {
                value: V::from_u64(result),
                params: Arc::clone(&self.params),
            };
        }

        // Priority 3: SIMD combined mul+reduce.
        #[cfg(feature = "simd")]
        if let Some(simd_mul_fn) = self.params.simd_mul_fn {
            let result = simd_mul_fn(
                self.value.as_u64_truncated(),
                rhs.value.as_u64_truncated(),
                self.params.m,
                self.params.primitive_poly.as_u64_truncated(),
            );
            return Gf2mElement_ {
                value: V::from_u64(result),
                params: Arc::clone(&self.params),
            };
        }

        let wide_reducer = self
            .params
            .wide_reducer
            .as_ref()
            .filter(|_| V::BITS == u128::BITS);
        let result = if let Some(reducer) = wide_reducer {
            let [lo, hi] = mul_with_wide_reducer(
                reducer,
                &wide_words(self.value),
                &wide_words(rhs.value),
                self.params.scalar_dispatch(),
            );
            V::from_u64(lo) | (V::from_u64(hi) << u64::BITS)
        } else {
            Gf2mField_::<V>::mul_raw(
                self.value,
                rhs.value,
                self.params.m,
                self.params.primitive_poly,
            )
        };

        Gf2mElement_ {
            value: result,
            params: Arc::clone(&self.params),
        }
    }
}

#[inline]
fn wide_words<V: UintExt>(value: V) -> [u64; 2] {
    [
        value.as_u64_truncated(),
        (value >> u64::BITS).as_u64_truncated(),
    ]
}

impl<V: UintExt> Mul for Gf2mElement_<V> {
    type Output = Gf2mElement_<V>;

    fn mul(self, rhs: Self) -> Self::Output {
        &self * &rhs
    }
}

impl<V: UintExt> Div for &Gf2mElement_<V> {
    type Output = Gf2mElement_<V>;

    /// Divides through the left operand's descriptor, which the quotient
    /// carries.
    ///
    /// # Panics
    ///
    /// Panics when the operands belong to different fields or `rhs` is zero.
    fn div(self, rhs: Self) -> Self::Output {
        assert!(
            self.same_field(rhs),
            "Cannot divide elements from different fields"
        );

        let inv = rhs.inverse().expect("division by zero");
        self * &inv
    }
}

impl<V: UintExt> Div for Gf2mElement_<V> {
    type Output = Gf2mElement_<V>;

    fn div(self, rhs: Self) -> Self::Output {
        &self / &rhs
    }
}

impl<V: UintExt> fmt::Display for Gf2mElement_<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#b}", self.value)
    }
}

// Hash only the element value, not the field context.
impl<V: UintExt> Hash for Gf2mElement_<V> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.value.hash(state);
    }
}

// Negation in GF(2^m): -a = a (every element is its own additive inverse)
impl<V: UintExt> Neg for &Gf2mElement_<V> {
    type Output = Gf2mElement_<V>;

    fn neg(self) -> Self::Output {
        self.clone()
    }
}

impl<V: UintExt> Neg for Gf2mElement_<V> {
    type Output = Gf2mElement_<V>;

    fn neg(self) -> Self::Output {
        self
    }
}

// Subtraction in GF(2^m) equals addition: a - b = a + b = a XOR b
#[allow(clippy::suspicious_arithmetic_impl)]
impl<V: UintExt> Sub for &Gf2mElement_<V> {
    type Output = Gf2mElement_<V>;

    /// Subtracts as addition; the difference carries the left operand's
    /// descriptor.
    ///
    /// # Panics
    ///
    /// Panics when the operands belong to different fields.
    fn sub(self, rhs: Self) -> Self::Output {
        self + rhs
    }
}

#[allow(clippy::suspicious_arithmetic_impl)]
impl<V: UintExt> Sub for Gf2mElement_<V> {
    type Output = Gf2mElement_<V>;

    fn sub(self, rhs: Self) -> Self::Output {
        &self - &rhs
    }
}

impl<V: UintExt> Add<&Gf2mElement_<V>> for Gf2mElement_<V> {
    type Output = Gf2mElement_<V>;

    fn add(self, rhs: &Gf2mElement_<V>) -> Self::Output {
        &self + rhs
    }
}

#[allow(clippy::suspicious_arithmetic_impl)]
impl<V: UintExt> Sub<&Gf2mElement_<V>> for Gf2mElement_<V> {
    type Output = Gf2mElement_<V>;

    fn sub(self, rhs: &Gf2mElement_<V>) -> Self::Output {
        &self - rhs
    }
}

impl<V: UintExt> Mul<&Gf2mElement_<V>> for Gf2mElement_<V> {
    type Output = Gf2mElement_<V>;

    fn mul(self, rhs: &Gf2mElement_<V>) -> Self::Output {
        &self * rhs
    }
}

impl<V: UintExt> Div<&Gf2mElement_<V>> for Gf2mElement_<V> {
    type Output = Gf2mElement_<V>;

    fn div(self, rhs: &Gf2mElement_<V>) -> Self::Output {
        &self / rhs
    }
}

// AddAssign — required by FiniteField trait (and Wide: AddAssign bound)
impl<V: UintExt> AddAssign for Gf2mElement_<V> {
    /// Adds by XOR in place, keeping `self`'s descriptor.
    ///
    /// # Panics
    ///
    /// Panics when the operands belong to different fields.
    fn add_assign(&mut self, rhs: Self) {
        assert!(
            self.same_field(&rhs),
            "Cannot add elements from different fields"
        );
        self.value ^= rhs.value;
    }
}

impl<V: UintExt> AddAssign<&Gf2mElement_<V>> for Gf2mElement_<V> {
    /// Adds by XOR in place, keeping `self`'s descriptor.
    ///
    /// # Panics
    ///
    /// Panics when the operands belong to different fields.
    fn add_assign(&mut self, rhs: &Gf2mElement_<V>) {
        assert!(
            self.same_field(rhs),
            "Cannot add elements from different fields"
        );
        self.value ^= rhs.value;
    }
}

impl<V: UintExt> SubAssign<&Self> for Gf2mElement_<V> {
    /// # Panics
    /// Panics when the operands belong to different fields.
    fn sub_assign(&mut self, rhs: &Self) {
        self.add_assign(rhs);
    }
}

impl<V: UintExt> MulAssign<&Self> for Gf2mElement_<V> {
    /// # Panics
    /// Panics when the operands belong to different fields.
    fn mul_assign(&mut self, rhs: &Self) {
        *self = &*self * rhs;
    }
}

#[cfg(not(verify_lean))]
impl<V: UintExt> super::newton_john::PackedResidue for Gf2mElement_<V> {
    type Witness<'a> = &'a Self;

    #[inline]
    fn degree(w: &Self) -> usize {
        w.params.m
    }

    /// The defining polynomial without its degree-`m` term, truncated to
    /// the low word.
    #[inline]
    fn modulus_low(w: &Self) -> u64 {
        let m = w.params.m;
        w.params.primitive_poly.as_u64_truncated() & (u64::MAX >> 64usize.saturating_sub(m))
    }

    #[inline]
    fn residue(&self) -> u64 {
        self.value.as_u64_truncated()
    }

    #[inline]
    fn store_residue<const ADD: bool>(&mut self, value: u64) {
        self.value = V::from_u64(if ADD {
            self.value.as_u64_truncated() ^ value
        } else {
            value
        });
    }
}

#[cfg(not(verify_lean))]
impl<V: UintExt> super::elimination::ByteCarrier for Gf2mElement_<V> {
    const ELIGIBLE: bool = V::IS_U64;

    fn tables(w: &Self) -> &'static super::byte_table::Gf256SplitTables {
        use super::newton_john::PackedResidue;
        Resolution::of(crate::field::FiniteField::resource_policy(w))
            .byte_tables(true)
            .expect("admitted byte carrier")
            .byte_products(8, Self::modulus_low(w) as u8)
    }

    fn byte(&self) -> u8 {
        self.value.as_u64_truncated() as u8
    }

    fn element(w: &Self, byte: u8) -> Self {
        Self {
            value: V::from_u64(u64::from(byte)),
            params: Arc::clone(&w.params),
        }
    }

    #[inline]
    fn set_byte<const ADD: bool>(&mut self, _: &Self, byte: u8) {
        use super::newton_john::PackedResidue;
        self.store_residue::<ADD>(u64::from(byte));
    }

    #[inline]
    fn in_field(&self, w: &Self) -> bool {
        w.same_field(self)
    }
}

#[cfg(not(verify_lean))]
impl<V: UintExt> Gf2mElement_<V> {
    /// The degree and dispatch admission the byte hooks need beyond `ByteCarrier::ELIGIBLE`.
    #[inline]
    fn byte_admitted(&self) -> bool {
        self.params.m == 8 && !self.params.scalar_dispatch()
    }
}

impl<V: UintExt> crate::field::FiniteField for Gf2mElement_<V> {
    type Characteristic = u64;

    // XOR addition never overflows, so Wide = Self is correct for binary fields.
    type Wide = Self;

    #[cfg(not(verify_lean))]
    fn simd_ple_panel_lane(sample: Option<&Self>) -> Option<crate::field::PlePanelLane> {
        if !sample?.byte_admitted() {
            return None;
        }
        super::elimination::panel_lane::<Self>()
    }

    /// Declines, before writing, unless every element of rows `0..m` ×
    /// columns `col_lo..col_hi` belongs to the sample's field. The packing
    /// loop decides it with the arithmetic operators' test (pointer, then
    /// degree and polynomial), so separately constructed equal fields stay packed.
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
        use super::elimination::{ple_panel, with_scratch};

        if m == 0 || col_lo == col_hi {
            return None;
        }
        let sample = matrix.get(col_lo)?;
        Self::simd_ple_panel_lane(Some(sample))?;
        assert_eq!(perm.len(), m);
        // The sample borrows `matrix`, which the panel then borrows mutably.
        let witness = sample.clone();
        with_scratch(scratch, &witness, |w, s| {
            ple_panel(w, matrix, parent_cols, col_lo..col_hi, perm, pivot_cols, s)
        })
    }

    /// Declines, before writing, unless every element of `a`, `b` and `out`
    /// belongs to the sample's field. The packing loops and a pass over `out`
    /// decide it with the arithmetic operators' test (pointer, then degree and
    /// polynomial), so separately constructed equal fields stay packed.
    #[cfg(not(verify_lean))]
    fn try_simd_schur_update(
        _: crate::reference::Routes,
        a: &crate::field::matrix::MatView<'_, Self>,
        b: &crate::field::matrix::MatView<'_, Self>,
        out: &mut crate::field::matrix::MatViewMut<'_, Self>,
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    ) -> bool {
        use super::elimination::ByteCarrier;

        if a.rows() == 0 || a.cols() == 0 || b.cols() == 0 {
            return false;
        }
        let sample = &a.row_slice(0)[0];
        // The packing of `a` and `b` checks their fields; `out` is only written.
        let out_in_field = (0..out.rows()).all(|i| {
            out.as_view()
                .row_slice(i)
                .iter()
                .all(|cell| sample.same_field(cell))
        });
        if !Self::ELIGIBLE || !sample.byte_admitted() || !out_in_field {
            return false;
        }
        super::newton_john::try_schur(sample, a, b, out, scratch)
    }

    /// Declines, before writing, unless `b` and the triangle of `a` the solve
    /// reads belong to the field of `a`'s first element, decided as in the
    /// panel hook.
    #[cfg(not(verify_lean))]
    fn try_triangular_leaf<const UPPER: bool>(
        a: &crate::field::matrix::MatView<'_, Self>,
        b: &mut crate::field::matrix::MatViewMut<'_, Self>,
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
        diagonal: crate::field::matrix::UnitDiag,
    ) -> bool {
        use super::elimination::{triangular_carrier, with_scratch};

        if a.rows() == 0 {
            return false;
        }
        let sample = &a.row_slice(0)[0];
        if !sample.byte_admitted() {
            return false;
        }
        with_scratch(scratch, sample, |w, s| {
            triangular_carrier::<_, UPPER>(w, a, b, s, diagonal)
        })
    }

    #[cfg(not(verify_lean))]
    fn presentation_coordinates(
        &self,
    ) -> Option<impl crate::field::PresentationCoordinates<Self> + '_> {
        Some(crate::field::coordinates::BinaryCoordinates {
            witness: self,
            compatible: |a: &Self, b: &Self| a.same_field(b),
            index: |v: &Self| v.value().as_u64_truncated() as u16,
        })
    }

    fn characteristic(&self) -> u64 {
        2
    }

    fn extension_degree(&self) -> usize {
        self.params.m
    }

    fn is_zero(&self) -> bool {
        self.value == V::ZERO
    }

    fn is_one(&self) -> bool {
        self.value == V::ONE
    }

    fn inv(&self) -> Option<Self> {
        self.inverse()
    }

    fn zero_like(&self) -> Self {
        Gf2mElement_ {
            value: V::ZERO,
            params: Arc::clone(&self.params),
        }
    }

    fn one_like(&self) -> Self {
        Gf2mElement_ {
            value: V::ONE,
            params: Arc::clone(&self.params),
        }
    }

    fn to_wide(&self) -> Self::Wide {
        self.clone()
    }

    fn mul_to_wide(&self, rhs: &Self) -> Self::Wide {
        self.clone() * rhs
    }

    fn reduce_wide(wide: &Self::Wide) -> Self {
        wide.clone()
    }

    fn max_unreduced_additions() -> usize {
        usize::MAX
    }

    /// Runs a GF(2^8) fused multiply-add in one pass over the elements,
    /// looking each product up in the coefficient's 256 products, expanded
    /// once from its cached split table; allocates nothing.
    ///
    /// `crate::gf2m::byte_table::gf256_table_dispatch` states the predicate
    /// that selects this lane; it declines when the operands do not all share
    /// the coefficient's field context, so a mixed-context call reaches the
    /// caller's scalar loop and its field-context assertion.
    fn try_simd_axpy(_: crate::reference::Routes, y: &mut [Self], a: &Self, x: &[Self]) -> bool {
        let Some(table) = crate::gf2m::byte_table::gf256_table_dispatch(
            a.params.m,
            V::IS_U64,
            (a.params.primitive_poly.as_u64_truncated() & 0xff) as u8,
            Resolution::of(a.resource_policy()).byte_tables(!a.params.scalar_dispatch()),
            || {
                y.iter().all(|e| Arc::ptr_eq(&e.params, &a.params))
                    && x.iter().all(|e| Arc::ptr_eq(&e.params, &a.params))
            },
        ) else {
            return false;
        };

        crate::gf2m::byte_table::axpy_elements(
            y,
            x,
            &table[usize::from(a.value.as_u64_truncated() as u8)],
            |source| source.value.as_u64_truncated() as u8,
            |destination, product| {
                destination.value =
                    V::from_u64(destination.value.as_u64_truncated() ^ u64::from(product));
            },
        );
        true
    }

    fn gemm_capability_for(
        &self,
        _: crate::reference::Routes,
        _m: usize,
        _k: usize,
        _n: usize,
    ) -> crate::field::panel_gemm::GemmCapability {
        super::byte_table::classical_capability(
            V::IS_U64 && self.params.m == 8 && !self.params.scalar_dispatch(),
        )
    }

    fn trsm_blocked_min_rhs(&self) -> usize {
        // With one column the trailing update is a matrix-vector product.
        2
    }

    /// The thread's bounded field part lends the byte buffers of the whole-product,
    /// Schur and triangular hooks.
    fn with_gemm_scratch<R>(
        f: impl FnOnce(Option<&mut crate::field::panel_gemm::WorkspacePart>) -> R,
    ) -> R {
        crate::field::panel_gemm::with_gemm_field(|part| f(Some(part)))
    }

    #[cfg(not(verify_lean))]
    fn try_simd_gemm_row_major(
        _: crate::reference::Routes,
        a: &[Self],
        b: &[Self],
        m: usize,
        k: usize,
        n: usize,
        out: &mut [Self],
        _scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    ) -> bool {
        let Some(context) = a.first() else {
            return false;
        };
        let shape = super::byte_table::GemmShape { m, k, n };
        // Reassembly keeps the destination handles. Decline mixed fields
        // so the direct product retains its field checks.
        if !V::IS_U64
            || context.params.scalar_dispatch()
            || !super::sliced::admitted(context.params.m, &shape)
            || !a
                .iter()
                .chain(b)
                .chain(out.iter())
                .all(|x| context.same_field(x))
        {
            return false;
        }
        super::sliced::multiply(context, shape, a, b, out);
        true
    }

    /// Routes a dense GF(2^8) product through the blocked byte product;
    /// `crate::gf2m::byte_table::gf256_table_dispatch` states the predicate
    /// that selects this lane.
    ///
    /// The destination joins the operands in the field-context check because
    /// writing values in place keeps the destination's own handles, which the
    /// per-cell path replaces; declining sends a mixed-context product to that
    /// path and its field-context assertion. A left operand with no elements
    /// carries no field context to check against and also declines.
    ///
    /// The operand supplies the extension degree to the capability query.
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
        let Some(context) = a.first() else {
            return false;
        };
        let Some(table) = crate::gf2m::byte_table::gf256_table_dispatch(
            context.params.m,
            V::IS_U64,
            (context.params.primitive_poly.as_u64_truncated() & 0xff) as u8,
            Resolution::of(context.resource_policy())
                .byte_tables(!context.params.scalar_dispatch()),
            || {
                a.iter()
                    .chain(b_t.iter())
                    .chain(out.iter())
                    .all(|e| Arc::ptr_eq(&e.params, &context.params))
            },
        ) else {
            return false;
        };

        crate::gf2m::byte_table::gemm_region(
            a,
            b_t,
            &crate::gf2m::byte_table::GemmShape { m, k, n },
            out,
            table,
            crate::gf2m::Gf256GemmBlocking::structural(),
            |source| source.value.as_u64_truncated() as u8,
            |destination, product| destination.value = V::from_u64(u64::from(product)),
            super::byte_table::lent_bytes::<Self>(scratch),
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
        if !V::IS_U64 {
            return None;
        }
        Some(Box::new(super::word_basis::WordBasis::new(
            choice,
            super::word_basis::WordCarrier {
                dot: Self::word_dot,
                word: |x| x.value.as_u64_truncated(),
                element: Self::with_word,
            },
        )))
    }

    /// Takes the field of the first operand, or of `zero` for empty input.
    fn try_gf2m_word_dot_product(a: &[Self], b: &[Self], zero: &Self) -> Option<Self> {
        let context = a.first().unwrap_or(zero);
        let value = context.word_dot()?.dot(a, b, |x| context.word_operand(x));
        Some(context.with_word(value))
    }

    fn try_simd_spmv(
        a_row_ptr: &[usize],
        a_col_idx: &[usize],
        a_values: &[Self],
        x: &[Self],
        out: &mut [Self],
    ) -> bool {
        Self::word_csr(a_row_ptr, a_col_idx, a_values, x, 1, out)
    }

    fn try_simd_spmm(
        a_row_ptr: &[usize],
        a_col_idx: &[usize],
        a_values: &[Self],
        b: &[Self],
        _b_rows: usize,
        n: usize,
        out: &mut [Self],
    ) -> bool {
        Self::word_csr(a_row_ptr, a_col_idx, a_values, b, n, out)
    }
}

impl<V: UintExt> Gf2mElement_<V> {
    /// Delayed-reduction sums over this element's one-word field.
    fn word_dot(&self) -> Option<simd_word::WordDot> {
        let modulus = self.params.word_modulus?;
        Some(super::word_dot(modulus, self.params.scalar_dispatch()))
    }

    /// The word of an operand of a product with `self`.
    ///
    /// # Panics
    ///
    /// Panics when `x` belongs to another field, as a product would.
    #[inline(always)]
    fn word_operand(&self, x: &Self) -> u64 {
        assert!(
            self.same_field(x),
            "Cannot multiply elements from different fields"
        );
        x.value.as_u64_truncated()
    }

    fn with_word(&self, value: u64) -> Self {
        Gf2mElement_ {
            value: V::from_u64(value),
            params: Arc::clone(&self.params),
        }
    }

    /// Writes the CSR product into `out` in the field of its first entry.
    fn word_csr(
        row_ptr: &[usize],
        cols: &[usize],
        values: &[Self],
        rhs: &[Self],
        width: usize,
        out: &mut [Self],
    ) -> bool {
        let Some(context) = out.first().cloned() else {
            return false;
        };
        let Some(dot) = context.word_dot() else {
            return false;
        };
        dot.csr(
            row_ptr,
            cols,
            values,
            rhs,
            width,
            out,
            |x| context.word_operand(x),
            |cell, value| cell.value = V::from_u64(value),
        );
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Element multiplication reads its kernels from the parameters, so a
    /// scalar-dispatch field holds none while the dispatched field holds the
    /// host's, and both give the same products.
    #[cfg(feature = "simd")]
    #[test]
    fn scalar_dispatch_drops_the_cached_multiplication_kernels() {
        let field = Gf2mField::gf65536();
        let scalar_field = field.clone().with_scalar_dispatch(true);
        let host = crate::simd::maybe_gf2m();
        assert_eq!(field.params.simd_mul_fn.is_some(), host.is_some());
        assert_eq!(
            field.params.clmul_barrett_fn.is_some(),
            host.is_some_and(|fns| fns.clmul_barrett_fn.is_some())
        );
        assert!(scalar_field.params.simd_mul_fn.is_none());
        assert!(scalar_field.params.clmul_fn.is_none());
        assert!(scalar_field.params.clmul_barrett_fn.is_none());
        assert!(scalar_field.params.barrett_reducer.is_none());
        let sample = scalar_field.element(0x1234);
        assert!(sample.clmul_fn().is_none() && sample.clmul_batch_fn().is_none());
        for (x, y) in [(0x1234, 0xfedc), (0xffff, 0xffff), (1, 0x8000)] {
            assert_eq!(
                (scalar_field.element(x) * scalar_field.element(y)).value(),
                (field.element(x) * field.element(y)).value()
            );
        }
    }

    #[test]
    fn prepared_inversion_preserves_the_field_context_without_allocating() {
        let field = Gf2mField::gf256().with_tables();
        for value in [0, 1, 0x53] {
            let input = field.element(value);
            let (inverse, counts) = thread_allocations::count(|| input.inverse());
            assert_eq!(counts.allocations + counts.reallocations, 0);
            let exact = crate::gf2m::mul_raw::gf2m_inverse_raw(value, 8, crate::gf2m::POLY_11D);
            assert_eq!(
                inverse.as_ref().map(Gf2mElement::value),
                (value != 0).then_some(exact)
            );
            if let Some(inverse) = inverse {
                assert!(Arc::ptr_eq(&input.params, &inverse.params));
            }
        }
    }

    fn assert_inverses<V: UintExt>(degree: usize, modulus: u64) {
        use crate::gf2m::mul_raw::gf2m_mul_raw;

        let plain = Gf2mField_::<V>::new(degree, V::from_u64(modulus)).with_scalar_dispatch(true);
        assert!(crate::primitive_polys::is_irreducible_u128(
            modulus.into(),
            degree as u32
        ));
        let prepared = plain.clone().with_tables();
        assert_eq!(prepared.has_tables(), degree <= 16);
        assert!(plain.zero().inverse().is_none());
        assert!(prepared.zero().inverse().is_none());
        for value in 1..(1 << degree) {
            let a = V::from_u64(value);
            let plain_inv = plain.element(a).inverse().unwrap();
            let prepared_inv = prepared.element(a).inverse().unwrap();
            assert!(Arc::ptr_eq(&plain.params, &plain_inv.params));
            assert!(Arc::ptr_eq(&prepared.params, &prepared_inv.params));
            let inverse = prepared_inv.value().as_u64_truncated();
            assert_eq!(inverse, plain_inv.value().as_u64_truncated());
            assert_eq!(gf2m_mul_raw(value, inverse, degree, modulus), 1);
        }
    }

    #[test]
    fn prepared_inversion_agrees_with_scalar_for_each_table_degree() {
        use crate::primitive_polys::PrimitivePolynomialDatabase;

        assert_inverses::<u64>(1, 0b11);
        for degree in 2..=16 {
            assert_inverses::<u64>(
                degree,
                PrimitivePolynomialDatabase::standard(degree).unwrap(),
            );
        }
        assert_inverses::<u64>(8, 0x11b);
        assert_inverses::<u64>(17, 0x2_0009);
    }

    #[test]
    fn prepared_inversion_agrees_across_integer_carriers() {
        assert_inverses::<u8>(7, 0b10000011);
        assert_inverses::<u16>(15, 0x8003);
        assert_inverses::<u32>(8, crate::gf2m::POLY_11D);
        assert_inverses::<u128>(8, crate::gf2m::POLY_11D);
    }

    #[test]
    fn prepared_division_agrees_across_field_contexts() {
        use crate::gf2m::mul_raw::gf2m_mul_raw;

        for (degree, modulus) in [
            (8, 0x11b),
            (8, crate::gf2m::POLY_11D),
            (16, crate::gf2m::POLY_DVB_T2_16),
        ] {
            let plain = Gf2mField::new(degree, modulus);
            let prepared = Gf2mField::new(degree, modulus).with_tables();
            let alias = prepared.clone();

            for (dividend, divisor) in [
                (&plain, &prepared),
                (&prepared, &plain),
                (&prepared, &alias),
            ] {
                let check = |x, y| {
                    let lhs = dividend.element(x);
                    let rhs = divisor.element(y);
                    let quotient = &lhs / &rhs;
                    assert!(Arc::ptr_eq(&dividend.params, &quotient.params));
                    assert_eq!(gf2m_mul_raw(quotient.value(), y, degree, modulus), x);
                };
                if degree == 8 {
                    for x in 0..256 {
                        for y in 1..256 {
                            check(x, y);
                        }
                    }
                } else {
                    for x in [0, 1, 2, 0x7fff, 0x8000, 0xffff] {
                        for y in [1, 2, 3, 0x7fff, 0x8000, 0xffff] {
                            check(x, y);
                        }
                    }
                }

                let lhs = dividend.element(3);
                let rhs = divisor.element(2);
                let expected = &lhs / &rhs;
                for quotient in [lhs.clone() / &rhs, lhs / rhs] {
                    assert_eq!(quotient, expected);
                    assert!(Arc::ptr_eq(&dividend.params, &quotient.params));
                }
            }
        }
    }

    #[test]
    #[should_panic(expected = "division by zero")]
    fn dividing_by_prepared_zero_panics() {
        let dividend = Gf2mField::gf256().one();
        let zero = Gf2mField::gf256().with_tables().zero();
        let _ = &dividend / &zero;
    }

    #[test]
    #[should_panic(expected = "different fields")]
    fn dividing_by_foreign_prepared_zero_reports_context_mismatch_first() {
        let dividend = Gf2mField::gf256().one();
        let zero = Gf2mField::new(8, 0x11b).with_tables().zero();
        let _ = &dividend / &zero;
    }

    #[test]
    fn debug_omits_lookup_tables_and_reports_field_definition() {
        const DEBUG_LIMIT: usize = 128;
        let field = Gf2mField::gf256().with_tables();
        let debug = format!("{field:?}");

        assert!(debug.len() <= DEBUG_LIMIT, "{debug}");
        assert!(debug.contains("m: 8"), "{debug}");
        assert!(
            debug.contains(&format!("primitive_poly: {:?}", crate::gf2m::POLY_11D)),
            "{debug}"
        );
        assert!(!debug.contains("log_table"), "{debug}");
        assert!(!debug.contains("exp_table"), "{debug}");

        let element_debug = format!("{:?}", field.element(0x53));
        assert!(!element_debug.contains("log_table"), "{element_debug}");
        assert!(!element_debug.contains("exp_table"), "{element_debug}");
    }

    fn two_gf16_fields() -> (Gf2mField, Gf2mField) {
        (Gf2mField::new(4, 0b10011), Gf2mField::new(4, 0b11001))
    }

    #[test]
    #[should_panic(expected = "different fields")]
    fn adding_elements_of_different_fields_panics() {
        let (left, right) = two_gf16_fields();
        let _ = &left.element(3) + &right.element(5);
    }

    #[test]
    #[should_panic(expected = "different fields")]
    fn add_assigning_elements_of_different_fields_panics() {
        let (left, right) = two_gf16_fields();
        let mut sum = left.element(3);
        sum += &right.element(5);
    }

    #[test]
    #[should_panic(expected = "different fields")]
    fn multiplying_elements_of_different_fields_panics() {
        let (left, right) = two_gf16_fields();
        let _ = &left.element(3) * &right.element(5);
    }

    #[test]
    #[should_panic(expected = "different fields")]
    fn dividing_elements_of_different_fields_panics() {
        let (left, right) = two_gf16_fields();
        let _ = &left.element(3) / &right.element(5);
    }

    /// The GF(2^8) batch lanes decline operands from a second descriptor of
    /// the same field; the scalar path they fall back to gives the matched
    /// result.
    #[test]
    fn batch_paths_agree_across_descriptors_of_one_field() {
        use crate::field::matrix::{gemm, FieldMatrix};
        use crate::field::FieldVec;
        let (left, right) = (Gf2mField::new(8, 0x11d), Gf2mField::new(8, 0x11d));
        let values = |field: &Gf2mField, seed: u64, len: usize| -> Vec<Gf2mElement> {
            (0..len as u64)
                .map(|i| field.element((i * 37 + seed * 11 + 1) & 0xff))
                .collect()
        };

        let matched_x = FieldVec::from(values(&left, 2, 40));
        let mixed_x = FieldVec::from(values(&right, 2, 40));
        let mut matched = FieldVec::from(values(&left, 1, 40));
        let mut mixed = matched.clone();
        let coefficient = left.element(0x53);
        matched.axpy(&coefficient, &matched_x);
        mixed.axpy(&coefficient, &mixed_x);
        assert_eq!(mixed, matched, "axpy");

        let rows = |field: &Gf2mField, seed: u64| -> FieldMatrix<Gf2mElement> {
            FieldMatrix::from_rows(
                (0..6)
                    .map(|row| FieldVec::from(values(field, seed + row, 5)))
                    .collect(),
            )
        };
        let a = rows(&left, 3);
        let b_matched = FieldMatrix::from_rows(
            (0..5)
                .map(|row| FieldVec::from(values(&left, 7 + row, 4)))
                .collect(),
        );
        let b_mixed = FieldMatrix::from_rows(
            (0..5)
                .map(|row| FieldVec::from(values(&right, 7 + row, 4)))
                .collect(),
        );
        assert_eq!(gemm(&a, &b_mixed), gemm(&a, &b_matched), "gemm");
    }

    #[test]
    fn test_field_creation() {
        let field = Gf2mField::new(4, 0b10011);
        assert_eq!(field.degree(), 4);
        assert_eq!(field.order(), 16);
        assert_eq!(field.modulus_tail(), 0b0011);
    }

    #[test]
    fn test_gf256_preset() {
        let field = Gf2mField::gf256();
        assert_eq!(field.degree(), 8);
        assert_eq!(field.order(), 256);
        assert_eq!(
            Some(field.modulus_tail()),
            crate::primitive_polys::PrimitivePolynomialDatabase::standard(8)
                .map(|poly| poly ^ (1 << 8))
        );
    }

    #[test]
    fn test_gf65536_preset() {
        let field = Gf2mField::gf65536();
        assert_eq!(field.degree(), 16);
        assert_eq!(field.order(), 65536);
        assert_eq!(
            Some(field.modulus_tail()),
            crate::primitive_polys::PrimitivePolynomialDatabase::standard(16)
                .map(|poly| poly ^ (1 << 16))
        );
    }

    #[test]
    fn test_element_creation() {
        let field = Gf2mField::new(4, 0b10011);
        let elem = field.element(0b1010);
        assert_eq!(elem.value(), 0b1010);
        assert!(!elem.is_zero());
        assert!(!elem.is_one());
    }

    #[test]
    fn test_zero_and_one() {
        let field = Gf2mField::new(4, 0b10011);
        let zero = field.zero();
        let one = field.one();

        assert!(zero.is_zero());
        assert!(!zero.is_one());
        assert!(!one.is_zero());
        assert!(one.is_one());
    }

    #[test]
    #[should_panic(expected = "exceeds field size")]
    fn test_element_too_large() {
        let field = Gf2mField::new(4, 0b10011);
        field.element(0b10000);
    }

    #[test]
    fn test_addition_commutative() {
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(0b0101);
        let b = field.element(0b1010);

        assert_eq!(&a + &b, &b + &a);
    }

    #[test]
    fn test_addition_associative() {
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(0b0101);
        let b = field.element(0b1010);
        let c = field.element(0b1100);

        assert_eq!(&(&a + &b) + &c, &a + &(&b + &c));
    }

    #[test]
    fn test_addition_identity() {
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(0b0101);
        let zero = field.zero();

        assert_eq!(&a + &zero, a);
        assert_eq!(&zero + &a, a);
    }

    #[test]
    fn test_addition_self_inverse() {
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(0b0101);
        let zero = field.zero();

        assert_eq!(&a + &a, zero);
    }

    #[test]
    fn test_multiplication_commutative() {
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(0b0101);
        let b = field.element(0b1010);

        assert_eq!(&a * &b, &b * &a);
    }

    #[test]
    fn test_multiplication_associative() {
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(0b0101);
        let b = field.element(0b0011);
        let c = field.element(0b1100);

        assert_eq!(&(&a * &b) * &c, &a * &(&b * &c));
    }

    #[test]
    fn test_multiplication_identity() {
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(0b0101);
        let one = field.one();

        assert_eq!(&a * &one, a);
        assert_eq!(&one * &a, a);
    }

    #[test]
    fn test_multiplication_zero() {
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(0b0101);
        let zero = field.zero();

        assert_eq!(&a * &zero, zero);
        assert_eq!(&zero * &a, zero);
    }

    #[test]
    fn test_distributive_law() {
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(0b0101);
        let b = field.element(0b0011);
        let c = field.element(0b1100);

        assert_eq!(&a * &(&b + &c), &(&a * &b) + &(&a * &c));
    }

    #[test]
    fn test_gf16_addition_example() {
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(0b0101);
        let b = field.element(0b1010);

        let sum = a + b;
        assert_eq!(sum.value(), 0b1111);
    }

    #[test]
    fn test_gf16_multiplication_example() {
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(0b0101);
        let b = field.element(0b1010);

        let product = a * b;
        assert_eq!(product.value(), 0b0100);
    }

    #[test]
    fn test_gf256_addition() {
        let field = Gf2mField::gf256();
        let a = field.element(0x53);
        let b = field.element(0xCA);

        let sum = a + b;
        assert_eq!(sum.value(), 0x99);
    }

    #[test]
    fn test_gf256_multiplication_simple() {
        let field = Gf2mField::gf256();
        let a = field.element(0x02);
        let b = field.element(0x03);

        let product = a * b;
        assert_eq!(product.value(), 0x06);
    }

    #[test]
    fn test_inverse_of_one() {
        let field = Gf2mField::new(4, 0b10011);
        let one = field.one();
        let inv = one.inverse().expect("one should have inverse");
        assert_eq!(inv, one);
    }

    #[test]
    fn test_inverse_exists_for_nonzero() {
        let field = Gf2mField::new(4, 0b10011);
        for i in 1..16 {
            let elem = field.element(i);
            let inv = elem
                .inverse()
                .expect("non-zero element should have inverse");
            let product = &elem * &inv;
            assert_eq!(
                product,
                field.one(),
                "element {} * inverse should equal 1",
                i
            );
        }
    }

    #[test]
    fn test_inverse_of_zero_is_none() {
        let field = Gf2mField::new(4, 0b10011);
        let zero = field.zero();
        assert!(zero.inverse().is_none(), "zero should not have inverse");
    }

    #[test]
    fn test_inverse_of_inverse() {
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(0b0101);
        let inv_a = a.inverse().expect("should have inverse");
        let inv_inv_a = inv_a.inverse().expect("inverse should have inverse");
        assert_eq!(inv_inv_a, a, "(a^(-1))^(-1) = a");
    }

    #[test]
    fn test_division_by_one() {
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(0b0101);
        let one = field.one();
        let quotient = &a / &one;
        assert_eq!(quotient, a, "a / 1 = a");
    }

    #[test]
    fn test_division_roundtrip() {
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(0b0101);
        let b = field.element(0b1010);

        let product = &a * &b;
        let quotient = &product / &b;
        assert_eq!(quotient, a, "(a * b) / b = a");
    }

    #[test]
    fn test_division_self() {
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(0b0101);
        let quotient = &a / &a;
        assert_eq!(quotient, field.one(), "a / a = 1");
    }

    #[test]
    #[should_panic(expected = "division by zero")]
    fn test_division_by_zero_panics() {
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(0b0101);
        let zero = field.zero();
        let _ = a / zero;
    }

    #[test]
    fn test_gf256_division() {
        let field = Gf2mField::gf256();
        let a = field.element(0x53);
        let b = field.element(0xCA);

        let product = &a * &b;
        let quotient = &product / &b;
        assert_eq!(quotient, a);
    }

    #[test]
    fn test_table_generation_gf16() {
        let field = Gf2mField::new(4, 0b10011).with_tables();
        assert!(field.has_tables(), "GF(2^4) should have tables");
    }

    #[test]
    fn test_table_generation_gf256() {
        let field = Gf2mField::gf256().with_tables();
        assert!(field.has_tables(), "GF(2^8) should have tables");
    }

    #[test]
    fn test_tables_not_generated_for_large_field() {
        let field = Gf2mField::new(17, 0b100000000000001001);
        assert!(
            !field.has_tables(),
            "GF(2^17) should not have tables by default"
        );
    }

    #[test]
    fn test_table_multiply_matches_schoolbook_gf16() {
        let field_with_tables = Gf2mField::new(4, 0b10011).with_tables();
        let field_no_tables = Gf2mField::new(4, 0b10011);

        for i in 1..16 {
            for j in 1..16 {
                let a_t = field_with_tables.element(i);
                let b_t = field_with_tables.element(j);
                let a_n = field_no_tables.element(i);
                let b_n = field_no_tables.element(j);

                assert_eq!(
                    (&a_t * &b_t).value(),
                    (&a_n * &b_n).value(),
                    "Table multiply should match schoolbook for {} * {}",
                    i,
                    j
                );
            }
        }
    }

    #[test]
    fn test_primitive_element_generates_field() {
        let field = Gf2mField::new(4, 0b10011).with_tables();

        // The multiplicative group has order 2^4 - 1 = 15
        if let Some(alpha) = field.primitive_element() {
            let mut power = field.one();
            let mut seen = std::collections::HashSet::new();

            for i in 0..15 {
                seen.insert(power.value());
                power = &power * &alpha;

                if i < 14 {
                    assert!(
                        !seen.contains(&power.value()),
                        "Generated duplicate element at power {}",
                        i + 1
                    );
                }
            }

            assert_eq!(power, field.one(), "α^15 should equal 1 in GF(2^4)");
            assert_eq!(
                seen.len(),
                15,
                "Should have generated all 15 non-zero elements"
            );
        }
    }

    #[test]
    fn test_exp_log_inverse_property() {
        let field = Gf2mField::new(4, 0b10011).with_tables();

        for i in 1..16 {
            let elem = field.element(i);
            if let Some(log_val) = field.discrete_log(&elem) {
                let reconstructed = field.exp_value(log_val as usize).unwrap();
                assert_eq!(
                    reconstructed.value(),
                    elem.value(),
                    "exp[log[{}]] should equal {}",
                    i,
                    i
                );
            }
        }
    }

    #[test]
    fn test_verify_primitive_gf4() {
        let field = Gf2mField::new(2, 0b111);
        assert!(field.verify_primitive());
    }

    #[test]
    fn test_verify_primitive_gf8() {
        let field = Gf2mField::new(3, 0b1011);
        assert!(field.verify_primitive());
    }

    #[test]
    fn test_verify_primitive_gf16() {
        let field = Gf2mField::new(4, 0b10011);
        assert!(field.verify_primitive());
    }

    #[test]
    fn test_verify_primitive_gf256() {
        let field = Gf2mField::new(8, 0b100011101);
        assert!(field.verify_primitive());
    }

    #[test]
    fn test_verify_primitive_dvb_t2_gf14() {
        // `@/citation/Etsi2015` (DVB-T2) BCH field polynomial for short frames
        let field = Gf2mField::new(14, 0b100000000101011);
        assert!(field.verify_primitive());
    }

    #[test]
    fn test_verify_primitive_dvb_t2_gf16() {
        // `@/citation/Etsi2015` (DVB-T2) BCH field polynomial for normal frames
        let field = Gf2mField::new(16, 0b10000000000101101);
        assert!(field.verify_primitive());
    }

    #[test]
    fn test_verify_not_primitive_wrong_dvb_t2() {
        // x^14 + x^5 + 1 is not primitive; `@/citation/Etsi2015` (DVB-T2) uses
        // x^14 + x^5 + x^3 + x + 1.
        let field = Gf2mField::new(14, 0b100000000100001);

        assert!(!field.verify_primitive(), "x^14 + x^5 + 1 is not primitive");

        use crate::primitive_polys::{PrimitivePolynomialDatabase, VerificationResult};
        assert_eq!(
            PrimitivePolynomialDatabase::verify(14, 0b100000000100001),
            VerificationResult::Conflict,
            "Should conflict with DVB-T2 standard"
        );
    }

    #[test]
    fn test_verify_not_primitive_reducible() {
        // (x + 1)^2 = x^2 + 1 is reducible
        let field = Gf2mField::new(2, 0b101);
        assert!(!field.verify_primitive());
    }

    /// Multiplicative order of `x` modulo `poly` of degree `m`, found by
    /// repeated multiplication by `x`; `None` when no power of `x` is 1.
    /// The order is 2^m - 1 exactly when `poly` is primitive.
    fn stepped_order_of_x(m: usize, poly: u64) -> Option<u64> {
        let top = 1u64 << m;
        let mut current = 1u64;
        for exponent in 1..top {
            current <<= 1;
            if current & top != 0 {
                current ^= poly;
            }
            if current == 1 {
                return Some(exponent);
            }
        }
        None
    }

    #[test]
    fn test_verify_primitive_matches_stepped_order_of_x() {
        for m in 1usize..=12 {
            let full_order = (1u64 << m) - 1;
            for low in 0..(1u64 << m) {
                let poly = (1u64 << m) | low;
                assert_eq!(
                    Gf2mField::new(m, poly).verify_primitive(),
                    stepped_order_of_x(m, poly) == Some(full_order),
                    "m={m}: wrong verdict for {poly:#b}"
                );
            }
        }
    }

    /// For α a root of an irreducible polynomial of degree m and a prime q
    /// dividing 2^m - 1, the minimal polynomial g of α^q is irreducible and
    /// (α^q)^((2^m - 1)/q) = 1, so g of degree m is not primitive. Covers each
    /// prime q below 2^16.
    #[test]
    fn test_verify_primitive_rejects_minimal_polynomials_of_proper_powers() {
        use crate::field::FiniteFieldExt;
        use crate::gf2m::generation::{GenerationStrategy, PrimitiveGenerator};

        let mut cases = 0;
        for m in 17usize..=63 {
            let full_order = (1u64 << m) - 1;
            let base_poly = [
                GenerationStrategy::Trinomial,
                GenerationStrategy::Pentanomial,
            ]
            .into_iter()
            .find_map(|strategy| {
                PrimitiveGenerator::new(m)
                    .with_strategy(strategy)
                    .find_first()
            })
            .unwrap_or_else(|| panic!("m={m}: no sparse irreducible polynomial found"));
            let base_field = Gf2mField::new(m, base_poly);
            assert!(base_field.is_irreducible_rabin(), "m={m}: {base_poly:#x}");
            let alpha = base_field.element(2);

            let mut remaining = full_order;
            for q in 2u64..(1 << 16) {
                if !remaining.is_multiple_of(q) {
                    continue;
                }
                while remaining.is_multiple_of(q) {
                    remaining /= q;
                }
                let minimal = alpha.pow(q).minimal_polynomial();
                assert_eq!(minimal.degree(), Some(m), "m={m} q={q}");
                let poly = (0..=m).fold(0u64, |bits, i| bits | (minimal.coeff(i).value() << i));
                let field = Gf2mField::new(m, poly);
                assert!(
                    field.element(2).pow(full_order / q).is_one(),
                    "m={m} q={q}: order of x modulo {poly:#x} does not divide (2^m - 1)/q"
                );
                assert!(
                    !field.verify_primitive(),
                    "m={m} q={q}: {poly:#x} is not primitive"
                );
                cases += 1;
            }
        }
        assert!(cases > 0);
    }

    #[test]
    fn test_hash_equal_elements_have_equal_hash() {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(5);
        let b = field.element(5);

        let mut ha = DefaultHasher::new();
        let mut hb = DefaultHasher::new();
        a.hash(&mut ha);
        b.hash(&mut hb);
        assert_eq!(ha.finish(), hb.finish());
    }

    #[test]
    fn test_hash_different_values_have_different_hash() {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let field = Gf2mField::gf256();
        let a = field.element(0x53);
        let b = field.element(0xCA);

        let mut ha = DefaultHasher::new();
        let mut hb = DefaultHasher::new();
        a.hash(&mut ha);
        b.hash(&mut hb);
        assert_ne!(ha.finish(), hb.finish());
    }

    #[test]
    fn test_hash_ignores_field_context() {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let field1 = Gf2mField::gf256();
        let field2 = Gf2mField::gf256();
        let a = field1.element(42);
        let b = field2.element(42);

        let mut ha = DefaultHasher::new();
        let mut hb = DefaultHasher::new();
        a.hash(&mut ha);
        b.hash(&mut hb);
        assert_eq!(ha.finish(), hb.finish());
    }

    #[test]
    fn test_subtraction_equals_addition() {
        let field = Gf2mField::new(4, 0b10011);
        for a_val in 0..16u64 {
            for b_val in 0..16u64 {
                let a = field.element(a_val);
                let b = field.element(b_val);
                assert_eq!(&a - &b, &a + &b);
            }
        }
    }

    #[test]
    fn test_subtraction_self_is_zero() {
        let field = Gf2mField::new(4, 0b10011);
        let zero = field.zero();
        for val in 0..16u64 {
            let a = field.element(val);
            assert_eq!(&a - &a, zero);
        }
    }

    #[test]
    fn test_subtraction_identity() {
        let field = Gf2mField::new(4, 0b10011);
        let zero = field.zero();
        for val in 0..16u64 {
            let a = field.element(val);
            assert_eq!(&a - &zero, a);
        }
    }

    #[test]
    fn test_negation_is_identity() {
        let field = Gf2mField::new(4, 0b10011);
        for val in 0..16u64 {
            let a = field.element(val);
            assert_eq!(-&a, a);
        }
    }

    #[test]
    fn test_negation_zero() {
        let field = Gf2mField::new(4, 0b10011);
        let zero = field.zero();
        assert_eq!(-&zero, zero);
    }

    #[test]
    fn test_double_negation() {
        let field = Gf2mField::new(4, 0b10011);
        for val in 0..16u64 {
            let a = field.element(val);
            assert_eq!(-(-&a), a);
        }
    }

    /// Known-answer multiplication test vectors for GF(2^64) with the
    /// standard irreducible polynomial p(x) = x^64 + x^4 + x^3 + x + 1
    /// (`@/citation/Seroussi1998`, via `PrimitivePolynomialDatabase::standard_u128(64)`;
    /// see that accessor's doc for the exact strength of the guarantee).
    #[test]
    fn test_gf2_64_known_multiplication_vectors() {
        use crate::primitive_polys::PrimitivePolynomialDatabase;
        let poly = PrimitivePolynomialDatabase::standard_u128(64).unwrap();
        assert_eq!(poly, (1u128 << 64) | 0b11011);

        let field = Gf2mField_::<u128>::new(64, poly);

        let x = field.element(2);
        let x2 = &x * &x;
        assert_eq!(
            x2.value(),
            4,
            "x * x should be x^2 (value 4), got {:#x}",
            x2.value()
        );

        let x63 = field.element(1u128 << 63);
        let x64_reduced = &x63 * &x;
        assert_eq!(
            x64_reduced.value(),
            0b11011,
            "x^63 * x should reduce to x^4 + x^3 + x + 1 = 0b11011, got {:#x}",
            x64_reduced.value()
        );

        let a = 1u128 << 63;
        let b = 1u128 << 63;
        let expected = Gf2mField_::<u128>::mul_raw(a, b, 64, poly);
        let op_result = (&field.element(a) * &field.element(b)).value();
        assert_eq!(
            op_result, expected,
            "operator-mul and mul_raw disagree: op={:#x}, raw={:#x}",
            op_result, expected
        );
    }

    #[test]
    fn test_gf2_64_identities_on_u128() {
        use crate::primitive_polys::PrimitivePolynomialDatabase;
        let poly = PrimitivePolynomialDatabase::standard_u128(64).unwrap();
        let field = Gf2mField_::<u128>::new(64, poly);

        let a_val: u128 = 0xDEAD_BEEF_CAFE_BABE_0123_4567_89AB_CDEF;
        let mask: u128 = (1u128 << 64) - 1;
        let a = field.element(a_val & mask);
        let one = field.one();
        assert_eq!((&a * &one).value(), a.value(), "a * 1 != a");

        let zero = field.zero();
        assert_eq!((&a * &zero).value(), 0, "a * 0 != 0");

        let b = field.element(0x0123_4567_89AB_CDEF);
        let ab = (&a * &b).value();
        let ba = (&b * &a).value();
        assert_eq!(ab, ba, "GF(2^64) multiplication is not commutative");
    }
}

/// A polynomial with coefficients in GF(2^m).
///
/// A type alias for [`FieldPoly<Gf2mElement_<V>>`](crate::field::FieldPoly),
/// which carries the generic polynomial algorithms. Binary-field-specific
/// extras (`BitVec` conversions, construction from exponent lists, the
/// indeterminate `x(field)`) are inherent methods declared in
/// [`crate::gf2m::poly_helpers`].
pub type Gf2mPoly_<V = u64> = crate::field::FieldPoly<Gf2mElement_<V>>;

/// Convenience alias: `Gf2mPoly` is `Gf2mPoly_<u64>`.
pub type Gf2mPoly = Gf2mPoly_<u64>;

#[cfg(test)]
mod poly_tests {
    use super::*;
    use crate::BitVec;

    #[test]
    fn test_poly_creation() {
        let field = Gf2mField::new(4, 0b10011);
        let coeffs = vec![field.element(1), field.element(2), field.element(3)];
        let poly = Gf2mPoly_::new(coeffs);

        assert_eq!(poly.degree(), Some(2));
        assert!(!poly.is_zero());
    }

    #[test]
    fn test_zero_poly() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::zero(&field);

        assert!(poly.is_zero());
        assert_eq!(poly.degree(), None);
    }

    #[test]
    fn test_constant_poly() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::constant(field.element(5));

        assert_eq!(poly.degree(), Some(0));
        assert_eq!(poly.coeff(0).value(), 5);
    }

    #[test]
    fn test_poly_normalization() {
        let field = Gf2mField::new(4, 0b10011);
        let coeffs = vec![
            field.element(1),
            field.element(2),
            field.zero(),
            field.zero(),
        ];
        let poly = Gf2mPoly_::new(coeffs);

        assert_eq!(poly.degree(), Some(1));
    }

    #[test]
    fn test_poly_coeff_access() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::new(vec![field.element(1), field.element(2), field.element(3)]);

        assert_eq!(poly.coeff(0).value(), 1);
        assert_eq!(poly.coeff(1).value(), 2);
        assert_eq!(poly.coeff(2).value(), 3);
        assert_eq!(poly.coeff(10).value(), 0);
    }

    #[test]
    fn test_poly_addition() {
        let field = Gf2mField::new(4, 0b10011);
        let p1 = Gf2mPoly_::new(vec![field.element(1), field.element(2), field.element(3)]);
        let p2 = Gf2mPoly_::new(vec![field.element(4), field.element(5)]);

        let sum = &p1 + &p2;
        assert_eq!(sum.coeff(0).value(), 1 ^ 4);
        assert_eq!(sum.coeff(1).value(), 2 ^ 5);
        assert_eq!(sum.coeff(2).value(), 3);
    }

    #[test]
    fn test_poly_multiplication_simple() {
        let field = Gf2mField::new(4, 0b10011);
        let p1 = Gf2mPoly_::constant(field.element(2));
        let p2 = Gf2mPoly_::constant(field.element(3));

        let product = &p1 * &p2;
        assert_eq!(product.degree(), Some(0));
        assert_eq!(product.coeff(0), &field.element(2) * &field.element(3));
    }

    #[test]
    fn test_poly_multiplication_linear() {
        let field = Gf2mField::new(4, 0b10011);
        let p1 = Gf2mPoly_::new(vec![field.element(1), field.element(1)]);
        let p2 = Gf2mPoly_::new(vec![field.element(2), field.element(1)]);

        let product = &p1 * &p2;
        assert_eq!(product.degree(), Some(2));
        assert_eq!(product.coeff(0).value(), 2);
        assert_eq!(product.coeff(1).value(), 1 ^ 2);
        assert_eq!(product.coeff(2).value(), 1);
    }

    // Karatsuba vs schoolbook cross-verification lives on the generic
    // `FieldPoly<F>` tests in `crate::field::poly`; this checks that the alias
    // exposes `Mul`.
    #[test]
    fn test_mul_with_zero_on_alias() {
        let field = Gf2mField::gf256();
        let p1 = Gf2mPoly_::new(vec![field.element(1), field.element(2)]);
        let zero = Gf2mPoly_::zero(&field);

        assert_eq!(&p1 * &zero, zero);
        assert_eq!(&zero * &p1, zero);
    }

    #[test]
    fn test_poly_eval_constant() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::constant(field.element(5));
        let x = field.element(7);

        let result = poly.eval(&x);
        assert_eq!(result.value(), 5);
    }

    #[test]
    fn test_poly_eval_linear() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::new(vec![field.element(2), field.element(3)]);
        let x = field.element(5);

        let result = poly.eval(&x);
        let expected = &field.element(2) + &(&field.element(3) * &field.element(5));
        assert_eq!(result, expected);
    }

    #[test]
    fn test_poly_eval_quadratic() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::new(vec![field.element(1), field.element(2), field.element(3)]);
        let x = field.element(5);

        let result = poly.eval(&x);
        let x_squared = &x * &x;
        let term1 = field.element(1);
        let term2 = &field.element(2) * &x;
        let term3 = &field.element(3) * &x_squared;
        let expected = &(&term1 + &term2) + &term3;

        assert_eq!(result, expected);
    }

    #[test]
    fn test_poly_div_rem_simple() {
        let field = Gf2mField::new(4, 0b10011);
        let dividend = Gf2mPoly_::new(vec![field.element(1), field.element(1), field.element(1)]);
        let divisor = Gf2mPoly_::new(vec![field.element(1), field.element(1)]);

        let (quotient, remainder) = dividend.div_rem(&divisor);

        assert_eq!(quotient.degree(), Some(1));
        assert_eq!(remainder.degree(), Some(0));
    }

    #[test]
    fn test_poly_div_rem_exact() {
        let field = Gf2mField::new(4, 0b10011);
        let dividend = Gf2mPoly_::new(vec![field.element(1), field.zero(), field.element(1)]);
        let divisor = Gf2mPoly_::new(vec![field.element(1), field.element(1)]);

        let (quotient, remainder) = dividend.div_rem(&divisor);

        assert!(remainder.is_zero() || remainder.degree() == Some(0));

        let check = &(&quotient * &divisor) + &remainder;
        assert_eq!(check, dividend);
    }

    #[test]
    fn test_poly_div_rem_constant_divisor() {
        let field = Gf2mField::new(4, 0b10011);
        let dividend = Gf2mPoly_::new(vec![field.element(2), field.element(4), field.element(6)]);
        let divisor = Gf2mPoly_::constant(field.element(2));

        let (quotient, remainder) = dividend.div_rem(&divisor);

        assert_eq!(quotient.degree(), Some(2));
        assert!(remainder.is_zero());
    }

    #[test]
    #[should_panic(expected = "division by zero")]
    fn test_poly_div_by_zero() {
        let field = Gf2mField::new(4, 0b10011);
        let dividend = Gf2mPoly_::constant(field.element(1));
        let divisor = Gf2mPoly_::zero(&field);

        let _ = dividend.div_rem(&divisor);
    }

    #[test]
    fn test_poly_div_rem_roundtrip() {
        let field = Gf2mField::new(4, 0b10011);
        for a in 1..8 {
            for b in 1..8 {
                for c in 1..8 {
                    let dividend =
                        Gf2mPoly_::new(vec![field.element(a), field.element(b), field.element(c)]);
                    let divisor = Gf2mPoly_::new(vec![field.element(1), field.element(2)]);

                    let (quotient, remainder) = dividend.div_rem(&divisor);

                    let check = &(&quotient * &divisor) + &remainder;
                    assert_eq!(
                        check, dividend,
                        "Failed for dividend coeffs [{}, {}, {}]",
                        a, b, c
                    );

                    if let Some(rem_deg) = remainder.degree() {
                        assert!(rem_deg < divisor.degree().unwrap());
                    }
                }
            }
        }
    }

    #[test]
    fn test_poly_eval_batch_empty() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::new(vec![field.element(1), field.element(2)]);
        let points: Vec<Gf2mElement> = vec![];
        let results = poly.eval_batch(&points);
        assert!(results.is_empty());
    }

    #[test]
    fn test_poly_eval_batch_single() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::new(vec![field.element(3), field.element(2)]);
        let x = field.element(5);

        let batch_result = poly.eval_batch(std::slice::from_ref(&x));
        let single_result = poly.eval(&x);

        assert_eq!(batch_result.len(), 1);
        assert_eq!(batch_result[0], single_result);
    }

    #[test]
    fn test_poly_eval_batch_multiple() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::new(vec![field.element(1), field.element(2), field.element(3)]);

        let points = vec![field.element(0), field.element(1), field.element(5)];
        let results = poly.eval_batch(&points);

        assert_eq!(results.len(), 3);

        for (point, result) in points.iter().zip(results.iter()) {
            let expected = poly.eval(point);
            assert_eq!(*result, expected);
        }
    }

    #[test]
    fn test_poly_eval_batch_syndrome_pattern() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::new(vec![field.element(5), field.element(3), field.element(7)]);

        let alpha = field.element(2);
        let mut points = vec![alpha.clone()];
        let mut current = alpha.clone();
        for _ in 1..4 {
            current = &current * &alpha;
            points.push(current.clone());
        }

        let results = poly.eval_batch(&points);
        assert_eq!(results.len(), 4);

        for (point, result) in points.iter().zip(results.iter()) {
            assert_eq!(*result, poly.eval(point));
        }
    }

    #[test]
    fn test_gcd_coprime() {
        let field = Gf2mField::new(4, 0b10011);
        let p1 = Gf2mPoly_::new(vec![field.element(1), field.element(1)]);
        let p2 = Gf2mPoly_::new(vec![field.element(2), field.element(1)]);

        let gcd = Gf2mPoly_::gcd(&p1, &p2);

        assert_eq!(gcd.degree(), Some(0));
        assert!(gcd.coeff(0).is_one());
    }

    #[test]
    fn test_gcd_common_factor() {
        let field = Gf2mField::new(4, 0b10011);
        let common = Gf2mPoly_::new(vec![field.element(1), field.element(1)]);

        let f1 = Gf2mPoly_::new(vec![field.element(2), field.element(1)]);
        let p1 = &common * &f1;

        let f2 = Gf2mPoly_::new(vec![field.element(3), field.element(1)]);
        let p2 = &common * &f2;

        let gcd = Gf2mPoly_::gcd(&p1, &p2);

        assert_eq!(gcd.degree(), Some(1));
        assert!(gcd.coeff(1).is_one());
    }

    #[test]
    fn test_gcd_identical() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::new(vec![field.element(1), field.element(2), field.element(3)]);

        let gcd = Gf2mPoly_::gcd(&poly, &poly);

        assert_eq!(gcd.degree(), poly.degree());
        assert!(gcd.coeff(gcd.degree().unwrap()).is_one());
    }

    #[test]
    fn test_gcd_with_zero() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::new(vec![field.element(1), field.element(2)]);
        let zero = Gf2mPoly_::zero(&field);

        let gcd = Gf2mPoly_::gcd(&poly, &zero);

        assert_eq!(gcd.degree(), poly.degree());
    }

    #[test]
    fn test_from_bitvec_empty() {
        let field = Gf2mField::new(4, 0b10011);
        let bits = BitVec::new();
        let poly = Gf2mPoly_::from_bitvec(&bits, &field);
        assert!(poly.is_zero());
    }

    #[test]
    fn test_from_bitvec_all_zeros() {
        let field = Gf2mField::new(4, 0b10011);
        let mut bits = BitVec::new();
        bits.push_bit(false);
        bits.push_bit(false);
        bits.push_bit(false);
        let poly = Gf2mPoly_::from_bitvec(&bits, &field);
        assert!(poly.is_zero());
    }

    #[test]
    fn test_from_bitvec_simple() {
        let field = Gf2mField::new(4, 0b10011);
        let mut bits = BitVec::new();
        bits.push_bit(true);
        bits.push_bit(false);
        bits.push_bit(true);

        let poly = Gf2mPoly_::from_bitvec(&bits, &field);
        assert_eq!(poly.degree(), Some(2));
        assert!(poly.coeff(0).is_one());
        assert!(poly.coeff(1).is_zero());
        assert!(poly.coeff(2).is_one());
    }

    #[test]
    fn test_from_bitvec_all_ones() {
        let field = Gf2mField::new(4, 0b10011);
        let mut bits = BitVec::new();
        for _ in 0..5 {
            bits.push_bit(true);
        }

        let poly = Gf2mPoly_::from_bitvec(&bits, &field);
        assert_eq!(poly.degree(), Some(4));
        for i in 0..5 {
            assert!(poly.coeff(i).is_one(), "Coefficient {} should be one", i);
        }
    }

    #[test]
    fn test_to_bitvec_zero_polynomial() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::zero(&field);

        let bits = poly.to_bitvec(5);
        assert_eq!(bits.len(), 5);
        for i in 0..5 {
            assert!(!bits.get(i), "Bit {} should be zero", i);
        }
    }

    #[test]
    fn test_to_bitvec_simple() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::new(vec![
            field.one(), // x^0
            field.zero(),
            field.one(),
        ]);

        let bits = poly.to_bitvec(5);
        assert_eq!(bits.len(), 5);
        assert!(bits.get(0));
        assert!(!bits.get(1));
        assert!(bits.get(2));
        assert!(!bits.get(3));
        assert!(!bits.get(4));
    }

    #[test]
    fn test_to_bitvec_length_shorter_than_degree() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::new(vec![
            field.one(), // x^0
            field.zero(),
            field.one(),
            field.one(),
        ]);

        let bits = poly.to_bitvec(2);
        assert_eq!(bits.len(), 2);
        assert!(bits.get(0));
        assert!(!bits.get(1));
    }

    #[test]
    fn test_to_bitvec_minimal_zero() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::zero(&field);

        let bits = poly.to_bitvec_minimal();
        assert_eq!(bits.len(), 0);
    }

    #[test]
    fn test_from_bitvec_reversed_empty() {
        let field = Gf2mField::new(4, 0b10011);
        let bits = BitVec::new();
        let poly = Gf2mPoly_::from_bitvec_reversed(&bits, &field);
        assert!(poly.is_zero());
    }

    #[test]
    fn test_from_bitvec_reversed_simple() {
        let field = Gf2mField::new(4, 0b10011);
        let mut bits = BitVec::new();
        bits.push_bit(true);
        bits.push_bit(false);
        bits.push_bit(true);

        let poly = Gf2mPoly_::from_bitvec_reversed(&bits, &field);
        assert_eq!(poly.degree(), Some(2));
        assert!(poly.coeff(0).is_one());
        assert!(poly.coeff(1).is_zero());
        assert!(poly.coeff(2).is_one());
    }

    #[test]
    fn test_from_bitvec_reversed_single_bit() {
        let field = Gf2mField::new(4, 0b10011);
        let mut bits = BitVec::new();
        bits.push_bit(true);

        let poly = Gf2mPoly_::from_bitvec_reversed(&bits, &field);
        assert_eq!(poly.degree(), Some(0));
        assert!(poly.coeff(0).is_one());
    }

    #[test]
    fn test_from_bitvec_reversed_leading_zeros() {
        let field = Gf2mField::new(4, 0b10011);
        let mut bits = BitVec::new();
        bits.push_bit(false);
        bits.push_bit(false);
        bits.push_bit(true);
        bits.push_bit(false);
        bits.push_bit(true);

        let poly = Gf2mPoly_::from_bitvec_reversed(&bits, &field);
        assert_eq!(poly.degree(), Some(2));
        assert!(poly.coeff(0).is_one());
        assert!(poly.coeff(1).is_zero());
        assert!(poly.coeff(2).is_one());
    }

    #[test]
    fn test_to_bitvec_reversed_simple() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::new(vec![
            field.one(), // x^0
            field.zero(),
            field.one(),
        ]);

        let bits = poly.to_bitvec_reversed(5);
        assert_eq!(bits.len(), 5);
        assert!(!bits.get(0));
        assert!(!bits.get(1));
        assert!(bits.get(2));
        assert!(!bits.get(3));
        assert!(bits.get(4));
    }

    #[test]
    fn test_to_bitvec_reversed_exact_degree() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::new(vec![
            field.one(), // x^0
            field.zero(),
            field.one(),
        ]);

        let bits = poly.to_bitvec_reversed(3);
        assert_eq!(bits.len(), 3);
        assert!(bits.get(0));
        assert!(!bits.get(1));
        assert!(bits.get(2));
    }

    #[test]
    fn test_to_bitvec_reversed_zero_polynomial() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::zero(&field);

        let bits = poly.to_bitvec_reversed(5);
        assert_eq!(bits.len(), 5);
        for i in 0..5 {
            assert!(!bits.get(i), "Bit {} should be zero", i);
        }
    }

    #[test]
    fn test_to_bitvec_reversed_shorter_than_degree() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::new(vec![
            field.one(), // x^0
            field.zero(),
            field.one(),
            field.one(),
        ]);

        let bits = poly.to_bitvec_reversed(2);
        assert_eq!(bits.len(), 2);
        assert!(!bits.get(0));
        assert!(bits.get(1));
    }

    #[test]
    fn test_bitvec_reversed_roundtrip() {
        let field = Gf2mField::new(4, 0b10011);
        let mut original = BitVec::new();
        original.push_bit(true);
        original.push_bit(false);
        original.push_bit(true);
        original.push_bit(true);
        original.push_bit(false);

        let poly = Gf2mPoly_::from_bitvec_reversed(&original, &field);
        let roundtrip = poly.to_bitvec_reversed(5);

        assert_eq!(original.len(), roundtrip.len());
        for i in 0..original.len() {
            assert_eq!(original.get(i), roundtrip.get(i), "Bit {} mismatch", i);
        }
    }

    #[test]
    fn test_bch_systematic_codeword_pattern() {
        // `@/citation/Etsi2015` (DVB-T2): bit 0 is highest coefficient
        let field = Gf2mField::new(4, 0b10011);
        let k = 3;
        let r = 2;
        let _n = k + r;

        let mut codeword = BitVec::new();
        codeword.push_bit(true);
        codeword.push_bit(false);
        codeword.push_bit(true);
        codeword.push_bit(false);
        codeword.push_bit(true);

        let poly = Gf2mPoly_::from_bitvec_reversed(&codeword, &field);

        assert_eq!(poly.degree(), Some(4));
        assert!(poly.coeff(0).is_one());
        assert!(poly.coeff(1).is_zero());
        assert!(poly.coeff(2).is_one());
        assert!(poly.coeff(3).is_zero());
        assert!(poly.coeff(4).is_one());
    }

    #[test]
    fn test_reversed_vs_standard_conversion() {
        let field = Gf2mField::new(4, 0b10011);
        let mut bits = BitVec::new();
        bits.push_bit(true);
        bits.push_bit(false);
        bits.push_bit(true);

        let poly_standard = Gf2mPoly_::from_bitvec(&bits, &field);
        let poly_reversed = Gf2mPoly_::from_bitvec_reversed(&bits, &field);

        assert!(poly_standard.coeff(0).is_one());
        assert!(poly_standard.coeff(1).is_zero());
        assert!(poly_standard.coeff(2).is_one());

        assert!(poly_reversed.coeff(0).is_one());
        assert!(poly_reversed.coeff(1).is_zero());
        assert!(poly_reversed.coeff(2).is_one());

        let mut asym = BitVec::new();
        asym.push_bit(true);
        asym.push_bit(false);
        asym.push_bit(false);

        let poly_std = Gf2mPoly_::from_bitvec(&asym, &field);
        let poly_rev = Gf2mPoly_::from_bitvec_reversed(&asym, &field);

        assert_eq!(poly_std.degree(), Some(0));
        assert!(poly_std.coeff(0).is_one());

        assert_eq!(poly_rev.degree(), Some(2));
        assert!(poly_rev.coeff(2).is_one());
        assert!(poly_rev.coeff(1).is_zero());
        assert!(poly_rev.coeff(0).is_zero());
    }

    #[test]
    fn test_to_bitvec_minimal_degree_two() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::new(vec![
            field.one(), // x^0
            field.zero(),
            field.one(),
        ]);

        let bits = poly.to_bitvec_minimal();
        assert_eq!(bits.len(), 3);
        assert!(bits.get(0));
        assert!(!bits.get(1));
        assert!(bits.get(2));
    }

    #[test]
    fn test_roundtrip_bitvec_to_poly_to_bitvec() {
        let field = Gf2mField::new(4, 0b10011);
        let mut original = BitVec::new();
        original.push_bit(true);
        original.push_bit(false);
        original.push_bit(true);
        original.push_bit(false);
        original.push_bit(true);

        let poly = Gf2mPoly_::from_bitvec(&original, &field);
        let recovered = poly.to_bitvec(original.len());

        assert_eq!(original.len(), recovered.len());
        for i in 0..original.len() {
            assert_eq!(original.get(i), recovered.get(i), "Bit {} mismatch", i);
        }
    }

    #[test]
    fn test_roundtrip_poly_to_bitvec_to_poly() {
        let field = Gf2mField::new(4, 0b10011);
        let original = Gf2mPoly_::new(vec![
            field.element(1),
            field.element(0),
            field.element(1),
            field.element(0),
            field.element(1),
        ]);

        let bits = original.to_bitvec_minimal();
        let recovered = Gf2mPoly_::from_bitvec(&bits, &field);

        assert_eq!(original.degree(), recovered.degree());
        if let Some(deg) = original.degree() {
            for i in 0..=deg {
                assert_eq!(
                    original.coeff(i).is_zero(),
                    recovered.coeff(i).is_zero(),
                    "Coefficient {} mismatch",
                    i
                );
            }
        }
    }

    #[test]
    fn test_minimal_polynomial_zero() {
        let field = Gf2mField::new(4, 0b10011);
        let zero = field.element(0);
        let min_poly = zero.minimal_polynomial();

        assert_eq!(min_poly.degree(), Some(1));
        assert_eq!(min_poly.coeff(0).value(), 0);
        assert_eq!(min_poly.coeff(1).value(), 1);
    }

    #[test]
    fn test_minimal_polynomial_one() {
        let field = Gf2mField::new(4, 0b10011);
        let one = field.element(1);
        let min_poly = one.minimal_polynomial();

        assert_eq!(min_poly.degree(), Some(1));
        assert_eq!(min_poly.coeff(0).value(), 1);
        assert_eq!(min_poly.coeff(1).value(), 1);
    }

    #[test]
    fn test_minimal_polynomial_gf4() {
        let field = Gf2mField::new(2, 0b111);

        let alpha = field.element(0b10);
        let min_poly = alpha.minimal_polynomial();

        assert_eq!(min_poly.degree(), Some(2));
        assert_eq!(min_poly.coeff(0).value(), 1);
        assert_eq!(min_poly.coeff(1).value(), 1);
        assert_eq!(min_poly.coeff(2).value(), 1);
    }

    #[test]
    fn test_minimal_polynomial_is_root() {
        let field = Gf2mField::new(4, 0b10011);
        let alpha = field.element(0b0110);
        let min_poly = alpha.minimal_polynomial();

        let result = min_poly.eval(&alpha);
        assert!(
            result.is_zero(),
            "Element should be a root of its minimal polynomial"
        );
    }

    #[test]
    fn test_minimal_polynomial_degree_divides_m() {
        let field = Gf2mField::gf256();

        for value in [0x00, 0x01, 0x02, 0x53, 0xFF] {
            let elem = field.element(value);
            let min_poly = elem.minimal_polynomial();
            if let Some(deg) = min_poly.degree() {
                assert!(
                    8 % deg == 0,
                    "Minimal polynomial degree {} should divide m=8 for value 0x{:02x}",
                    deg,
                    value
                );
            }
        }
    }

    #[test]
    fn test_minimal_polynomial_monic() {
        let field = Gf2mField::new(4, 0b10011);

        for value in 0..16 {
            let elem = field.element(value);
            let min_poly = elem.minimal_polynomial();
            if let Some(deg) = min_poly.degree() {
                let leading = min_poly.coeff(deg);
                assert_eq!(
                    leading.value(),
                    1,
                    "Minimal polynomial should be monic for value {}",
                    value
                );
            }
        }
    }

    #[test]
    fn test_minimal_polynomial_gf16_known_values() {
        let field = Gf2mField::new(4, 0b10011);

        let zero = field.element(0);
        assert_eq!(zero.minimal_polynomial().degree(), Some(1));

        let one = field.element(1);
        let mp_one = one.minimal_polynomial();
        assert_eq!(mp_one.degree(), Some(1));
        assert_eq!(mp_one.coeff(0).value(), 1);
        assert_eq!(mp_one.coeff(1).value(), 1);
    }

    #[test]
    fn test_is_irreducible_rabin_small_cases() {
        let field = Gf2mField::new(2, 0b111);
        assert!(field.is_irreducible_rabin());

        // x^2 + 1 = (x + 1)^2 is reducible
        let field = Gf2mField::new(2, 0b101);
        assert!(!field.is_irreducible_rabin());
    }

    #[test]
    fn test_is_irreducible_rabin_gf8() {
        let field = Gf2mField::new(3, 0b1011);
        assert!(field.is_irreducible_rabin());

        // x^3 + 1 = (x + 1)(x^2 + x + 1) is reducible
        let field = Gf2mField::new(3, 0b1001);
        assert!(!field.is_irreducible_rabin());
    }

    #[test]
    fn test_all_database_entries_are_primitive() {
        use crate::primitive_polys::PrimitivePolynomialDatabase;
        for m in 1..(u64::BITS as usize) {
            if let Some(poly) = PrimitivePolynomialDatabase::standard(m) {
                let field = Gf2mField::new(m, poly);
                assert!(
                    field.verify_primitive(),
                    "Database entry for m={} ({:#b}) is not primitive!",
                    m,
                    poly
                );
            }
        }
    }
}

#[cfg(test)]
mod poly_construction_tests {
    use super::*;

    #[test]
    fn test_from_exponents_simple() {
        let field = Gf2mField::new(4, 0b10011);

        let poly = Gf2mPoly_::from_exponents(&field, &[0, 1, 4]);

        assert_eq!(poly.degree(), Some(4));
        assert_eq!(poly.coeff(0), field.one());
        assert_eq!(poly.coeff(1), field.one());
        assert_eq!(poly.coeff(2), field.zero());
        assert_eq!(poly.coeff(3), field.zero());
        assert_eq!(poly.coeff(4), field.one());
    }

    #[test]
    fn test_from_exponents_single() {
        let field = Gf2mField::new(4, 0b10011);

        let poly = Gf2mPoly_::from_exponents(&field, &[5]);

        assert_eq!(poly.degree(), Some(5));
        assert_eq!(poly.coeff(0), field.zero());
        assert_eq!(poly.coeff(5), field.one());
    }

    #[test]
    fn test_from_exponents_duplicates() {
        let field = Gf2mField::new(4, 0b10011);

        let poly = Gf2mPoly_::from_exponents(&field, &[2, 2]);

        assert!(poly.is_zero());
        assert_eq!(poly.degree(), None);
    }

    #[test]
    fn test_from_exponents_duplicates_odd_count() {
        let field = Gf2mField::new(4, 0b10011);

        let poly = Gf2mPoly_::from_exponents(&field, &[0, 2, 2, 2]);

        assert_eq!(poly.degree(), Some(2));
        assert_eq!(poly.coeff(0), field.one());
        assert_eq!(poly.coeff(1), field.zero());
        assert_eq!(poly.coeff(2), field.one());
    }

    #[test]
    fn test_from_exponents_unsorted() {
        let field = Gf2mField::new(4, 0b10011);

        let poly = Gf2mPoly_::from_exponents(&field, &[5, 1, 3]);

        assert_eq!(poly.degree(), Some(5));
        assert_eq!(poly.coeff(0), field.zero());
        assert_eq!(poly.coeff(1), field.one());
        assert_eq!(poly.coeff(2), field.zero());
        assert_eq!(poly.coeff(3), field.one());
        assert_eq!(poly.coeff(4), field.zero());
        assert_eq!(poly.coeff(5), field.one());
    }

    #[test]
    #[should_panic(expected = "exponents cannot be empty")]
    fn test_from_exponents_empty() {
        let field = Gf2mField::new(4, 0b10011);
        let _poly = Gf2mPoly_::from_exponents(&field, &[]);
    }

    #[test]
    fn test_from_exponents_dvb_t2_g1() {
        // `@/citation/Etsi2015` (DVB-T2) short-frame BCH generator g_1(x)
        let field = Gf2mField::new(14, 0b100000000100001);

        let g1 = Gf2mPoly_::from_exponents(&field, &[0, 1, 3, 5, 14]);

        assert_eq!(g1.degree(), Some(14));
        assert_eq!(g1.coeff(0), field.one());
        assert_eq!(g1.coeff(1), field.one());
        assert_eq!(g1.coeff(2), field.zero());
        assert_eq!(g1.coeff(3), field.one());
        assert_eq!(g1.coeff(4), field.zero());
        assert_eq!(g1.coeff(5), field.one());
        for i in 6..14 {
            assert_eq!(g1.coeff(i), field.zero());
        }
        assert_eq!(g1.coeff(14), field.one());
    }

    #[test]
    fn test_from_exponents_constant() {
        let field = Gf2mField::new(4, 0b10011);

        let poly = Gf2mPoly_::from_exponents(&field, &[0]);

        assert_eq!(poly.degree(), Some(0));
        assert_eq!(poly.coeff(0), field.one());
    }

    #[test]
    fn test_from_exponents_large_sparse() {
        let field = Gf2mField::new(8, 0b100011101);

        let poly = Gf2mPoly_::from_exponents(&field, &[0, 10, 100, 1000]);

        assert_eq!(poly.degree(), Some(1000));
        assert_eq!(poly.coeff(0), field.one());
        assert_eq!(poly.coeff(10), field.one());
        assert_eq!(poly.coeff(100), field.one());
        assert_eq!(poly.coeff(1000), field.one());

        assert_eq!(poly.coeff(5), field.zero());
        assert_eq!(poly.coeff(50), field.zero());
        assert_eq!(poly.coeff(500), field.zero());
    }

    #[test]
    fn test_monomial_zero_degree() {
        let field = Gf2mField::new(4, 0b10011);
        let alpha = field.element(0b0010);

        let poly = Gf2mPoly_::monomial(alpha.clone(), 0);

        assert_eq!(poly.degree(), Some(0));
        assert_eq!(poly.coeff(0), alpha);
    }

    #[test]
    fn test_monomial_zero_coeff() {
        let field = Gf2mField::new(4, 0b10011);

        let poly = Gf2mPoly_::monomial(field.zero(), 5);

        assert!(poly.is_zero());
        assert_eq!(poly.degree(), None);
    }

    #[test]
    fn test_monomial_general() {
        let field = Gf2mField::new(4, 0b10011);
        let alpha = field.element(0b0010);

        let poly = Gf2mPoly_::monomial(alpha.clone(), 3);

        assert_eq!(poly.degree(), Some(3));
        assert_eq!(poly.coeff(0), field.zero());
        assert_eq!(poly.coeff(1), field.zero());
        assert_eq!(poly.coeff(2), field.zero());
        assert_eq!(poly.coeff(3), alpha);
    }

    #[test]
    fn test_monomial_one_coefficient() {
        let field = Gf2mField::new(8, 0b100011101);

        let poly = Gf2mPoly_::monomial(field.one(), 10);

        assert_eq!(poly.degree(), Some(10));
        assert_eq!(poly.coeff(10), field.one());
    }

    #[test]
    fn test_x_basic() {
        let field = Gf2mField::new(4, 0b10011);

        let x = Gf2mPoly_::x(&field);

        assert_eq!(x.degree(), Some(1));
        assert_eq!(x.coeff(0), field.zero());
        assert_eq!(x.coeff(1), field.one());
    }

    #[test]
    fn test_x_multiply() {
        let field = Gf2mField::new(4, 0b10011);

        let p = Gf2mPoly_::from_exponents(&field, &[0, 2]);
        let x = Gf2mPoly_::x(&field);
        let result = &p * &x;

        assert_eq!(result.degree(), Some(3));
        assert_eq!(result.coeff(0), field.zero());
        assert_eq!(result.coeff(1), field.one());
        assert_eq!(result.coeff(2), field.zero());
        assert_eq!(result.coeff(3), field.one());
    }

    #[test]
    fn test_from_roots_single() {
        let field = Gf2mField::gf256().with_tables();
        let alpha = field.primitive_element().unwrap();

        let poly = Gf2mPoly_::from_roots(std::slice::from_ref(&alpha));

        assert_eq!(poly.degree(), Some(1));

        assert!(poly.eval(&alpha).is_zero());
    }

    #[test]
    fn test_from_roots_two() {
        let field = Gf2mField::gf256().with_tables();
        let alpha = field.primitive_element().unwrap();
        let alpha2 = &alpha * &alpha;

        let poly = Gf2mPoly_::from_roots(&[alpha.clone(), alpha2.clone()]);

        assert_eq!(poly.degree(), Some(2));

        assert!(poly.eval(&alpha).is_zero());
        assert!(poly.eval(&alpha2).is_zero());
    }

    #[test]
    fn test_from_roots_bch() {
        let field = Gf2mField::gf256().with_tables();
        let alpha = field.primitive_element().unwrap();

        let alpha2 = &alpha * &alpha;
        let alpha3 = &alpha2 * &alpha;

        let poly = Gf2mPoly_::from_roots(&[alpha.clone(), alpha2.clone(), alpha3.clone()]);

        assert_eq!(poly.degree(), Some(3));

        assert!(poly.eval(&alpha).is_zero());
        assert!(poly.eval(&alpha2).is_zero());
        assert!(poly.eval(&alpha3).is_zero());
    }

    #[test]
    fn test_from_roots_duplicate() {
        let field = Gf2mField::gf256().with_tables();
        let alpha = field.primitive_element().unwrap();

        let poly = Gf2mPoly_::from_roots(&[alpha.clone(), alpha.clone()]);

        assert_eq!(poly.degree(), Some(2));

        assert!(poly.eval(&alpha).is_zero());
    }

    #[test]
    #[should_panic(expected = "roots cannot be empty")]
    fn test_from_roots_empty() {
        let roots: Vec<Gf2mElement> = vec![];
        let _poly = Gf2mPoly_::from_roots(&roots);
    }

    #[test]
    fn test_from_roots_large() {
        let field = Gf2mField::gf256().with_tables();
        let alpha = field.primitive_element().unwrap();

        // 12 consecutive roots, the `@/citation/Etsi2015` (DVB-T2) BCH t = 12 case
        let mut roots = Vec::new();
        let mut power = alpha.clone();
        for _ in 0..12 {
            roots.push(power.clone());
            power = &power * &alpha;
        }

        let poly = Gf2mPoly_::from_roots(&roots);

        assert_eq!(poly.degree(), Some(12));

        for root in &roots {
            assert!(poly.eval(root).is_zero());
        }
    }

    #[test]
    fn test_product_single() {
        let field = Gf2mField::new(4, 0b10011);
        let p = Gf2mPoly_::from_exponents(&field, &[0, 1, 2]);

        let result = Gf2mPoly_::product(std::slice::from_ref(&p));

        assert_eq!(result.degree(), p.degree());
        if let Some(d) = result.degree() {
            for i in 0..=d {
                assert_eq!(result.coeff(i), p.coeff(i));
            }
        }
    }

    #[test]
    fn test_product_two() {
        let field = Gf2mField::new(4, 0b10011);
        let p1 = Gf2mPoly_::from_exponents(&field, &[0, 1]);
        let p2 = Gf2mPoly_::from_exponents(&field, &[0, 2]);

        let result = Gf2mPoly_::product(&[p1.clone(), p2.clone()]);

        assert_eq!(result.degree(), Some(3));
        assert_eq!(result.coeff(0), field.one());
        assert_eq!(result.coeff(1), field.one());
        assert_eq!(result.coeff(2), field.one());
        assert_eq!(result.coeff(3), field.one());
    }

    #[test]
    fn test_product_three() {
        let field = Gf2mField::new(4, 0b10011);
        let p1 = Gf2mPoly_::from_exponents(&field, &[0, 1]);
        let p2 = Gf2mPoly_::from_exponents(&field, &[0, 2]);
        let p3 = Gf2mPoly_::from_exponents(&field, &[0, 1, 2]);

        let result = Gf2mPoly_::product(&[p1, p2, p3]);

        assert_eq!(result.degree(), Some(5));
    }

    #[test]
    fn test_product_dvb_t2_simulation() {
        let field = Gf2mField::new(14, 0b100000000100001);

        // First three `@/citation/Etsi2015` (DVB-T2) short-frame BCH generators
        let g1 = Gf2mPoly_::from_exponents(&field, &[0, 1, 3, 5, 14]);
        let g2 = Gf2mPoly_::from_exponents(&field, &[0, 6, 8, 11, 14]);
        let g3 = Gf2mPoly_::from_exponents(&field, &[0, 1, 2, 6, 9, 10, 14]);

        let product = Gf2mPoly_::product(&[g1, g2, g3]);

        assert_eq!(product.degree(), Some(42));
    }

    #[test]
    #[should_panic(expected = "polys cannot be empty")]
    fn test_product_empty() {
        let polys: Vec<Gf2mPoly> = vec![];
        let _result = Gf2mPoly_::product(&polys);
    }
}

#[test]
fn test_matches_gf2_coding_workaround() {
    let field = Gf2mField::new(4, 0b10011);
    let k = 3;
    let r = 2;
    let n = k + r;

    let mut codeword = crate::BitVec::new();
    codeword.push_bit(true);
    codeword.push_bit(false);
    codeword.push_bit(true);
    codeword.push_bit(false);
    codeword.push_bit(true);

    let poly_new = Gf2mPoly_::from_bitvec_reversed(&codeword, &field);

    let mut coeffs_manual = Vec::new();

    for i in (k..n).rev() {
        coeffs_manual.push(if codeword.get(i) {
            field.one()
        } else {
            field.zero()
        });
    }

    for i in (0..k).rev() {
        coeffs_manual.push(if codeword.get(i) {
            field.one()
        } else {
            field.zero()
        });
    }

    let poly_manual = Gf2mPoly_::new(coeffs_manual);

    assert_eq!(poly_new.degree(), poly_manual.degree());
    if let Some(d) = poly_new.degree() {
        for i in 0..=d {
            assert_eq!(
                poly_new.coeff(i).value(),
                poly_manual.coeff(i).value(),
                "Coefficient mismatch at degree {}",
                i
            );
        }
    }
}

#[cfg(test)]
mod generic_width_tests {
    use super::*;
    use crate::field::FiniteField;

    #[test]
    fn test_gf16_u8() {
        let field = Gf2mField_::<u8>::new(4, 0b10011);
        let a = field.element(5);
        let b = field.element(3);
        assert_eq!((a.clone() + b.clone()).value(), 5u8 ^ 3);
        assert!((a.clone() * a.inv().unwrap()).is_one());
    }

    // GF(2^7) with u8 — max m for u8 is 7 (strict < 8)
    #[test]
    fn test_gf128_u8_max_degree() {
        let field = Gf2mField_::<u8>::new(7, 0b10000011);
        let a = field.element(0x5A);
        assert!((a.clone() * a.inv().unwrap()).is_one());
    }

    #[test]
    fn test_gf16_u16() {
        let field = Gf2mField_::<u16>::new(4, 0b10011);
        let a = field.element(5);
        let b = field.element(3);
        assert_eq!((a.clone() + b.clone()).value(), 5u16 ^ 3);
    }

    #[test]
    fn test_gf16_u128() {
        let field = Gf2mField_::<u128>::new(4, 0b10011);
        let a = field.element(5);
        let b = field.element(3);
        assert_eq!((a.clone() + b.clone()).value(), 5u128 ^ 3);
        assert!((a.clone() * a.inv().unwrap()).is_one());
    }

    #[test]
    fn test_cross_width_consistency() {
        let f8 = Gf2mField_::<u8>::new(4, 0b10011);
        let f16 = Gf2mField_::<u16>::new(4, 0b10011);
        let f64 = Gf2mField::new(4, 0b10011);
        let f128 = Gf2mField_::<u128>::new(4, 0b10011);

        for a_val in 0u8..16 {
            for b_val in 0u8..16 {
                let sum8 = (f8.element(a_val) + f8.element(b_val)).value();
                let sum16 = (f16.element(a_val as u16) + f16.element(b_val as u16)).value();
                let sum64 = (f64.element(a_val as u64) + f64.element(b_val as u64)).value();
                let sum128 = (f128.element(a_val as u128) + f128.element(b_val as u128)).value();
                assert_eq!(sum8 as u128, sum128);
                assert_eq!(sum16 as u128, sum128);
                assert_eq!(sum64 as u128, sum128);

                let prod8 = (f8.element(a_val) * f8.element(b_val)).value();
                let prod64 = (f64.element(a_val as u64) * f64.element(b_val as u64)).value();
                assert_eq!(prod8 as u64, prod64);
            }
        }
    }

    #[test]
    #[should_panic(expected = "must be strictly less than")]
    fn test_m_equals_bits_rejected_u8() {
        Gf2mField_::<u8>::new(8, 0); // poly value irrelevant; panics on m check
    }

    #[test]
    #[should_panic(expected = "must be strictly less than")]
    fn test_m_equals_bits_rejected_u64() {
        Gf2mField_::<u64>::new(64, 0);
    }

    #[test]
    fn max_degree_order_and_modulus_fit_each_carrier() {
        use crate::field::extension::BinaryPrimeExt;
        use crate::field::modulus_select::SelectExtension;
        use crate::gfp::Fp;

        fn check<V: UintExt>(degree: usize, order: V) {
            assert_eq!(Gf2mField_::<V>::MAX_DEGREE, degree);
            let extension = BinaryPrimeExt::<V>::select(Fp::<2>::new(0), degree).unwrap();
            let field = extension.field();
            assert_eq!(field.unit_group_order(), order);

            let top = field.element(V::ONE << (degree - 1) as u32);
            let x = field.element(V::ONE << 1);
            assert_eq!(field.modulus_tail(), (top * x).value());
        }

        check(7, u8::MAX >> 1);
        check(15, u16::MAX >> 1);
        check(31, u32::MAX >> 1);
        check(63, u64::MAX >> 1);
        check(128, u128::MAX);
    }

    #[test]
    fn test_display_binary_format() {
        let field = Gf2mField::new(4, 0b10011);
        let elem = field.element(0b1010);
        let s = format!("{}", elem);
        assert_eq!(s, "0b1010");
    }
}

#[cfg(test)]
mod kani_table_validation {
    use super::*;
    use crate::primitive_polys::PrimitivePolynomialDatabase;

    #[test]
    fn logarithm_products_match_odd_extension_arithmetic() {
        use crate::gfp::Fp;
        use crate::gfpn::quotient::Gf9;

        let decode = |i: u16| Gf9::new(Fp::new(u64::from(i % 3)), Fp::new(u64::from(i / 3)));
        let encode = |x: &Gf9| (x.c0().value() + 3 * x.c1().value()) as u16;
        let (log, exp) = small_field_log_tables(9, decode, encode, |a, b| a * b).unwrap();
        for i in 1..9 {
            for j in 1..9 {
                let exponent = usize::from(log[i] + log[j]) % exp.len();
                assert_eq!(decode(exp[exponent]), decode(i as u16) * decode(j as u16));
            }
        }
    }

    #[test]
    fn precomputed_tables_match_database_gf16() {
        let poly = PrimitivePolynomialDatabase::standard(4).unwrap();
        assert_eq!(poly, 0b10011);
        let (log_table, exp_table) = Gf2mField_::<u64>::generate_tables(4, poly);
        let expected_exp: [u16; 15] = [1, 2, 4, 8, 3, 6, 12, 11, 5, 10, 7, 14, 15, 13, 9];
        let expected_log: [u16; 16] = [0, 0, 1, 4, 2, 8, 5, 10, 3, 14, 9, 7, 6, 13, 11, 12];
        assert_eq!(exp_table, expected_exp);
        assert_eq!(log_table, expected_log);
    }

    #[test]
    fn precomputed_tables_match_database_gf256() {
        let poly = PrimitivePolynomialDatabase::standard(8).unwrap();
        assert_eq!(poly, 0b100011101);
        let (log_table, exp_table) = Gf2mField_::<u64>::generate_tables(8, poly);
        assert_eq!(exp_table[0], 1);
        assert_eq!(exp_table[1], 2);
        assert_eq!(exp_table.len(), 255);
        assert_eq!(log_table.len(), 256);
        assert_eq!(log_table[1], 0);
        assert_eq!(log_table[2], 1);
        #[rustfmt::skip]
        let kani_exp: [u16; 255] = [
            1, 2, 4, 8, 16, 32, 64, 128, 29, 58, 116, 232, 205, 135, 19, 38,
            76, 152, 45, 90, 180, 117, 234, 201, 143, 3, 6, 12, 24, 48, 96, 192,
            157, 39, 78, 156, 37, 74, 148, 53, 106, 212, 181, 119, 238, 193, 159, 35,
            70, 140, 5, 10, 20, 40, 80, 160, 93, 186, 105, 210, 185, 111, 222, 161,
            95, 190, 97, 194, 153, 47, 94, 188, 101, 202, 137, 15, 30, 60, 120, 240,
            253, 231, 211, 187, 107, 214, 177, 127, 254, 225, 223, 163, 91, 182, 113, 226,
            217, 175, 67, 134, 17, 34, 68, 136, 13, 26, 52, 104, 208, 189, 103, 206,
            129, 31, 62, 124, 248, 237, 199, 147, 59, 118, 236, 197, 151, 51, 102, 204,
            133, 23, 46, 92, 184, 109, 218, 169, 79, 158, 33, 66, 132, 21, 42, 84,
            168, 77, 154, 41, 82, 164, 85, 170, 73, 146, 57, 114, 228, 213, 183, 115,
            230, 209, 191, 99, 198, 145, 63, 126, 252, 229, 215, 179, 123, 246, 241, 255,
            227, 219, 171, 75, 150, 49, 98, 196, 149, 55, 110, 220, 165, 87, 174, 65,
            130, 25, 50, 100, 200, 141, 7, 14, 28, 56, 112, 224, 221, 167, 83, 166,
            81, 162, 89, 178, 121, 242, 249, 239, 195, 155, 43, 86, 172, 69, 138, 9,
            18, 36, 72, 144, 61, 122, 244, 245, 247, 243, 251, 235, 203, 139, 11, 22,
            44, 88, 176, 125, 250, 233, 207, 131, 27, 54, 108, 216, 173, 71, 142,
        ];
        assert_eq!(exp_table.as_slice(), &kani_exp[..]);
        #[rustfmt::skip]
        let kani_log: [u16; 256] = [
            0, 0, 1, 25, 2, 50, 26, 198, 3, 223, 51, 238, 27, 104, 199, 75,
            4, 100, 224, 14, 52, 141, 239, 129, 28, 193, 105, 248, 200, 8, 76, 113,
            5, 138, 101, 47, 225, 36, 15, 33, 53, 147, 142, 218, 240, 18, 130, 69,
            29, 181, 194, 125, 106, 39, 249, 185, 201, 154, 9, 120, 77, 228, 114, 166,
            6, 191, 139, 98, 102, 221, 48, 253, 226, 152, 37, 179, 16, 145, 34, 136,
            54, 208, 148, 206, 143, 150, 219, 189, 241, 210, 19, 92, 131, 56, 70, 64,
            30, 66, 182, 163, 195, 72, 126, 110, 107, 58, 40, 84, 250, 133, 186, 61,
            202, 94, 155, 159, 10, 21, 121, 43, 78, 212, 229, 172, 115, 243, 167, 87,
            7, 112, 192, 247, 140, 128, 99, 13, 103, 74, 222, 237, 49, 197, 254, 24,
            227, 165, 153, 119, 38, 184, 180, 124, 17, 68, 146, 217, 35, 32, 137, 46,
            55, 63, 209, 91, 149, 188, 207, 205, 144, 135, 151, 178, 220, 252, 190, 97,
            242, 86, 211, 171, 20, 42, 93, 158, 132, 60, 57, 83, 71, 109, 65, 162,
            31, 45, 67, 216, 183, 123, 164, 118, 196, 23, 73, 236, 127, 12, 111, 246,
            108, 161, 59, 82, 41, 157, 85, 170, 251, 96, 134, 177, 187, 204, 62, 90,
            203, 89, 95, 176, 156, 169, 160, 81, 11, 245, 22, 235, 122, 117, 44, 215,
            79, 174, 213, 233, 230, 231, 173, 232, 116, 214, 244, 234, 168, 80, 88, 175,
        ];
        assert_eq!(log_table.as_slice(), &kani_log[..]);
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;
    use crate::gf2m::mul_raw::gf2m_mul_raw;

    // Polynomials from PrimitivePolynomialDatabase::standard(), hardcoded to
    // keep the database match statement out of the GOTO program; the
    // companion #[test] kani_table_validation verifies they match.
    //
    // Harnesses call generate_tables() and gf2m_mul_raw() directly, bypassing
    // the Gf2mElement API (Arc, trait dispatch, multi-path Mul).

    const M4: usize = 4;
    const POLY4: u64 = 0b10011;
    const ORDER4: usize = (1 << M4) - 1;

    const M8: usize = 8;
    const POLY8: u64 = 0b100011101;
    const ORDER8: usize = (1 << M8) - 1;

    fn tables_gf16() -> (Vec<u16>, Vec<u16>) {
        Gf2mField_::<u64>::generate_tables(M4, POLY4)
    }

    fn tables_gf256() -> (Vec<u16>, Vec<u16>) {
        Gf2mField_::<u64>::generate_tables(M8, POLY8)
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn table_consistency_gf16() {
        let (log_table, exp_table) = tables_gf16();

        assert_eq!(exp_table[0], 1);
        assert!(exp_table[1] >= 2);

        let mut x: usize = 1;
        while x < 16 {
            let log_x = log_table[x] as usize;
            assert!(log_x < ORDER4);
            assert!(exp_table[log_x] == x as u16);
            x += 1;
        }

        let mut i: usize = 0;
        while i < ORDER4 {
            let exp_i = exp_table[i] as usize;
            assert!(exp_i > 0 && exp_i < (1 << M4));
            assert!(log_table[exp_i] as usize == i);
            i += 1;
        }
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn table_mul_matches_schoolbook_gf16() {
        let (log_table, exp_table) = tables_gf16();

        let a: u64 = kani::any();
        let b: u64 = kani::any();
        kani::assume(a >= 1 && a < 16);
        kani::assume(b >= 1 && b < 16);

        let log_a = log_table[a as usize] as usize;
        let log_b = log_table[b as usize] as usize;
        let table_result = exp_table[(log_a + log_b) % ORDER4] as u64;

        let schoolbook_result = gf2m_mul_raw(a, b, M4, POLY4);
        assert_eq!(table_result, schoolbook_result);
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn table_inverse_correct_gf16() {
        let (log_table, exp_table) = tables_gf16();

        let a: u64 = kani::any();
        kani::assume(a >= 1 && a < 16);

        let log_a = log_table[a as usize] as usize;
        let inv_a = exp_table[(ORDER4 - log_a) % ORDER4] as u64;

        let product = gf2m_mul_raw(a, inv_a, M4, POLY4);
        assert_eq!(product, 1);
    }

    #[kani::proof]
    #[kani::unwind(260)]
    fn table_consistency_gf256() {
        let (log_table, exp_table) = tables_gf256();

        assert_eq!(exp_table[0], 1);
        assert!(exp_table[1] >= 2);

        let mut x: usize = 1;
        while x < 256 {
            let log_x = log_table[x] as usize;
            assert!(log_x < ORDER8);
            assert!(exp_table[log_x] == x as u16);
            x += 1;
        }

        let mut i: usize = 0;
        while i < ORDER8 {
            let exp_i = exp_table[i] as usize;
            assert!(exp_i > 0 && exp_i < (1 << M8));
            assert!(log_table[exp_i] as usize == i);
            i += 1;
        }
    }

    #[kani::proof]
    #[kani::unwind(260)]
    fn table_mul_matches_schoolbook_gf256() {
        let (log_table, exp_table) = tables_gf256();

        let a: u64 = kani::any();
        let b: u64 = kani::any();
        kani::assume(a >= 1 && a < 256);
        kani::assume(b >= 1 && b < 256);

        let log_a = log_table[a as usize] as usize;
        let log_b = log_table[b as usize] as usize;
        let table_result = exp_table[(log_a + log_b) % ORDER8] as u64;

        let schoolbook_result = gf2m_mul_raw(a, b, M8, POLY8);
        assert_eq!(table_result, schoolbook_result);
    }

    #[kani::proof]
    #[kani::unwind(260)]
    fn table_inverse_correct_gf256() {
        let (log_table, exp_table) = tables_gf256();

        let a: u64 = kani::any();
        kani::assume(a >= 1 && a < 256);

        let log_a = log_table[a as usize] as usize;
        let inv_a = exp_table[(ORDER8 - log_a) % ORDER8] as u64;

        let product = gf2m_mul_raw(a, inv_a, M8, POLY8);
        assert_eq!(product, 1);
    }
}
