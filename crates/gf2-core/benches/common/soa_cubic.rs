use gf2_core::gfp::Fp;
use gf2_core::gfpn::{CubicExt, ExtConfig};

pub(crate) const CUBIC_PRIME: u64 = 65539;

pub(crate) struct CubicCfg;
impl ExtConfig for CubicCfg {
    type BaseField = Fp<CUBIC_PRIME>;
    const NON_RESIDUE: Self::BaseField = Fp::new(3);
}
pub(crate) type Fq3 = CubicExt<CubicCfg>;

pub(crate) fn make_fq3_inputs(n: usize, seed: u64) -> Vec<Fq3> {
    (0..n)
        .map(|i| {
            let i = i as u64;
            Fq3::new(
                Fp::new(i.wrapping_mul(2_654_435_761).wrapping_add(seed)),
                Fp::new(i.wrapping_mul(40_503).wrapping_add(seed * 7)),
                Fp::new(i.wrapping_mul(1_103_515_245).wrapping_add(seed * 13)),
            )
        })
        .collect()
}
