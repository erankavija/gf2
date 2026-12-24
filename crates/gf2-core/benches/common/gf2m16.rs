//! The GF(2^16) field of the field-matrix benches, for files that include it
//! through `#[path = "common/gf2m16.rs"] mod gf2m16;`.

use gf2_core::gf2m::Gf2mWideConfig;

/// `x^16 + x^5 + x^3 + x^2 + 1`; the leading bit is implicit.
pub struct Gf2m16Cfg;

impl Gf2mWideConfig<1> for Gf2m16Cfg {
    const M: usize = 16;
    const MODULUS: [u64; 1] = [0x002D];
    const NAME: &'static str = "bench-gf2m16-0x2d";
}
