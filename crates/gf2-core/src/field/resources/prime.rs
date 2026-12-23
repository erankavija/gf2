//! Prime tables shared by every `Fp` carrier of one prime, indexed by the prime.

#[cfg(test)]
use super::TableKind;
use super::TablePermit;
use crate::gfp::Fp;
use std::sync::OnceLock;

/// Conversion tables between Montgomery storage words and canonical bytes
/// for `3 ≤ P ≤ 251`, the `f32` pack table and pivot inverses.
#[cfg_attr(not(feature = "simd"), allow(dead_code))] // Scalar GEMM uses only the byte conversions.
pub(crate) struct SmallPrimeTables {
    /// Canonical byte of each storage word in `[0, P)`.
    pub(crate) from_mont: Box<[u8; 256]>,
    /// Storage word of each canonical value in `[0, P)`.
    pub(crate) to_mont: Vec<u64>,
    /// 16-bit Barrett constant `μ = ⌊2¹⁶ / P⌋` of the `fp_small`
    /// `sub_scaled` kernel.
    pub(crate) barrett_mu: u16,
    /// Canonical value of each storage word as `f32`, the pack table of the
    /// f32 Schur update. The zero at index `P` packs the negation as `P − raw`.
    pub(crate) from_mont_f32: Box<[f32; 256]>,
    /// Inverse of each canonical byte in `[1, P)`; index zero holds zero.
    pub(crate) inv_table: Vec<u8>,
}

// `x^(p − 2) mod p`, the inverse of a nonzero residue `x < p < 2^16`.
fn fermat_inverse(x: u64, p: u64) -> u64 {
    let (mut result, mut base, mut e) = (1, x, p - 2);
    while e > 0 {
        if e & 1 == 1 {
            result = result * base % p;
        }
        e >>= 1;
        base = base * base % p;
    }
    result
}

impl SmallPrimeTables {
    fn new<const P: u64>() -> Self {
        #[cfg(test)]
        TableKind::SmallPrime.record(|counts| counts.build += 1);
        let p = P as usize;
        let mut from_mont = Box::new([0u8; 256]);
        let mut to_mont = vec![0u64; p];
        let mut from_mont_f32 = Box::new([0.0f32; 256]);
        for (raw, slot) in from_mont[..p].iter_mut().enumerate() {
            let canonical = Fp::<P>::from_raw_storage(raw as u64).value();
            *slot = canonical as u8;
            from_mont_f32[raw] = canonical as f32;
            to_mont[canonical as usize] = Fp::<P>::new(canonical).raw_storage();
        }
        let mut inv_table = vec![0u8; p];
        for (v, slot) in inv_table.iter_mut().enumerate().skip(1) {
            *slot = fermat_inverse(v as u64, P) as u8;
        }
        Self {
            from_mont,
            to_mont,
            barrett_mu: gf2_kernels_simd::fp_small::barrett_mu_u16(P as u8),
            from_mont_f32,
            inv_table,
        }
    }
}

// One slot per prime: a static inside a generic function would be shared
// across all of its instantiations.
static SMALL_PRIME_TABLES: [OnceLock<SmallPrimeTables>; 256] = [const { OnceLock::new() }; 256];

#[cfg(feature = "simd")]
const MEDIUM_PRIME_SLOTS: usize = 1 << 16;

// Indexed by the prime, so a published table is one acquire load away and
// concurrent first requesters of one prime wait for its single construction.
#[cfg(feature = "simd")]
static MEDIUM_PRIME_INVERSES: [OnceLock<Box<[u16]>>; MEDIUM_PRIME_SLOTS] =
    [const { OnceLock::new() }; MEDIUM_PRIME_SLOTS];

impl TablePermit {
    /// The small-prime tables of `P` in `3..=251`, built on first request
    /// for the process with up to `P − 1` Fermat exponentiations.
    #[inline]
    pub(crate) fn small_prime<const P: u64>(&self) -> &'static SmallPrimeTables {
        debug_assert!((3..=251).contains(&P));
        let slot = &SMALL_PRIME_TABLES[P as usize];
        #[cfg(test)]
        TableKind::SmallPrime.record(|counts| {
            counts.published += 1;
            counts.slow += usize::from(slot.get().is_none());
        });
        #[cfg(test)]
        TableKind::SmallPrime.record_lock(slot.get().is_none());
        slot.get_or_init(SmallPrimeTables::new::<P>)
    }

    /// Canonical inverses of `[0, p)` for a prime `251 < p < 2^16`, index
    /// zero holding zero, built on first request for the process with
    /// `p − 1` Fermat exponentiations.
    ///
    /// # Panics
    ///
    /// Panics if `p` is not below `2^16`.
    #[cfg(feature = "simd")]
    #[inline]
    pub(crate) fn medium_prime_inverses(&self, p: u64) -> &'static [u16] {
        let slot = &MEDIUM_PRIME_INVERSES[p as usize];
        #[cfg(test)]
        TableKind::MediumInverse.record(|counts| {
            counts.published += 1;
            counts.slow += usize::from(slot.get().is_none());
        });
        #[cfg(test)]
        TableKind::MediumInverse.record_lock(slot.get().is_none());
        slot.get_or_init(|| {
            #[cfg(test)]
            TableKind::MediumInverse.record(|counts| counts.build += 1);
            (0..p)
                .map(|v| {
                    if v == 0 {
                        0
                    } else {
                        fermat_inverse(v, p) as u16
                    }
                })
                .collect()
        })
    }
}
