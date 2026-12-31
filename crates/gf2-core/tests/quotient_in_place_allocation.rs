//! Allocation witnesses for quotient arithmetic over fixed-size base coefficients.
#![cfg(feature = "test-support")]

use gf2_core::field::matrix::{
    gemm_axpy_into_view_diag_with_panel_threshold, gemm_axpy_into_view_with_panel_threshold,
    FieldMatrix, UnitDiag,
};
use gf2_core::field::panel_gemm::{panel_gemm, PanelCarrier, PanelThreshold, PanelWorkspace};
use gf2_core::field::{FieldExtension, FieldIdentity, FieldPoly, FiniteField};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{QuotientElement, QuotientField};
use thread_allocations::{count, CountingAllocator};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn allocation_free<T>(operation: &str, f: impl FnOnce() -> T) -> T {
    let (result, counts) = count(f);
    assert_eq!(
        (counts.allocations, counts.reallocations),
        (0, 0),
        "{operation}: {counts:?}"
    );
    result
}

fn field<const P: u64>(modulus: &[u64]) -> QuotientField<Fp<P>> {
    QuotientField::new(
        Fp::<P>::new(0),
        FieldPoly::new(modulus.iter().copied().map(Fp::new).collect()),
    )
    .unwrap()
}

fn check_elements<const P: u64>(field: &QuotientField<Fp<P>>) {
    let degree = field.relative_degree();
    let x = field.indeterminate();
    let peer = QuotientField::new(field.base_zero(), field.modulus().clone()).unwrap();
    let b = peer.element(vec![Fp::new(1); degree]).unwrap();
    let mut copy = x.clone();
    allocation_free("clone_from", || copy.clone_from(&b));
    let mut difference = x.clone();
    difference -= &b;
    let mut product = x.clone();
    product *= &b;

    for (origin, mut a) in [
        (
            "element",
            field.element(vec![Fp::new(1); degree + 1]).unwrap(),
        ),
        ("indeterminate", field.indeterminate()),
        ("elements", field.elements().unwrap().pop().unwrap()),
        ("embed", field.embed(&Fp::new(1))),
        ("ext_zero", field.ext_zero()),
        ("ext_one", field.ext_one()),
        ("zero_like", x.zero_like()),
        ("one_like", x.one_like()),
        (
            "from_prime_coords",
            x.from_prime_coords(&vec![1; degree]).unwrap(),
        ),
        (
            "from_coefficients_unchecked",
            QuotientElement::from_coefficients_unchecked(&x, b.coefficients()),
        ),
        ("clone", x.clone()),
        ("clone_from", copy),
        ("neg", -&x),
        ("add", &x + &b),
        ("sub", &x - &b),
        ("mul", &x * &b),
        ("div", &x / &b),
        ("inv", x.inv().unwrap()),
        ("sub_assign", difference),
        ("mul_assign", product),
    ] {
        let expected = (&a - &b) * &b;
        allocation_free(origin, || {
            a -= &b;
            a *= &b;
        });
        assert_eq!(a, expected, "{origin}");
    }
}

fn check_scaling<const P: u64>(field: &QuotientField<Fp<P>>) {
    let x = field.indeterminate();
    let b = field
        .element(vec![Fp::new(1); field.relative_degree()])
        .unwrap();
    let mut matrix = FieldMatrix::new(2, 3, x.clone());
    let factor = b.clone();
    let panel_beta = b.clone();
    allocation_free("scale_row", || matrix.scale_row(0, factor));
    let mut polynomial = FieldPoly::new(vec![x.clone(), b.clone()]);
    allocation_free("FieldPoly::scale", || polynomial.scale(&b));

    let lhs = FieldMatrix::new(2, 0, x.clone());
    let rhs = FieldMatrix::new(0, 2, x.clone());
    let scaled = &x * &b;
    assert_eq!(matrix[(0, 0)], scaled);
    assert_eq!(polynomial.coeff(0), scaled);
    let twice = &scaled * &b;
    let thrice = &twice * &b;
    let (alpha, beta) = (x.clone(), b.clone());
    allocation_free("zero-inner GEMM", || {
        gemm_axpy_into_view_with_panel_threshold(
            alpha,
            &lhs.submat(.., ..),
            &rhs.submat(.., ..),
            beta,
            matrix.submat_mut(.., 1..),
            PanelThreshold::Structural,
        );
    });
    assert_eq!(matrix[(0, 1)], twice);
    allocation_free("zero-inner diagonal GEMM", || {
        gemm_axpy_into_view_diag_with_panel_threshold(
            UnitDiag::Implicit,
            x,
            &lhs,
            UnitDiag::Implicit,
            &rhs,
            b,
            matrix.submat_mut(.., 1..),
            PanelThreshold::Structural,
        );
    });
    assert_eq!(matrix[(0, 0)], scaled);
    assert_eq!(matrix[(0, 2)], thrice);
    assert_eq!(matrix[(1, 1)], twice);

    let mut workspace = PanelWorkspace::new();
    let (alpha, beta) = (field.indeterminate(), panel_beta);
    let mut out = matrix.submat_mut(.., 1..);
    allocation_free("zero-inner panel GEMM", || {
        panel_gemm(&alpha, &lhs, &rhs, &beta, &mut out, &mut workspace);
    });
    assert_eq!(matrix[(0, 2)], &thrice * &beta);
}

fn check_same_row_axpy<const P: u64>(field: &QuotientField<Fp<P>>) {
    let factor = field.indeterminate();
    let mut matrix = FieldMatrix::new(1, 3, factor.clone());
    let expected = &factor + &(&factor * &factor);
    allocation_free("axpy_row", || matrix.axpy_row(0, 0, factor));
    assert_eq!(matrix[(0, 0)], expected);
}

const DEGREE_TWO: &[u64] = &[1, 0, 1];
const DEGREE_THREE: &[u64] = &[1, 1, 0, 1];
const DEGREE_EIGHT: &[u64] = &[1, 1, 0, 1, 1, 0, 0, 0, 1];

#[test]
fn inversion_stops_at_the_first_nonzero_constant_remainder() {
    let field = field::<7>(DEGREE_TWO);
    let element = |a, b| field.element(vec![Fp::new(a), Fp::new(b)]).unwrap();
    // In GF(7)[x]/(x² + 1), (a + bx)⁻¹ = (a - bx)/(a² + b²).
    let requests = |value: QuotientElement<Fp<7>>, expected| {
        let (inverse, counts) = count(|| value.inv());
        assert_eq!(inverse, Some(expected));
        counts.allocations + counts.reallocations
    };
    let constant = requests(element(3, 0), element(5, 0));
    let linear = requests(element(1, 2), element(3, 1));
    // Input, two remainders, initial unit, reduced result and output.
    // One division adds quotient, remainder, product and difference.
    assert!(constant <= 6 && linear <= 6 + 4, "{constant}, {linear}");
}

#[test]
fn quotient_operations_reuse_the_coefficient_buffer() {
    check_elements(&field::<7>(DEGREE_TWO));
    check_elements(&field::<5>(DEGREE_THREE));
    check_elements(&field::<2>(DEGREE_EIGHT));
}

#[test]
fn clone_from_a_larger_field_leaves_room_for_the_product() {
    let mut a = field::<2>(&[1, 1, 1]).indeterminate();
    let b = field::<2>(DEGREE_EIGHT).indeterminate();
    a.clone_from(&b);
    let expected = &b * &b;
    allocation_free("multiply after clone_from", || a *= &b);
    assert_eq!(a, expected);
}

#[test]
fn matrix_and_polynomial_scaling_reuse_the_coefficient_buffers() {
    check_scaling(&field::<7>(DEGREE_TWO));
    check_scaling(&field::<5>(DEGREE_THREE));
    check_scaling(&field::<2>(DEGREE_EIGHT));
}

#[test]
fn same_row_axpy_reuses_the_coefficient_buffers() {
    check_same_row_axpy(&field::<7>(DEGREE_TWO));
    check_same_row_axpy(&field::<5>(DEGREE_THREE));
    check_same_row_axpy(&field::<2>(DEGREE_EIGHT));
}
