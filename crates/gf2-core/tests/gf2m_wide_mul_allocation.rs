//! Allocation witness for `Gf2mWide` arithmetic: every product, from the
//! first one, and the field operations BCH encoding composes from it reach no
//! allocator, on the dispatched lanes and the portable one.

#![cfg(feature = "test-support")]
// Every operator form is exercised, so the by-reference and spelled-out
// assignment forms are deliberate.
#![allow(clippy::op_ref, clippy::assign_op_pattern)]

use gf2_core::field::resources::{Ordinary, Prepare, Prohibit, ResourceMarker, ResourcePolicy};
use gf2_core::field::{ConstField, FiniteField};
use gf2_core::gf2m::{Gf2mWide, Gf2mWideConfig, Poly11d, ScalarDispatch};
use thread_allocations::{count, CountingAllocator};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

macro_rules! config {
    ($name:ident, $n:literal, $m:literal, $modulus:expr) => {
        struct $name;
        impl Gf2mWideConfig<$n> for $name {
            const M: usize = $m;
            const MODULUS: [u64; $n] = $modulus;
        }
    };
}

// Degrees at and beside the word boundaries; the products are checked for
// allocation, so the moduli need not be irreducible.
config!(Deg1, 1, 1, [1]);
config!(Deg8, 1, 8, Poly11d::MODULUS);
config!(Deg63, 1, 63, [3]);
config!(Deg64, 1, 64, [0x1b]);
config!(Deg65, 2, 65, [(1 << 18) | 1, 0]);
config!(Deg128, 2, 128, [0x87, 0]);
config!(Deg192, 3, 192, [0x87, 0, 0]);
config!(Deg256, 4, 256, [0x425, 0, 0, 0]);
config!(Deg571, 9, 571, [0x425, 0, 0, 0, 0, 0, 0, 0, 0]);
config!(Deg1024, 16, 1024, {
    let mut words = [0; 16];
    words[0] = 0x80043;
    words
});

/// Operands with bits set in every word, the top word tail-masked.
fn operands<const N: usize, Cfg: Gf2mWideConfig<N>>() -> (Gf2mWide<N, Cfg>, Gf2mWide<N, Cfg>) {
    let mut a = [0u64; N];
    let mut b = [0u64; N];
    for (i, (x, y)) in a.iter_mut().zip(b.iter_mut()).enumerate() {
        *x = 0x9E37_79B9_7F4A_7C15u64.rotate_left(i as u32 * 7) | 1;
        *y = 0xD1B5_4A32_D192_ED03u64.rotate_left(i as u32 * 11) | 2;
    }
    (Gf2mWide::new(a), Gf2mWide::new(b))
}

/// The arithmetic a BCH encode over this field runs, counted from the first
/// product of the type on this thread.
fn assert_arithmetic_allocates_nothing<const N: usize, Cfg: Gf2mWideConfig<N>>(label: &str) {
    let (a, b) = operands::<N, Cfg>();
    let ((), counts) = count(|| {
        let mut acc = a * b;
        acc *= &b;
        acc *= a;
        acc = &acc * &a;
        acc += &a;
        acc = -acc;
        acc = acc + FiniteField::mul_to_wide(&a, &b);
        acc += <Gf2mWide<N, Cfg>>::reduce_product_sum_wide(&a.mul_product_sum_wide(&b));
        acc = acc - <Gf2mWide<N, Cfg> as ConstField>::one();
        std::hint::black_box(acc.is_zero());
    });
    assert!(counts.is_zero(), "{label}: {counts:?}");
}

/// `Cfg` itself, on the dispatched lanes.
type Dispatched<Cfg> = Cfg;

/// Runs [`assert_arithmetic_allocates_nothing`] at every degree, each
/// configuration wrapped in `$lane`.
macro_rules! assert_every_degree_allocates_nothing {
    ($lane:ident) => {{
        let lane = stringify!($lane);
        assert_arithmetic_allocates_nothing::<1, $lane<Deg1>>(&format!("{lane} m=1"));
        assert_arithmetic_allocates_nothing::<1, $lane<Deg8>>(&format!("{lane} m=8"));
        assert_arithmetic_allocates_nothing::<1, $lane<Deg63>>(&format!("{lane} m=63"));
        assert_arithmetic_allocates_nothing::<1, $lane<Deg64>>(&format!("{lane} m=64"));
        assert_arithmetic_allocates_nothing::<2, $lane<Deg65>>(&format!("{lane} m=65"));
        assert_arithmetic_allocates_nothing::<2, $lane<Deg128>>(&format!("{lane} m=128"));
        assert_arithmetic_allocates_nothing::<3, $lane<Deg192>>(&format!("{lane} m=192"));
        assert_arithmetic_allocates_nothing::<4, $lane<Deg256>>(&format!("{lane} m=256"));
        assert_arithmetic_allocates_nothing::<9, $lane<Deg571>>(&format!("{lane} m=571"));
        assert_arithmetic_allocates_nothing::<16, $lane<Deg1024>>(&format!("{lane} m=1024"));
    }};
}

/// Each test runs on its own thread, so every product counted is that
/// thread's first of its type.
#[test]
fn dispatched_products_allocate_nothing() {
    assert_every_degree_allocates_nothing!(Dispatched);
}

#[test]
fn portable_products_allocate_nothing() {
    assert_every_degree_allocates_nothing!(ScalarDispatch);
}

#[test]
fn inversion_allocates_nothing() {
    let (a, _) = operands::<4, Deg256>();
    let (inverse, counts) = count(|| a.inverse());
    assert!(counts.is_zero(), "{counts:?}");
    assert!(inverse.is_some());
}

#[test]
fn byte_degree_preparation_and_inversion_allocate_nothing() {
    fn check<R: ResourceMarker>() {
        let x = Gf2mWide::<1, Deg8, R>::from_u64(2);
        let ((cold, warm), counts) = count(|| {
            let cold = x.inverse();
            x.prepare_resources();
            (cold, x.inv())
        });
        assert!(counts.is_zero(), "{counts:?}");
        assert_eq!(cold, warm);
        assert_eq!(cold.unwrap() * x, Gf2mWide::one());
    }
    check::<Ordinary>();
    check::<Prepare>();
    check::<Prohibit>();
}

#[test]
fn multi_word_markers_have_no_preparation_or_retained_tables() {
    fn check<R: ResourceMarker>() {
        let x = Gf2mWide::<2, Deg128, R>::from_u64(2);
        assert_eq!(x.resource_policy(), ResourcePolicy::Ordinary);
        let (inverse, counts) = count(|| {
            x.prepare_resources();
            x.inv().unwrap()
        });
        assert!(counts.is_zero(), "{counts:?}");
        assert_eq!(inverse * x, x.one_like());
    }
    check::<Ordinary>();
    check::<Prepare>();
    check::<Prohibit>();
}
