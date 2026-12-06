//! Word and resident elimination share the same prime-field contract.
use gf2_core::bench_seed::{fp_matrix_from_seed, fp_vec_from_seed};
use gf2_core::field::{
    matrix::{gemm, FieldMatrix},
    test_random_matrix::direct_rref_oracle_fp,
};
use gf2_core::gfp::Fp;
use gf2_core::tuning::{self, CoreSelectors, CoreTuning, PrimeRouteSelectors};

#[path = "support/core_tuning.rs"]
mod support;

fn check<const P: u64>(a: FieldMatrix<Fp<P>>) {
    let (p, l, e) = a.clone().ple().into_factors();
    let rank = e.rows();
    assert_eq!(p.apply(&gemm(&l, &e)), a);
    assert_eq!(a.rref(), (direct_rref_oracle_fp(&a), rank));
    let (m, n) = a.shape();
    if m == n {
        let b = fp_vec_from_seed(n, 31);
        let x = a.solve(&b);
        assert_eq!(x.is_some(), rank == n);
        if let Some(x) = x {
            assert_eq!(a.matvec(&x), b);
        }
        let identity = FieldMatrix::identity(n);
        let inverse = a.inv();
        assert_eq!(inverse, a.solve_batch(&identity));
        if let Some(inverse) = inverse {
            assert_eq!(gemm(&a, &inverse), identity);
        }
    }
}

fn cases<const P: u64>() {
    for n in [0, 1, 63, 64, 65] {
        let mut a = fp_matrix_from_seed::<P>(n, n, 0xc0ffee);
        check(a.clone());
        for i in 0..n {
            a.row_mut(i)[..n - 1 - i].fill(Fp::new(0));
            a.set(i, n - 1 - i, Fp::new(1));
        }
        if n > 2 {
            // Compose the reversal with a transposition to distinguish P from its inverse.
            a.swap_rows(0, 1);
        }
        check(a.clone());
        if n > 0 {
            a.row_mut(n / 2).fill(Fp::new(0));
            check(a);
        }
    }
    for (m, n) in [(0, 65), (65, 0), (65, 259), (259, 65)] {
        let mut a = fp_matrix_from_seed::<P>(m, n, 42);
        for i in 0..m {
            for j in 0..n {
                if j % 3 == 0 || i % 11 == 0 {
                    a.set(i, j, Fp::new(0));
                }
            }
        }
        check(a);
    }
}

fn check_route(min_order: usize) {
    let mut selectors = CoreSelectors::CONSERVATIVE;
    let p = &selectors.prime_route;
    selectors.prime_route = PrimeRouteSelectors::try_new(
        p.f32_min_prime(),
        p.f32_min_cols(),
        min_order,
        p.f32_k_chunk_cap(),
        p.f64_k_chunk_cap(),
    )
    .unwrap();
    tuning::install(support::prepared_core(CoreTuning::from_selectors(
        selectors,
    )))
    .unwrap();
    cases::<257>();
    cases::<65521>();
}

support::fresh_tuning_test!(
    word,
    {
        check_route(usize::MAX);
    },
    resident_when_available,
    {
        check_route(0);
    }
);
