//! The binary fields `gf2-core` names. Each modulus has one definition here,
//! read by every compile-time config of this crate, named
//! [`super::Gf2mField`] constructor and
//! [`crate::primitive_polys::PrimitivePolynomialDatabase`] entry of that
//! modulus.

use super::Gf2mWideConfig;

/// `x^8 + x^4 + x^3 + x^2 + 1`, the GF(2^8) modulus of RaptorQ (RFC 6330).
pub(crate) const POLY_11D: u64 = 0x11D;

/// `x^8 + x^4 + x^3 + x + 1`, the AES modulus (`@/citation/Nist2001`
/// Section 4.2).
pub(crate) const POLY_11B: u64 = 0x11B;

/// `x^16 + x^5 + x^3 + x^2 + 1`, the GF(2^16) of the DVB-T2 BCH code for the
/// normal FEC frame (`@/citation/Etsi2015`).
pub(crate) const POLY_DVB_T2_16: u64 = 0x1_002D;

/// The low eight bits of a degree-8 modulus, as `Gf2mWideConfig::MODULUS`
/// stores it.
const fn degree_8_tail(modulus: u64) -> [u64; 1] {
    assert!(
        modulus >> 8 == 1,
        "a degree-8 modulus has its leading bit at 8"
    );
    [modulus & 0xFF]
}

/// GF(2^8) under `x^8 + x^4 + x^3 + x^2 + 1` (0x11D), the field of
/// [`Gf2mField::gf256`](super::Gf2mField::gf256) and of RaptorQ (RFC 6330).
///
/// [`Gf256<Poly11d>`](super::Gf256) is the one-byte element.
#[doc(alias = "0x11D")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Poly11d;

impl Gf2mWideConfig<1> for Poly11d {
    const M: usize = 8;
    const MODULUS: [u64; 1] = degree_8_tail(POLY_11D);
    const NAME: &'static str = "Poly11d";
}

/// GF(2^8) under `x^8 + x^4 + x^3 + x + 1` (0x11B), the AES field
/// (`@/citation/Nist2001` Section 4.2).
///
/// [`Gf256<Poly11b>`](super::Gf256) is the one-byte element.
#[doc(alias = "AES")]
#[doc(alias = "Rijndael")]
#[doc(alias = "0x11B")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Poly11b;

impl Gf2mWideConfig<1> for Poly11b {
    const M: usize = 8;
    const MODULUS: [u64; 1] = degree_8_tail(POLY_11B);
    const NAME: &'static str = "Poly11b";
}

/// The field of [`Gf2mField::gf65536`](super::Gf2mField::gf65536) as a
/// compile-time config.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
pub struct DvbT2Degree16;

#[cfg(any(test, feature = "test-support"))]
impl Gf2mWideConfig<1> for DvbT2Degree16 {
    const M: usize = 16;
    const MODULUS: [u64; 1] = [POLY_DVB_T2_16 ^ (1 << 16)];
}
