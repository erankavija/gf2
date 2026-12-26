//! Retention and release of per-thread prime and wide product buffers.
use gf2_core::field::matrix::{gemm, FieldMatrix};
use gf2_core::field::panel_gemm::{
    prime_gemm_scratch_bytes, release_thread_scratch, with_prime_gemm_scratch_borrowed,
};
use gf2_core::field::{ConstField, FieldVec, FiniteField};
use gf2_core::gf2m::wide::{clmul_slice, clmul_slice_overwrite, split_scratch_bytes};
use gf2_core::gf2m::{Gf256, Gf2mWide, Poly11d};
use gf2_core::gfp::simd_ops::matvec_scratch_bytes;
use gf2_core::gfp::Fp;
use gf2_core::tuning::{self, CoreSelectors, CoreTuning};

#[path = "support/core_tuning.rs"]
mod support;

fn install_bound(bound: usize) {
    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.gemm = selectors
        .gemm
        .with_panel_workspace_retention_bytes(Some(bound));
    tuning::install(support::prepared_core(CoreTuning::from_selectors(
        selectors,
    )))
    .unwrap();
}

fn matrix<F: ConstField>(n: usize, entry: impl Fn(u64) -> F) -> FieldMatrix<F> {
    let mut a = FieldMatrix::new(n, n, F::zero());
    for i in 0..n {
        for j in 0..n {
            a.set(i, j, entry((i * 31 + j * 7) as u64));
        }
    }
    a
}

/// A binary product keeps no scratch in the prime store.
fn binary_products_keep_no_prime_scratch() {
    install_bound(usize::MAX);
    release_thread_scratch();
    for n in [1, 63, 64, 65, 256] {
        let a = matrix(n, |x| Gf256::<Poly11d>::new(x as u8));
        gemm(&a, &a);
        gemm(&a, &a);
        assert_eq!(prime_gemm_scratch_bytes(), 0, "Gf256, order {n}");
        let a = matrix(n, |x| Gf2mWide::<1, Poly11d>::from_u64(x & 0xff));
        gemm(&a, &a);
        gemm(&a, &a);
        assert_eq!(prime_gemm_scratch_bytes(), 0, "Gf2mWide, order {n}");
    }
    let a = matrix(256, |x| Fp::<251>::new(x % 251));
    let expected = gemm(&a, &a);
    assert!(
        prime_gemm_scratch_bytes() > 0,
        "the prime base keeps its own"
    );
    release_thread_scratch();
    assert_eq!(prime_gemm_scratch_bytes(), 0);
    assert_eq!(gemm(&a, &a), expected);
    assert!(prime_gemm_scratch_bytes() > 0);
}

/// A release during a product leaves the lent buffers to that product, and
/// the slot stays empty until the product returns them.
fn release_during_a_product_leaves_the_lent_set() {
    install_bound(0);
    let a = matrix(256, |x| Fp::<251>::new(x % 251));
    let expected = gemm(&a, &a);
    let held = prime_gemm_scratch_bytes();
    assert!(held > 0, "a bound of zero does not cover the prime set");
    with_prime_gemm_scratch_borrowed(|| {
        release_thread_scratch();
        let second = || with_prime_gemm_scratch_borrowed(|| ());
        assert!(std::panic::catch_unwind(second).is_err());
        assert_eq!(gemm(&a, &a), expected);
    });
    assert_eq!(prime_gemm_scratch_bytes(), held);
    release_thread_scratch();
    assert_eq!(prime_gemm_scratch_bytes(), 0);
}

/// A medium-prime matvec issued while the store is borrowed allocates its own
/// buffers and returns the product.
fn matvec_while_the_store_is_borrowed() {
    type F = Fp<65521>;
    // A build without `simd` packs nothing.
    if !cfg!(feature = "simd") {
        return;
    }
    for m in [1, 63, 64, 65, 200] {
        let k = 33;
        let a: Vec<F> = (0..m * k).map(|i| F::new((i * 7 + 3) as u64)).collect();
        let x: Vec<F> = (0..k).map(|i| F::new((i * 5 + 1) as u64)).collect();
        let packed =
            gf2_kernels_simd::contract::require_detected("avx2", F::try_prepack_matvec(&a, m, k));
        let expected: Vec<F> = (0..m)
            .map(|r| (0..k).fold(F::zero(), |acc, c| acc + a[r * k + c] * x[c]))
            .collect();
        use gf2_core::field::matrix::PackedMatvecRoute::{Auto, PerRow, RowPanel};
        for route in [Auto, PerRow, RowPanel] {
            let mut out = vec![F::zero(); m];
            assert!(packed.matvec_with_route(&x, &mut out, route));
            assert_eq!(out, expected, "free store, {route:?}, m={m}");
            let mut out = vec![F::zero(); m];
            let ran =
                with_prime_gemm_scratch_borrowed(|| packed.matvec_with_route(&x, &mut out, route));
            assert!(ran);
            assert_eq!(out, expected, "borrowed store, {route:?}, m={m}");
        }
    }
}

fn prime_matvec<const P: u64>(n: usize) -> bool {
    let minus_one = Fp::<P>::new(P - 1);
    let a = FieldMatrix::new(n, n, minus_one);
    let sum = Fp::new(n as u64);
    let x = FieldVec::from(vec![minus_one; n]);
    assert_eq!(a.matvec(&x).as_slice(), vec![sum; n]);

    let packed = Fp::<P>::try_prepack_matvec(&vec![minus_one; n * n], n, n);
    if !cfg!(feature = "simd") {
        assert!(packed.is_none());
        return false;
    }
    let features = if P > u16::MAX as u64 && P < 1 << 32 {
        "avx2+fma"
    } else {
        "avx2"
    };
    let packed = gf2_kernels_simd::contract::require_detected(features, packed);
    let mut out = vec![Fp::zero(); n];
    packed.matvec(x.as_slice(), &mut out);
    assert_eq!(out, vec![sum; n]);
    if P > u16::MAX as u64 {
        out.fill(Fp::zero());
        let transpose = packed.matvec_and_transposed(x.as_slice(), x.as_slice(), &mut out);
        assert_eq!(transpose.unwrap(), vec![sum; n]);
        assert_eq!(out, vec![sum; n]);
    }
    true
}

fn split_product(n: usize) {
    // Multiplication by x carries the high bit across each word boundary.
    let a = vec![u64::MAX; n];
    let mut b = vec![0; n];
    let mut expected = vec![0; 2 * n];
    if n != 0 {
        b[0] = 2;
        expected[..n].fill(u64::MAX);
        expected[0] -= 1;
        expected[n] = 1;
    }
    let mut out = vec![u64::MAX; 2 * n];
    clmul_slice_overwrite(&a, &b, &mut out);
    assert_eq!(out, expected);
    clmul_slice(&a, &b, &mut out);
    assert_eq!(out, vec![0; 2 * n]);
}

fn scratch_boundaries(bound: usize) {
    install_bound(bound);
    for n in [0, 1, 63, 64, 65] {
        let a = matrix(n, Fp::<251>::new);
        assert_eq!(gemm(&a, &FieldMatrix::identity(n)), a);
        let small = prime_matvec::<251>(n);
        prime_matvec::<65521>(n);
        let word = prime_matvec::<4_294_967_291>(n);
        split_product(n);
        let bytes = matvec_scratch_bytes();
        assert!(bytes.iter().all(|&b| b <= bound), "{bytes:?}");
        assert!(split_scratch_bytes() <= bound);
        if n > 0 && (bound == usize::MAX || (n == 1 && bound == 64)) {
            assert_eq!(bytes.map(|b| b > 0), [small, small, word, word, word, word]);
            assert!(split_scratch_bytes() > 0);
        }
        release_thread_scratch();
        assert_eq!(matvec_scratch_bytes(), [0; 6]);
        assert_eq!(split_scratch_bytes(), 0);
        assert_eq!(prime_gemm_scratch_bytes(), 0);
    }
}

/// Residues above the limit are dropped although the planes of the input,
/// lent with them, fit it.
fn residues_alone_exceed_the_limit() {
    type F = Fp<4_294_967_291>;
    let bound = 1024;
    install_bound(bound);
    let m = bound / size_of::<u32>() + 1;
    let Some(packed) = F::try_prepack_matvec(&vec![F::new(1); m], m, 1) else {
        return;
    };
    let mut out = vec![F::zero(); m];
    packed.matvec(&[F::new(3)], &mut out);
    assert_eq!(out, vec![F::new(3); m]);
    let [_, _, planes, _, residues, _] = matvec_scratch_bytes();
    assert!((1..=bound).contains(&planes), "{planes}");
    assert_eq!(residues, 0);
}

#[cfg(feature = "parallel")]
mod workers {
    use super::*;

    const WIDTH: usize = 6;

    /// Every pool thread keeps the prime scratch of the lone product it ran,
    /// with a bound that sheds every panel plane.
    pub(super) fn keep_prime_scratch() {
        install_bound(1);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(WIDTH)
            .build()
            .unwrap();
        let a = matrix(256, |x| Fp::<31>::new(x % 31));
        let expected = gemm(&a, &a);
        // Each worker runs one product of its own, then reports what it holds.
        let products = pool.broadcast(|_| {
            release_thread_scratch();
            gemm(&a, &a)
        });
        assert!(products.iter().all(|product| *product == expected));
        let held = pool.broadcast(|_| prime_gemm_scratch_bytes());
        assert_eq!(held.len(), WIDTH);
        assert!(held.iter().all(|&bytes| bytes > 0), "{held:?}");
    }
}

support::fresh_tuning_test!(
    standalone_scratch_leaves_the_global_pool_uninitialized,
    {
        #[cfg(feature = "parallel")]
        {
            split_product(65);
            prime_matvec::<251>(65);
            prime_matvec::<4_294_967_291>(65);
            rayon::ThreadPoolBuilder::new()
                .num_threads(1)
                .build_global()
                .unwrap();
        }
    },
    release_prime_and_wide_buffers,
    {
        scratch_boundaries(usize::MAX);
    },
    zero_matvec_and_split_retention,
    {
        scratch_boundaries(0);
    },
    bounded_matvec_and_split_retention,
    {
        scratch_boundaries(64);
    },
    tall_word_matvec_drops_its_residues_alone,
    {
        residues_alone_exceed_the_limit();
    },
    binary_products_keep_no_scratch_in_the_prime_store,
    {
        binary_products_keep_no_prime_scratch();
    },
    release_leaves_a_lent_prime_set_to_its_product,
    {
        release_during_a_product_leaves_the_lent_set();
    },
    medium_matvec_with_the_prime_store_borrowed_matches_the_product,
    {
        matvec_while_the_store_is_borrowed();
    },
    pool_workers_keep_prime_scratch_beyond_the_plane_bound,
    {
        #[cfg(feature = "parallel")]
        workers::keep_prime_scratch();
    }
);
