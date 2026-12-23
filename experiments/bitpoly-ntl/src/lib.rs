//! Inputs of the binary polynomial comparison against NTL (@/issue/17981ce0,
//! @/issue/9a8426f9). `benchmarks/run.sh` runs the comparison and times gf2
//! through this package's binary, one call per process. A bench of gf2-core
//! would take `test-support` from that crate's dev-dependencies into the call.

use gf2_core::rng::splitmix64;
use gf2_core::BitPoly;

/// Returns the monic polynomial of degree `degree` whose lower coefficients are
/// the SplitMix64 stream of `seed`, the input `ntl_bitpoly_bench` builds too.
pub fn polynomial(degree: usize, mut seed: u64) -> BitPoly {
    let mut words: Vec<_> = (0..=degree / 64).map(|_| splitmix64(&mut seed)).collect();
    let lead = 1u64 << (degree % 64);
    let last = words.last_mut().unwrap();
    *last = (*last & (lead - 1)) | lead;
    BitPoly::from_words(words)
}
