use super::{
    remainder, Gf2mWideConfig, GroupedPlan, HostCaches, Leaf, LeafBuffers, Routes,
    SkinnyOutputGemm, ONES,
};
use crate::matrix::BitMatrix;
use std::marker::PhantomData;

// In finite-residue order: x, x+1, then irreducibles of doubling degree.
// Each added factor doubles the number of known coefficients.
const BINARY_BITS: usize = 2;
const QUAD_END: usize = BINARY_BITS + Leaf::<2>::M;
const QUART_END: usize = QUAD_END + Leaf::<4>::M;

pub(super) struct CrtProduct<Cfg> {
    routes: Routes,
    quadratic: GroupedPlan,
    quartic: Option<GroupedPlan>,
    field: PhantomData<Cfg>,
}

impl<Cfg: Gf2mWideConfig<1>> CrtProduct<Cfg> {
    // Infinity supplies the leading bit of the unreduced product.
    const FINITE_BITS: usize = 2 * (Cfg::M - 1);

    pub(super) fn new(
        routes: Routes,
        n: usize,
        options: SkinnyOutputGemm,
        caches: HostCaches,
    ) -> Option<Self> {
        let quartic = match Self::FINITE_BITS {
            QUAD_END => None,
            QUART_END => Some(Leaf::<4>::plan(routes, n, options, caches)?),
            _ => return None,
        };
        Some(Self {
            routes,
            quadratic: Leaf::<2>::plan(routes, n, options, caches)?,
            quartic,
            field: PhantomData,
        })
    }

    // Invert the CRT map on unit residue bits and reduce their preimages
    // modulo the caller's polynomial. The last slot always denotes infinity.
    const WEIGHTS: [u8; QUART_END + 1] = {
        let top = Self::FINITE_BITS;
        let modulus = (1 << Cfg::M) | Cfg::MODULUS[0] as u16;
        let mut weights = [0; QUART_END + 1];
        if top == QUAD_END || top == QUART_END {
            let mut raw = 1u16;
            while raw < (2 << top) {
                let mut code = (raw & 1)
                    | (((raw.count_ones() as u16) & 1) << 1)
                    | ((remainder(raw, Leaf::<2>::POLY) as u16) << BINARY_BITS)
                    | ((raw >> top) << QUART_END);
                if top == QUART_END {
                    code |= (remainder(raw, Leaf::<4>::POLY) as u16) << QUAD_END;
                }
                if code.is_power_of_two() {
                    weights[code.trailing_zeros() as usize] = remainder(raw, modulus);
                }
                raw += 1;
            }
        }
        weights
    };

    const BINARY: [[u64; 256]; 3] = [
        expansion(Self::WEIGHTS[0]),
        expansion(Self::WEIGHTS[1]),
        expansion(Self::WEIGHTS[QUART_END]),
    ];

    #[inline]
    fn pack_word(bytes: &[u8; 64]) -> [u64; 3] {
        let gather = |v: u64| ((v & ONES).wrapping_mul(0x0102_0408_1020_4080) >> 56) as u8;
        let mut bits = [[0; 8]; 3];
        for (i, &octet) in bytes.as_chunks::<8>().0.iter().enumerate() {
            let x = u64::from_le_bytes(octet);
            let p = x ^ (x >> 4);
            let p = p ^ (p >> 2);
            bits[0][i] = gather(x);
            bits[1][i] = gather(p ^ (p >> 1));
            bits[2][i] = gather(x >> (Cfg::M - 1));
        }
        bits.map(u64::from_le_bytes)
    }

    fn split_binary(src: &[u8], n: usize) -> [BitMatrix; 3] {
        let mut planes = std::array::from_fn(|_| BitMatrix::zeros(n, n));
        for (r, row) in src.chunks_exact(n).enumerate() {
            let [zero, one, inf] = planes.each_mut().map(|m| m.row_words_mut(r));
            let (full, tail) = row.as_chunks::<64>();
            for (w, chunk) in full.iter().enumerate() {
                [zero[w], one[w], inf[w]] = Self::pack_word(chunk);
            }
            if !tail.is_empty() {
                let mut padded = [0; 64];
                padded[..tail.len()].copy_from_slice(tail);
                let w = full.len();
                [zero[w], one[w], inf[w]] = Self::pack_word(&padded);
            }
        }
        planes
    }

    #[inline]
    fn expand_word(packed: [u64; 3], out: &mut [u8; 64]) {
        let [z, o, h] = packed.map(u64::to_le_bytes);
        for (i, dst) in out.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            *dst = (Self::BINARY[0][z[i] as usize]
                ^ Self::BINARY[1][o[i] as usize]
                ^ Self::BINARY[2][h[i] as usize])
                .to_le_bytes();
        }
    }

    const fn projection<const D: usize>() -> [u8; 8] {
        let mut basis = [0; 8];
        let mut i = 0;
        while i < Cfg::M {
            basis[i] = remainder(1 << i, Leaf::<D>::POLY);
            i += 1;
        }
        basis
    }

    pub(super) fn product(
        &self,
        a: &[u8],
        b: &[u8],
        out: &mut [u8],
        n: usize,
        buffers: &mut LeafBuffers<'_>,
    ) {
        let left = Self::split_binary(a, n);
        let right = Self::split_binary(b, n);
        // Parallel base batches run this product on their own workers.
        let routes = self.routes;
        let binary: [_; 3] =
            std::array::from_fn(|i| crate::alg::m4rm::multiply_serial(routes, &left[i], &right[i]));
        for (r, row) in out.chunks_exact_mut(n).enumerate() {
            let planes = binary.each_ref().map(|m| m.row_words(r));
            let (full, tail) = row.as_chunks_mut::<64>();
            for (w, chunk) in full.iter_mut().enumerate() {
                Self::expand_word(planes.map(|p| p[w]), chunk);
            }
            if !tail.is_empty() {
                let mut padded = [0; 64];
                Self::expand_word(planes.map(|p| p[full.len()]), &mut padded);
                tail.copy_from_slice(&padded[..tail.len()]);
            }
        }
        buffers.add::<2>(
            &self.quadratic,
            n,
            [a, b],
            out,
            &const { Self::projection::<2>() },
            Self::WEIGHTS[BINARY_BITS..QUAD_END].try_into().unwrap(),
        );
        if let Some(plan) = &self.quartic {
            buffers.add::<4>(
                plan,
                n,
                [a, b],
                out,
                &const { Self::projection::<4>() },
                Self::WEIGHTS[QUAD_END..QUART_END].try_into().unwrap(),
            );
        }
    }
}

const fn expansion(weight: u8) -> [u64; 256] {
    let mut table = [0; 256];
    let mut i = 1;
    while i < 256 {
        table[i] = (table[i >> 1] << 8) | ((i as u64 & 1) * weight as u64);
        i += 1;
    }
    table
}
