//! Configuration trait for multi-word GF(2^m) extensions: a zero-sized
//! [`Gf2mWideConfig`] marker gives [`crate::gf2m::Gf2mWide`] its extension
//! degree and irreducible polynomial. `MODULUS` leaves the leading
//! coefficient at bit `M` implicit, whereas [`crate::gf2m::Gf2mField_::new`]
//! takes it explicit at bit `m`; the field identity of a `Gf2mWide` appends
//! it, so both carriers name the same monic modulus.

/// Zero-sized configuration specifying an irreducible polynomial for
/// GF(2^M), packed into `N` little-endian `u64` words.
///
/// # Irreducibility contract
///
/// Implementors **must** guarantee that `MODULUS` (together with the implicit
/// high bit at position `M`) is irreducible over GF(2). Violating this
/// breaks correctness of every multiplicative operation built on top of the
/// config — addition still works because it is word-wise XOR and is
/// polynomial independent.
///
/// # Examples
///
/// A configuration for GF(2^256) with modulus `x^256 + x^10 + x^5 + x^2 + 1`,
/// used to multiply two elements:
///
/// ```
/// use gf2_core::gf2m::{Gf2mWide, Gf2mWideConfig};
///
/// struct Gf2m256Config;
///
/// impl Gf2mWideConfig<4> for Gf2m256Config {
///     const M: usize = 256;
///     const MODULUS: [u64; 4] = [0x425, 0, 0, 0];
/// }
///
/// let x = Gf2mWide::<4, Gf2m256Config>::new([2, 0, 0, 0]);
/// let y = Gf2mWide::<4, Gf2m256Config>::new([0, 0, 0, 1 << 63]);
/// // x * x^255 = x^256 = x^10 + x^5 + x^2 + 1
/// assert_eq!(x * y, Gf2mWide::new([0x425, 0, 0, 0]));
/// ```
pub trait Gf2mWideConfig<const N: usize>: 'static {
    /// Extension degree: the field has `2^M` elements.
    ///
    /// Must satisfy `64 * (N - 1) < M <= 64 * N`. Implementations are
    /// encouraged to enforce this with a `const _: () = assert!(...);` line.
    const M: usize;

    /// Low-order `M` bits of the irreducible polynomial, little-endian across
    /// `N` `u64` words.
    ///
    /// The leading coefficient at bit `M` is **implicit** and always equal
    /// to one. For example, the polynomial `x^256 + x^10 + x^5 + x^2 + 1`
    /// is stored as `[0x425, 0, 0, 0]`.
    const MODULUS: [u64; N];

    /// Human-readable name of the field.
    const NAME: &'static str = "Gf2mWide";

    /// Whether [`crate::gf2m::Gf2mWide`] may precompute indexed byte-field
    /// products and inverses. [`WithoutTables`] disables this for a configuration.
    const ALLOW_TABLES: bool = true;

    /// Makes every accelerated hook decline and every product take the
    /// portable path for elements over this configuration; see
    /// [`ScalarDispatch`].
    #[cfg(any(test, feature = "test-support"))]
    const SCALAR_DISPATCH: bool = false;
}

/// Applies a table-free policy to [`crate::gf2m::Gf2mWide`] over `Cfg`.
///
/// At degrees 2 through 8 this excludes shared and operation-local product
/// and inverse tables, even when already prepared. Generic algorithms retain
/// this policy through the element type. Other degrees, ordinary scratch,
/// compile-time constants and binary-plane algorithms are unaffected.
///
/// Explicit conversions adopt the destination carrier's policy. In particular,
/// [`crate::gf2m::Gf2mByte`] still uses its own tables with this configuration.
pub struct WithoutTables<Cfg>(std::marker::PhantomData<fn() -> Cfg>);

impl<const N: usize, Cfg: Gf2mWideConfig<N>> Gf2mWideConfig<N> for WithoutTables<Cfg> {
    const M: usize = Cfg::M;
    const MODULUS: [u64; N] = Cfg::MODULUS;
    const NAME: &'static str = Cfg::NAME;
    const ALLOW_TABLES: bool = false;
    #[cfg(any(test, feature = "test-support"))]
    const SCALAR_DISPATCH: bool = Cfg::SCALAR_DISPATCH;
}

/// `Cfg` with [`Gf2mWideConfig::SCALAR_DISPATCH`] set: a
/// [`crate::gf2m::Gf2mWide`] or [`crate::gf2m::Gf2mByte`] over it runs no SIMD,
/// vector or carry-less-instruction kernel, so every accelerated hook declines
/// and every product takes the portable path. The field and its values are
/// `Cfg`'s; each call reads the choice from its operand type, so concurrent
/// calls over `Cfg` keep the dispatched lanes.
#[cfg(any(test, feature = "test-support"))]
pub struct ScalarDispatch<Cfg>(std::marker::PhantomData<Cfg>);

#[cfg(any(test, feature = "test-support"))]
impl<const N: usize, Cfg: Gf2mWideConfig<N>> Gf2mWideConfig<N> for ScalarDispatch<Cfg> {
    const M: usize = Cfg::M;
    const MODULUS: [u64; N] = Cfg::MODULUS;
    const NAME: &'static str = Cfg::NAME;
    const ALLOW_TABLES: bool = Cfg::ALLOW_TABLES;
    const SCALAR_DISPATCH: bool = true;
}

/// [`Gf2mWideConfig::SCALAR_DISPATCH`]: whether calls over `Cfg` run no
/// accelerated kernel; `false` outside test builds.
#[cfg_attr(
    not(any(test, feature = "test-support")),
    allow(clippy::extra_unused_type_parameters)
)]
pub(crate) const fn scalar_dispatch<const N: usize, Cfg: Gf2mWideConfig<N>>() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    {
        Cfg::SCALAR_DISPATCH
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        false
    }
}
