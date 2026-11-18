/// Test config for GF(2^256) using the pentanomial
/// `x^256 + x^10 + x^5 + x^2 + 1` (`@/citation/Seroussi1998`, Table 1 row
/// `m = 256`).
pub(super) struct Gf2m256TestConfig;

impl Gf2mWideConfig<4> for Gf2m256TestConfig {
    const M: usize = 256;
    const MODULUS: [u64; 4] = [0x425, 0, 0, 0];
    const NAME: &'static str = "Gf2m256TestConfig";
}

/// GF(2^571) B-571/K-571 binary-field polynomial (`@/citation/Nist2013`,
/// Appendix D): `x^571 + x^10 + x^5 + x^2 + 1`.
pub(super) struct Gf2m571TestConfig;

impl Gf2mWideConfig<9> for Gf2m571TestConfig {
    const M: usize = 571;
    // Low terms x^10 + x^5 + x^2 + 1; the x^571 term is implicit.
    const MODULUS: [u64; 9] = [0x425, 0, 0, 0, 0, 0, 0, 0, 0];
    const NAME: &'static str = "Gf2m571TestConfig";
}

/// Synthetic test config with `M = 250` to exercise the tail-masking
/// path (the top word must zero its high 6 bits).
struct Gf2m250TestConfig;

impl Gf2mWideConfig<4> for Gf2m250TestConfig {
    const M: usize = 250;
    // Not irreducible: this config only tests the tail-masking invariant, and
    // no multiplicative operation runs against it.
    const MODULUS: [u64; 4] = [0x1, 0, 0, 0];
}

/// `M = 63`: top (and only) word uses 63 of 64 bits — one high bit
/// must be masked.
struct Gf2m63TestConfig;

impl Gf2mWideConfig<1> for Gf2m63TestConfig {
    const M: usize = 63;
    const MODULUS: [u64; 1] = [0x1b]; // unused by the tests
}

/// `M = 64`: top (and only) word is fully used — `top_word_mask`
/// must be `u64::MAX`.
struct Gf2m64TestConfig;

impl Gf2mWideConfig<1> for Gf2m64TestConfig {
    const M: usize = 64;
    const MODULUS: [u64; 1] = [0x1b]; // unused by the tests
}

/// `M = 65`: storage spans two words — top word uses only 1 bit
/// (the other 63 must be masked). This is the smallest multi-word
/// config possible.
struct Gf2m65TestConfig;

impl Gf2mWideConfig<2> for Gf2m65TestConfig {
    const M: usize = 65;
    const MODULUS: [u64; 2] = [0x1b, 0]; // unused by the tests
}
