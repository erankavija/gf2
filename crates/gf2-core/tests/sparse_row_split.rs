//! Sparse forward products on Rayon pools: the result, the handle of every
//! cell and the failure of a foreign operand do not depend on the worker count
//! or on whether the caller is a pool worker.
#![cfg(feature = "parallel")]

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::OnceLock;

use gf2_core::field::extension::FieldIdentity;
use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::resources::ResourcePolicy;
use gf2_core::field::sparse_matrix::SpFieldMatrix;
use gf2_core::field::vec::FieldVec;
use gf2_core::field::{ConstField, FieldPoly, FiniteField};
use gf2_core::gf2m::{Gf2mElement, Gf2mField, Gf2mField_, Gf2mWide, Gf2mWideConfig};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{
    ConstQuotient, ConstQuotientConfig, CubicExt, ExtConfig, QuadraticExt, QuotientElement,
    QuotientField,
};
use gf2_core::reference::{Routes, RowStrips};
use rayon::{ThreadPool, ThreadPoolBuilder};
use thread_allocations::{count, CountingAllocator};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[path = "support/carrier_families.rs"]
mod carrier_families;
#[path = "support/tower_fields.rs"]
mod tower_fields;

use carrier_families::{mix, Gf243, Gf2m16, Gf343, Gf49A, ORDERS, P62};

/// Dense widths around one vector of the prime kernels.
const WIDTHS: [usize; 2] = [1, 17];

/// Routes whose results must agree.
const ROUTES: [Routes; 3] = [
    Routes::AUTOMATIC,
    Routes::AUTOMATIC.with_row_strips(RowStrips::Serial),
    Routes::AUTOMATIC.with_row_strips(RowStrips::Rayon),
];

fn pools() -> &'static [ThreadPool] {
    static POOLS: OnceLock<Vec<ThreadPool>> = OnceLock::new();
    POOLS.get_or_init(|| {
        [1, 2, 4, 6, 12]
            .map(|workers| {
                ThreadPoolBuilder::new()
                    .num_threads(workers)
                    .build()
                    .unwrap()
            })
            .into()
    })
}

/// Runs `check` on this thread, outside the pool it splits over, and on a
/// worker of each pool.
fn every_caller(check: impl Fn(&str) + Sync) {
    assert!(rayon::current_thread_index().is_none());
    check("outside the pool");
    for pool in pools() {
        pool.install(|| check(&format!("on {} workers", rayon::current_num_threads())));
    }
}

fn element<F: FieldIdentity>(zero: &F, seed: usize) -> F {
    let p = zero.characteristic();
    let coordinates: Vec<_> = (0..zero.extension_degree())
        .map(|i| match mix((seed * 131 + i) as u64) {
            // The largest digit bounds the unreduced sums.
            random if random % 5 == 0 => p - 1,
            random => random % p,
        })
        .collect();
    zero.from_prime_coords(&coordinates).unwrap()
}

/// Entries per row, by row and column count.
type Weights = fn(usize, usize, usize) -> usize;

/// Row weights that differ in how a partition can balance them.
const WEIGHTS: [(&str, Weights); 6] = [
    ("no entries", |_, _, _| 0),
    ("even", |_, _, cols| cols.min(6)),
    ("runs of empty rows", |r, rows, cols| {
        if r * 5 / rows % 2 == 0 {
            0
        } else {
            cols.min(12)
        }
    }),
    ("one dominant row", |r, rows, cols| {
        if r == rows / 2 {
            cols
        } else {
            cols.min(1)
        }
    }),
    ("ramp", |r, rows, cols| r * cols.min(24) / rows),
    ("entries in the last row only", |r, rows, cols| {
        if r + 1 == rows {
            cols
        } else {
            0
        }
    }),
];

/// `weights` consecutive columns per row, wrapping at the last one.
fn matrix<F: FieldIdentity>(
    zero: &F,
    (rows, cols): (usize, usize),
    weights: impl Fn(usize) -> usize,
) -> SpFieldMatrix<F> {
    SpFieldMatrix::from_coo(
        rows,
        cols,
        (0..rows).flat_map(|r| {
            let start = r * 7;
            (0..weights(r)).map(move |i| (r, (start + i) % cols, element(zero, r * 79 + i)))
        }),
    )
}

/// The product of `a` and the row-major `b` as sums of single products.
fn single_products<F: FiniteField>(
    a: &SpFieldMatrix<F>,
    b: &[F],
    width: usize,
    zero: &F,
) -> Vec<F> {
    let rows = a.shape().0;
    let mut out = vec![zero.clone(); rows * width];
    for r in 0..rows {
        for (c, value) in a.row_iter(r) {
            for lane in 0..width {
                out[r * width + lane] += value.clone() * &b[c * width + lane];
            }
        }
    }
    out
}

/// Compares both products of `a` with sums of single products.
fn agree<F: FieldIdentity>(a: &SpFieldMatrix<F>, zero: &F, case: &str) {
    let (rows, cols) = a.shape();
    // A runtime carrier without a single value names no field for the output.
    let unnamed = F::zero_hint().is_none() && cols == 0 && rows > 0;
    for width in WIDTHS {
        let b: Vec<F> = (0..cols * width).map(|i| element(zero, i + 1)).collect();
        let expected = single_products(a, &b, width, zero);
        if width == 1 && !unnamed {
            let x = FieldVec::from(b.clone());
            every_caller(|caller| {
                for routes in ROUTES {
                    assert_eq!(
                        routes.on(a).matvec(&x).as_slice(),
                        expected,
                        "times vector, {case}, {caller}, {routes:?}"
                    );
                }
            });
        }
        if cols > 0 {
            let b = FieldMatrix::from_row_major(cols, width, b.into());
            every_caller(|caller| {
                for routes in ROUTES {
                    assert_eq!(
                        routes.on(a).matmat(&b).into_row_major().as_slice(),
                        expected,
                        "times {width} columns, {case}, {caller}, {routes:?}"
                    );
                }
            });
        }
    }
}

/// Word-boundary shapes with every weight pattern, then rectangular products
/// with more work than the hand-overs of a small pool.
fn conformance<F: FieldIdentity>(zero: F) {
    let small = ORDERS.map(|rows| ORDERS.map(|cols| (rows, cols)));
    for shape in small.into_iter().flatten().chain([(3001, 1500)]) {
        for (name, weight) in WEIGHTS {
            let a = matrix(&zero, shape, |r| weight(r, shape.0, shape.1));
            agree(&a, &zero, &format!("{shape:?}, {name}"));
        }
    }
}

fn runtime<const P: u64>(monic: &[u64]) -> QuotientField<Fp<P>> {
    let modulus = monic.iter().map(|&c| Fp::new(c)).collect();
    QuotientField::new(Fp::<P>::new(0), FieldPoly::new(modulus)).unwrap()
}

/// $x^8 + x + 3$ over $\mathbb{F}_7$.
struct Gf7D8;
impl ConstQuotientConfig<8> for Gf7D8 {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 8] = {
        let mut f = [Fp::new(0); 8];
        f[0] = Fp::new(3);
        f[1] = Fp::new(1);
        f
    };
}
type Octic = ConstQuotient<8, Gf7D8>;

/// $x^3 + x + 4$ over $\mathbb{F}_{251}$.
struct Gf251D3;
impl ConstQuotientConfig<3> for Gf251D3 {
    type BaseField = Fp<251>;
    const MODULUS: [Fp<251>; 3] = [Fp::new(4), Fp::new(1), Fp::new(0)];
}

/// $\mathbb{F}_{31}[v]/(v^3 - 3)$.
struct Gf31D3;
impl ExtConfig for Gf31D3 {
    type BaseField = Fp<31>;
    const NON_RESIDUE: Fp<31> = Fp::new(3);
}

/// $x^6 - 3$ over $\mathbb{F}_{31}$.
struct Gf31D6;
impl ConstQuotientConfig<6> for Gf31D6 {
    type BaseField = Fp<31>;
    const MODULUS: [Fp<31>; 6] = {
        let mut f = [Fp::new(0); 6];
        f[0] = Fp::new(28);
        f
    };
}

/// Adjoins a square root of $v$. The monomials are a permutation of the powers
/// of $x$ in [`Gf31D6`], which serves the products by packed convolution.
struct Gf31Tower;
impl ExtConfig for Gf31Tower {
    fn quadratic_flat(
        shape: gf2_core::field::FlatShape,
    ) -> Option<gf2_core::field::FlatPresentation<QuadraticExt<Self>, impl FiniteField>> {
        ConstQuotient::<6, Gf31D6>::for_tower(
            shape,
            QuadraticExt::new(Self::BaseField::zero(), Self::BaseField::one()),
        )
    }
    type BaseField = CubicExt<Gf31D3>;
    const NON_RESIDUE: CubicExt<Gf31D3> = CubicExt::new(Fp::new(0), Fp::new(1), Fp::new(0));
}

struct Gf2m128;
impl Gf2mWideConfig<2> for Gf2m128 {
    const M: usize = 128;
    const MODULUS: [u64; 2] = [0x87, 0];
}

#[test]
fn packed_powers() {
    conformance(ConstQuotient::<2, Gf49A>::zero());
    conformance(ConstQuotient::<3, Gf343>::zero());
    conformance(ConstQuotient::<5, Gf243>::zero());
}

#[test]
fn packed_powers_of_a_runtime_field() {
    conformance(runtime::<7>(&[3, 6, 1]).element(vec![]).unwrap());
}

#[test]
fn packed_convolution() {
    conformance(Octic::zero());
}

#[test]
fn packed_convolution_of_a_runtime_field() {
    conformance(
        runtime::<7>(&[3, 1, 0, 0, 0, 0, 0, 0, 1])
            .element(vec![])
            .unwrap(),
    );
}

/// Rows above the bound of the convolution digits take the native kernel.
#[test]
fn convolution_rows_on_both_sides_of_the_bound() {
    // At base 7 and half length 4 the middle product adds at most 576 per digit.
    let bound = usize::from(u16::MAX) / (4 * 4 * 6 * 6);
    let zero = Octic::zero();
    let a = matrix(&zero, (301, 2 * bound), |r| bound - 1 + r % 3);
    agree(&a, &zero, "rows around the convolution bound");
}

#[test]
fn native_quotients() {
    conformance(ConstQuotient::<3, Gf251D3>::zero());
}

#[test]
fn native_runtime_quotient() {
    conformance(runtime::<251>(&[4, 1, 0, 1]).element(vec![]).unwrap());
}

#[test]
fn towers() {
    conformance(tower_fields::Fq2Small::zero());
    conformance(tower_fields::Fq4Large::zero());
    conformance(QuadraticExt::<Gf31Tower>::zero());
}

#[test]
fn binary_words() {
    conformance(Gf2m16::zero());
    conformance(Gf2mWide::<2, Gf2m128>::zero());
}

#[test]
fn runtime_binary_words() {
    conformance(Gf2mField::new(8, 0x11d).zero());
    conformance(Gf2mField_::<u32>::new(8, 0x11d).zero());
}

#[test]
fn prime_fields() {
    conformance(Fp::<7>::zero());
    conformance(Fp::<251>::zero());
    conformance(Fp::<65521>::zero());
    conformance(Fp::<P62>::zero());
}

/// The rows whose one entry differs in the tests below, so that it falls into
/// the first, a middle and the last part of any partition.
fn odd_rows(rows: usize) -> [usize; 3] {
    [0, rows / 2, rows - 1]
}

/// One restrictive entry decides the policy of every cell, wherever its row is.
#[test]
fn a_restrictive_entry_in_one_row_decides_every_cell() {
    let (rows, cols) = (3001, 3001);
    let field = Gf2mField::new(8, 0x11d).with_resources(ResourcePolicy::Prepare);
    let value = |field: &Gf2mField, i: usize| field.element(1 + mix(i as u64) % 255);
    for policy in [ResourcePolicy::Ordinary, ResourcePolicy::Prohibit] {
        let strict = field.clone().with_resources(policy);
        for odd in odd_rows(rows) {
            let a = banded(rows, |place, i| {
                value(if place == (odd, 0) { &strict } else { &field }, i)
            });
            for width in WIDTHS {
                let b = (0..cols * width).map(|i| value(&field, i)).collect();
                let case = format!("{policy:?} in row {odd} of the matrix");
                one_policy_everywhere(&a, b, width, policy, &case);
            }
        }
    }
}

/// Compares both products with sums of single products, and the policy of every
/// cell with `policy`. A pool of one is among the callers.
fn one_policy_everywhere<F: FiniteField>(
    a: &SpFieldMatrix<F>,
    b: Vec<F>,
    width: usize,
    policy: ResourcePolicy,
    case: &str,
) {
    let expected = single_products(a, &b, width, &b[0].zero_like());
    let vector = FieldVec::from(b.clone());
    let b = FieldMatrix::from_row_major(a.shape().1, width, b.into());
    every_caller(|caller| {
        for routes in ROUTES {
            let case = format!("{case}, width {width}, {caller}, {routes:?}");
            let product = routes.on(a).matmat(&b).into_row_major();
            assert_eq!(product.as_slice(), expected, "{case}");
            let mut cells = product.as_slice().to_vec();
            if width == 1 {
                let product = routes.on(a).matvec(&vector);
                assert_eq!(product.as_slice(), expected, "{case}");
                cells.extend_from_slice(product.as_slice());
            }
            assert!(
                cells.iter().all(|cell| cell.resource_policy() == policy),
                "{case}"
            );
        }
    });
}

/// Right-hand entries whose handle differs in the tests below. One entry read
/// only by neighbouring rows in the first, a middle and the last part of any
/// partition into at most twelve, then a half that gives most parts one handle
/// each.
fn odd_entries(order: usize) -> [std::ops::Range<usize>; 4] {
    [5..6, 1400..1401, order - 1..order, order / 2..order]
}

/// Products whose matrix takes its values from `value(false, _)`, while the last
/// lane of the odd right-hand entries comes from `value(true, _)`, which gives
/// another handle. The matrix has one handle, so the difference shows only while
/// the rows are computed.
fn right_entries_of_another_handle<F: FiniteField>(
    value: impl Fn(bool, usize) -> F + Copy,
    policy: ResourcePolicy,
) {
    let order = 3001;
    let a = banded(order, |_, i| value(false, i));
    for odd in odd_entries(order)
        .into_iter()
        .chain(std::iter::once(0..order))
    {
        for width in WIDTHS {
            let b = (0..order * width)
                .map(|i| {
                    let other = odd.contains(&(i / width)) && i % width == width - 1;
                    value(other, i)
                })
                .collect();
            let case = format!("{policy:?}, right entries {odd:?}");
            one_policy_everywhere(&a, b, width, policy, &case);
        }
    }
}

/// Six entries per row: row r reads entries r to r + 5, wrapping at the last
/// one. `value` takes the row and column offset, and a running index.
fn banded<F: FiniteField>(
    order: usize,
    value: impl Fn((usize, usize), usize) -> F + Copy,
) -> SpFieldMatrix<F> {
    SpFieldMatrix::from_coo(
        order,
        order,
        (0..order)
            .flat_map(|r| (0..6).map(move |i| (r, (r + i) % order, value((r, i), 6 * r + i)))),
    )
}

/// Nonzero elements of two fields, the second where asked.
fn one_of<'a>(
    field: &'a Gf2mField,
    other: &'a Gf2mField,
) -> impl Fn(bool, usize) -> Gf2mElement + Copy + 'a {
    move |second, i| {
        let field = if second { other } else { field };
        field.element(1 + mix(i as u64) % ((1 << field.extension_degree()) - 1))
    }
}

#[test]
fn a_restrictive_right_entry_read_by_few_rows_decides_every_cell() {
    for (m, modulus) in [(8, 0x11d), (32, (1 << 32) | 0x8299)] {
        let field = Gf2mField::new(m, modulus).with_resources(ResourcePolicy::Prepare);
        for policy in [ResourcePolicy::Ordinary, ResourcePolicy::Prohibit] {
            let strict = field.clone().with_resources(policy);
            right_entries_of_another_handle(one_of(&field, &strict), policy);
        }
    }
}

/// Two equal fields have different handles, and either may carry a result.
#[test]
fn handles_of_equal_fields_give_the_single_handle_product() {
    for (m, modulus) in [(8, 0x11d), (32, (1 << 32) | 0x8299)] {
        let [field, equal] = [(); 2].map(|()| Gf2mField::new(m, modulus));
        right_entries_of_another_handle(one_of(&field, &equal), ResourcePolicy::Ordinary);
    }
    let fields = [(); 2].map(|()| Gf2mField_::<u32>::new(8, 0x11d));
    let value = |second: bool, i: usize| {
        fields[usize::from(second)].element(1 + (mix(i as u64) % 255) as u32)
    };
    right_entries_of_another_handle(value, ResourcePolicy::Ordinary);
    // Degree 64 and the quotient field have no kernel that compares handles while
    // it computes. Output cells that no kernel wrote must not become the product.
    let fields = [(); 2].map(|()| Gf2mField_::<u128>::new(64, (1 << 64) | 0x1b));
    let value =
        |second: bool, i: usize| fields[usize::from(second)].element(u128::from(mix(i as u64) | 1));
    right_entries_of_another_handle(value, ResourcePolicy::Ordinary);
    let fields = [(); 2].map(|()| runtime::<251>(&[4, 1, 0, 1]));
    let value = |second: bool, i: usize| {
        let coordinate = |k: usize| Fp::<251>::new(mix((3 * i + k) as u64) % 251);
        fields[usize::from(second)]
            .element((0..3).map(coordinate).collect())
            .unwrap()
    };
    right_entries_of_another_handle(value, ResourcePolicy::Ordinary);
}

/// The message of the panic of `product`.
fn message(product: impl FnOnce()) -> String {
    let payload = catch_unwind(AssertUnwindSafe(product)).expect_err("a foreign entry took part");
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
        .expect("a panic message")
}

/// A foreign entry that only a few rows read, in the matrix or in the vector,
/// fails every product with the message of a one-worker product.
fn foreign_entry<F: FieldIdentity>(zero: &F, foreign: &F) {
    let order = 3001;
    let nonzero = |i: usize| {
        let value = element(zero, i);
        if value.is_zero() {
            zero.one_like()
        } else {
            value
        }
    };
    let native = banded(order, |_, i| nonzero(i));
    let in_matrix = odd_rows(order).map(|odd| {
        let a = banded(order, |place, i| {
            if place == (odd, 0) {
                foreign.clone()
            } else {
                nonzero(i)
            }
        });
        (a, order..order, format!("matrix row {odd}"))
    });
    let [first, middle, last, _] = odd_entries(order);
    // Entry 0 is the first that takes part, so it is the reference the others
    // are compared with.
    let in_vector = [0..1, first, middle, last]
        .map(|odd| (native.clone(), odd.clone(), format!("entry {odd:?}")));
    for (a, odd, case) in in_matrix.into_iter().chain(in_vector) {
        let x: Vec<F> = (0..order)
            .map(|i| {
                if odd.contains(&i) {
                    foreign.clone()
                } else {
                    nonzero(i)
                }
            })
            .collect();
        let x = FieldVec::from(x);
        let b = FieldMatrix::from_row_major(order, 1, x.clone());
        for routes in ROUTES {
            let products = || {
                [
                    message(|| drop(routes.on(&a).matvec(&x))),
                    message(|| drop(routes.on(&a).matmat(&b))),
                ]
            };
            let expected = pools()[0].install(products);
            assert!(
                expected.iter().all(|m| m.contains("field")),
                "{case}: {expected:?}"
            );
            every_caller(|caller| assert_eq!(products(), expected, "{case}, {caller}, {routes:?}"));
        }
    }
}

#[test]
fn a_foreign_entry_in_one_row_fails_the_product() {
    for foreign in [Gf2mField::new(4, 0x13), Gf2mField::new(8, 0x11b)] {
        foreign_entry(&Gf2mField::new(8, 0x11d).zero(), &foreign.one());
    }
    let one = |monic: &[u64]| -> QuotientElement<Fp<251>> {
        runtime::<251>(monic).element(vec![Fp::new(1)]).unwrap()
    };
    // x³ + x + 4 and its image under x → −x.
    foreign_entry(&one(&[4, 1, 0, 1]), &one(&[247, 1, 0, 1]));
}

/// A pool admitted by the entry count alone: one row holds them all and exceeds
/// the convolution, so neither the rows nor the conversions split. Planning
/// allocates alike for both products, and the vector product never copies its
/// output.
#[test]
fn a_dense_product_that_stays_serial_on_a_pool_copies_no_output() {
    let zero = QuadraticExt::<Gf31Tower>::zero();
    let a = matrix(&zero, (200, 200), |r| if r == 199 { 200 } else { 0 });
    let x: Vec<_> = (0..400).map(|i| element(&zero, i)).collect();
    let b = FieldMatrix::from_row_major(200, 2, x.clone().into());
    let x = FieldVec::from(x[..200].to_vec());
    pools()[1].install(|| {
        let products = |strips| {
            let routes = Routes::AUTOMATIC.with_row_strips(strips);
            let (y, vector) = count(|| routes.on(&a).matvec(&x));
            let (c, dense) = count(|| routes.on(&a).matmat(&b));
            let of =
                |counts: thread_allocations::Counts| (counts.allocations, counts.reallocations);
            ((y, c), [of(vector), of(dense)])
        };
        // The first products retain tables and packings, and read the host's caches.
        products(RowStrips::Serial);
        products(RowStrips::Automatic);
        let (expected, serial) = products(RowStrips::Serial);
        let (results, pooled) = products(RowStrips::Automatic);
        assert_eq!(gf2_core::field::sparse_matrix::last_row_strips(), Some(1));
        assert!(results == expected);
        let extra = [0, 1].map(|i| (pooled[i].0 - serial[i].0, pooled[i].1 - serial[i].1));
        assert_eq!(extra[0], extra[1], "{pooled:?}, serial {serial:?}");
    });
}
