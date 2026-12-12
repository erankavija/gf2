//! The base-prime GEMM scratch of a thread: which products keep it and where.
use gf2_core::field::matrix::{gemm, FieldMatrix};
use gf2_core::field::panel_gemm::{
    prime_gemm_scratch_bytes, release_thread_scratch, with_prime_gemm_scratch_borrowed,
};
use gf2_core::field::{ConstField, FiniteField};
use gf2_core::gf2m::{Gf256, Gf2mWide, Poly11d};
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
    gemm(&a, &a);
    assert!(
        prime_gemm_scratch_bytes() > 0,
        "the prime base keeps its own"
    );
}

/// A medium-prime matvec issued while the store is borrowed allocates its own
/// buffers and returns the product.
fn matvec_while_the_store_is_borrowed() {
    type F = Fp<65521>;
    for m in [1, 63, 64, 65, 200] {
        let k = 33;
        let a: Vec<F> = (0..m * k).map(|i| F::new((i * 7 + 3) as u64)).collect();
        let x: Vec<F> = (0..k).map(|i| F::new((i * 5 + 1) as u64)).collect();
        let Some(packed) = F::try_prepack_matvec(&a, m, k) else {
            return;
        };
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

#[cfg(feature = "parallel")]
mod workers {
    use super::*;
    use gf2_core::field::{FlatPresentation, FlatShape};
    use gf2_core::gfpn::{ConstQuotient, ConstQuotientConfig, CubicExt, ExtConfig, QuadraticExt};

    struct Cubic;
    impl ExtConfig for Cubic {
        type BaseField = Fp<31>;
        const NON_RESIDUE: Fp<31> = Fp::new(3);
    }

    /// $x^6 - 3$ over $\mathbb{F}_{31}$, the tower's power-basis presentation.
    struct Sextic;
    impl ConstQuotientConfig<6> for Sextic {
        type BaseField = Fp<31>;
        const MODULUS: [Fp<31>; 6] = [
            Fp::new(28),
            Fp::new(0),
            Fp::new(0),
            Fp::new(0),
            Fp::new(0),
            Fp::new(0),
        ];
    }

    /// The comparison grid's quadratic-over-cubic tower with its compiled
    /// flat presentation.
    struct FlatQuadratic;
    impl ExtConfig for FlatQuadratic {
        fn quadratic_flat(
            shape: FlatShape,
        ) -> Option<FlatPresentation<QuadraticExt<Self>, impl FiniteField>> {
            ConstQuotient::<6, Sextic>::for_tower(
                shape,
                QuadraticExt::new(Self::BaseField::zero(), Self::BaseField::one()),
            )
        }
        type BaseField = CubicExt<Cubic>;
        const NON_RESIDUE: CubicExt<Cubic> = CubicExt::new(Fp::new(0), Fp::new(1), Fp::new(0));
    }

    const WIDTH: usize = 6;

    /// Every pool thread keeps the prime scratch of the base products it ran,
    /// with a bound that sheds every panel plane.
    pub(super) fn keep_prime_scratch() {
        install_bound(1);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(WIDTH)
            .build()
            .unwrap();
        let prime = |x: u64| Fp::<31>::new(x % 31);
        let cubic = |x: u64| CubicExt::<Cubic>::new(prime(x), prime(x >> 3), prime(x + 5));
        let flat = |x: u64| QuadraticExt::<FlatQuadratic>::new(cubic(x), cubic(x + 9));
        let a = matrix(512, flat);
        let held = pool.install(|| {
            let mut held = Vec::new();
            // Work stealing decides which workers run base products; a bounded
            // number of warm calls reaches all of them.
            for _ in 0..32 {
                gemm(&a, &a);
                held = pool.broadcast(|_| prime_gemm_scratch_bytes());
                if held.iter().all(|&bytes| bytes > 0) {
                    break;
                }
            }
            held
        });
        assert_eq!(held.len(), WIDTH);
        assert!(held.iter().all(|&bytes| bytes > 0), "{held:?}");
    }
}

support::fresh_tuning_test!(
    binary_products_keep_no_scratch_in_the_prime_store,
    {
        binary_products_keep_no_prime_scratch();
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
