pub(crate) struct Gf2m16Config;
impl Gf2mWideConfig<1> for Gf2m16Config {
    const M: usize = 16;
    const MODULUS: [u64; 1] = [0x100b];
}
pub(crate) type Gf2m16 = Gf2mWide<1, Gf2m16Config>;

pub(crate) struct Gf2m32Config;
impl Gf2mWideConfig<1> for Gf2m32Config {
    const M: usize = 32;
    const MODULUS: [u64; 1] = [0x8299];
}
pub(crate) type Gf2m32 = Gf2mWide<1, Gf2m32Config>;
