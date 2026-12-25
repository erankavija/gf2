//! Seed-reproducible 64-bit linear-congruential generator with the MMIX
//! constants of `@/citation/Knuth1997`, and the SplitMix64 step of
//! `@/citation/Vigna2015` for seed derivation, for simulation, test and
//! benchmark data. Neither is suitable for cryptographic use.

/// Advances `state` by one SplitMix64 step (`@/citation/Vigna2015`) and
/// returns the output word.
#[inline]
pub fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// LCG state.
#[derive(Debug)]
pub struct Lcg {
    state: u64,
}

impl Lcg {
    /// Starts the stream at state `seed`.
    #[inline]
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// Advances the state one step and returns the raw 64-bit output.
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self
            .state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.state
    }

    /// Advances the state and returns the top 32 bits of the new state.
    #[inline]
    pub fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    /// Returns a pseudo-uniform `f32` in the closed interval `[-1.0, 1.0]`.
    #[inline]
    pub fn next_unit_f32(&mut self) -> f32 {
        (self.next_u32() as f32 / u32::MAX as f32) * 2.0 - 1.0
    }

    /// Returns a pseudo-uniform `f64` in the closed interval `[-1.0, 1.0]`.
    #[inline]
    pub fn next_unit_f64(&mut self) -> f64 {
        (self.next_u32() as f64 / u32::MAX as f64) * 2.0 - 1.0
    }

    /// Returns `lo + t · (hi - lo)` for a pseudo-uniform `f32` `t` in `[0, 1]`.
    #[inline]
    pub fn next_positive_f32(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (self.next_u32() as f32 / u32::MAX as f32) * (hi - lo)
    }

    /// Returns `lo + t · (hi - lo)` for a pseudo-uniform `f64` `t` in `[0, 1]`.
    #[inline]
    pub fn next_positive_f64(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (self.next_u32() as f64 / u32::MAX as f64) * (hi - lo)
    }

    /// Returns a pseudo-uniform `usize` in `[0, n)`, scaled from the whole
    /// state because its low bits have short periods.
    ///
    /// # Panics
    ///
    /// Panics if `n == 0`.
    #[inline]
    pub fn next_bounded_usize(&mut self, n: usize) -> usize {
        assert!(n != 0, "the range must be nonempty");
        ((u128::from(self.next_u64()) * n as u128) >> 64) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lcg_derived_methods_stay_in_range() {
        let mut rng = Lcg::new(42);

        let _v = rng.next_u32();

        let uf32 = rng.next_unit_f32();
        assert!((-1.0_f32..=1.0_f32).contains(&uf32));

        let uf64 = rng.next_unit_f64();
        assert!((-1.0_f64..=1.0_f64).contains(&uf64));

        let pf32 = rng.next_positive_f32(0.1, 0.9);
        assert!((0.1_f32..=0.9_f32).contains(&pf32));

        let pf64 = rng.next_positive_f64(0.1, 0.9);
        assert!((0.1_f64..=0.9_f64).contains(&pf64));

        for n in [1, 7, usize::MAX] {
            assert!(rng.next_bounded_usize(n) < n);
        }
    }

    /// The least significant bit of the state alternates.
    #[test]
    fn bounded_draws_from_two_values_do_not_alternate() {
        let mut rng = Lcg::new(42);
        let draws: Vec<usize> = (0..64).map(|_| rng.next_bounded_usize(2)).collect();
        assert!(draws.windows(2).any(|pair| pair[0] == pair[1]));
        assert!(draws.contains(&0) && draws.contains(&1));
    }

    #[test]
    #[should_panic(expected = "the range must be nonempty")]
    fn an_empty_range_panics() {
        Lcg::new(0).next_bounded_usize(0);
    }
}
