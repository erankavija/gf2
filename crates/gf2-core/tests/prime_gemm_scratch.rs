//! Retention and release of per-thread prime and wide product buffers.
use gf2_core::field::matrix::{gemm, FieldMatrix, PackedMatvec};
use gf2_core::field::panel_gemm::{
    prime_gemm_scratch_bytes, release_thread_scratch, with_prime_gemm_scratch_borrowed,
};
use gf2_core::field::{ConstField, FieldVec, FiniteField};
use gf2_core::gf2m::wide::{clmul_slice, clmul_slice_overwrite, split_scratch_bytes};
use gf2_core::gf2m::{Gf256, Gf2mWide, Poly11d};
use gf2_core::gfp::simd_ops::matvec_scratch_bytes;
use gf2_core::gfp::Fp;
use gf2_core::tuning::{self, CoreSelectors, CoreTuning};
use thread_allocations::{count, CountingAllocator};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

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
        prime_matvec::<4_294_967_291>(n);
        split_product(n);
        let bytes = matvec_scratch_bytes();
        assert!(bytes.iter().all(|&b| b <= bound), "{bytes:?}");
        assert!(split_scratch_bytes() <= bound);
        if n > 0 && (bound == usize::MAX || (n == 1 && bound == 64)) {
            assert_eq!(bytes.map(|b| b > 0), [small, small]);
            assert!(split_scratch_bytes() > 0);
        }
        release_thread_scratch();
        assert_eq!(matvec_scratch_bytes(), [0; 2]);
        assert_eq!(split_scratch_bytes(), 0);
        assert_eq!(prime_gemm_scratch_bytes(), 0);
    }
}

/// Heap requests of one ordinary product of a warm `m × 2` pack of ones
/// under `bound`, above every stack class.
fn warm_tall_word_product(bound: usize) -> Option<(u64, u64, u64)> {
    type F = Fp<4_294_967_291>;
    install_bound(bound);
    let m = 4099;
    let packed = F::try_prepack_matvec(&vec![F::new(1); 2 * m], m, 2)?;
    let mut out = vec![F::zero(); m];
    packed.matvec(&[F::new(3); 2], &mut out);
    let ((), counts) = count(|| packed.matvec(&[F::new(5); 2], &mut out));
    assert_eq!(out, vec![F::new(10); m]);
    Some((
        counts.allocations,
        counts.reallocations,
        counts.deallocations,
    ))
}

/// A pack keeps each of its buffers that fits the limit: every one without a
/// limit, the planes alone when only the residues exceed it, and neither
/// buffer nor their holder at zero.
fn word_pack_buffers_follow_the_limit(bound: usize, requests: u64) {
    if let Some(counts) = warm_tall_word_product(bound) {
        assert_eq!(counts, (requests, 0, requests), "bound {bound}");
    }
}

/// A word-prime matrix with two vector pairs, and `A · x` and `Aᵀ · w` of
/// each pair in integer arithmetic.
struct WordCase<const P: u64> {
    shape: (usize, usize),
    a: Vec<Fp<P>>,
    pairs: [[Vec<Fp<P>>; 4]; 2],
}

impl<const P: u64> WordCase<P> {
    fn new(m: usize, k: usize) -> Self {
        let values = |n: usize, scale: u64| -> Vec<Fp<P>> {
            (0..n as u64)
                .map(|i| Fp::new(i.wrapping_mul(scale).wrapping_add(P - 3)))
                .collect()
        };
        let dot = |terms: &mut dyn Iterator<Item = (Fp<P>, Fp<P>)>| {
            let sum = terms.fold(0u128, |sum, (a, b)| {
                (sum + u128::from(a.value()) * u128::from(b.value())) % u128::from(P)
            });
            Fp::new(sum as u64)
        };
        let a = values(m * k, 1_000_003);
        let pairs = [2_654_435_761, 40_503].map(|scale| {
            let (x, w) = (values(k, scale), values(m, scale ^ 0x5555));
            let y = (0..m)
                .map(|r| dot(&mut (0..k).map(|c| (a[r * k + c], x[c]))))
                .collect();
            let t = (0..k)
                .map(|c| dot(&mut (0..m).map(|r| (a[r * k + c], w[r]))))
                .collect();
            [x, w, y, t]
        });
        Self {
            shape: (m, k),
            a,
            pairs,
        }
    }

    /// The packed form, or `None` in a build without `simd`.
    fn pack(&self) -> Option<Box<dyn PackedMatvec<Fp<P>> + '_>> {
        let (m, k) = self.shape;
        let packed = Fp::<P>::try_prepack_matvec(&self.a, m, k);
        cfg!(feature = "simd")
            .then(|| gf2_kernels_simd::contract::require_detected("avx2+fma", packed))
    }

    /// Runs both products of pair `i` over dirty outputs and returns the
    /// heap requests of the ordinary and the fused product.
    fn products(&self, packed: &dyn PackedMatvec<Fp<P>>, i: usize) -> [(u64, u64); 2] {
        let [x, w, y, t] = &self.pairs[i];
        let label = format!("P={P} shape={:?} pair={i}", self.shape);
        let mut out = vec![Fp::new(P - 1); y.len()];
        let ((), ordinary) = count(|| packed.matvec(x, &mut out));
        assert_eq!(&out, y, "{label}");
        out.fill(Fp::new(P - 1));
        let (transposed, fused) = count(|| packed.matvec_and_transposed(x, w, &mut out));
        assert_eq!(&out, y, "fused, {label}");
        assert_eq!(&transposed.unwrap(), t, "transposed, {label}");
        [ordinary, fused].map(|counts| (counts.allocations, counts.reallocations))
    }
}

/// Skinny, small and large shapes, with a zero axis.
const WORD_SHAPES: [(usize, usize); 8] = [
    (0, 9),
    (9, 0),
    (8, 9),
    (1, 513),
    (513, 1),
    (64, 65),
    (512, 513),
    (2, 4099),
];

/// A warm pack serves both products with the storage it had before the
/// thread released its scratch.
fn live_word_packs_outlast_a_thread_release<const P: u64>() {
    for (m, k) in WORD_SHAPES {
        let case = WordCase::<P>::new(m, k);
        let Some(packed) = case.pack() else { return };
        case.products(&*packed, 0);
        let warm = case.products(&*packed, 1);
        assert_eq!(warm[0], (0, 0), "warm ordinary, P={P} {m}x{k}");
        release_thread_scratch();
        assert_eq!(case.products(&*packed, 0), warm, "P={P} {m}x{k}");
    }
}

/// Packing, both products and the drop leave nothing on the thread.
fn word_pack_use_drop_is_balanced<const P: u64>() {
    for (m, k) in WORD_SHAPES {
        let case = WordCase::<P>::new(m, k);
        let [x, w, ..] = &case.pairs[0];
        let mut out = vec![Fp::new(0); m];
        let mut cycle = || {
            let Some(packed) = case.pack() else { return };
            packed.matvec(x, &mut out);
            let _ = packed.matvec_and_transposed(x, w, &mut out);
        };
        // The first product of a process reads the host's cache sizes.
        cycle();
        release_thread_scratch();
        let ((), counts) = count(cycle);
        assert_eq!(counts.reallocations, 0, "P={P} {m}x{k}");
        assert_eq!(counts.allocations, counts.deallocations, "P={P} {m}x{k}");
    }
}

/// Packs of different shapes serve interleaved products, a pack built and
/// used between two products of another included, each with both vector
/// pairs in turn.
fn interleaved_word_packs<const P: u64>() {
    let cases = WORD_SHAPES.map(|(m, k)| WordCase::<P>::new(m, k));
    let Some(packs) = cases.iter().map(WordCase::pack).collect::<Option<Vec<_>>>() else {
        return;
    };
    for round in 0..3 {
        for (i, (case, packed)) in cases.iter().zip(&packs).enumerate() {
            case.products(&**packed, (round + i) % 2);
            let inner = &cases[(i + round + 1) % cases.len()];
            inner.products(&*inner.pack().unwrap(), round % 2);
            case.products(&**packed, (round + i + 1) % 2);
        }
    }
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

    /// Every pool thread packs and multiplies on its own, at a shape that
    /// depends on the thread, beside a pack the submitting thread holds.
    pub(super) fn independent_word_packs<const P: u64>() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(WIDTH)
            .build()
            .unwrap();
        let outer = WordCase::<P>::new(513, 2);
        let Some(held) = outer.pack() else { return };
        for round in 0..2 {
            pool.broadcast(|context| {
                for offset in 0..WORD_SHAPES.len() {
                    let (m, k) = WORD_SHAPES[(context.index() + offset) % WORD_SHAPES.len()];
                    let case = WordCase::<P>::new(m, k);
                    let packed = case.pack().unwrap();
                    case.products(&*packed, round);
                    case.products(&*packed, 1 - round);
                }
            });
            outer.products(&*held, round);
        }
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
            // Above every stack class, so the pack's own buffers take a limit.
            prime_matvec::<4_294_967_291>(1537);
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
    warm_word_pack_keeps_its_buffers_without_a_limit,
    {
        word_pack_buffers_follow_the_limit(usize::MAX, 0);
    },
    tall_word_pack_drops_its_residues_alone,
    {
        word_pack_buffers_follow_the_limit(1024, 1);
    },
    word_pack_keeps_nothing_at_a_zero_limit,
    {
        word_pack_buffers_follow_the_limit(0, 3);
    },
    live_word_packs_keep_their_storage_through_a_thread_release,
    {
        install_bound(usize::MAX);
        live_word_packs_outlast_a_thread_release::<65537>();
        live_word_packs_outlast_a_thread_release::<4_294_967_291>();
    },
    word_pack_use_and_drop_leave_nothing_on_the_thread,
    {
        install_bound(usize::MAX);
        word_pack_use_drop_is_balanced::<65537>();
        word_pack_use_drop_is_balanced::<4_294_967_291>();
    },
    interleaved_word_packs_of_different_shapes_match_integers,
    {
        install_bound(usize::MAX);
        interleaved_word_packs::<65537>();
        interleaved_word_packs::<4_294_967_291>();
    },
    pool_workers_multiply_with_independent_word_packs,
    {
        #[cfg(feature = "parallel")]
        {
            install_bound(usize::MAX);
            workers::independent_word_packs::<65537>();
            workers::independent_word_packs::<4_294_967_291>();
        }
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
