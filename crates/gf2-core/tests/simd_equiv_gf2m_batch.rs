//! Equivalence of the GF(2^m) batch element-wise multiply, `m ∈ {8, 16, 32}`,
//! with three independent references: bitwise polynomial multiplication and long division, per-element
//! `Gf2mField` multiplication, and log/exp tables for `m ∈ {8, 16}`; the batch
//! square is checked against it. The batch entry points answer on every host;
//! [`batch_entries`] names the kernel they dispatch to.

mod simd_equiv;

use gf2_core::gf2m::barrett::{clmul, naive_reduce};
use gf2_core::gf2m::batch::{batch_mul, batch_square};
use gf2_core::gf2m::{Gf2mField, Gf2mWideConfig, Poly11d};
use gf2_core::kernels::backend::contract::{assert_each, Implementation};
use simd_equiv::{assert_simd_matches_scalar, WORD_BOUNDARY_LENGTHS};

/// The kernel `batch_mul` and `batch_square` run for `m ∈ {8, 16, 32}`.
fn dispatched_kernel() -> &'static str {
    #[cfg(feature = "simd")]
    {
        gf2_kernels_simd::contract::require_detected(
            "avx2+vpclmulqdq+pclmulqdq+sse4.1",
            gf2_core::kernels::simd::maybe_gf2m_batch(),
        );
        "the GF(2^m) batch SIMD kernel"
    }
    #[cfg(not(feature = "simd"))]
    "the scalar loop"
}

struct Batch {
    mul: fn(&Gf2mField, &[u64], &[u64], &mut [u64]),
    square: fn(&Gf2mField, &[u64], &mut [u64]),
}

fn batch_entries() -> Vec<Implementation<Batch>> {
    vec![Implementation::new(
        format!("batch_mul and batch_square over {}", dispatched_kernel()),
        Batch {
            mul: batch_mul,
            square: batch_square,
        },
    )]
}

/// Log/exp-table GF(2^m) multiplication; valid for `m ≤ 16`.
struct LogExpOracle {
    log_table: Vec<u32>,
    exp_table: Vec<u32>,
}

impl LogExpOracle {
    fn new(m: u32, poly: u64) -> Self {
        let order = (1usize << m) - 1;
        let mut log_table = vec![0u32; 1 << m];
        let mut exp_table = vec![0u32; 2 * order];
        let mut val = 1u64;
        for i in 0..order {
            exp_table[i] = val as u32;
            exp_table[i + order] = val as u32;
            log_table[val as usize] = i as u32;
            val <<= 1;
            if val & (1u64 << m) != 0 {
                val ^= poly;
            }
            val &= (1u64 << m) - 1;
        }
        Self {
            log_table,
            exp_table,
        }
    }

    fn mul(&self, a: u64, b: u64) -> u64 {
        if a == 0 || b == 0 {
            return 0;
        }
        let la = self.log_table[a as usize] as usize;
        let lb = self.log_table[b as usize] as usize;
        self.exp_table[la + lb] as u64
    }
}

fn run_boundary_test(m: u32, poly: u64) {
    let field = Gf2mField::new(m as usize, poly);
    let mask = if m == 64 { u64::MAX } else { (1u64 << m) - 1 };
    let oracle = if m <= 16 {
        Some(LogExpOracle::new(m, poly))
    } else {
        None
    };

    assert_each(&batch_entries(), |batch| {
        for &bits in WORD_BOUNDARY_LENGTHS {
            let len = bits;
            let a: Vec<u64> = (0..len)
                .map(|i| (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) & mask)
                .collect();
            let b: Vec<u64> = (0..len)
                .map(|i| (i as u64).wrapping_mul(0x6C62_272E_07BB_0142) & mask)
                .collect();

            let mut got = vec![0u64; len];
            (batch.mul)(&field, &a, &b, &mut got);

            for i in 0..len {
                let bitwise = naive_reduce(clmul(a[i], b[i]), poly.into(), m);
                assert_eq!(
                    got[i], bitwise,
                    "bitwise oracle disagrees at m={m}, len={len}, i={i}"
                );
                if a[i] != 0 && b[i] != 0 {
                    let ea = field.element(a[i]);
                    let eb = field.element(b[i]);
                    let single = (&ea * &eb).value();
                    assert_eq!(
                        got[i], single,
                        "Gf2mField single-shot disagrees at m={m}, len={len}, i={i}"
                    );
                }
                if let Some(oracle) = oracle.as_ref() {
                    let log_exp = oracle.mul(a[i], b[i]);
                    assert_eq!(
                        got[i], log_exp,
                        "log/exp oracle disagrees at m={m}, len={len}, i={i}"
                    );
                }
            }
        }
    });
}

#[test]
fn boundary_lengths_gf2_8() {
    run_boundary_test(8, 0x100 | Poly11d::MODULUS[0]);
}

#[test]
fn boundary_lengths_gf2_16() {
    run_boundary_test(16, 0b1_0001_0000_0000_1011);
}

#[test]
fn boundary_lengths_gf2_32() {
    run_boundary_test(32, 0b1_0000_0000_0100_0000_0000_0000_0000_0111);
}

fn check_batch_products(m: u32, poly: u64) {
    let field = Gf2mField::new(m as usize, poly);
    let mask = (1u64 << m) - 1;
    assert_each(&batch_entries(), |batch| {
        assert_simd_matches_scalar(
            |pairs: &mut Vec<(u64, u64)>| {
                pairs
                    .iter()
                    .map(|&(a, b)| naive_reduce(clmul(a, b), poly.into(), m))
                    .collect::<Vec<_>>()
            },
            |pairs| {
                let (a, b): (Vec<_>, Vec<_>) = pairs.iter().copied().unzip();
                let mut product = vec![0; a.len()];
                let mut swapped = vec![0; a.len()];
                (batch.mul)(&field, &a, &b, &mut product);
                (batch.mul)(&field, &b, &a, &mut swapped);
                assert_eq!(swapped, product);
                assert!(product.iter().all(|&x| x <= mask));

                let mut squared = vec![0; a.len()];
                (batch.square)(&field, &a, &mut squared);
                for (&x, &square) in a.iter().zip(&squared) {
                    assert_eq!(square, naive_reduce(clmul(x, x), poly.into(), m));
                }
                product
            },
            proptest::collection::vec((0..=mask, 0..=mask), 0..=257),
        );
    });
}

#[test]
fn proptest_batch_products_gf2_8() {
    check_batch_products(8, 0x100 | Poly11d::MODULUS[0]);
}

#[test]
fn proptest_batch_products_gf2_16() {
    check_batch_products(16, 0b1_0001_0000_0000_1011);
}

#[test]
fn proptest_batch_products_gf2_32() {
    check_batch_products(32, 0b1_0000_0000_0100_0000_0000_0000_0000_0111);
}

#[test]
fn square_matches_mul_self_gf2_8() {
    let field = Gf2mField::gf256();
    let a: Vec<u64> = (0..=255u64).collect();
    assert_each(&batch_entries(), |batch| {
        let mut squared = vec![0u64; a.len()];
        let mut product = vec![0u64; a.len()];
        (batch.square)(&field, &a, &mut squared);
        (batch.mul)(&field, &a, &a, &mut product);
        assert_eq!(
            squared, product,
            "square(a) should equal mul(a, a) elementwise"
        );
    });
}

#[test]
fn square_matches_mul_self_gf2_16_word_boundary_lengths() {
    let field = Gf2mField::gf65536();
    let mask = 0xFFFFu64;
    assert_each(&batch_entries(), |batch| {
        for &len in WORD_BOUNDARY_LENGTHS {
            let a: Vec<u64> = (0..len)
                .map(|i| (i as u64).wrapping_mul(0x9E37_79B9) & mask)
                .collect();
            let mut squared = vec![0u64; len];
            let mut product = vec![0u64; len];
            (batch.square)(&field, &a, &mut squared);
            (batch.mul)(&field, &a, &a, &mut product);
            assert_eq!(squared, product, "square != mul-self at len={len}");
        }
    });
}
