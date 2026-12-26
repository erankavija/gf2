//! Scratch allocation bounds for binary-extension dense products.
//!
//! Every route the classical GEMM hook admits is bound by these tests, including
//! a byte route added later.

#![cfg(feature = "test-support")]

use gf2_core::field::FiniteField;
use gf2_core::gf2m::{
    gf256_gemm_strip, last_gf256_table_lane, Gf256TableLane, Gf2mElement, Gf2mField, Gf2mWide,
    Gf2mWideConfig, Poly11d,
};
use thread_allocations::{count, CountingAllocator};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// The named shape: a 40 × 24 left operand by a 24 × 72 right operand.
const SHAPE: (usize, usize, usize) = (40, 24, 72);

/// Bytes of scratch the accepted path is allowed: the packed left operand, the
/// restored right operand with the slack that aligns it to a vector strip, and
/// the byte accumulator. `SHAPE`'s 72 columns are no multiple of a vector
/// strip, so the restored rows carry no L2 padding.
fn expected_bytes() -> u64 {
    let (m, k, n) = SHAPE;
    (m * k + k * n + (gf256_gemm_strip() - 1) + m * n) as u64
}

/// Buffers of the named shape: left operand, transposed right operand and a
/// zeroed destination, as the whole-product hook receives them.
fn operands<F: FiniteField>(value: impl Fn(u64) -> F) -> (Vec<F>, Vec<F>, Vec<F>) {
    let (m, k, n) = SHAPE;
    let a: Vec<F> = (0..m * k)
        .map(|i| value((i as u64 * 7 + 1) & 0xff))
        .collect();
    let b_t: Vec<F> = (0..n * k)
        .map(|i| value((i as u64 * 11 + 3) & 0xff))
        .collect();
    let out: Vec<F> = (0..m * n).map(|_| value(0)).collect();
    (a, b_t, out)
}

#[test]
fn the_element_product_allocates_three_byte_buffers() {
    let field = Gf2mField::gf256();
    let (a, b_t, mut out) = operands(|v| field.element(v));
    let (m, k, n) = SHAPE;

    // The first touch builds the table and initialises the lane witness; both
    // are process-wide and paid once, so they run before the counters arm.
    assert!(<Gf2mElement as FiniteField>::try_simd_gemm_classical(
        gf2_core::reference::Routes::AUTOMATIC,
        &a,
        &b_t,
        m,
        k,
        n,
        &mut out,
        None
    ));

    let ((), counts) = count(|| {
        assert!(<Gf2mElement as FiniteField>::try_simd_gemm_classical(
            gf2_core::reference::Routes::AUTOMATIC,
            &a,
            &b_t,
            m,
            k,
            n,
            &mut out,
            None
        ));
    });

    assert_eq!(last_gf256_table_lane(), Gf256TableLane::SplitTable);
    assert_eq!(counts.allocations + counts.reallocations, 3);
    assert_eq!(counts.bytes, expected_bytes());
}

#[test]
fn the_wide_product_allocates_three_byte_buffers() {
    type Wide = Gf2mWide<1, Poly11d>;
    let (a, b_t, mut out) = operands(Wide::from_u64);
    let (m, k, n) = SHAPE;

    assert!(<Wide as FiniteField>::try_simd_gemm_classical(
        gf2_core::reference::Routes::AUTOMATIC,
        &a,
        &b_t,
        m,
        k,
        n,
        &mut out,
        None
    ));

    let ((), counts) = count(|| {
        assert!(<Wide as FiniteField>::try_simd_gemm_classical(
            gf2_core::reference::Routes::AUTOMATIC,
            &a,
            &b_t,
            m,
            k,
            n,
            &mut out,
            None
        ));
    });

    assert_eq!(last_gf256_table_lane(), Gf256TableLane::SplitTable);
    assert_eq!(counts.allocations + counts.reallocations, 3);
    assert_eq!(counts.bytes, expected_bytes());
}

#[test]
fn narrow_quartic_product_uses_less_scratch_than_a_byte_per_left_entry() {
    struct Quartic;
    impl Gf2mWideConfig<1> for Quartic {
        const M: usize = 4;
        const MODULUS: [u64; 1] = [3];
    }
    type Wide = Gf2mWide<1, Quartic>;
    let (m, k, n) = (128, 65, 8);
    let a = vec![Wide::from_u64(2); m * k];
    let b = vec![Wide::from_u64(8); k * n];
    let mut out = vec![Wide::from_u64(0); m * n];
    let mut product = || {
        Wide::try_simd_gemm_row_major(
            gf2_core::reference::Routes::AUTOMATIC,
            &a,
            &b,
            m,
            k,
            n,
            &mut out,
            None,
        )
    };
    assert!(product());
    let (accepted, counts) = count(product);
    assert!(accepted);
    assert!(
        counts.bytes < a.len() as u64,
        "scratch bytes: {}",
        counts.bytes
    );
    assert!(out.iter().all(|value| value.words() == &[3]));
}

#[test]
fn a_lent_part_serves_the_warm_element_and_wide_products() {
    fn check<F: FiniteField>(value: impl Fn(u64) -> F) {
        let (a, b_t, mut out) = operands(value);
        let (m, k, n) = SHAPE;
        let mut part = Default::default();
        let mut product = |out: &mut [F], lend: bool| {
            let loan = lend.then_some(&mut part);
            F::try_simd_gemm_classical(
                gf2_core::reference::Routes::AUTOMATIC,
                &a,
                &b_t,
                m,
                k,
                n,
                out,
                loan,
            )
        };
        assert!(product(&mut out, true));
        let (accepted, warm) = count(|| product(&mut out, true));
        assert!(accepted);
        assert!(warm.is_zero(), "warm lent product: {warm:?}");
        let lent = out.clone();
        let (accepted, own) = count(|| product(&mut out, false));
        assert!(accepted);
        assert_eq!(own.allocations + own.reallocations, 3, "{own:?}");
        assert_eq!(out, lent);
    }
    let field = Gf2mField::gf256();
    check(|v| field.element(v));
    check(Gf2mWide::<1, Poly11d>::from_u64);
}
