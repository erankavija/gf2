//! Large squares whose native table holds just one coefficient per index.

use super::{GroupedPlan, Packing};
use crate::compute::HostCaches;
use crate::field::panel_gemm::WorkspacePart;
use crate::field::resources::ResourceMarker;
use crate::gf2m::{Gf2mByte, Gf2mWideConfig};
use crate::reference::Routes;
use crate::tuning::SkinnyOutputGemm;

mod crt;
mod tower;

pub(super) fn try_product<Cfg: Gf2mWideConfig<1>, R: ResourceMarker>(
    routes: Routes,
    [a, b]: [&[Gf2mByte<Cfg, R>]; 2],
    out: &mut [Gf2mByte<Cfg, R>],
    n: usize,
    options: SkinnyOutputGemm,
    caches: HostCaches,
    scratch: Option<&mut WorkspacePart>,
) -> bool {
    let a = Gf2mByte::as_byte_slice(a);
    let b = Gf2mByte::as_byte_slice(b);
    let out = Gf2mByte::as_byte_slice_mut_unchecked(out);
    if let Some(subdegree) = (2..Cfg::M).find(|d| Cfg::M.is_multiple_of(*d)) {
        let Some(plan) = tower::TowerProduct::<Cfg>::new(routes, subdegree, n, options, caches)
        else {
            return false;
        };
        LeafBuffers::with::<Cfg, R>(scratch, a.len(), |buffers| {
            plan.product(a, b, out, n, buffers)
        });
        #[cfg(any(test, feature = "test-support"))]
        super::observation::LAST.set(Some(super::SmallDegreeGemmRoute::Tower));
    } else {
        let Some(plan) = crt::CrtProduct::<Cfg>::new(routes, n, options, caches) else {
            return false;
        };
        LeafBuffers::with::<Cfg, R>(scratch, a.len(), |buffers| {
            plan.product(a, b, out, n, buffers)
        });
        #[cfg(any(test, feature = "test-support"))]
        super::observation::LAST.set(Some(super::SmallDegreeGemmRoute::Crt));
    }
    true
}

const fn remainder(mut poly: u16, modulus: u16) -> u8 {
    while poly >= (1 << modulus.ilog2()) {
        poly ^= modulus << (poly.ilog2() - modulus.ilog2());
    }
    poly as u8
}

// The first monic irreducible of each leaf degree fixes its polynomial basis.
struct Leaf<const D: usize>;

impl<const D: usize> Leaf<D> {
    const POLY: u16 = {
        let mut candidate = (1 << D) + 1;
        loop {
            let mut divisor = 2;
            while divisor < 1 << (D / 2 + 1) && remainder(candidate, divisor) != 0 {
                divisor += 1;
            }
            if divisor == 1 << (D / 2 + 1) {
                break candidate;
            }
            candidate += 2;
        }
    };

    fn plan(
        routes: Routes,
        n: usize,
        options: SkinnyOutputGemm,
        caches: HostCaches,
    ) -> Option<GroupedPlan> {
        let packing = Packing::new(D, Self::MODULUS[0]);
        GroupedPlan::with_coefficients(routes, n, &packing, u8::BITS as usize / D, options, caches)
    }

    #[inline(never)]
    fn product(
        plan: &GroupedPlan,
        a: &[u8],
        b: &[u8],
        out: &mut [u8],
        n: usize,
        indices: &mut Vec<u8>,
    ) {
        type F<const D: usize> = Gf2mByte<Leaf<D>>;
        plan.product(
            super::TypeWitness::new(),
            F::from_byte_slice_unchecked(a),
            F::from_byte_slice_unchecked(b),
            F::<D>::from_byte_slice_mut_unchecked(out),
            n,
            indices,
        );
    }
}

impl<const D: usize> Gf2mWideConfig<1> for Leaf<D> {
    const M: usize = D;
    const MODULUS: [u64; 1] = [(Self::POLY ^ (1 << D)) as u64];
}

const ONES: u64 = 0x0101_0101_0101_0101;

// Each isolated bit scales to its basis image within its own byte lane.
#[inline(always)]
fn linear<const BITS: usize>(word: u64, basis: &[u8; BITS]) -> u64 {
    basis.iter().enumerate().fold(0, |acc, (i, &weight)| {
        acc ^ (((word >> i) & ONES) * u64::from(weight))
    })
}

#[inline(always)]
fn map_bytes<const ADD: bool, const BITS: usize>(src: &[u8], dst: &mut [u8], basis: &[u8; BITS]) {
    let (src, tail) = src.as_chunks::<8>();
    let (dst, rest) = dst.as_chunks_mut::<8>();
    for (&word, out) in src.iter().zip(dst) {
        let prior = if ADD { u64::from_le_bytes(*out) } else { 0 };
        *out = (prior ^ linear(u64::from_le_bytes(word), basis)).to_le_bytes();
    }
    for (&value, out) in tail.iter().zip(rest) {
        let prior = if ADD { *out } else { 0 };
        *out = prior ^ linear(u64::from(value), basis) as u8;
    }
}

struct LeafBuffers<'a> {
    left: &'a mut [u8],
    right: &'a mut [u8],
    product: &'a mut [u8],
    indices: &'a mut Vec<u8>,
}

impl LeafBuffers<'_> {
    fn with<Cfg: Gf2mWideConfig<1>, R: ResourceMarker>(
        scratch: Option<&mut WorkspacePart>,
        len: usize,
        run: impl FnOnce(&mut LeafBuffers<'_>),
    ) {
        let multiply = |buffers: &mut [Vec<u8>; 3], indices: &mut Vec<u8>| {
            for buffer in &mut *buffers {
                buffer.resize(len, 0);
            }
            let [left, right, product] = buffers;
            run(&mut LeafBuffers {
                left,
                right,
                product,
                indices,
            });
        };
        #[cfg(not(verify_lean))]
        super::super::elimination::with_scratch::<Gf2mByte<Cfg, R>, _, _>(
            scratch,
            super::TypeWitness::<Gf2mByte<Cfg, R>>::new(),
            |_, s| multiply(&mut s.bytes, &mut s.wide.coefficients),
        );
        #[cfg(verify_lean)]
        {
            let _ = scratch;
            multiply(&mut Default::default(), &mut Vec::new());
        }
    }

    #[inline(always)]
    fn add<const D: usize>(
        &mut self,
        plan: &GroupedPlan,
        n: usize,
        inputs: [&[u8]; 2],
        out: &mut [u8],
        projection: &[u8; 8],
        weights: &[u8; D],
    ) {
        map_bytes::<false, 8>(inputs[0], self.left, projection);
        map_bytes::<false, 8>(inputs[1], self.right, projection);
        Leaf::<D>::product(plan, self.left, self.right, self.product, n, self.indices);
        map_bytes::<true, D>(self.product, out, weights);
    }
}
