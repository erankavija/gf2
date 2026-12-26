use super::{Gf2mWideConfig, POLY_DVB_T2_16};

/// The field of [`Gf2mField::gf65536`](super::Gf2mField::gf65536) as a
/// compile-time config.
#[derive(Debug)]
pub struct DvbT2Degree16;

impl Gf2mWideConfig<1> for DvbT2Degree16 {
    const M: usize = 16;
    const MODULUS: [u64; 1] = [POLY_DVB_T2_16 ^ (1 << 16)];
}
