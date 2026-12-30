//! # GF(2^m) - Binary Extension Field Arithmetic
//!
//! An **irreducible** defining polynomial of degree m defines GF(2^m) and is
//! all that field arithmetic requires. A **primitive** polynomial is an
//! irreducible polynomial whose root generates the full multiplicative group;
//! [`crate::primitive_polys::PrimitivePolynomialDatabase`] states which of its
//! accessors guarantee which property.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::{Add, AddAssign, Div, Mul, MulAssign, Neg, Range, Sub, SubAssign};
use std::sync::{Arc, OnceLock};

#[cfg(feature = "simd")]
use gf2_kernels_simd::gf2m as simd_gf2m;
use gf2_kernels_simd::gf2m as simd_word;

#[cfg(feature = "simd")]
use super::barrett::BarrettReducer;
use super::barrett::BarrettReducerWide;
use super::uint_ext::UintExt;
use super::wide::mul_with_wide_reducer;
use crate::field::extension::{FieldError, FieldId};
use crate::field::resources::{one_handle, BinaryLogs, Resolution, ResourcePolicy};
use crate::field::RowsOutcome;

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
/// Sparse row products can defer reduction of carry-less products
/// through degree 63 on every storage type. Dense sums and solves use
/// this route only with `u64` storage.
///
/// At degree 8 with `u64` storage, [`FieldMatrix`](crate::field::matrix::FieldMatrix)
/// elimination sends Schur updates and PLE panels to the packed GF(2^8)
/// kernels when all operands admit tables and belong to one field.
/// An element of another field sends the operation to the generic path,
/// whose arithmetic panics on it.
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
        // Fields are equal if they have the same m and modulus
        *self.params == *other.params
    }
}

impl<V: UintExt> Eq for Gf2mField_<V> {}

mod products {
    use super::{simd_word::WordModulus, UintExt};

    pub(super) struct Modulus(Option<WordModulus>);

    impl Modulus {
        pub(super) fn new<V: UintExt>(degree: usize, polynomial: V) -> Self {
            Self(
                ((1..u64::BITS as usize).contains(&degree)
                    && degree < V::BITS as usize
                    && (polynomial >> degree as u32) == V::ONE)
                    .then(|| {
                        WordModulus::new(
                            polynomial.as_u64_truncated() ^ (1 << degree),
                            degree as u32,
                        )
                    }),
            )
        }

        pub(super) fn sparse(&self) -> Option<WordModulus> {
            self.0
        }

        pub(super) fn dense<V: UintExt>(&self) -> Option<WordModulus> {
            if V::IS_U64 {
                self.0
            } else {
                None
            }
        }
    }
}

struct FieldParams_<V: UintExt = u64> {
    m: usize,
    // At full width the monic term is implicit.
    modulus_repr: V,
    policy: ResourcePolicy,
    logs: Option<BinaryLogs>,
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
    #[cfg(feature = "simd")]
    barrett_reducer: Option<BarrettReducer>,
    wide_reducer: Option<BarrettReducerWide<2>>,
    /// Barrett constants of a one-word modulus with its degree-`m` term.
    word_modulus: products::Modulus,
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

    #[inline]
    fn logs(&self) -> Option<(&[u16], &[u16])> {
        let permit = Resolution::of(self.policy).binary_logs(self.m)?;
        Some(permit.binary_logs(self.logs.as_ref()?))
    }

    #[inline]
    fn byte_permit(&self) -> Option<crate::field::resources::TablePermit> {
        Resolution::of(self.policy).admit(V::IS_U64 && self.m == 8 && !self.scalar_dispatch())
    }

    fn fmt_named(&self, f: &mut fmt::Formatter<'_>, name: &str) -> fmt::Result {
        let polynomial = if self.m == V::BITS as usize {
            "modulus_tail"
        } else {
            "modulus"
        };
        f.debug_struct(name)
            .field("m", &self.m)
            .field(polynomial, &self.modulus_repr)
            .finish()
    }
}

impl<V: UintExt> PartialEq for FieldParams_<V> {
    fn eq(&self, other: &Self) -> bool {
        self.m == other.m && self.modulus_repr == other.modulus_repr
    }
}

impl<V: UintExt> Eq for FieldParams_<V> {}

/// An element of a binary extension field GF(2^m).
///
/// Elements are represented as polynomials over GF(2) with degree < m,
/// encoded as binary integers where bit i represents the coefficient of x^i.
///
/// Binary arithmetic and assignment adopt the more restrictive field handle
/// before arithmetic, including for zero values. Prohibit wins over Ordinary,
/// which wins over Prepare. Equal policies keep the left handle. Equality,
/// hashing and field compatibility are independent of policy.
///
/// The type parameter `V` controls the underlying integer representation.
/// Use [`Gf2mElement`] (alias for `Gf2mElement_<u64>`) for the common case.
#[derive(Debug, PartialEq, Eq)]
pub struct Gf2mElement_<V: UintExt = u64> {
    value: V,
    params: Arc<FieldParams_<V>>,
}

impl<V: UintExt> Clone for Gf2mElement_<V> {
    fn clone(&self) -> Self {
        self.with_raw_value(self.value)
    }

    fn clone_from(&mut self, source: &Self) {
        if let Some(params) = self.replacement_handle(source) {
            self.params = params;
        }
        self.value = source.value;
    }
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
    /// `modulus` is the defining polynomial of degree `m`, with its
    /// leading coefficient explicit at bit `m`. It must be **irreducible**;
    /// primitivity is not required, since [`Self::with_resources`] builds its
    /// tables from a generator found by search.
    ///
    /// # Panics
    ///
    /// Panics if `m == 0` or `m >= V::BITS` (the polynomial is stored with its
    /// leading coefficient explicit at bit `m`, which must fit in `V`).
    pub fn new(m: usize, modulus: V) -> Self {
        assert!(m > 0, "Extension degree m must be positive");
        assert!(
            m < V::BITS as usize,
            "Extension degree m={} must be strictly less than {} bits for this integer type",
            m,
            V::BITS
        );

        Self::from_modulus_repr(m, modulus)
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

    fn from_modulus_repr(m: usize, modulus_repr: V) -> Self {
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
            && (modulus_repr.as_u64_truncated() >> (m as u32)) == 1
        {
            Some(BarrettReducer::new(
                modulus_repr.as_u64_truncated() as u128,
                m as u32,
            ))
        } else {
            None
        };

        let wide_reducer = if m > u64::BITS as usize
            && (m == V::BITS as usize || (modulus_repr >> m as u32) == V::ONE)
        {
            let tail = modulus_repr & V::low_mask(m as u32);
            Some(BarrettReducerWide::new(wide_words(tail), m as u32))
        } else {
            None
        };

        let word_modulus = products::Modulus::new(m, modulus_repr);

        Gf2mField_ {
            params: Arc::new(FieldParams_ {
                m,
                modulus_repr,
                policy: ResourcePolicy::Ordinary,
                logs: None,
                #[cfg(feature = "simd")]
                simd_mul_fn,
                #[cfg(feature = "simd")]
                clmul_fn,
                #[cfg(feature = "simd")]
                clmul_barrett_fn,
                #[cfg(feature = "simd")]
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

    /// Selects portable arithmetic when `scalar_only`, independently of the
    /// [resource policy](Self::with_resources). Direct arithmetic honors a
    /// scalar request on either operand and keeps the resolved result handle.
    /// The returned field has distinct parameters.
    ///
    /// For compound operations, apply the setting to **every participating
    /// field**, including those with different resource policies. The elements
    /// carry it across worker threads. Byte hooks decline forced operands.
    /// With conflicting dispatch settings, nested calls follow the handles
    /// left after resource resolution.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn with_scalar_dispatch(self, scalar_only: bool) -> Self {
        Self::from_modulus_repr(self.params.m, self.params.modulus_repr)
            .configured(self.resource_policy(), scalar_only)
    }

    fn configured(mut self, policy: ResourcePolicy, scalar_only: bool) -> Self {
        if Arc::get_mut(&mut self.params).is_none() {
            self = Self::from_modulus_repr(self.params.m, self.params.modulus_repr);
        }
        let params = Arc::get_mut(&mut self.params).expect("unique field parameters");
        params.policy = policy;
        params.logs = Resolution::of(policy).binary_logs(params.m).map(|permit| {
            permit.build_binary_logs(|| Self::generate_tables(params.m, params.modulus_repr))
        });
        #[cfg(any(test, feature = "test-support"))]
        {
            params.scalar_dispatch = scalar_only;
        }
        #[cfg(feature = "simd")]
        if scalar_only {
            params.simd_mul_fn = None;
            params.clmul_fn = None;
            params.clmul_barrett_fn = None;
            params.barrett_reducer = None;
        }
        #[cfg(not(feature = "simd"))]
        let _ = scalar_only;
        self
    }

    fn with_cached_field_id(self) -> Self {
        if let Ok(id) = crate::field::extension::gf2m_field_id(&self) {
            let _ = self.params.field_id.set(id);
        }
        self
    }

    /// Returns the extension degree m.
    pub fn extension_degree(&self) -> usize {
        self.params.m
    }

    /// Returns the number of elements in the field, `2^m`.
    ///
    /// # Errors
    ///
    /// [`FieldError::UnsupportedSize`] at degree 128, whose order exceeds
    /// `u128::MAX`.
    pub fn order(&self) -> Result<u128, FieldError> {
        let degree = self.extension_degree();
        1u128
            .checked_shl(degree as u32)
            .ok_or(FieldError::UnsupportedSize {
                degree,
                characteristic: 2,
            })
    }

    /// Returns the number of nonzero elements, `2^m - 1`.
    pub fn unit_group_order(&self) -> V {
        V::low_mask(self.extension_degree() as u32)
    }

    /// Returns the tail of the defining polynomial `x^m + tail(x)`.
    /// Bit `i` represents the coefficient of `x^i`, with the monic term implicit.
    pub fn modulus_tail(&self) -> V {
        self.modulus_repr() & self.unit_group_order()
    }

    /// Returns the stored polynomial, whose monic term is implicit at full width.
    pub(crate) fn modulus_repr(&self) -> V {
        self.params.modulus_repr
    }

    /// Whether this field keeps its calls off the accelerated kernels; see
    /// [`Self::with_scalar_dispatch`].
    pub(crate) fn scalar_dispatch(&self) -> bool {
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

    /// Selects the [resource policy](ResourcePolicy) for elements of this handle.
    /// Existing elements and clones retain their own choice. Selecting Prepare
    /// eagerly builds logarithms through degree 16. The shared byte record
    /// waits for first use or [explicit preparation](crate::field::FiniteField::prepare_resources).
    ///
    /// # Panics
    /// Panics if generator search fails for an invalid defining polynomial.
    #[must_use]
    pub fn with_resources(self, policy: ResourcePolicy) -> Self {
        if self.resource_policy() == policy {
            return self;
        }
        let scalar_only = self.params.scalar_dispatch();
        self.configured(policy, scalar_only)
    }

    /// The choice inherited by this handle's elements.
    pub fn resource_policy(&self) -> ResourcePolicy {
        self.params.policy
    }

    /// Returns the primitive element (generator) used for table generation, if tables exist.
    pub fn primitive_element(&self) -> Option<Gf2mElement_<V>> {
        self.exp_value(1)
    }

    /// Returns the discrete logarithm of an element (if tables exist).
    ///
    /// Returns the value i such that α^i = element, where α is the primitive element.
    /// Returns `None` for zero, a foreign field, or unless both handles
    /// select Prepare at a degree supporting logarithms.
    pub fn discrete_log(&self, element: &Gf2mElement_<V>) -> Option<u16> {
        if element.is_zero()
            || self.params != element.params
            || element.params.policy != ResourcePolicy::Prepare
        {
            return None;
        }
        self.log_table().map(|log| log[element.value().to_usize()])
    }

    /// Returns the raw antilog (`exp`) table, if precomputed.
    ///
    /// `exp_table[i] = α^i` (as a field-element value) for
    /// `i = 0..2^m - 1`, where `α` is the primitive element. The table has
    /// exactly `order = 2^m - 1` entries. Returns `None` above degree 16 or
    /// without [`ResourcePolicy::Prepare`].
    ///
    /// This is the exact device-upload source for the GPU `gf_mul` kernel
    /// (`gf2-kernels-hip`): handing the *live* table to the device guarantees
    /// the GPU multiply is bit-identical to the CPU table path
    /// ([`Gf2mField`] `Mul`), with no on-device table regeneration.
    pub fn exp_table(&self) -> Option<&[u16]> {
        self.params.logs().map(|(_, exp)| exp)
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
        self.params.logs().map(|(log, _)| log)
    }

    /// Returns α^i where α is the primitive element (if tables exist).
    pub fn exp_value(&self, i: usize) -> Option<Gf2mElement_<V>> {
        let exp = self.exp_table()?;
        Some(self.element(V::from_u16(exp[i % exp.len()])))
    }

    /// Only called at degree ≤ 16, where all log indices fit in a u16.
    fn generate_tables(m: usize, modulus: V) -> (Vec<u16>, Vec<u16>) {
        small_field_log_tables(
            1 << m,
            V::from_u16,
            |v| v.to_usize() as u16,
            |a, b| Self::mul_raw(a, *b, m, modulus),
        )
        .expect("an irreducible modulus defines a cyclic multiplicative group")
    }

    /// Raw multiplication without tables (used during table generation).
    pub(crate) fn mul_raw(a: V, b: V, m: usize, modulus: V) -> V {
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
                temp ^= modulus;
            }
        }

        result & V::low_mask(m as u32)
    }
}

impl Gf2mField_ {
    /// Verifies that the defining polynomial is primitive: irreducible, with
    /// `x` of multiplicative order 2^m - 1.
    ///
    /// Uses [`crate::primitive_polys::is_primitive_u128`] and its tabulated
    /// order factors, with O((k + 1)m²) word operations for k distinct
    /// prime factors of 2^m - 1 and O(1) auxiliary space.
    pub fn verify_primitive(&self) -> bool {
        crate::primitive_polys::is_primitive_u128(self.params.modulus_repr.into())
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
            self.params.modulus_repr.into(),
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
    /// The bytes are polynomial-basis elements. Ordinary and Prepare use
    /// cached split products with SIMD where available. Prohibit and forced
    /// scalar dispatch use shift-and-reduce arithmetic. All paths take
    /// O(`x.len()`) time. See [`ResourcePolicy`] for first-use costs.
    ///
    /// # Panics
    ///
    /// Panics unless the field has degree 8 and `x.len() == y.len()`.
    pub fn gf256_axpy(&self, c: u8, x: &[u8], y: &mut [u8]) {
        self.resolve_gf256_axpy()(c, x, y);
    }

    /// Binds the kernel and any admitted split tables of [`Self::gf256_axpy`] once.
    /// Each call `axpy(c, x, y)` takes linear time and may use a different
    /// coefficient and region length.
    ///
    /// # Panics
    ///
    /// Panics unless the field has degree 8. The returned function panics
    /// if the lengths of `x` and `y` differ.
    #[inline]
    pub fn resolve_gf256_axpy(&self) -> impl Fn(u8, &[u8], &mut [u8]) + Copy {
        let kernel = self
            .gf256_split_tables()
            .map(|tables| (tables, crate::gf256_region(false).mul_add_fn));
        let modulus = self.params.modulus_repr as u8;
        move |c, x, y| {
            if let Some((tables, mul_add)) = kernel {
                mul_add(&tables[usize::from(c)], x, y);
            } else {
                assert_eq!(x.len(), y.len(), "gf256_axpy: region lengths differ");
                for (dst, &src) in y.iter_mut().zip(x) {
                    *dst ^= Gf2mField_::<u8>::mul_raw(c, src, 8, modulus);
                }
            }
        }
    }

    /// Multiplies every byte-coded element of `y` by `c` in place.
    /// Takes O(`y.len()`) time and follows the policy of
    /// [`Self::gf256_axpy`].
    ///
    /// # Panics
    ///
    /// Panics unless the field has degree 8.
    pub fn gf256_scale(&self, c: u8, y: &mut [u8]) {
        if let Some(tables) = self.gf256_split_tables() {
            (crate::gf256_region(false).scale_fn)(&tables[usize::from(c)], y);
        } else {
            for dst in y {
                *dst = Gf2mField_::<u8>::mul_raw(c, *dst, 8, self.params.modulus_repr as u8);
            }
        }
    }

    /// `c = a · b` over byte-coded elements of this GF(2^8) field: `a` is
    /// `m × k`, `b` `k × n` and `c` `m × n`, all row-major, and `c` is
    /// overwritten.
    ///
    /// Prohibit and forced scalar dispatch use table-free arithmetic and no
    /// scratch. Otherwise the product runs in the cache blocks of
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
        self.gf256_gemm_dispatch(crate::reference::Ordinary, (m, k, n), a, b, c, blocking);
    }

    pub(crate) fn gf256_gemm_dispatch(
        &self,
        choice: impl crate::reference::Choices,
        (m, k, n): (usize, usize, usize),
        a: &[u8],
        b: &[u8],
        c: &mut [u8],
        blocking: crate::gf2m::Gf256GemmBlocking,
    ) {
        let tables = self.gf256_split_tables();
        assert_eq!(a.len(), m * k, "gf256_gemm: a holds m * k bytes");
        assert_eq!(b.len(), k * n, "gf256_gemm: b holds k * n bytes");
        assert_eq!(c.len(), m * n, "gf256_gemm: c holds m * n bytes");
        let shape = crate::gf2m::byte_table::GemmShape { m, k, n };
        if let Some(tables) = tables {
            crate::gf2m::byte_table::gemm_bytes(choice, tables, &shape, blocking, a, b, c, false);
        } else {
            self.gf256_raw_product::<false>(&shape, a, b, c);
        }
    }

    /// `c = a · b` over byte-coded elements of this GF(2^8) field with `b`
    /// given transposed: `a` is `m × k`, `b_t` `n × k` and `c` `m × n`, all
    /// row-major, and `c` is overwritten.
    ///
    /// Prohibit and forced scalar dispatch read the transposed bytes directly.
    /// The table path restores `b` to row order in square tiles, `O(k · n)` byte moves,
    /// then runs [`Self::gf256_gemm`]'s product, in the blocks and tiles of
    /// [`Gf256GemmBlocking::structural`](crate::gf2m::Gf256GemmBlocking::structural).
    /// Scratch holds the restored operand, row padding and alignment slack.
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
        self.gf256_gemm_transposed_dispatch(
            crate::reference::Ordinary,
            (m, k, n),
            a,
            b_t,
            c,
            blocking,
        );
    }

    pub(crate) fn gf256_gemm_transposed_dispatch(
        &self,
        choice: impl crate::reference::Choices,
        (m, k, n): (usize, usize, usize),
        a: &[u8],
        b_t: &[u8],
        c: &mut [u8],
        blocking: crate::gf2m::Gf256GemmBlocking,
    ) {
        let tables = self.gf256_split_tables();
        assert_eq!(a.len(), m * k, "gf256_gemm: a holds m * k bytes");
        assert_eq!(b_t.len(), n * k, "gf256_gemm: b_t holds n * k bytes");
        assert_eq!(c.len(), m * n, "gf256_gemm: c holds m * n bytes");
        let shape = crate::gf2m::byte_table::GemmShape { m, k, n };
        if let Some(tables) = tables {
            crate::gf2m::byte_table::gemm_transposed_bytes(
                choice, tables, &shape, blocking, a, b_t, c, false, None,
            );
        } else {
            self.gf256_raw_product::<true>(&shape, a, b_t, c);
        }
    }

    fn gf256_raw_product<const TRANSPOSED: bool>(
        &self,
        shape: &crate::gf2m::byte_table::GemmShape,
        a: &[u8],
        b: &[u8],
        c: &mut [u8],
    ) {
        let crate::gf2m::byte_table::GemmShape { m, k, n } = *shape;
        let modulus = self.params.modulus_repr as u8;
        for i in 0..m {
            for j in 0..n {
                let mut sum = 0;
                for l in 0..k {
                    let rhs = if TRANSPOSED {
                        b[j * k + l]
                    } else {
                        b[l * n + j]
                    };
                    sum ^= Gf2mField_::<u8>::mul_raw(a[i * k + l], rhs, 8, modulus);
                }
                c[i * n + j] = sum;
            }
        }
        #[cfg(any(test, feature = "test-support"))]
        if m != 0 && k != 0 && n != 0 {
            use super::byte_table::{Gf256GemmRoute, LAST_GF256_GEMM_ROUTE};
            LAST_GF256_GEMM_ROUTE.set(Some(Gf256GemmRoute::Scalar));
        }
    }

    fn gf256_split_tables(&self) -> Option<&'static crate::gf2m::byte_table::Gf256SplitTables> {
        assert_eq!(
            self.params.m, 8,
            "byte-region operations need a GF(2^8) field"
        );
        Some(
            self.params
                .byte_permit()?
                .byte_products(8, self.params.modulus_repr as u8),
        )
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

    /// Whether results of this element's handle and of `rhs`'s agree in field,
    /// policy and [scalar request](Gf2mField_::with_scalar_dispatch), so that
    /// either handle may carry a result of both.
    #[inline(always)]
    fn interchangeable(&self, rhs: &Self) -> bool {
        Arc::ptr_eq(&self.params, &rhs.params)
            || self.params.policy == rhs.params.policy
                && self.params.scalar_dispatch() == rhs.params.scalar_dispatch()
                && same_params(&self.params, &rhs.params)
    }

    /// Outlined to leave the registers of a product sum to its kernel.
    #[cold]
    #[inline(never)]
    fn interchangeable_with_all<const N: usize>(&self, parts: [&[Self]; N]) -> bool {
        parts.into_iter().flatten().all(|x| self.interchangeable(x))
    }

    /// Whether each part carries one handle, and this element's is
    /// [interchangeable](Self::interchangeable) with it.
    #[inline(always)]
    fn shares_policy_with<const N: usize>(&self, parts: [&[Self]; N]) -> bool {
        parts.iter().all(|part| {
            part.first()
                .is_none_or(|first| self.interchangeable(first) && one_handle(first, part))
        })
    }

    /// The handle resolved from `self` followed by the other operands of a
    /// product.
    ///
    /// # Panics
    ///
    /// Panics when an operand belongs to another field, as a product would.
    #[inline(always)]
    pub(crate) fn resolved_operands<'a>(
        &'a self,
        others: impl IntoIterator<Item = &'a Self>,
    ) -> &'a Self {
        others.into_iter().fold(self, |winner, x| {
            winner.word_operand(x);
            winner.resolved(x)
        })
    }

    #[inline]
    fn replacement_handle(&self, source: &Self) -> Option<Arc<FieldParams_<V>>> {
        (!Arc::ptr_eq(&self.params, &source.params)).then(|| Arc::clone(&source.params))
    }

    /// Called only after checking field compatibility.
    #[inline]
    fn resolved<'a>(&'a self, rhs: &'a Self) -> &'a Self {
        if Arc::ptr_eq(&self.params, &rhs.params)
            || self.params.policy.meet(rhs.params.policy) == self.params.policy
        {
            self
        } else {
            rhs
        }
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

    fn inverse_with(&self, scalar_only: bool) -> Option<Self> {
        if self.is_zero() {
            return None;
        }

        if self.is_one() {
            return Some(self.clone());
        }

        if let Some((log, exp)) = self.params.logs() {
            // The log is nonzero for every remaining input.
            let k = usize::from(log[self.value.to_usize()]);
            return Some(self.with_raw_value(V::from_u16(exp[exp.len() - k])));
        }

        // a^(2^m - 1) = 1 for all non-zero a, so a^(-1) = a^(2^m - 2).
        let m = self.params.m;
        // 2^m - 2 = (2^m - 1) XOR 1
        let exp = V::low_mask(m as u32) ^ V::ONE;

        let mut result = self.with_raw_value(V::ONE);
        let mut base = self.clone();
        let mut e = exp;

        let mut bit_pos = 0u32;
        while bit_pos < V::BITS {
            if e.bit(0) {
                result = self.product(result.value, base.value, scalar_only);
            }
            base = self.product(base.value, base.value, scalar_only);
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

    /// Adds by XOR under the [shared handle rule](Gf2mElement_).
    ///
    /// # Panics
    ///
    /// Panics when the operands belong to different fields.
    fn add(self, rhs: Self) -> Self::Output {
        assert!(
            self.same_field(rhs),
            "Cannot add elements from different fields"
        );
        self.resolved(rhs).with_raw_value(self.value ^ rhs.value)
    }
}

impl<V: UintExt> Add for Gf2mElement_<V> {
    type Output = Gf2mElement_<V>;

    fn add(self, rhs: Self) -> Self::Output {
        self + &rhs
    }
}

impl<V: UintExt> Mul for &Gf2mElement_<V> {
    type Output = Gf2mElement_<V>;

    /// Multiplies under the [shared handle rule](Gf2mElement_).
    ///
    /// # Panics
    ///
    /// Panics when the operands belong to different fields.
    fn mul(self, rhs: Self) -> Self::Output {
        assert!(
            self.same_field(rhs),
            "Cannot multiply elements from different fields"
        );

        self.resolved(rhs).product(
            self.value,
            rhs.value,
            self.params.scalar_dispatch() || rhs.params.scalar_dispatch(),
        )
    }
}

impl<V: UintExt> Gf2mElement_<V> {
    /// Keep policy resolution and possible handle replacement out of the
    /// single-handle multiply-add loop.
    #[inline(never)]
    fn mul_add_distinct(&mut self, a: &Self, b: &Self) {
        assert!(
            a.same_field(b),
            "Cannot multiply elements from different fields"
        );
        assert!(
            self.same_field(a),
            "Cannot add elements from different fields"
        );
        let scalar = self.params.scalar_dispatch()
            || a.params.scalar_dispatch()
            || b.params.scalar_dispatch();
        // When the accumulator already holds the left handle and the right one
        // is no stricter, no handle changes.
        if Arc::ptr_eq(&self.params, &a.params) && std::ptr::eq(self.resolved(b), self) {
            self.value ^= self.product_value(a.value, b.value, scalar);
            return;
        }
        let winner = self.resolved(a.resolved(b));
        let product = winner.product_value(a.value, b.value, scalar);
        if let Some(params) = self.replacement_handle(winner) {
            self.params = params;
        }
        self.value ^= product;
    }

    #[inline]
    fn product(&self, left: V, right: V, scalar_only: bool) -> Self {
        self.with_raw_value(self.product_value(left, right, scalar_only))
    }

    /// The value of a product over this handle's field and policy.
    #[inline]
    fn product_value(&self, left: V, right: V, scalar_only: bool) -> V {
        if left.is_zero() || right.is_zero() {
            return V::ZERO;
        }

        // Priority 1: table-based multiplication.
        if let Some((log_table, exp_table)) = self.params.logs() {
            let log_a = log_table[left.to_usize()] as usize;
            let log_b = log_table[right.to_usize()] as usize;
            let order = exp_table.len();
            let log_result = (log_a + log_b) % order;

            return V::from_u16(exp_table[log_result]);
        }

        #[cfg(all(feature = "simd", any(test, feature = "test-support")))]
        if scalar_only && V::IS_U64 {
            return Gf2mField_::<V>::mul_raw(left, right, self.params.m, self.params.modulus_repr);
        }

        // Priority 2a: all-in-one PCLMULQDQ + Barrett kernel (3 clmul ops in one
        // target_feature scope).
        #[cfg(feature = "simd")]
        if let (Some(clmul_barrett_fn), Some(barrett)) = (
            self.params.clmul_barrett_fn,
            self.params.barrett_reducer.as_ref(),
        ) {
            let result = clmul_barrett_fn(
                left.as_u64_truncated(),
                right.as_u64_truncated(),
                barrett.mu() as u64,
                barrett.modulus() as u64,
                barrett.degree(),
            );
            return V::from_u64(result);
        }

        // Priority 2b: Split PCLMULQDQ raw clmul + Barrett reduction (fallback
        // when the all-in-one kernel is unavailable).
        #[cfg(feature = "simd")]
        if let (Some(clmul_fn), Some(barrett)) =
            (self.params.clmul_fn, self.params.barrett_reducer.as_ref())
        {
            let product = clmul_fn(left.as_u64_truncated(), right.as_u64_truncated());
            let result = barrett.reduce_with_clmul(product, clmul_fn);
            return V::from_u64(result);
        }

        // Priority 3: SIMD combined mul+reduce.
        #[cfg(feature = "simd")]
        if let Some(simd_mul_fn) = self.params.simd_mul_fn {
            let result = simd_mul_fn(
                left.as_u64_truncated(),
                right.as_u64_truncated(),
                self.params.m,
                self.params.modulus_repr.as_u64_truncated(),
            );
            return V::from_u64(result);
        }

        let wide_reducer = self
            .params
            .wide_reducer
            .as_ref()
            .filter(|_| V::BITS == u128::BITS);
        if let Some(reducer) = wide_reducer {
            let [lo, hi] =
                mul_with_wide_reducer(reducer, &wide_words(left), &wide_words(right), scalar_only);
            V::from_u64(lo) | (V::from_u64(hi) << u64::BITS)
        } else if V::BITS > u64::BITS && self.params.m <= u64::BITS as usize {
            // Shift-and-reduce needs only the residue width. At degree 64
            // the shift discards the monic bit that reduction cancels.
            V::from_u64(Gf2mField_::<u64>::mul_raw(
                left.as_u64_truncated(),
                right.as_u64_truncated(),
                self.params.m,
                self.params.modulus_repr.as_u64_truncated(),
            ))
        } else {
            Gf2mField_::<V>::mul_raw(left, right, self.params.m, self.params.modulus_repr)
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
        self * &rhs
    }
}

impl<V: UintExt> Div for &Gf2mElement_<V> {
    type Output = Gf2mElement_<V>;

    /// Resolves the [result handle](Gf2mElement_) before inverting the divisor.
    ///
    /// # Panics
    ///
    /// Panics when the operands belong to different fields or `rhs` is zero.
    fn div(self, rhs: Self) -> Self::Output {
        assert!(
            self.same_field(rhs),
            "Cannot divide elements from different fields"
        );

        let context = self.resolved(rhs);
        let scalar = self.params.scalar_dispatch() || rhs.params.scalar_dispatch();
        let inv = if Arc::ptr_eq(&context.params, &rhs.params) {
            rhs.inverse_with(scalar)
        } else {
            context.with_raw_value(rhs.value).inverse_with(scalar)
        }
        .expect("division by zero");
        context.product(self.value, inv.value, scalar)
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

    /// Subtracts by XOR under the [shared handle rule](Gf2mElement_).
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
        self - &rhs
    }
}

impl<V: UintExt> Add<&Gf2mElement_<V>> for Gf2mElement_<V> {
    type Output = Gf2mElement_<V>;

    /// The result keeps the handle of `self` when `rhs` shares it.
    #[inline]
    fn add(mut self, rhs: &Gf2mElement_<V>) -> Self::Output {
        if !Arc::ptr_eq(&self.params, &rhs.params) {
            return &self + rhs;
        }
        self.value ^= rhs.value;
        self
    }
}

#[allow(clippy::suspicious_arithmetic_impl)]
impl<V: UintExt> Sub<&Gf2mElement_<V>> for Gf2mElement_<V> {
    type Output = Gf2mElement_<V>;

    /// The result keeps the handle of `self` when `rhs` shares it.
    #[inline]
    fn sub(mut self, rhs: &Gf2mElement_<V>) -> Self::Output {
        if !Arc::ptr_eq(&self.params, &rhs.params) {
            return &self - rhs;
        }
        self.value ^= rhs.value;
        self
    }
}

impl<V: UintExt> Mul<&Gf2mElement_<V>> for Gf2mElement_<V> {
    type Output = Gf2mElement_<V>;

    /// The product keeps the handle of `self` when `rhs` shares it.
    fn mul(mut self, rhs: &Gf2mElement_<V>) -> Self::Output {
        if !Arc::ptr_eq(&self.params, &rhs.params) {
            return &self * rhs;
        }
        self.value = self.product_value(self.value, rhs.value, self.params.scalar_dispatch());
        self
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
    /// Adds in place under the [shared handle rule](Gf2mElement_).
    ///
    /// # Panics
    ///
    /// Panics when the operands belong to different fields.
    fn add_assign(&mut self, rhs: Self) {
        *self += &rhs;
    }
}

impl<V: UintExt> AddAssign<&Gf2mElement_<V>> for Gf2mElement_<V> {
    /// Adds in place under the [shared handle rule](Gf2mElement_).
    ///
    /// # Panics
    ///
    /// Panics when the operands belong to different fields.
    fn add_assign(&mut self, rhs: &Gf2mElement_<V>) {
        assert!(
            self.same_field(rhs),
            "Cannot add elements from different fields"
        );
        let winner = self.resolved(rhs);
        if let Some(params) = self.replacement_handle(winner) {
            self.params = params;
        }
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
    /// Multiplies in place, keeping the handle when `rhs` shares it.
    ///
    /// # Panics
    /// Panics when the operands belong to different fields.
    fn mul_assign(&mut self, rhs: &Self) {
        if !Arc::ptr_eq(&self.params, &rhs.params) {
            *self = &*self * rhs;
            return;
        }
        self.value = self.product_value(self.value, rhs.value, self.params.scalar_dispatch());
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
        w.params.modulus_repr.as_u64_truncated() & (u64::MAX >> 64usize.saturating_sub(m))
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
        w.params
            .byte_permit()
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

    /// `w` admits the byte hooks, so an interchangeable entry does as well.
    #[inline]
    fn in_field(&self, w: &Self) -> bool {
        w.interchangeable(self)
    }

    /// Settles a row on the handle of `w` by comparing handles in blocks.
    #[inline]
    fn row_in_field(w: &Self, row: &[Self]) -> bool {
        one_handle(w, row) || row.iter().all(|v| v.in_field(w))
    }

    /// Compares the handles apart from copying the bytes.
    fn append_row(w: &Self, row: &[Self], packed: &mut Vec<u8>) -> bool {
        packed.extend(row.iter().map(Self::byte));
        Self::row_in_field(w, row)
    }
}

#[cfg(not(verify_lean))]
impl<V: UintExt> Gf2mElement_<V> {
    /// The degree and dispatch admission the byte hooks need beyond `ByteCarrier::ELIGIBLE`.
    #[inline]
    fn byte_admitted(&self) -> bool {
        self.params.byte_permit().is_some()
    }
}

impl<V: UintExt> crate::field::FiniteField for Gf2mElement_<V> {
    type Cells = crate::field::FieldVec<Self>;
    type Characteristic = u64;

    fn resource_policy(&self) -> ResourcePolicy {
        self.params.policy
    }

    #[inline(always)]
    fn shares_handle(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.params, &other.params)
    }

    fn rebind_like(&self, witness: &Self) -> Self {
        if self.same_field(witness) {
            witness.with_raw_value(self.value)
        } else {
            self.clone()
        }
    }

    fn prepare_resources(&self) {
        if let Some(permit) = self.params.byte_permit() {
            permit.byte_products(8, self.params.modulus_repr.as_u64_truncated() as u8);
        }
    }

    // XOR addition never overflows, so Wide = Self is correct for binary fields.
    type Wide = Self;

    #[cfg(not(verify_lean))]
    fn simd_ple_panel_lane(
        product: crate::reference::Gf256Product,
        sample: Option<&Self>,
    ) -> Option<crate::field::PlePanelLane> {
        if !sample?.byte_admitted() {
            return None;
        }
        super::elimination::panel_lane::<Self>(product)
    }

    /// Declines, before writing, unless every element of rows `0..m` ×
    /// columns `col_lo..col_hi` belongs to the sample's field. The packing
    /// loop decides it with the arithmetic operators' test (pointer, then
    /// degree and polynomial), so separately constructed equal fields stay packed.
    #[cfg(not(verify_lean))]
    fn try_simd_ple_panel_base(
        product: crate::reference::Gf256Product,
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
        Self::simd_ple_panel_lane(product, Some(sample))?;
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
        routes: crate::reference::Routes,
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
        if !Self::ELIGIBLE || !sample.byte_admitted() {
            return false;
        }
        // The packing of `a` and `b` checks their fields; `out` is only written.
        if !super::elimination::view_in_field(sample, &out.as_view()) {
            return false;
        }
        super::newton_john::try_schur(routes, sample, a, b, out, scratch)
    }

    /// Declines, before writing, unless `b` and the triangle of `a` the solve
    /// reads belong to the field of `a`'s first element, decided as in the
    /// panel hook.
    #[cfg(not(verify_lean))]
    fn try_triangular_leaf<const UPPER: bool>(
        choice: crate::reference::Routes,
        a: &crate::field::matrix::MatView<'_, Self>,
        b: &mut crate::field::matrix::MatViewMut<'_, Self>,
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
        diagonal: crate::field::matrix::UnitDiag,
    ) -> bool {
        use super::elimination::{triangular_carrier, with_scratch};
        use crate::field::triangular::{TriangularBlocks, TriangularOp::Solve};

        if a.rows() == 0 {
            return false;
        }
        let sample = &a.row_slice(0)[0];
        if !sample.byte_admitted() {
            return false;
        }
        with_scratch(scratch, sample, |w, s| {
            let whole = TriangularBlocks {
                leaf: a.rows(),
                panel: 0,
            };
            triangular_carrier::<_, UPPER>(choice, w, (Solve, diagonal), a, b, s, whole)
        })
    }

    #[cfg(not(verify_lean))]
    fn try_packed_triangular<const UPPER: bool>(
        choice: crate::reference::Routes,
        op: crate::field::triangular::TriangularOp,
        a: &crate::field::matrix::MatView<'_, Self>,
        b: &mut crate::field::matrix::MatViewMut<'_, Self>,
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
        blocks: crate::field::triangular::TriangularBlocks,
    ) -> bool {
        use super::elimination::{triangular_carrier, with_scratch};
        use crate::field::matrix::UnitDiag::Stored;

        if a.rows() == 0 || !a.row_slice(0)[0].byte_admitted() {
            return false;
        }
        with_scratch(scratch, &a.row_slice(0)[0], |w, s| {
            triangular_carrier::<_, UPPER>(choice, w, (op, Stored), a, b, s, blocks)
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

    /// Returns the multiplicative inverse, or `None` for zero.
    ///
    /// A [table-backed field](Gf2mField_::with_resources) uses at most two
    /// lookups. Without tables, inversion uses O(m) field multiplications.
    fn inv(&self) -> Option<Self> {
        self.inverse_with(self.params.scalar_dispatch())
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

    #[inline]
    fn mul_add_assign(&mut self, a: &Self, b: &Self, _: &mut Self) {
        if self.shares_handle(a) && self.shares_handle(b) {
            self.value ^= self.product_value(a.value, b.value, self.params.scalar_dispatch());
        } else {
            self.mul_add_distinct(a, b);
        }
    }

    /// One handle needs no temporary element: only the product takes a count.
    fn mul_to_wide(&self, rhs: &Self) -> Self::Wide {
        if !Arc::ptr_eq(&self.params, &rhs.params) {
            return self * rhs;
        }
        self.product(self.value, rhs.value, self.params.scalar_dispatch())
    }

    fn reduce_wide(wide: &Self::Wide) -> Self {
        wide.clone()
    }

    fn max_unreduced_additions() -> usize {
        usize::MAX
    }

    /// Runs a GF(2^8) fused multiply-add in one pass over the elements through
    /// `crate::gf2m::byte_table::axpy_elements`; allocates nothing.
    ///
    /// `crate::gf2m::byte_table::gf256_table_dispatch` states the predicate
    /// that selects this lane. It takes operands of one handle each, of one
    /// field and one policy; a call over several fields reaches the caller's
    /// scalar loop and its field check.
    fn try_simd_axpy(_: crate::reference::Routes, y: &mut [Self], a: &Self, x: &[Self]) -> bool {
        let Some(table) = crate::gf2m::byte_table::gf256_table_dispatch(
            a.params.m,
            V::IS_U64,
            (a.params.modulus_repr.as_u64_truncated() & 0xff) as u8,
            a.params.byte_permit(),
            || a.shares_policy_with([&*y, x]),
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
        routes: crate::reference::Routes,
        m: usize,
        k: usize,
        n: usize,
    ) -> crate::field::panel_gemm::GemmCapability {
        crate::field::panel_gemm::GemmCapability {
            row_major: cfg!(not(verify_lean))
                && V::IS_U64
                && !self.params.scalar_dispatch()
                && super::sliced::admitted(
                    routes,
                    self.params.m,
                    &super::byte_table::GemmShape { m, k, n },
                ),
            ..super::byte_table::classical_capability(
                routes.gf256_product,
                self.params.byte_permit().is_some(),
            )
        }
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
        routes: crate::reference::Routes,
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
        if !V::IS_U64
            || context.params.scalar_dispatch()
            || !super::sliced::admitted(routes, context.params.m, &shape)
        {
            return false;
        }
        // Reassembly keeps the destination handles. Decline mixed fields
        // so the direct product retains its field checks. Equal handles settle
        // each part; only parts of several handles compare fields per entry.
        let parts = [a, b, &*out];
        if !context.shares_policy_with(parts) && !context.interchangeable_with_all(parts) {
            return false;
        }
        super::sliced::multiply(routes, context, shape, a, b, out);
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
        choice: crate::reference::Routes,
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
            (context.params.modulus_repr.as_u64_truncated() & 0xff) as u8,
            context.params.byte_permit(),
            || [a, b_t, &*out].iter().all(|part| one_handle(context, part)),
        ) else {
            return false;
        };

        crate::gf2m::byte_table::gemm_region(
            choice,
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
    ///
    /// The reducer panics, as scalar arithmetic does, when a pushed column or
    /// a reduced vector mixes in an element of another field.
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

    /// The whole-product hooks compare the handles, or the fields and
    /// policies, of all entries before they read a table.
    #[inline]
    fn product_resolves_policy(&self) -> bool {
        self.params.word_modulus.dense::<V>().is_some()
    }

    fn try_one_policy_products(
        a: &[Self],
        b_t: &[Self],
        k: usize,
        (rows, cols): (Range<usize>, Range<usize>),
        out: &mut [Self],
    ) -> bool {
        let (left, right) = (&a[0], &b_t[0]);
        if !left.interchangeable(right) || !left.shares_handle(&out[0]) {
            return false;
        }
        let Some(dot) = left.word_dot() else {
            return false;
        };
        let handles = OperandHandles::of(left, right);
        let width = b_t.len() / k;
        let read = [
            &a[rows.start * k..rows.end * k],
            &b_t[cols.start * k..cols.end * k],
        ];
        for i in rows {
            let a_row = &a[i * k..][..k];
            let columns = b_t[cols.start * k..cols.end * k].chunks_exact(k);
            for (cell, column) in out[i * width..][cols.clone()].iter_mut().zip(columns) {
                let value = dot.dot(a_row, column, |side, x| handles.word(side, x));
                cell.value = V::from_u64(value);
            }
        }
        handles.matched() || left.interchangeable_with_all(read)
    }

    /// The word sum reads no table, so it runs while the handles are compared.
    /// Inlined, because a call around the shared kernel would show in short sums.
    #[inline(always)]
    fn try_one_policy_dot_product(
        left: &Self,
        right: &Self,
        a: &[Self],
        b: &[Self],
    ) -> Option<Self> {
        if !left.interchangeable(right) {
            return None;
        }
        let handles = OperandHandles::of(left, right);
        let value = left.word_dot()?.dot(a, b, |side, x| handles.word(side, x));
        (handles.matched() || left.interchangeable_with_all([a, b])).then(|| left.with_word(value))
    }

    fn try_one_policy_axpy(dst: &mut [Self], a: &Self, src: &[Self]) -> bool {
        let one_policy = a.shares_policy_with([&*dst, src]);
        if one_policy {
            let scalar_only = a.params.scalar_dispatch();
            for (y, x) in dst.iter_mut().zip(src) {
                y.value ^= a.product_value(a.value, x.value, scalar_only);
            }
        }
        one_policy
    }

    fn add_one_policy_prefix(dst: &mut [Self], src: &[Self], _subtract: bool) -> usize {
        // XORs a block after comparing all its handles.
        #[inline(always)]
        fn add_block<V: UintExt>(
            first: &Gf2mElement_<V>,
            src_first: &Gf2mElement_<V>,
            dst: &mut [Gf2mElement_<V>],
            src: &[Gf2mElement_<V>],
        ) -> bool {
            let differs = dst.iter().zip(src).fold(0, |d, (x, y)| {
                d | first.handle_difference(x) | src_first.handle_difference(y)
            });
            if differs == 0 {
                for (x, y) in dst.iter_mut().zip(src) {
                    x.value ^= y.value;
                }
            }
            differs == 0
        }

        let (Some(first), Some(src_first)) = (dst.first().cloned(), src.first()) else {
            return 0;
        };
        if !first.interchangeable(src_first) {
            return 0;
        }
        let (blocks, tail) = dst.as_chunks_mut::<8>();
        let (src_blocks, src_tail) = src.as_chunks::<8>();
        for (i, (x, y)) in blocks.iter_mut().zip(src_blocks).enumerate() {
            if !add_block(&first, src_first, x, y) {
                return 8 * i;
            }
        }
        let done = 8 * blocks.len();
        done + if add_block(&first, src_first, tail, src_tail) {
            tail.len()
        } else {
            0
        }
    }

    /// Takes the field of the first operand, or of `zero` for empty input.
    fn try_gf2m_word_dot_product(a: &[Self], b: &[Self], zero: &Self) -> Option<Self> {
        let context = a.first().unwrap_or(zero);
        let value = context
            .word_dot()?
            .dot(a, b, |_, x| context.word_operand(x));
        Some(context.with_word(value))
    }

    /// The word sums of a foreign entry are meaningless but panic nowhere:
    /// its raw word needs no conversion, and the reduction accepts any sum.
    fn try_one_policy_rows_unchecked(
        (row_ptr, cols, values): (&[usize], &[usize], &[Self]),
        rhs: &[Self],
        width: usize,
        (left, right): (&Self, &Self),
        rows: Range<usize>,
        out: &mut [Self],
    ) -> RowsOutcome {
        if !left.interchangeable(right) {
            return RowsOutcome::Declined;
        }
        let Some(modulus) = left.params.word_modulus.sparse() else {
            return RowsOutcome::Declined;
        };
        let dot = super::word_dot(modulus, left.params.scalar_dispatch());
        debug_assert!(
            out.iter().all(|cell| left.shares_handle(cell)),
            "every output cell carries the handle of `left`"
        );
        let handles = InterchangeableHandles::of(left, right);
        let check = handles.checker();
        let write = |cell: &mut Self, value| cell.value = V::from_u64(value);
        let row_ptr = &row_ptr[rows.start..=rows.end];
        let word = |_, x: &Self| x.value.as_u64_truncated();
        dot.csr(row_ptr, cols, values, rhs, width, out, check, word, write);
        if handles.matched() {
            RowsOutcome::Matched
        } else {
            RowsOutcome::Mixed
        }
    }

    fn try_one_policy_combination<const N: usize>(
        terms: [(&Self, &[Self]); N],
        out: &mut [Self],
    ) -> bool {
        let Some(&(first, _)) = terms.first() else {
            return false;
        };
        // The products of single cells read the logarithms that Prepare admits.
        let params = &first.params;
        if Resolution::of(params.policy)
            .binary_logs(params.m)
            .is_some()
        {
            return false;
        }
        let Some(dot) = first.word_dot() else {
            return false;
        };
        first.bind_cells(out);
        let handles = InterchangeableHandles::of(first, first);
        let read = handles.reader();
        let factors = terms.map(|(factor, _)| read(factor));
        let write = |cell: &mut Self, value| cell.value = V::from_u64(value);
        dot.combine(factors, terms.map(|(_, row)| row), out, read, write);
        handles.matched()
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
}

impl<V: UintExt> Gf2mElement_<V> {
    /// Delayed-reduction sums over this element's one-word field.
    fn word_dot(&self) -> Option<simd_word::WordDot> {
        let modulus = self.params.word_modulus.dense::<V>()?;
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

    /// Only referenced rows of `rhs` participate in resource resolution and
    /// in the [scalar request](Gf2mField_::with_scalar_dispatch). A request by
    /// any one participant declines the accelerated kernel; the product then
    /// runs on the portable one-word lane, which is scalar execution. Every
    /// output cell carries the resolved handle.
    fn word_csr(
        (row_ptr, cols, values): (&[usize], &[usize], &[Self]),
        rhs: &[Self],
        width: usize,
        out: &mut [Self],
        strips: crate::reference::RowStrips,
    ) -> bool {
        let Some(context) = out.first().cloned() else {
            return false;
        };
        if context.params.word_modulus.sparse().is_none() {
            return false;
        }
        let mut witness = crate::field::resources::PolicyWitness::new();
        let mut scalar_only = false;
        crate::field::sparse_matrix::visit_csr_dense_participants(values, cols, rhs, width, |v| {
            scalar_only |= v.params.scalar_dispatch();
            witness.push::<Self>(v);
        });
        let winner = witness.winner().copied().unwrap_or(&context).clone();
        // Without participants the destination makes the request.
        scalar_only |= winner.params.scalar_dispatch();
        let Some(modulus) = winner.params.word_modulus.sparse() else {
            return false;
        };
        winner.bind_cells(out);
        let write = |cell: &mut Self, value| cell.value = V::from_u64(value);
        let word = |_, x: &Self| winner.word_operand(x);
        let dot = super::word_dot(modulus, scalar_only);
        strips.fill_rows(row_ptr, width, width, out, |row_ptr, out| {
            dot.csr(row_ptr, cols, values, rhs, width, out, |_| {}, word, write);
        });
        true
    }

    /// The dot product of nonempty `a` and `b` on the caller's stack, with the
    /// policy resolved over all entries before the first table access.
    ///
    /// # Panics
    ///
    /// Panics when the entries belong to different fields.
    pub(crate) fn portable_dot_product(a: &[Self], b: &[Self]) -> Self {
        use crate::field::FiniteField;
        if let Some(sum) = Self::try_one_policy_dot_product(&a[0], &b[0], a, b) {
            return sum;
        }
        let winner = a[0].resolved_operands(a[1..].iter().chain(b));
        if let Some(dot) = winner.word_dot() {
            return winner.with_word(dot.dot(a, b, |_, x| x.value.as_u64_truncated()));
        }
        let scalar_only = winner.params.scalar_dispatch();
        a.iter().zip(b).fold(winner.zero_like(), |mut sum, (x, y)| {
            sum.value ^= winner.product_value(x.value, y.value, scalar_only);
            sum
        })
    }

    /// Zeros under this handle the cells of `out` that carry another one.
    fn bind_cells(&self, out: &mut [Self]) {
        for cell in out {
            if !Arc::ptr_eq(&cell.params, &self.params) {
                *cell = self.with_raw_value(V::ZERO);
            }
        }
    }

    /// The address identifying this element's handle.
    #[inline(always)]
    fn handle(&self) -> usize {
        Arc::as_ptr(&self.params) as usize
    }

    /// Identifies the handle as [`Self::handle`] does, by the address in front
    /// of the two reference counts, where the stored pointer of an `Arc` leads.
    /// A loop that compares it for equality needs no addition per entry. The
    /// offset affects speed only: every handle has it, so that comparisons give
    /// the same result under any layout of `Arc`.
    #[inline(always)]
    fn stored_handle(&self) -> usize {
        let counts = 2 * std::mem::size_of::<usize>();
        self.handle().wrapping_sub(counts)
    }

    /// Zero exactly when both elements carry one handle. Differences combine
    /// by OR, which vectorizes with the loop that reads the values.
    #[inline(always)]
    pub(crate) fn handle_difference(&self, other: &Self) -> usize {
        other.handle().wrapping_sub(self.handle())
    }
}

/// Accepts the entries of a kernel that agree with `first` in field, policy and
/// scalar request, whatever handle they carry. Entries under one of two known
/// handles cost comparisons only; another handle replaces the second.
struct InterchangeableHandles<'a, V: UintExt> {
    first: &'a Gf2mElement_<V>,
    second: std::cell::Cell<usize>,
    refused: std::cell::Cell<bool>,
}

impl<'a, V: UintExt> InterchangeableHandles<'a, V> {
    /// `second` is interchangeable with `first`.
    fn of(first: &'a Gf2mElement_<V>, second: &Gf2mElement_<V>) -> Self {
        Self {
            first,
            second: std::cell::Cell::new(second.stored_handle()),
            refused: std::cell::Cell::new(false),
        }
    }

    /// Reads the word of an entry and compares its handle. The closure holds
    /// the first handle by value, which keeps it in a register of the kernel.
    #[inline(always)]
    fn reader(&self) -> impl Fn(&Gf2mElement_<V>) -> u64 + '_ {
        let first = self.first.stored_handle();
        move |x| {
            let handle = x.stored_handle();
            if handle != first && handle != self.second.get() {
                self.admit(x);
            }
            x.value.as_u64_truncated()
        }
    }

    /// Compares the handles of a slice whose words the kernel reads itself.
    #[inline(always)]
    fn checker(&self) -> impl Fn(&[Gf2mElement_<V>]) + '_ {
        let read = self.reader();
        move |entries| {
            for x in entries {
                read(x);
            }
        }
    }

    /// Outlined so that a known handle costs untaken branches only.
    #[cold]
    #[inline(never)]
    fn admit(&self, x: &Gf2mElement_<V>) {
        if self.first.interchangeable(x) {
            self.second.set(x.stored_handle());
        } else {
            self.refused.set(true);
        }
    }

    /// Whether every entry read so far was accepted.
    fn matched(&self) -> bool {
        !self.refused.get()
    }
}

/// The handles of the two operands of a product sum, and a record of the
/// entries that carry another one. One struct, so that a kernel loop holds a
/// single address and can keep the fields in registers. The handles are
/// negated, which leaves the loop one addition per comparison.
struct OperandHandles {
    left: usize,
    right: usize,
    differs: std::cell::Cell<usize>,
}

impl OperandHandles {
    fn of<V: UintExt>(left: &Gf2mElement_<V>, right: &Gf2mElement_<V>) -> Self {
        Self {
            left: left.handle().wrapping_neg(),
            right: right.handle().wrapping_neg(),
            differs: std::cell::Cell::new(0),
        }
    }

    /// The word of an entry of the operand `side`, whose handle is compared.
    #[inline(always)]
    fn word<V: UintExt>(&self, side: simd_word::Side, x: &Gf2mElement_<V>) -> u64 {
        let negated = match side {
            simd_word::Side::Left => self.left,
            simd_word::Side::Right => self.right,
        };
        self.differs
            .set(self.differs.get() | x.handle().wrapping_add(negated));
        x.value.as_u64_truncated()
    }

    /// Whether every entry read so far carries the handle of its operand.
    fn matched(&self) -> bool {
        self.differs.get() == 0
    }
}

#[cfg(test)]
mod policy_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::FiniteField;
    #[cfg(feature = "parallel")]
    use std::num::NonZeroUsize;

    #[test]
    fn sparse_word_rows_by_degree_preserve_dense_dispatch() {
        use crate::reference::RowStrips;

        fn check<V: UintExt>(field: Gf2mField_<V>) {
            for scalar in [false, true] {
                let f = field.clone().with_scalar_dispatch(scalar);
                let m = f.params.m;
                let x = f.element(V::low_mask(m as u32));
                let y = f.element(V::ONE << (m as u32 - 1));
                let eligible = m < 64;
                assert_eq!(x.product_resolves_policy(), V::IS_U64 && eligible);
                assert_eq!(x.word_dot().is_some(), V::IS_U64 && eligible);
                let left = [x.clone()];
                let right = [y.clone(), x.clone()];
                let csr = (&[0, 0, 1][..], &[0][..], &left[..]);
                let expected = if eligible {
                    RowsOutcome::Matched
                } else {
                    RowsOutcome::Declined
                };
                let rows = |range, out: &mut [_]| {
                    Gf2mElement_::try_one_policy_rows_unchecked(
                        csr,
                        &right,
                        2,
                        (&x, &y),
                        range,
                        out,
                    )
                };
                assert_eq!(rows(0..0, &mut []), expected);
                let mut out = vec![f.zero(); 4];
                assert_eq!(rows(0..2, &mut out), expected);
                if eligible && scalar {
                    assert_eq!(
                        crate::gf2m::take_last_word_dot_lane(),
                        Some(crate::gf2m::WordDotLane::Portable)
                    );
                    super::policy_tests::check_row_ranges(&f);
                }
                let product = [f.zero(), f.zero(), &x * &y, &x * &x];
                if eligible {
                    assert_eq!(out, product);
                }
                out.fill(f.zero());
                assert_eq!(
                    Gf2mElement_::word_csr(csr, &right, 2, &mut out, RowStrips::Serial),
                    eligible
                );
                if eligible {
                    assert_eq!(out, product);
                }
            }
        }

        check(Gf2mField_::<u64>::new(63, (1 << 63) | 3));
        check(Gf2mField_::<u128>::new(64, (1 << 64) | 0x1b));
        check(Gf2mField_::<u128>::from_modulus_tail(128, 0x87));
        check(Gf2mField_::<u32>::new(8, 0x11d));
        check(Gf2mField_::<u8>::new(1, 3));
        check(Gf2mField_::<u8>::new(7, 0x83));
        check(Gf2mField_::<u16>::new(8, 0x11d));
        check(Gf2mField_::<u32>::new(16, 0x1_002d));
        check(Gf2mField_::<u128>::new(63, (1 << 63) | 3));
    }

    /// Element multiplication reads its kernels from the parameters, so a
    /// scalar-dispatch field holds none while the dispatched field holds the
    /// host's, and both give the same products.
    #[cfg(feature = "simd")]
    #[test]
    fn scalar_dispatch_drops_the_cached_multiplication_kernels() {
        let field = Gf2mField::gf65536();
        let scalar_field = field.clone().with_scalar_dispatch(true);
        let host = gf2_kernels_simd::contract::require_detected(
            "pclmulqdq+sse4.1",
            crate::simd::maybe_gf2m(),
        );
        assert!(field.params.simd_mul_fn.is_some());
        assert_eq!(
            field.params.clmul_barrett_fn.is_some(),
            host.clmul_barrett_fn.is_some()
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
        let field = Gf2mField::gf256().with_resources(ResourcePolicy::Prepare);
        for value in [0, 1, 0x53] {
            let input = field.element(value);
            let (inverse, counts) = thread_allocations::count(|| input.inv());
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
        let prepared = plain.clone().with_resources(ResourcePolicy::Prepare);
        assert_eq!(prepared.log_table().is_some(), degree <= 16);
        assert!(plain.zero().inv().is_none());
        assert!(prepared.zero().inv().is_none());
        for value in 1..(1 << degree) {
            let a = V::from_u64(value);
            let plain_inv = plain.element(a).inv().unwrap();
            let prepared_inv = prepared.element(a).inv().unwrap();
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
        assert_inverses::<u64>(8, crate::gf2m::POLY_11B);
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
            (8, crate::gf2m::POLY_11B),
            (8, crate::gf2m::POLY_11D),
            (16, crate::gf2m::POLY_DVB_T2_16),
        ] {
            let plain = Gf2mField::new(degree, modulus);
            let prepared = Gf2mField::new(degree, modulus).with_resources(ResourcePolicy::Prepare);
            let alias = prepared.clone();

            for (dividend, divisor, winner) in [
                (&plain, &prepared, &plain),
                (&prepared, &plain, &plain),
                (&prepared, &alias, &prepared),
            ] {
                let check = |x, y| {
                    let lhs = dividend.element(x);
                    let rhs = divisor.element(y);
                    let quotient = &lhs / &rhs;
                    assert!(Arc::ptr_eq(&winner.params, &quotient.params));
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
                    assert!(Arc::ptr_eq(&winner.params, &quotient.params));
                }
            }
        }
    }

    #[test]
    fn arithmetic_resolves_the_handle_before_any_lookup() {
        use crate::field::resources::take_table_observations;
        use crate::field::FiniteField;
        use ResourcePolicy::{Ordinary, Prepare, Prohibit};

        let policies = [Prohibit, Ordinary, Prepare];
        let reference = Gf2mField::gf256().with_scalar_dispatch(true);
        for (i, left) in policies.into_iter().enumerate() {
            for (j, right) in policies.into_iter().enumerate() {
                let a = Gf2mField::gf256().with_resources(left);
                let b = Gf2mField::gf256().with_resources(right);
                let winner = if i <= j { &a } else { &b };
                assert_eq!(a, b);
                assert_eq!(a.one(), b.one());
                take_table_observations();
                for (x, y) in [(0, 0), (0, 5), (3, 0), (3, 5)] {
                    let (l, r) = (a.element(x), b.element(y));
                    let (u, v) = (reference.element(x), reference.element(y));
                    let check = |actual: Gf2mElement, expected: Gf2mElement| {
                        assert_eq!(actual, expected);
                        assert!(Arc::ptr_eq(&actual.params, &winner.params));
                    };
                    check(&l + &r, &u + &v);
                    check(&l - &r, &u - &v);
                    check(&l * &r, &u * &v);
                    if y != 0 {
                        check(&l / &r, &u / &v);
                    }
                    let mut value = l.clone();
                    value += &r;
                    check(value, &u + &v);
                    let mut value = l.clone();
                    value += r.clone();
                    check(value, &u + &v);
                    let mut value = l.clone();
                    value -= &r;
                    check(value, &u - &v);
                    let mut value = l.clone();
                    value *= &r;
                    check(value, &u * &v);
                    assert!(Arc::ptr_eq(&l.rebind_like(&r).params, &b.params));
                    assert_eq!(
                        a.discrete_log(&r).is_some(),
                        y != 0 && left == Prepare && right == Prepare
                    );
                }
                let counts = take_table_observations();
                assert_eq!(
                    counts == Default::default(),
                    winner.resource_policy() != Prepare
                );
                let foreign = Gf2mField::new(8, crate::gf2m::POLY_11B).with_resources(right);
                assert!(Arc::ptr_eq(
                    &a.one().rebind_like(&foreign.zero()).params,
                    &a.params
                ));
                assert!(std::panic::catch_unwind(|| a.one() / foreign.one()).is_err());
            }
        }
    }

    #[cfg(feature = "simd")]
    #[test]
    fn direct_products_honor_a_forced_losing_operand() {
        use crate::field::FiniteField;
        use ResourcePolicy::{Ordinary, Prepare, Prohibit};

        let scalar = Gf2mField::gf256()
            .with_resources(Prepare)
            .with_scalar_dispatch(true);
        for policy in [Ordinary, Prohibit] {
            let mut other = Gf2mField::gf256().with_resources(policy);
            // Exercise the same cached-kernel boundary even on scalar hosts.
            let params = Arc::get_mut(&mut other.params).unwrap();
            params.barrett_reducer = None;
            params.simd_mul_fn = Some(|_, _, _, _| panic!("forced multiplication used SIMD"));
            for (left, right) in [(&other, &scalar), (&scalar, &other)] {
                let x = left.element(2);
                let y = right.element(3);
                let check = |v: Gf2mElement, expected: u64| {
                    assert_eq!(v.value(), expected);
                    assert!(Arc::ptr_eq(&v.params, &other.params));
                };
                check(&x * &y, 6);
                check(&x / &y, (scalar.element(2) / scalar.element(3)).value());
                let mut v = x.clone();
                v *= &y;
                check(v, 6);
                let mut acc = other.one();
                acc.mul_add_assign(&x, &y, &mut other.zero());
                check(acc, 7);
            }
        }
    }

    #[test]
    fn expression_ties_visit_whole_operands() {
        use crate::field::expr::{Evaluate, NegProxy, Scale, Sum};
        use crate::field::matrix::FieldMatrix;
        use crate::field::resources::take_table_observations;
        use ResourcePolicy::{Prepare, Prohibit};

        let p = Gf2mField::gf256().with_resources(Prepare);
        let l = Gf2mField::gf256().with_resources(Prohibit);
        let r = Gf2mField::gf256().with_resources(Prohibit);
        let mut a = FieldMatrix::new(1, 2, p.one());
        let mut b = a.clone();
        a.set(0, 1, l.one());
        b.set(0, 0, r.one());
        let mut out = FieldMatrix::new(1, 2, p.zero());
        let check = |out: &FieldMatrix<Gf2mElement>, expected: &Gf2mField| {
            assert_eq!(take_table_observations(), Default::default());
            for v in out.as_data_slice() {
                assert_eq!(v.value(), 0);
                assert!(Arc::ptr_eq(&v.params, &expected.params));
            }
        };
        take_table_observations();
        check(&(a.clone() + &b), &l);
        (&a + &b).evaluate_into(&mut out);
        check(&out, &l);
        let expression = Scale(p.one(), &b) + Scale(p.one(), &a);
        NegProxy(&expression).evaluate_into(&mut out);
        check(&out, &r);
        let nested = Sum(&a, &b);
        Scale(p.one(), &nested).evaluate_into(&mut out);
        check(&out, &l);
    }

    #[test]
    fn expression_ties_preserve_commuted_products() {
        use crate::field::expr::{
            Evaluate, FusedProductPlus, Product, Scale, ScaledTransposedProduct,
        };
        use crate::field::matrix::FieldMatrix;
        use ResourcePolicy::{Ordinary, Prepare, Prohibit};

        for (policy, uniform) in [
            (Prohibit, false),
            (Ordinary, true),
            (Prepare, true),
            (Prohibit, true),
        ] {
            let l = Gf2mField::gf256().with_resources(policy);
            let r = Gf2mField::gf256().with_resources(policy);
            // The other factors tie on a uniform policy and lose on a mixed one.
            let p = Gf2mField::gf256().with_resources(Prepare);
            let [lp, rp] = [&l, &r].map(|f| if uniform { f } else { &p });
            let a = FieldMatrix::new(1, 1, r.one());
            let b = FieldMatrix::new(1, 1, rp.one());
            let c = FieldMatrix::new(1, 1, l.one());
            let mut out = FieldMatrix::new(1, 1, p.zero());
            let check = |out: &FieldMatrix<Gf2mElement>, expected: &Gf2mField| {
                let v = &out.as_data_slice()[0];
                assert_eq!(v.value(), 0);
                assert!(Arc::ptr_eq(&v.params, &expected.params));
            };
            (&a * &b + &c).evaluate_into(&mut out);
            check(&out, &r);
            (&c + &a * &b).evaluate_into(&mut out);
            check(&out, &l);
            (Scale(lp.one(), &c) + &a * &b).evaluate_into(&mut out);
            check(&out, &l);
            (Scale(lp.one(), &c) + ScaledTransposedProduct(rp.one(), &a, &b))
                .evaluate_into(&mut out);
            check(&out, &l);
            FusedProductPlus(&c, Product(Scale(rp.one(), &a), &b)).evaluate_into(&mut out);
            check(&out, &l);
        }
    }

    #[test]
    fn uniform_sums_keep_the_handle_of_each_cell() {
        use crate::field::expr::{Evaluate, FusedProductPlus, Product, Sum};
        use crate::field::matrix::FieldMatrix;
        use ResourcePolicy::{Ordinary, Prepare, Prohibit};

        for policy in [Ordinary, Prepare, Prohibit] {
            let [f, g, h] = [(); 3].map(|()| Gf2mField::gf256().with_resources(policy));
            let mut a = FieldMatrix::new(1, 2, f.one());
            a.set(0, 1, g.one());
            let b = FieldMatrix::new(1, 2, h.element(2));
            let mut out = b.clone();
            let check = |out: &FieldMatrix<Gf2mElement>, value| {
                for (v, field) in out.as_data_slice().iter().zip([&f, &g]) {
                    assert_eq!(v.value(), value);
                    assert!(Arc::ptr_eq(&v.params, &field.params));
                }
            };
            check(&(a.clone() + &b), 3);
            Sum(&a, &b).evaluate_into(&mut out);
            check(&out, 3);
            let [left, right] = [(1, 0), (0, 2)].map(|(m, n)| FieldMatrix::new(m, n, h.zero()));
            FusedProductPlus(Product(&left, &right), &a).evaluate_into(&mut out);
            check(&out, 1);
        }
    }

    #[test]
    fn expression_ties_preserve_right_scalar() {
        use crate::field::expr::Evaluate;
        use crate::field::matrix::FieldMatrix;
        use ResourcePolicy::{Prepare, Prohibit};

        let p = Gf2mField::gf256().with_resources(Prepare);
        let l = Gf2mField::gf256().with_resources(Prohibit);
        let r = Gf2mField::gf256().with_resources(Prohibit);
        let mut a = FieldMatrix::new(1, 2, p.one());
        a.set(0, 1, l.one());
        let mut out = FieldMatrix::new(1, 2, p.zero());
        (&a * r.one()).evaluate_into(&mut out);
        assert!(out
            .as_data_slice()
            .iter()
            .all(|v| Arc::ptr_eq(&v.params, &l.params)));
    }

    #[test]
    fn primed_expressions_read_no_table_for_a_final_prohibited_input() {
        use crate::field::expr::{
            Evaluate, NegProxy, Product, Scale, ScaledTransposedProduct, Sum,
        };
        use crate::field::matrix::FieldMatrix;
        use crate::field::resources::take_table_observations;
        use crate::matrix_like::MatrixLike;
        use ResourcePolicy::{Prepare, Prohibit};

        let p = Gf2mField::gf256().with_resources(Prepare);
        let x = Gf2mField::gf256().with_resources(Prohibit);
        let [ap, bp, cp] = [3, 5, 7].map(|v| FieldMatrix::new(2, 2, p.element(v)));
        let [ax, bx, cx] = [3, 5, 7].map(|v| FieldMatrix::new(2, 2, x.element(v)));
        let last = |m: &FieldMatrix<Gf2mElement>| {
            let mut m = m.clone();
            let v = MatrixLike::get(&m, 1, 1).value();
            m.set(1, 1, x.element(v));
            m
        };
        let (lb, lc) = (last(&bp), last(&cp));
        let mut out = FieldMatrix::new(2, 2, p.zero());
        let mut expected = out.clone();
        let check = |out: &FieldMatrix<Gf2mElement>, expected: &FieldMatrix<Gf2mElement>| {
            assert_eq!(take_table_observations(), Default::default());
            assert_eq!(out, expected);
            for v in out.as_data_slice() {
                assert!(Arc::ptr_eq(&v.params, &x.params));
            }
        };
        let visit = |expr: &dyn MatrixLike<Gf2mElement, Owned = FieldMatrix<Gf2mElement>>| {
            let mut prohibited = false;
            expr.visit_leaves(&mut |run| {
                prohibited |= run.iter().any(|v| Arc::ptr_eq(&v.params, &x.params));
            });
            assert_eq!(take_table_observations(), Default::default());
            assert!(prohibited);
        };

        (&ap * &bp + &cp).evaluate_into(&mut out);
        Scale(p.element(2), &ap).evaluate_into(&mut out);
        assert_ne!(take_table_observations(), Default::default());

        let e = Sum(Scale(p.element(2), &ap), NegProxy(&lc));
        visit(&e);
        e.evaluate_into(&mut out);
        Sum(Scale(x.element(2), &ax), NegProxy(&cx)).evaluate_into(&mut expected);
        check(&out, &expected);

        let nested = Sum(&ap, &lc);
        let e = Scale(p.element(2), &nested);
        visit(&e);
        e.evaluate_into(&mut out);
        Scale(x.element(2), &Sum(&ax, &cx)).evaluate_into(&mut expected);
        check(&out, &expected);

        let e = &ap * x.element(2);
        visit(&e);
        e.evaluate_into(&mut out);
        (&ax * x.element(2)).evaluate_into(&mut expected);
        check(&out, &expected);

        (&ap * &bp + &lc).evaluate_into(&mut out);
        (&ax * &bx + &cx).evaluate_into(&mut expected);
        check(&out, &expected);

        (&cp + &ap * &lb).evaluate_into(&mut out);
        (&cx + &ax * &bx).evaluate_into(&mut expected);
        check(&out, &expected);

        Product(Scale(p.element(2), &ap), &lb).evaluate_into(&mut out);
        Product(Scale(x.element(2), &ax), &bx).evaluate_into(&mut expected);
        check(&out, &expected);

        (Scale(p.one(), &cp) + ScaledTransposedProduct(p.element(2), &ap, &lb))
            .evaluate_into(&mut out);
        (Scale(x.one(), &cx) + ScaledTransposedProduct(x.element(2), &ax, &bx))
            .evaluate_into(&mut expected);
        check(&out, &expected);
    }

    #[test]
    fn external_leaves_keep_written_order_and_constant_carriers_skip_the_scan() {
        use crate::field::expr::{Evaluate, Sum};
        use crate::field::matrix::FieldMatrix;
        use crate::field::FiniteField;
        use crate::gfp::Fp;
        use crate::matrix_like::MatrixLike;
        use std::cell::Cell;
        use ResourcePolicy::{Prepare, Prohibit};

        // Implements only the required methods, as a downstream crate would.
        struct Leaf<F: FiniteField>(FieldMatrix<F>, Cell<usize>);
        impl<F: FiniteField> MatrixLike<F> for Leaf<F> {
            type Owned = FieldMatrix<F>;
            fn rows(&self) -> usize {
                self.0.rows()
            }
            fn cols(&self) -> usize {
                self.0.cols()
            }
            fn get(&self, r: usize, c: usize) -> F {
                self.1.set(self.1.get() + 1);
                MatrixLike::get(&self.0, r, c)
            }
            fn transpose(&self) -> Self::Owned {
                self.0.transpose()
            }
        }

        let p = Gf2mField::gf256().with_resources(Prepare);
        let l = Gf2mField::gf256().with_resources(Prohibit);
        let r = Gf2mField::gf256().with_resources(Prohibit);
        let mut a = FieldMatrix::new(1, 2, p.one());
        let mut b = a.clone();
        a.set(0, 1, l.one());
        b.set(0, 0, r.one());
        let (a, b) = (Leaf(a, Cell::new(0)), Leaf(b, Cell::new(0)));
        let mut out = FieldMatrix::new(1, 2, p.zero());
        for (expression, winner) in [(Sum(&a, &b), &l), (Sum(&b, &a), &r)] {
            expression.evaluate_into(&mut out);
            for v in out.as_data_slice() {
                assert_eq!(v.value(), 0);
                assert!(Arc::ptr_eq(&v.params, &winner.params));
            }
        }
        // One scan and one evaluation per expression.
        assert_eq!((a.1.get(), b.1.get()), (8, 8));

        let leaf = || Leaf(FieldMatrix::new(1, 2, Fp::<7>::new(3)), Cell::new(0));
        let (a, b) = (leaf(), leaf());
        let mut out = FieldMatrix::zeros(1, 2);
        Sum(&a, &b).evaluate_into(&mut out);
        assert_eq!(out, FieldMatrix::new(1, 2, Fp::<7>::new(6)));
        assert_eq!((a.1.get(), b.1.get()), (2, 2));
    }

    use crate::core_tuning as support;

    support::fresh_tuning_test!(
        expression_sliced_product_overwrites_stale_handles,
        {
            use crate::field::expr::Evaluate;
            use crate::field::matrix::FieldMatrix;
            use ResourcePolicy::{Ordinary, Prepare, Prohibit};
            let n = crate::gf2m::sliced::structural_minimum(16);

            for (policy, other) in [
                (Prohibit, Prepare),
                (Ordinary, Ordinary),
                (Prepare, Prepare),
                (Prohibit, Prohibit),
            ] {
                let p = Gf2mField::gf65536().with_resources(other);
                let first = Gf2mField::gf65536().with_resources(policy);
                let stale = Gf2mField::gf65536().with_resources(policy);
                let a = FieldMatrix::new(n, n, p.element(2));
                let mut b = FieldMatrix::new(n, n, p.element(0));
                for i in 0..n {
                    b.set(i, i, p.element(3));
                }
                let c = FieldMatrix::new(n, n, first.one());
                let mut out = FieldMatrix::new(n, n, stale.one());
                let check = |out: &mut FieldMatrix<Gf2mElement>, expected: &Gf2mField| {
                    let v = &out.as_data_slice()[0];
                    assert_eq!(v.value(), 7);
                    assert!(Arc::ptr_eq(&v.params, &expected.params));
                    out.set(0, 0, stale.one());
                };
                (&a * &b + &c).evaluate_into(&mut out);
                check(&mut out, if policy == other { &p } else { &first });
                (&c + &a * &b).evaluate_into(&mut out);
                check(&mut out, &first);
            }
        },
        equal_policy_products_keep_values_and_admission,
        {
            use crate::field::expr::Evaluate;
            use crate::field::matrix::FieldMatrix;
            use crate::field::resources::take_table_observations;
            use crate::field::FiniteField;
            use ResourcePolicy::{Ordinary, Prepare, Prohibit};
            type M = FieldMatrix<Gf2mElement>;

            let routes = crate::reference::Routes::AUTOMATIC.with_sliced_product(
                crate::reference::SlicedProduct::FromOrder(std::num::NonZeroUsize::MIN),
            );
            const N: usize = 3;

            for (degree, modulus) in [
                (8, crate::gf2m::POLY_11D),
                (16, crate::gf2m::POLY_DVB_T2_16),
            ] {
                for policy in [Ordinary, Prepare, Prohibit] {
                    let fields =
                        [(); 5].map(|()| Gf2mField::new(degree, modulus).with_resources(policy));
                    // Neighbouring entries of one matrix carry different handles.
                    let matrix = |from: usize| {
                        let entry =
                            |i: usize| fields[from + i % 2].element((7 * i + from + 2) as u64);
                        M::from_row_major(N, N, (0..N * N).map(entry).collect())
                    };
                    let (a, b, alpha) = (matrix(0), matrix(2), fields[4].element(29));
                    // The first request in the process builds the shared record.
                    alpha.prepare_resources();
                    let check = |out: &M, expected: &M, operands: &[Gf2mField]| {
                        assert_eq!(out, expected);
                        for (v, e) in out.as_data_slice().iter().zip(expected.as_data_slice()) {
                            assert!(operands.iter().any(|f| Arc::ptr_eq(&v.params, &f.params)));
                            let admitted = [v, e].map(|x| {
                                take_table_observations();
                                x.prepare_resources();
                                assert!((x * x).inv().is_some());
                                (x.resource_policy(), take_table_observations())
                            });
                            assert_eq!(admitted[0], admitted[1]);
                        }
                    };
                    let same_handles = |x: &M, y: &M| {
                        let mut pairs = x.as_data_slice().iter().zip(y.as_data_slice());
                        pairs.all(|(x, y)| Arc::ptr_eq(&x.params, &y.params))
                    };

                    let scale = || {
                        let mut out = b.clone();
                        take_table_observations();
                        (&a * alpha.clone()).evaluate_into(&mut out);
                        (out, take_table_observations())
                    };
                    take_table_observations();
                    let expected = M::from_row_major(
                        N,
                        N,
                        a.as_data_slice().iter().map(|x| x * &alpha).collect(),
                    );
                    let reads = take_table_observations();
                    let (out, counts) = scale();
                    assert_eq!(counts, reads);
                    let operands = [&fields[..2], &fields[4..]].concat();
                    check(&out, &expected, &operands);
                    assert!(same_handles(&out, &scale().0));

                    let entry = |i: usize| {
                        let term = |t| a.get(i / N, t) * b.get(t, i % N);
                        term(0) + term(1) + term(2)
                    };
                    let expected = M::from_row_major(N, N, (0..N * N).map(entry).collect());
                    assert_eq!(
                        Gf2mElement::try_simd_gemm_row_major(
                            routes,
                            a.as_data_slice(),
                            b.as_data_slice(),
                            N,
                            N,
                            N,
                            &mut a.as_data_slice().to_vec(),
                            None
                        ),
                        degree == 16
                    );
                    let product = || {
                        take_table_observations();
                        let out = routes.on(&a) * &b;
                        let counts = take_table_observations();
                        if degree == 16 || policy == Prohibit {
                            assert_eq!(counts, Default::default());
                        }
                        out
                    };
                    let out = product();
                    check(&out, &expected, &fields[..4]);
                    #[cfg(feature = "parallel")]
                    for workers in [1, 4] {
                        use crate::compute::field::run_in_dedicated_parallel_pool;
                        let other =
                            run_in_dedicated_parallel_pool(NonZeroUsize::new(workers), product);
                        assert_eq!(other, out);
                        assert!(same_handles(&other, &out));
                    }
                    assert!(same_handles(&product(), &out));
                }
            }
        }
    );

    #[test]
    fn forced_execution_preserves_the_resource_winner() {
        use crate::field::matrix::{gemm, FieldMatrix};
        use crate::field::resources::take_table_observations;
        use crate::field::vec::{max_effective_dot_chunk_len, reset_max_effective_dot_chunk_len};
        use crate::field::{batch_inverse, FieldVec, FiniteField};
        use ResourcePolicy::{Ordinary, Prepare, Prohibit};

        let prepared = Gf2mField::gf256().with_resources(Prepare);
        prepared.one().prepare_resources();
        let scalar = prepared.with_scalar_dispatch(true);
        for policy in [Ordinary, Prohibit] {
            let other = Gf2mField::gf256()
                .with_resources(policy)
                .with_scalar_dispatch(true);
            for (left, right) in [(&other, &scalar), (&scalar, &other)] {
                let winner = &other;
                let x = left.element(2);
                let y = right.element(3);
                let check = |v: &Gf2mElement| assert!(Arc::ptr_eq(&v.params, &winner.params));
                let a = FieldVec::from(vec![x.clone(); 64]);
                let b = FieldVec::from(vec![y.clone(); 64]);
                reset_max_effective_dot_chunk_len();
                take_table_observations();
                check(&a.simd_dot(&b));
                assert_eq!(max_effective_dot_chunk_len(), 0);
                check(&(&x * &y));
                check(&(&x / &y));
                for inv in batch_inverse(&[x.clone(), x.clone(), y.clone()]).unwrap() {
                    check(&inv);
                }
                let a = FieldMatrix::new(8, 8, x.clone());
                let b = FieldMatrix::new(8, 8, y.clone());
                for cell in gemm(&a, &b).as_data_slice() {
                    check(cell);
                }
                let mut a = a;
                a.set(7, 7, y);
                for cell in a.rref().0.as_data_slice() {
                    check(cell);
                }
                assert_eq!(take_table_observations(), Default::default());
            }
        }
    }

    #[test]
    #[should_panic(expected = "division by zero")]
    fn dividing_by_prepared_zero_panics() {
        let dividend = Gf2mField::gf256().one();
        let zero = Gf2mField::gf256()
            .with_resources(ResourcePolicy::Prepare)
            .zero();
        let _ = &dividend / &zero;
    }

    #[test]
    #[should_panic(expected = "different fields")]
    fn dividing_by_foreign_prepared_zero_reports_context_mismatch_first() {
        let dividend = Gf2mField::gf256().one();
        let zero = Gf2mField::new(8, crate::gf2m::POLY_11B)
            .with_resources(ResourcePolicy::Prepare)
            .zero();
        let _ = &dividend / &zero;
    }

    #[test]
    fn debug_omits_lookup_tables_and_reports_field_definition() {
        const DEBUG_LIMIT: usize = 128;
        let field = Gf2mField::gf256().with_resources(ResourcePolicy::Prepare);
        let debug = format!("{field:?}");

        assert!(debug.len() <= DEBUG_LIMIT, "{debug}");
        assert!(debug.contains("m: 8"), "{debug}");
        assert!(
            debug.contains(&format!("modulus: {:?}", crate::gf2m::POLY_11D)),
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
        let (left, right) = (
            Gf2mField::new(8, crate::gf2m::POLY_11D),
            Gf2mField::new(8, crate::gf2m::POLY_11D),
        );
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
        assert_eq!(field.extension_degree(), 4);
        assert_eq!(field.order(), Ok(16));
        assert_eq!(field.modulus_tail(), 0b0011);
    }

    #[test]
    fn test_gf256_preset() {
        let field = Gf2mField::gf256();
        assert_eq!(field.extension_degree(), 8);
        assert_eq!(field.order(), Ok(256));
        assert_eq!(
            Some(field.modulus_tail()),
            crate::primitive_polys::PrimitivePolynomialDatabase::standard(8)
                .map(|poly| poly ^ (1 << 8))
        );
    }

    #[test]
    fn test_gf65536_preset() {
        let field = Gf2mField::gf65536();
        assert_eq!(field.extension_degree(), 16);
        assert_eq!(field.order(), Ok(65536));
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
        let inv = one.inv().expect("one should have inverse");
        assert_eq!(inv, one);
    }

    #[test]
    fn test_inverse_exists_for_nonzero() {
        let field = Gf2mField::new(4, 0b10011);
        for i in 1..16 {
            let elem = field.element(i);
            let inv = elem.inv().expect("non-zero element should have inverse");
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
        assert!(zero.inv().is_none(), "zero should not have inverse");
    }

    #[test]
    fn test_inverse_of_inverse() {
        let field = Gf2mField::new(4, 0b10011);
        let a = field.element(0b0101);
        let inv_a = a.inv().expect("should have inverse");
        let inv_inv_a = inv_a.inv().expect("inverse should have inverse");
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
        let field = Gf2mField::new(4, 0b10011).with_resources(ResourcePolicy::Prepare);
        assert!(field.log_table().is_some(), "GF(2^4) should have tables");
    }

    #[test]
    fn test_table_generation_gf256() {
        let field = Gf2mField::gf256().with_resources(ResourcePolicy::Prepare);
        assert!(field.log_table().is_some(), "GF(2^8) should have tables");
    }

    #[test]
    fn test_tables_not_generated_for_large_field() {
        let field = Gf2mField::new(17, 0b100000000000001001);
        assert!(
            field.log_table().is_none(),
            "GF(2^17) should not have tables by default"
        );
    }

    #[test]
    fn test_table_multiply_matches_schoolbook_gf16() {
        let field_with_tables = Gf2mField::new(4, 0b10011).with_resources(ResourcePolicy::Prepare);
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
        let field = Gf2mField::new(4, 0b10011).with_resources(ResourcePolicy::Prepare);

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
        let field = Gf2mField::new(4, 0b10011).with_resources(ResourcePolicy::Prepare);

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
        let field = Gf2mField::new(8, crate::gf2m::POLY_11D);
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
                    .unwrap()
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

        let gcd = p1.gcd(&p2);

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

        let gcd = p1.gcd(&p2);

        assert_eq!(gcd.degree(), Some(1));
        assert!(gcd.coeff(1).is_one());
    }

    #[test]
    fn test_gcd_identical() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::new(vec![field.element(1), field.element(2), field.element(3)]);

        let gcd = poly.gcd(&poly);

        assert_eq!(gcd.degree(), poly.degree());
        assert!(gcd.coeff(gcd.degree().unwrap()).is_one());
    }

    #[test]
    fn test_gcd_with_zero() {
        let field = Gf2mField::new(4, 0b10011);
        let poly = Gf2mPoly_::new(vec![field.element(1), field.element(2)]);
        let zero = Gf2mPoly_::zero(&field);

        let gcd = poly.gcd(&zero);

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
        let field = Gf2mField::new(8, crate::gf2m::POLY_11D);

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
        let field = Gf2mField::new(8, crate::gf2m::POLY_11D);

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
        let field = Gf2mField::gf256().with_resources(ResourcePolicy::Prepare);
        let alpha = field.primitive_element().unwrap();

        let poly = Gf2mPoly_::from_roots(std::slice::from_ref(&alpha));

        assert_eq!(poly.degree(), Some(1));

        assert!(poly.eval(&alpha).is_zero());
    }

    #[test]
    fn test_from_roots_two() {
        let field = Gf2mField::gf256().with_resources(ResourcePolicy::Prepare);
        let alpha = field.primitive_element().unwrap();
        let alpha2 = &alpha * &alpha;

        let poly = Gf2mPoly_::from_roots(&[alpha.clone(), alpha2.clone()]);

        assert_eq!(poly.degree(), Some(2));

        assert!(poly.eval(&alpha).is_zero());
        assert!(poly.eval(&alpha2).is_zero());
    }

    #[test]
    fn test_from_roots_bch() {
        let field = Gf2mField::gf256().with_resources(ResourcePolicy::Prepare);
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
        let field = Gf2mField::gf256().with_resources(ResourcePolicy::Prepare);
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
        let field = Gf2mField::gf256().with_resources(ResourcePolicy::Prepare);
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
    fn order_is_exact_below_degree_128_and_unsupported_at_it() {
        assert_eq!(Gf2mField_::<u8>::new(7, 0x83).order(), Ok(128));
        assert_eq!(
            Gf2mField_::<u64>::new(63, (1 << 63) | 3).order(),
            Ok(1 << 63)
        );
        for (degree, tail) in [(63, 3), (64, 0x1b), (127, 3)] {
            let field = Gf2mField_::<u128>::from_modulus_tail(degree, tail);
            assert_eq!(field.order(), Ok(1 << degree), "degree {degree}");
        }
        assert_eq!(
            Gf2mField_::<u128>::from_modulus_tail(128, 0x87).order(),
            Err(FieldError::UnsupportedSize {
                degree: 128,
                characteristic: 2,
            })
        );
    }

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
    const POLY8: u64 = crate::gf2m::POLY_11D;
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
