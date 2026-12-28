use super::{
    remainder, Gf2mWideConfig, GroupedPlan, HostCaches, Leaf, LeafBuffers, Routes, SkinnyOutputGemm,
};
use std::marker::PhantomData;

type Subfield = Leaf<2>;
const ORDER: usize = 1 << Subfield::M;

pub(super) struct TowerProduct<Cfg> {
    leaf: GroupedPlan,
    field: PhantomData<Cfg>,
}

struct Maps {
    project: [[u8; 8]; ORDER + 1],
    reconstruct: [[u8; Subfield::M]; ORDER + 1],
}

impl<Cfg: Gf2mWideConfig<1>> TowerProduct<Cfg> {
    const RELATIVE: usize = Cfg::M / Subfield::M;
    const POINTS: usize = (2 * Self::RELATIVE).saturating_sub(1);

    pub(super) fn new(
        routes: Routes,
        subdegree: usize,
        n: usize,
        options: SkinnyOutputGemm,
        caches: HostCaches,
    ) -> Option<Self> {
        if subdegree != Subfield::M || Self::POINTS > ORDER + 1 {
            return None;
        }
        Some(Self {
            leaf: Subfield::plan(routes, n, options, caches)?,
            field: PhantomData,
        })
    }

    // t=x generates the caller's field over the subfield. A root w of
    // the quadratic modulus embeds its coefficients as 0, 1, w, w+1.
    const MAPS: Maps = {
        let mut maps = Maps {
            project: [[0; 8]; ORDER + 1],
            reconstruct: [[0; Subfield::M]; ORDER + 1],
        };
        if Cfg::M.is_multiple_of(Subfield::M) && Self::POINTS <= ORDER + 1 {
            let modulus = (1 << Cfg::M) | Cfg::MODULUS[0] as u16;
            let mut w = 2u8;
            while multiply(w, w, modulus) ^ w ^ 1 != 0 {
                w += 1;
            }
            let embed = [0, 1, w, w ^ 1];
            let mut count = Self::RELATIVE;
            loop {
                let mut poly = 1;
                while poly < 1 << (Subfield::M * count) {
                    let native = evaluate(poly, count, 2, modulus, embed);
                    let mut code =
                        (poly >> (Subfield::M * (count - 1))) << (Subfield::M * (Self::POINTS - 1));
                    let mut point = 0;
                    while point < Self::POINTS - 1 {
                        let value =
                            evaluate(poly, count, point as u8, Subfield::POLY, [0, 1, 2, 3]);
                        code |= (value as u16) << (Subfield::M * point);
                        point += 1;
                    }
                    if count == Self::RELATIVE && native.is_power_of_two() {
                        let mut p = 0;
                        while p < Self::POINTS {
                            maps.project[p][native.trailing_zeros() as usize] =
                                ((code >> (p * Subfield::M)) as u8) & (ORDER as u8 - 1);
                            p += 1;
                        }
                    }
                    if count == Self::POINTS && code.is_power_of_two() {
                        let bit = code.trailing_zeros() as usize;
                        maps.reconstruct[bit / Subfield::M][bit % Subfield::M] = native;
                    }
                    poly += 1;
                }
                if count == Self::POINTS {
                    break;
                }
                count = Self::POINTS;
            }
        }
        maps
    };

    fn add_point<const P: usize>(
        &self,
        buffers: &mut LeafBuffers<'_>,
        inputs: [&[u8]; 2],
        out: &mut [u8],
        n: usize,
    ) {
        buffers.add(
            &self.leaf,
            n,
            inputs,
            out,
            &Self::MAPS.project[P],
            &Self::MAPS.reconstruct[P],
        );
    }

    pub(super) fn product(
        &self,
        a: &[u8],
        b: &[u8],
        out: &mut [u8],
        n: usize,
        buffers: &mut LeafBuffers<'_>,
    ) {
        out.fill(0);
        // Specialize each linear map so zero images and constant shifts fold
        // out of the byte loops. The last selected point denotes infinity.
        let points = [
            Self::add_point::<0>,
            Self::add_point::<1>,
            Self::add_point::<2>,
            Self::add_point::<3>,
            Self::add_point::<4>,
        ];
        for point in &points[..Self::POINTS] {
            point(self, buffers, [a, b], out, n);
        }
    }
}

const fn multiply(a: u8, mut b: u8, modulus: u16) -> u8 {
    let mut term = a as u16;
    let mut raw = 0;
    while b != 0 {
        if b & 1 != 0 {
            raw ^= term;
        }
        term <<= 1;
        b >>= 1;
    }
    remainder(raw, modulus)
}

const fn evaluate(poly: u16, mut count: usize, point: u8, modulus: u16, embed: [u8; ORDER]) -> u8 {
    let mut value = 0;
    while count != 0 {
        count -= 1;
        let coefficient = (poly as usize >> (Subfield::M * count)) & (ORDER - 1);
        value = multiply(value, point, modulus) ^ embed[coefficient];
    }
    value
}
