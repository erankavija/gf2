//! Sparse RREF agrees with scalar Gauss–Jordan over every extension carrier.

#![deny(unsafe_code)]

use std::cell::Cell;
use std::ops::{Add, AddAssign, Div, Mul, MulAssign, Neg, Sub, SubAssign};

use gf2_core::field::sparse_matrix::SparseFieldMatrix;
use gf2_core::field::{ConstField, FiniteField};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{ConstQuotient, ConstQuotientConfig, CubicExt, ExtConfig, QuadraticExt};
use gf2_core::reference::{PivotWindow, Routes};

struct Tower<const P: u64, const B: u64>;
impl<const P: u64, const B: u64> ExtConfig for Tower<P, B> {
    type BaseField = Fp<P>;
    const NON_RESIDUE: Fp<P> = Fp::new(B);
}

struct Quintic<const P: u64>;
type TernaryFive = Quintic<3>;
impl<const P: u64> ConstQuotientConfig<5> for Quintic<P> {
    type BaseField = Fp<P>;
    const MODULUS: [Fp<P>; 5] = [Fp::new(1), Fp::new(2), Fp::new(0), Fp::new(0), Fp::new(0)];
}

struct SeptenaryThree;
impl ConstQuotientConfig<3> for SeptenaryThree {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 3] = [Fp::new(4), Fp::new(0), Fp::new(6)];
}

struct SeptenaryFour;
impl ConstQuotientConfig<4> for SeptenaryFour {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 4] = [Fp::new(3), Fp::new(1), Fp::new(0), Fp::new(0)];
}

struct Quadratic<const P: u64>;
impl<const P: u64> ConstQuotientConfig<2> for Quadratic<P> {
    type BaseField = Fp<P>;
    const MODULUS: [Fp<P>; 2] = [Fp::new(P - 3), Fp::new(0)];
}

fn generic_rref<F: FiniteField>(a: &SparseFieldMatrix<F>, zero: &F) -> SparseFieldMatrix<F> {
    let (m, n) = a.shape();
    let mut rows = vec![vec![zero.clone(); n]; m];
    for (r, row) in rows.iter_mut().enumerate() {
        for (c, value) in a.row_iter(r) {
            row[c] = value.clone();
        }
    }
    let mut rank = 0;
    for c in 0..n {
        let Some(pivot) = (rank..m).find(|&r| !rows[r][c].is_zero()) else {
            continue;
        };
        rows.swap(rank, pivot);
        let inverse = rows[rank][c].inv().unwrap();
        for value in &mut rows[rank] {
            *value = value.clone() * &inverse;
        }
        let source = rows[rank].clone();
        for (r, row) in rows.iter_mut().enumerate() {
            if r != rank {
                let factor = row[c].clone();
                for (value, source) in row.iter_mut().zip(&source) {
                    *value = value.clone() - factor.clone() * source;
                }
            }
        }
        rank += 1;
    }
    SparseFieldMatrix::from_triplets(
        m,
        n,
        rows.into_iter()
            .enumerate()
            .flat_map(|(r, row)| row.into_iter().enumerate().map(move |(c, v)| (r, c, v))),
    )
}

fn check<F: FiniteField>(a: SparseFieldMatrix<F>, zero: &F) {
    let expected = generic_rref(&a, zero);
    let actual = a.rref();
    assert_eq!(actual, expected, "shape {:?}", a.shape());
    for window in [
        PivotWindow::Automatic,
        PivotWindow::Within(0),
        PivotWindow::Within(1),
    ] {
        let routes = Routes::AUTOMATIC.with_pivot_window(window);
        assert_eq!(
            routes.on(&a).rref(),
            expected,
            "{window:?}, shape {:?}",
            a.shape()
        );
    }
    for r in 0..actual.rows() {
        let mut previous = None;
        for (c, v) in actual.row_iter(r) {
            assert!(!v.is_zero());
            assert!(previous.is_none_or(|p| p < c));
            previous = Some(c);
        }
    }
    assert_eq!(actual.rref(), actual);
}

fn conformance<F: FiniteField>(element: impl Fn(u64) -> F) {
    let zero = element(0).zero_like();
    for m in [0usize, 1, 63, 64, 65] {
        for n in [0, 1, 63, 64, 65] {
            let mut entries = Vec::new();
            // Only half the rows are independent; the others are duplicates
            // or empty. Elimination creates both fill and cancellations.
            let independent = m.div_ceil(2);
            for r in 0..m {
                if r % 5 == 4 {
                    continue;
                }
                let source = r % independent;
                for c in 0..n {
                    if (source * 17 + c * 13) % 7 < 2 {
                        entries.push((r, c, element((source * 37 + c * 11 + 1) as u64)));
                    }
                }
            }
            check(SparseFieldMatrix::from_triplets(m, n, entries), &zero);
        }
        let entries = (0..m).map(|r| (r, m - 1 - r, element(1).one_like()));
        check(SparseFieldMatrix::from_triplets(m, m, entries), &zero);
    }
    let x = element(2);
    let y = element(3);
    // Two proportional rows cancel completely; the third starts empty.
    check(
        SparseFieldMatrix::from_triplets(
            3,
            5,
            [(0, 0, x.clone()), (0, 4, y.clone()), (1, 0, x), (1, 4, y)],
        ),
        &zero,
    );
}

#[test]
fn quadratic_carrier() {
    conformance(|i| QuadraticExt::<Tower<7, 3>>::new(Fp::new(i), Fp::new(i / 7)));
}

#[test]
fn cubic_carrier() {
    conformance(|i| CubicExt::<Tower<7, 3>>::new(Fp::new(i), Fp::new(i / 7), Fp::new(i / 49)));
}

#[test]
fn const_quotient_work_list_fields() {
    conformance(|i| {
        ConstQuotient::<5, TernaryFive>::new(std::array::from_fn(|j| {
            Fp::new(i / 3u64.pow(j as u32))
        }))
    });
    conformance(|i| {
        ConstQuotient::<3, SeptenaryThree>::new(std::array::from_fn(|j| {
            Fp::new(i / 7u64.pow(j as u32))
        }))
    });
}

#[test]
fn runtime_quotient_carrier() {
    let field = ConstQuotient::<5, TernaryFive>::runtime_field().unwrap();
    conformance(|i| {
        field
            .element((0..5).map(|j| Fp::new(i / 3u64.pow(j))).collect())
            .unwrap()
    });
}

fn batch_products_conformance<F: ConstField>(element: impl Fn(u64) -> F) {
    for len in [0, 1, 63, 64, 65, 4099] {
        let x: Vec<_> = (0..len).map(|i| element(i as u64 * 37 + 1)).collect();
        let mut y: Vec<_> = (0..len).map(|i| element((i as u64 + 13) * 53)).collect();
        let factor = element(211);
        let expected: Vec<_> = y.iter().zip(&x).map(|(y, x)| *y + factor * *x).collect();
        assert!(
            F::try_simd_axpy(gf2_core::reference::Routes::AUTOMATIC, &mut y, &factor, &x),
            "carrier declined the base-kernel batch"
        );
        assert_eq!(y, expected);
    }
}

#[test]
fn batched_products_preserve_scalar_output() {
    batch_products_conformance(|i| {
        ConstQuotient::<5, TernaryFive>::new(std::array::from_fn(|j| {
            Fp::new(i / 3u64.pow(j as u32))
        }))
    });
    batch_products_conformance(|i| {
        ConstQuotient::<4, SeptenaryFour>::new(std::array::from_fn(|j| {
            Fp::new(i / 7u64.pow(j as u32))
        }))
    });
    batch_products_conformance(|i| {
        ConstQuotient::<3, SeptenaryThree>::new(std::array::from_fn(|j| {
            Fp::new(i / 7u64.pow(j as u32))
        }))
    });
}

#[test]
fn declining_base_hooks() {
    const P: u64 = (1 << 61) - 1;
    let mut y = [Fp::<P>::one()];
    assert!(!Fp::try_simd_axpy(
        gf2_core::reference::Routes::AUTOMATIC,
        &mut y,
        &Fp::one(),
        &[Fp::one()]
    ));
    let mut part = Default::default();
    for lend in [false, true] {
        assert!(!Fp::try_simd_gemm_classical(
            gf2_core::reference::Routes::AUTOMATIC,
            &[Fp::one()],
            &[Fp::one()],
            1,
            1,
            1,
            &mut y,
            lend.then_some(&mut part)
        ));
    }
    let mut declined = [ConstQuotient::<2, Quadratic<P>>::new([
        Fp::new(2),
        Fp::new(3),
    ])];
    let before = declined;
    let factor = ConstQuotient::<2, Quadratic<P>>::new([Fp::new(4), Fp::new(5)]);
    assert!(!ConstQuotient::try_simd_axpy(
        gf2_core::reference::Routes::AUTOMATIC,
        &mut declined,
        &factor,
        &before
    ));
    assert_eq!(declined, before);
    conformance(|i| QuadraticExt::<Tower<P, 3>>::new(Fp::new(i), Fp::new(i + 1)));
    conformance(|i| CubicExt::<Tower<P, 5>>::new(Fp::new(i), Fp::new(i + 1), Fp::new(i + 2)));
    conformance(|i| ConstQuotient::<2, Quadratic<P>>::new([Fp::new(i), Fp::new(i + 1)]));
    let field = ConstQuotient::<2, Quadratic<P>>::runtime_field().unwrap();
    conformance(|i| field.element(vec![Fp::new(i), Fp::new(i + 1)]).unwrap());
}

#[test]
fn accumulator_budget_below_degree() {
    const P: u64 = 9_223_372_036_854_775_783;
    assert!(Fp::<P>::max_unreduced_additions() < 5);
    assert!(ConstQuotient::<5, Quintic<P>>::extension().is_ok());
    conformance(|i| {
        ConstQuotient::<5, Quintic<P>>::new(std::array::from_fn(|j| Fp::new(P - 1 - i - j as u64)))
    });
}

thread_local! {
    static BATCH_OFFERS: Cell<usize> = const { Cell::new(0) };
    static PRODUCT_SUM_CALLS: Cell<usize> = const { Cell::new(0) };
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Observed<F>(F);

macro_rules! binary_op {
    ($trait:ident, $method:ident) => {
        impl<F: FiniteField> $trait for Observed<F> {
            type Output = Self;
            fn $method(self, rhs: Self) -> Self {
                Self(self.0.$method(rhs.0))
            }
        }
        impl<F: FiniteField> $trait<&Self> for Observed<F> {
            type Output = Self;
            fn $method(self, rhs: &Self) -> Self {
                Self(self.0.$method(&rhs.0))
            }
        }
    };
}
binary_op!(Add, add);
binary_op!(Sub, sub);
binary_op!(Mul, mul);
binary_op!(Div, div);

impl<F: FiniteField> AddAssign for Observed<F> {
    fn add_assign(&mut self, rhs: Self) {
        self.0 += rhs.0;
    }
}
impl<F: FiniteField> AddAssign<&Self> for Observed<F> {
    fn add_assign(&mut self, rhs: &Self) {
        self.0 += &rhs.0;
    }
}

impl<F: FiniteField> SubAssign<&Self> for Observed<F> {
    fn sub_assign(&mut self, rhs: &Self) {
        self.0 -= &rhs.0;
    }
}

impl<F: FiniteField> MulAssign<&Self> for Observed<F> {
    fn mul_assign(&mut self, rhs: &Self) {
        self.0 *= &rhs.0;
    }
}
impl<F: FiniteField> Neg for Observed<F> {
    type Output = Self;
    fn neg(self) -> Self {
        Self(-self.0)
    }
}
impl<F: FiniteField> FiniteField for Observed<F> {
    type Characteristic = F::Characteristic;
    type Wide = F::Wide;
    fn characteristic(&self) -> Self::Characteristic {
        self.0.characteristic()
    }
    fn extension_degree(&self) -> usize {
        self.0.extension_degree()
    }
    fn is_zero(&self) -> bool {
        self.0.is_zero()
    }
    fn is_one(&self) -> bool {
        self.0.is_one()
    }
    fn inv(&self) -> Option<Self> {
        self.0.inv().map(Self)
    }
    fn zero_like(&self) -> Self {
        Self(self.0.zero_like())
    }
    fn one_like(&self) -> Self {
        Self(self.0.one_like())
    }
    fn to_wide(&self) -> Self::Wide {
        self.0.to_wide()
    }
    fn mul_to_wide(&self, rhs: &Self) -> Self::Wide {
        self.0.mul_to_wide(&rhs.0)
    }
    fn reduce_wide(wide: &Self::Wide) -> Self {
        Self(F::reduce_wide(wide))
    }
    fn mul_product_sum_wide(&self, rhs: &Self) -> Self::Wide {
        PRODUCT_SUM_CALLS.with(|calls| calls.set(calls.get() + 1));
        self.0.mul_product_sum_wide(&rhs.0)
    }
    fn reduce_product_sum_wide(wide: &Self::Wide) -> Self {
        Self(F::reduce_product_sum_wide(wide))
    }
    fn try_simd_axpy(
        _: gf2_core::reference::Routes,
        _y: &mut [Self],
        _a: &Self,
        _x: &[Self],
    ) -> bool {
        BATCH_OFFERS.with(|offers| offers.set(offers.get() + 1));
        false
    }
    fn max_unreduced_additions() -> usize {
        F::max_unreduced_additions()
    }
}

#[test]
fn observed_field_axioms() {
    use gf2_core::field::axiom_tests::{fp_strategy, test_field_axioms};
    use proptest::strategy::Strategy;

    test_field_axioms(fp_strategy::<7>().prop_map(Observed).boxed(), 7);
}

#[test]
fn delayed_products_preserve_generic_output() {
    type F = ConstQuotient<5, TernaryFive>;
    let value = |i| Observed(F::new(std::array::from_fn(|j| Fp::new(i + j as u64))));
    let a = SparseFieldMatrix::from_triplets(
        2,
        3,
        [
            (0, 0, value(1)),
            (0, 1, value(2)),
            (1, 0, value(2)),
            (1, 2, value(1)),
        ],
    );
    let expected = generic_rref(&a, &value(0).zero_like());
    PRODUCT_SUM_CALLS.with(|calls| calls.set(0));
    assert_eq!(a.rref(), expected);
    assert!(
        PRODUCT_SUM_CALLS.with(Cell::get) > 0,
        "RREF bypassed the delayed-product hooks"
    );
}

fn products_with_singleton_pivots(routes: Routes) -> usize {
    let one = Observed(Fp::<7>::one());
    let mut entries: Vec<_> = (0..4).map(|c| (0, c, one.clone())).collect();
    entries.extend((4..7).map(|c| (1, c, one.clone())));
    entries.push((1, 0, Observed(Fp::new(2))));
    entries.extend((1..4).map(|c| (c + 1, c, one.clone())));
    let matrix = SparseFieldMatrix::from_triplets(5, 7, entries);
    let expected = generic_rref(&matrix, &one.zero_like());
    PRODUCT_SUM_CALLS.set(0);
    assert_eq!(routes.on(&matrix).rref(), expected);
    let products = PRODUCT_SUM_CALLS.take();
    if routes == Routes::AUTOMATIC {
        assert_eq!(matrix.rref(), expected);
        assert_eq!(PRODUCT_SUM_CALLS.take(), products);
    }
    products
}

#[test]
fn singleton_pivots_avoid_propagating_their_columns() {
    // Removing the three singletons first leaves only the factor at (1, 0)
    // to multiply by a unit pivot row.
    assert!(products_with_singleton_pivots(Routes::AUTOMATIC) <= 1);
}

#[test]
fn finite_pivot_window_preserves_canonical_output() {
    let products = |width| {
        let routes = Routes::AUTOMATIC.with_pivot_window(PivotWindow::Within(width));
        products_with_singleton_pivots(routes)
    };
    // Each additional column admits another singleton before column zero.
    let [leftmost, one, two, all] = [0, 1, 2, 3].map(products);
    assert!(leftmost > one && one > two && two > all);
    assert_eq!(all, products_with_singleton_pivots(Routes::AUTOMATIC));
}

fn check_product_route<F: FiniteField>(x: F, offer_batch: bool) {
    let one = x.one_like();
    for entries in [
        vec![(0, 0, x.clone())],
        vec![(0, 0, one.clone()), (1, 0, x.clone()), (1, 1, one.clone())],
    ] {
        check(
            SparseFieldMatrix::from_triplets(2, 2, entries.clone()),
            &x.zero_like(),
        );
        let observed = entries.into_iter().map(|(r, c, v)| (r, c, Observed(v)));
        let a = SparseFieldMatrix::from_triplets(2, 2, observed);
        let expected = generic_rref(&a, &Observed(x.zero_like()));
        BATCH_OFFERS.with(|offers| offers.set(0));
        assert_eq!(a.rref(), expected);
        assert_eq!(BATCH_OFFERS.with(Cell::get) > 0, offer_batch);
    }
}

fn check_carrier_routes(max_direct_degree: usize) {
    let x = Fp::new(2);
    check_product_route(
        QuadraticExt::<Tower<7, 3>>::new(x, x),
        2 > max_direct_degree,
    );
    check_product_route(CubicExt::<Tower<7, 3>>::new(x, x, x), 3 > max_direct_degree);
    type F = ConstQuotient<3, SeptenaryThree>;
    check_product_route(F::new([x; 3]), 3 > max_direct_degree);
    let field = F::runtime_field().unwrap();
    check_product_route(field.element(vec![x; 3]).unwrap(), 3 > max_direct_degree);
}

#[test]
fn quadratic_map_setup_selects_direct_sparse_products() {
    check_carrier_routes(2);
}

#[cfg(feature = "tuning-profile")]
#[path = "support/core_tuning.rs"]
mod support;

#[cfg(feature = "tuning-profile")]
fn check_installed_product_route(max_direct_degree: usize) {
    let body = format!(r#"{{"sparse":{{"rref_direct_max_degree":{max_direct_degree}}}}}"#);
    gf2_core::tuning::install(support::prepared_core_json(&body).unwrap()).unwrap();
    check_carrier_routes(max_direct_degree);
    quadratic_carrier();
    cubic_carrier();
    const_quotient_work_list_fields();
    runtime_quotient_carrier();
}

#[cfg(feature = "tuning-profile")]
support::fresh_tuning_test!(
    conservative_pivot_window,
    {
        use gf2_core::tuning::{self, CoreSelectors, CoreTuning};
        tuning::install(support::prepared_core(CoreTuning::from_selectors(
            CoreSelectors::CONSERVATIVE,
        )))
        .unwrap();
        singleton_pivots_avoid_propagating_their_columns();
        finite_pivot_window_preserves_canonical_output();
        back_substitution_in_a_bidiagonal_chain_uses_each_link_once();
    },
    force_batch_for_all_carriers,
    { check_installed_product_route(0) },
    force_direct_for_all_carriers,
    { check_installed_product_route(5) }
);

#[test]
fn back_substitution_in_a_bidiagonal_chain_uses_each_link_once() {
    let rows = 8;
    let entries = (0..rows).flat_map(|r| {
        [
            (r, r, Observed(Fp::<7>::one())),
            (r, r + 1, Observed(Fp::new(2))),
        ]
    });
    let a = SparseFieldMatrix::from_triplets(rows, rows + 1, entries);
    let expected = generic_rref(&a, &Observed(Fp::zero()));
    PRODUCT_SUM_CALLS.with(|calls| calls.set(0));
    assert_eq!(a.rref(), expected);
    // The dense panel scales only the tail of each two-entry pivot.
    assert_eq!(PRODUCT_SUM_CALLS.take(), rows - 1);
    assert_eq!(Routes::AUTOMATIC.on(&a).rref(), expected);
    assert_eq!(PRODUCT_SUM_CALLS.take(), rows - 1);
}
