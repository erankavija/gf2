//! Field declarations shared by the quotient properties and field-law tests.

use super::ConstQuotientConfig;
use crate::gfp::Fp;
use crate::gfpn::{ExtConfig, QuadraticExt};

/// GF(3²) as GF(3)[u]/(u² + 1); the squares modulo 3 are {0, 1}, so −1 = 2 is
/// a non-residue.
pub(crate) struct Gf9Config;

impl ExtConfig for Gf9Config {
    type BaseField = Fp<3>;
    const NON_RESIDUE: Fp<3> = Fp::<3>::new(2);
}

pub(crate) type Gf9 = QuadraticExt<Gf9Config>;

// The shared field-law suite validates these declarations through the public
// `ConstQuotient::extension` API.

/// GF(2⁴) as GF(2)[x]/(x⁴ + x + 1), a non-binomial modulus: x⁴ − β is
/// reducible over GF(2) for both values of β, so no binomial tower presents
/// this field.
pub(crate) struct Gf16QuotientConfig;

impl ConstQuotientConfig<4> for Gf16QuotientConfig {
    type BaseField = Fp<2>;
    const MODULUS: [Fp<2>; 4] = [Fp::new(1), Fp::new(1), Fp::new(0), Fp::new(0)];
}

/// GF(5³) as GF(5)[x]/(x³ + x + 1); the polynomial has no root in GF(5), and a
/// cubic without roots is irreducible.
pub(crate) struct Gf125QuotientConfig;

impl ConstQuotientConfig<3> for Gf125QuotientConfig {
    type BaseField = Fp<5>;
    const MODULUS: [Fp<5>; 3] = [Fp::new(1), Fp::new(1), Fp::new(0)];
}

/// GF(3⁴) as GF(9)[y]/(y² − (1 + u)), the tower-base case: the declared
/// coefficients live in a non-prime base, and −(1 + u) = 2 + 2u over GF(3).
pub(crate) struct Gf81QuotientConfig;

impl ConstQuotientConfig<2> for Gf81QuotientConfig {
    type BaseField = Gf9;
    const MODULUS: [Gf9; 2] = [
        QuadraticExt::new(Fp::<3>::new(2), Fp::<3>::new(2)),
        QuadraticExt::new(Fp::<3>::new(0), Fp::<3>::new(0)),
    ];
}
