//! Handle resolution of bulk operations over several handles.

use super::*;
use crate::field::expr::Evaluate;
use crate::field::matrix::{gemm, FieldMatrix};
use crate::field::poly::FieldPoly;
use crate::field::resources::take_table_observations;
use crate::field::sparse_matrix::SpFieldMatrix;
use crate::field::{FieldVec, FiniteField, RowsOutcome};
use std::panic::{catch_unwind, AssertUnwindSafe};
use ResourcePolicy::{Ordinary, Prepare, Prohibit};

type Vector = FieldVec<Gf2mElement>;

const LENGTHS: [usize; 4] = [1, 63, 64, 65];

fn same(a: &Gf2mElement, b: &Gf2mElement) -> bool {
    Arc::ptr_eq(&a.params, &b.params)
}

/// `v` as both columns of a matrix.
fn two_columns(v: &Vector) -> FieldMatrix<Gf2mElement> {
    let entries = v.iter().flat_map(|x| [x.clone(), x.clone()]);
    FieldMatrix::from_row_major(v.len(), 2, entries.collect())
}

/// An operation's name, the entries it read in written order and its result.
type Operation = (&'static str, Vec<Gf2mElement>, Vector);

/// The operations over two equal-length vectors and a scalar.
fn operations(a: &Vector, b: &Vector, c: &Gf2mElement) -> Vec<Operation> {
    let n = a.len();
    let c1 = || vec![c.clone()];
    let [va, vb] = [a, b].map(|v| v.as_slice().to_vec());
    let ab = [va.clone(), vb.clone()].concat();
    let row = |v: &Vector| FieldMatrix::from_row_major(1, n, v.clone());
    let cells = |m: FieldMatrix<Gf2mElement>| FieldVec::from(m.as_data_slice().to_vec());
    let poly = |v: &Vector| FieldPoly::new(v.as_slice().to_vec());
    let one = |v| FieldVec::from(vec![v]);
    let mut out = vec![
        ("scale", [va.clone(), c1()].concat(), a.scale(c)),
        ("add_vec", ab.clone(), a.add_vec(b)),
        ("sub_vec", ab.clone(), a.sub_vec(b)),
        ("mul_vec", ab.clone(), a.mul_vec(b)),
    ];
    let mut y = a.clone();
    y.axpy(c, b);
    out.push(("axpy", [va.clone(), c1(), vb.clone()].concat(), y));
    if n == 0 {
        return out;
    }
    out.push(("dot", ab.clone(), one(a.dot(b))));
    out.push(("simd_dot", ab.clone(), one(a.simd_dot(b))));
    out.push(("matvec", ab.clone(), row(a).matvec(b)));
    let sparse = SpFieldMatrix::from_dense(&row(a));
    out.push(("sparse matvec", ab.clone(), sparse.matvec(b)));
    let product = sparse.matmat(&two_columns(b));
    out.push(("sparse matmat", ab.clone(), one(product.get(0, 1).clone())));
    let column = FieldMatrix::from_row_major(n, 1, b.clone());
    let diagonal = (0..n).map(|i| (i, i, b[i].clone()));
    let product = sparse.matmul(&SpFieldMatrix::from_coo(n, n, diagonal));
    out.push(("sparse product", ab.clone(), cells(product.to_dense())));
    out.push(("gemm", ab.clone(), cells(gemm(&row(a), &column))));
    let mut product = FieldMatrix::from_row_major(1, 1, one(c.zero_like()));
    (&row(a) * &column).evaluate_into(&mut product);
    out.push(("gemm into", ab.clone(), cells(product)));
    let mut sum = row(a);
    sum += &row(b);
    out.push(("matrix +=", ab.clone(), cells(sum)));
    let mut difference = row(a);
    difference -= &row(b);
    out.push(("matrix -=", ab.clone(), cells(difference)));
    let mut sum = row(a);
    (&row(a) + &row(b)).evaluate_into(&mut sum);
    out.push(("matrix +", ab.clone(), cells(sum)));
    let sum = &poly(a) + &poly(b);
    out.push(("poly +", ab, sum.iter().cloned().collect()));
    out.push(("poly eval", [va, c1()].concat(), one(poly(a).eval(c))));
    out
}

/// Both vectors over `field`, except for the entry at `place` of the
/// concatenation. Every entry is nonzero and `a[i] != b[i]`.
fn operands(
    field: &Gf2mField,
    other: &Gf2mField,
    n: usize,
    place: Option<usize>,
) -> (Vector, Vector) {
    let entry = |i: usize| {
        let handle = if place == Some(i) { other } else { field };
        handle.element((i % n + 1 + 100 * (i / n)) as u64)
    };
    ((0..n).map(entry).collect(), (n..2 * n).map(entry).collect())
}

/// The first, middle and last entry of either operand.
fn places(n: usize) -> impl Iterator<Item = usize> {
    [0, n / 2, n - 1, n, n + n / 2, 2 * n - 1].into_iter()
}

/// Each result of `mixed` equals its counterpart over one handle and carries
/// the first strictest handle among the entries it read.
fn check_strictest(mixed: &[Operation], uniform: &[Operation], at: &str) {
    for ((name, inputs, got), (_, _, expected)) in mixed.iter().zip(uniform) {
        assert_eq!(got, expected, "{name} {at}");
        let policies = inputs.iter().map(FiniteField::resource_policy);
        let strictest = policies.reduce(ResourcePolicy::meet).unwrap();
        let winner = inputs
            .iter()
            .find(|v| v.resource_policy() == strictest)
            .unwrap();
        assert!(got.iter().all(|v| same(v, winner)), "{name} {at}: handle");
    }
}

#[test]
fn one_differing_entry_rebinds_every_result() {
    for (degree, modulus) in [(8, crate::gf2m::POLY_11D), (16, 0x1100b)] {
        let make = |policy| Gf2mField::new(degree, modulus).with_resources(policy);
        for (policy, other) in [
            (Ordinary, Prohibit),
            (Prepare, Ordinary),
            (Prepare, Prohibit),
            (Prohibit, Prepare),
        ] {
            let (field, other) = (make(policy), make(other));
            let c = field.element(6);
            for n in LENGTHS {
                let (a, b) = operands(&field, &field, n, None);
                let uniform = operations(&a, &b, &c);
                for place in places(n) {
                    let (a, b) = operands(&field, &other, n, Some(place));
                    take_table_observations();
                    let mixed = operations(&a, &b, &c);
                    let counts = take_table_observations();
                    // `scale` and `poly eval` read only the first operand.
                    if policy == Prohibit || place < n && other.resource_policy() == Prohibit {
                        assert_eq!(counts, Default::default(), "{n} {place}");
                    }
                    check_strictest(&mixed, &uniform, &format!("{n} {place}"));
                }
            }
        }
    }
}

/// Two handles before the strictest one, which only the last entry of an
/// operand carries.
#[test]
fn the_last_of_three_handles_rebinds_every_result() {
    for (degree, modulus) in [(8, crate::gf2m::POLY_11D), (16, 0x1100b)] {
        let make = |policy| Gf2mField::new(degree, modulus).with_resources(policy);
        let [field, second, last] = [Ordinary, Prepare, Prohibit].map(make);
        let c = field.element(6);
        for n in [3, 63, 64, 65] {
            let (a, b) = operands(&field, &field, n, None);
            let uniform = operations(&a, &b, &c);
            let rebound = |v: &Vector| {
                let mut v = v.as_slice().to_vec();
                v[1] = second.element(v[1].value());
                v[n - 1] = last.element(v[n - 1].value());
                Vector::from(v)
            };
            take_table_observations();
            let mixed = operations(&rebound(&a), &b, &c);
            assert_eq!(take_table_observations(), Default::default(), "{n}");
            check_strictest(&mixed, &uniform, &format!("{n} left"));
            let mixed = operations(&a, &rebound(&b), &c);
            check_strictest(&mixed, &uniform, &format!("{n} right"));
        }
    }
}

/// The portable product sum returns the strictest handle, first on ties. A
/// scalar request reaches it on every host.
#[test]
fn portable_dot_products_resolve_every_entry() {
    // The last degree has no one-word modulus and sums reduced products.
    for (degree, modulus) in [(8, crate::gf2m::POLY_11D), (16, 0x1100b), (64, 0b11011)] {
        let make = |policy| {
            Gf2mField::from_modulus_repr(degree, modulus)
                .with_resources(policy)
                .with_scalar_dispatch(true)
        };
        for (policy, other) in [
            (Ordinary, Prohibit),
            (Prepare, Ordinary),
            (Prepare, Prohibit),
            (Prohibit, Prepare),
            (Ordinary, Ordinary),
        ] {
            let (field, other) = (make(policy), make(other));
            let resolved = policy.meet(other.resource_policy()) == policy;
            let winner = if resolved { &field } else { &other };
            for n in [2, 63, 64, 65] {
                let (a, b) = operands(&field, &field, n, None);
                let expected = a.dot(&b);
                // Index zero supplies the first handle of the resolution.
                for place in places(n).filter(|&place| place != 0) {
                    let (a, b) = operands(&field, &other, n, Some(place));
                    for sum in [
                        a.simd_dot(&b),
                        Gf2mElement::portable_dot_product(a.as_slice(), b.as_slice()),
                    ] {
                        let at = format!("{degree} {policy:?} {n} {place}");
                        assert_eq!(sum, expected, "{at}");
                        assert!(same(&sum, &winner.zero()), "{at}: handle");
                    }
                }
            }
        }
    }
}

#[test]
fn distinct_handles_of_one_policy_are_not_rebound() {
    for (degree, modulus) in [(8, crate::gf2m::POLY_11D), (16, 0x1100b)] {
        for policy in [Ordinary, Prepare, Prohibit] {
            let make = || Gf2mField::new(degree, modulus).with_resources(policy);
            let (field, other) = (make(), make());
            let c = field.element(6);
            for n in LENGTHS {
                let (a, b) = operands(&field, &field, n, None);
                let uniform = operations(&a, &b, &c);
                for place in places(n) {
                    let (a, b) = operands(&field, &other, n, Some(place));
                    let mixed = operations(&a, &b, &c);
                    for ((name, _, got), (_, _, expected)) in mixed.iter().zip(&uniform) {
                        assert_eq!(got, expected, "{name} {n} {place}");
                        // Each result keeps the handle of its first term.
                        // Horner's rule starts from the leading coefficient.
                        let first = if *name == "poly eval" { n - 1 } else { 0 };
                        for (v, left) in got.iter().zip(&a.as_slice()[first..]) {
                            assert!(same(v, left), "{name} {n} {place}: handle");
                        }
                    }
                }
            }
        }
    }
}

/// The second operand comes whole from another handle of the field.
#[test]
fn operands_of_two_handles_resolve_as_one_field() {
    for (degree, modulus) in [(8, crate::gf2m::POLY_11D), (16, 0x1100b)] {
        let make = |policy| Gf2mField::new(degree, modulus).with_resources(policy);
        for policy in [Ordinary, Prepare, Prohibit] {
            for other in [Ordinary, Prepare, Prohibit] {
                let (left, right) = (make(policy), make(other));
                let winner = if policy.meet(other) == policy {
                    &left
                } else {
                    &right
                }
                .zero();
                let c = left.element(6);
                for n in [1, 4, 63, 64, 65, 300] {
                    let entry = |i: usize| (i % 250 + 1) as u64;
                    let vector = |f: &Gf2mField, shift: usize| -> Vector {
                        (0..n).map(|i| f.element(entry(i + shift))).collect()
                    };
                    let (a, b) = (vector(&left, 0), vector(&right, 100));
                    let expected = operations(&a, &vector(&left, 100), &c);
                    take_table_observations();
                    let mixed = operations(&a, &b, &c);
                    let counts = take_table_observations();
                    if policy == Prohibit {
                        assert_eq!(counts, Default::default(), "{n}");
                    }
                    for ((name, _, got), (_, _, expected)) in mixed.iter().zip(&expected) {
                        assert_eq!(got, expected, "{name} {n}");
                        // `scale` and `poly eval` read only the first operand.
                        let only_left = matches!(*name, "scale" | "poly eval");
                        let handle = if only_left { &c } else { &winner };
                        assert!(got.iter().all(|v| same(v, handle)), "{name} {n}: handle");
                    }
                    // The scalar as the operand of the other handle.
                    let scaled = a.scale(&right.element(6));
                    assert_eq!(scaled, a.scale(&c));
                    assert!(scaled.iter().all(|v| same(v, &winner)), "scale {n}: handle");
                }
            }
        }
    }
}

/// Operands of one policy need no second kernel run, whether their handles
/// differ between the operands or within one.
#[test]
fn equal_policies_run_each_product_sum_once() {
    use crate::gf2m::WORD_DOT_RUNS;

    let [field, other] = [(); 2].map(|()| Gf2mField::new(16, 0x1100b));
    for n in LENGTHS {
        let whole = (0..n).map(|i| other.element(i as u64 + 1)).collect();
        let first = operands(&field, &field, n, None).0;
        for (a, b) in [
            (first, whole),
            operands(&field, &other, n, Some(n - 1)),
            operands(&field, &other, n, Some(2 * n - 1)),
        ] {
            let row = FieldMatrix::from_row_major(1, n, a.clone());
            let sparse = SpFieldMatrix::from_dense(&row);
            let runs = |run: &dyn Fn()| {
                WORD_DOT_RUNS.set(0);
                run();
                WORD_DOT_RUNS.get()
            };
            assert_eq!(runs(&|| drop(a.dot(&b))), 1, "dot {n}");
            assert_eq!(runs(&|| drop(row.matvec(&b))), 1, "matvec {n}");
            assert_eq!(runs(&|| drop(sparse.matvec(&b))), 1, "spmv {n}");
            let rhs = two_columns(&b);
            assert_eq!(runs(&|| drop(sparse.matmat(&rhs))), 1, "spmm {n}");
            // The batch kernel, where the host has one, is not counted.
            assert!(runs(&|| drop(a.simd_dot(&b))) <= 1, "simd {n}");
        }
    }
}

/// The word sums of a dense product stand when its operands hold several
/// handles of one policy.
#[test]
fn equal_policies_run_each_dense_product_once() {
    use crate::gf2m::WORD_DOT_RUNS;

    for (degree, modulus, _) in PRODUCT_FIELDS {
        let [field, other] = [(); 2].map(|()| Gf2mField::new(degree, modulus));
        let n = 9;
        let product = |[left, right]: [Option<(usize, &Gf2mField)>; 2]| {
            let (a, b) = (square(n, 1, &field, left), square(n, 2, &field, right));
            WORD_DOT_RUNS.set(0);
            (gemm(&a, &b), WORD_DOT_RUNS.get())
        };
        let (expected, runs) = product([None; 2]);
        assert!(runs <= 1, "{modulus:#x}");
        for place in [0, n * n / 2, n * n - 1].map(|i| Some((i, &other))) {
            for plant in [[place, None], [None, place], [place; 2]] {
                let (got, runs) = product(plant);
                assert_eq!(got, expected, "{modulus:#x} {plant:?}");
                assert_eq!(runs, 1, "{modulus:#x} {plant:?}");
            }
        }
    }
}

/// A stricter entry decides a product whichever column tile reads it.
#[test]
fn a_stricter_entry_in_any_column_tile_decides_the_product() {
    let (rows, cols) = (3, 9);
    // Tiles of at most four columns.
    let inner = crate::tuning::host_caches().l2 / (16 * size_of::<Gf2mElement>());
    let (_, tile) = crate::field::matrix::gemm_tiles::<Gf2mElement>(rows, inner, cols);
    assert!(tile <= 4);
    for (degree, modulus, _) in PRODUCT_FIELDS {
        let make = |policy| Gf2mField::new(degree, modulus).with_resources(policy);
        let [field, strict] = [Ordinary, Prohibit].map(make);
        let fill = |rows: usize, cols: usize| {
            let entry = |i: usize| field.element((i % 250 + 1) as u64);
            FieldMatrix::from_row_major(rows, cols, (0..rows * cols).map(entry).collect())
        };
        let (a, b) = (fill(rows, inner), fill(inner, cols));
        let expected = gemm(&a, &b);
        for col in 0..cols {
            let mut b = b.clone();
            b.set(
                inner / 2,
                col,
                strict.element(b.get(inner / 2, col).value()),
            );
            let got = gemm(&a, &b);
            assert_eq!(got, expected, "{modulus:#x} {col}");
            let carried = |v: &Gf2mElement| same(v, &strict.zero());
            assert!(
                got.as_data_slice().iter().all(carried),
                "{modulus:#x} {col}"
            );
        }
    }
}

#[test]
fn empty_operands_need_no_witness() {
    let field = Gf2mField::gf256();
    let empty = FieldVec::from(Vec::new());
    for (name, _, got) in operations(&empty, &empty, &field.one()) {
        assert!(got.is_empty(), "{name}");
    }
}

/// Whether `run` panics as a scalar operation on two fields does.
fn rejects(run: &dyn Fn()) -> bool {
    let Err(payload) = catch_unwind(AssertUnwindSafe(run)) else {
        return false;
    };
    let message = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied());
    assert!(message.unwrap().contains("different fields"), "{message:?}");
    true
}

/// Policies of the common and of the foreign field.
const FOREIGN_POLICIES: [(ResourcePolicy, ResourcePolicy); 5] = [
    (Ordinary, Ordinary),
    (Prepare, Prepare),
    (Prohibit, Prohibit),
    (Ordinary, Prohibit),
    (Prohibit, Ordinary),
];

/// An operand of another field panics as a scalar operation on it does, with
/// equal policies as with differing ones.
#[test]
fn a_foreign_entry_reaches_the_arithmetic() {
    for (policy, other) in FOREIGN_POLICIES {
        let field = Gf2mField::new(8, crate::gf2m::POLY_11D).with_resources(policy);
        let second = Gf2mField::new(8, crate::gf2m::POLY_11D).with_resources(policy);
        let strict = second.clone().with_resources(Prohibit);
        let foreign = Gf2mField::new(8, crate::gf2m::POLY_11B).with_resources(other);
        let c = field.element(6);
        let check = |a: &Vector, b: &Vector, in_first: bool, at: &str| {
            let n = a.len();
            let row = |v: &Vector| FieldMatrix::from_row_major(1, n, v.clone());
            let column = |v: &Vector| FieldMatrix::from_row_major(n, 1, v.clone());
            let sparse = |m: FieldMatrix<Gf2mElement>| SpFieldMatrix::from_dense(&m);
            let poly = |v: &Vector| FieldPoly::new(v.as_slice().to_vec());
            let both = || {
                let rows = [a, b].map(|v| v.as_slice().to_vec()).concat();
                FieldMatrix::from_row_major(2, n, rows.into())
            };
            let cases: [(&str, &dyn Fn()); 24] = [
                ("simd dot", &|| drop(a.simd_dot(b))),
                ("dot", &|| drop(a.dot(b))),
                ("add", &|| drop(a.add_vec(b))),
                ("sub", &|| drop(a.sub_vec(b))),
                ("mul", &|| drop(a.mul_vec(b))),
                ("axpy", &|| a.clone().axpy(&c, b)),
                ("matvec", &|| drop(row(a).matvec(b))),
                ("transposed matvec", &|| drop(column(a).matvec_transpose(b))),
                ("matrix +", &|| {
                    (&row(a) + &row(b)).evaluate_into(&mut row(a))
                }),
                ("eager matrix +", &|| drop(row(a) + row(b))),
                ("matrix -", &|| drop(&row(a) - &row(b))),
                ("matrix +=", &|| row(a).add_assign(&row(b))),
                ("matrix -=", &|| row(a).sub_assign(&row(b))),
                ("sparse matvec", &|| drop(sparse(row(a)).matvec(b))),
                ("sparse transposed matvec", &|| {
                    drop(sparse(column(a)).matvec_transpose(b))
                }),
                ("sparse matmat", &|| {
                    drop(sparse(row(a)).matmat(&two_columns(b)))
                }),
                ("sparse matmul", &|| {
                    drop(sparse(row(a)).matmul(&sparse(column(b))))
                }),
                ("poly +", &|| drop(&poly(a) + &poly(b))),
                ("poly -", &|| drop(&poly(a) - &poly(b))),
                ("poly *", &|| drop(&poly(a) * &poly(b))),
                ("poly +=", &|| poly(a).add_assign(&poly(b))),
                ("poly -=", &|| poly(a).sub_assign(&poly(b))),
                ("axpy_row down", &|| both().axpy_row(1, 0, c.clone())),
                ("axpy_row up", &|| both().axpy_row(0, 1, c.clone())),
            ];
            for (name, run) in cases {
                assert!(rejects(run), "{name} {policy:?} {other:?} {at}");
            }
            // Operations on the first operand and a factor.
            let scales: [(&str, &dyn Fn()); 6] = [
                ("scale", &|| drop(a.scale(&c))),
                ("matrix *=", &|| row(a).mul_assign(c.clone())),
                ("matrix *= one", &|| row(a).mul_assign(field.one())),
                ("scale_row", &|| row(a).scale_row(0, c.clone())),
                ("axpy_row in place", &|| row(a).axpy_row(0, 0, c.clone())),
                ("poly scale", &|| poly(a).scale(&c)),
            ];
            for (name, run) in scales {
                assert_eq!(rejects(run), in_first, "{name} {policy:?} {at}");
            }
        };
        for n in LENGTHS {
            // The second operand shares the first one's handle, or has its own
            // of the same or a stricter policy.
            for right in [&field, &second, &strict] {
                for place in places(n) {
                    let entry = |i: usize| {
                        let home = if i < n { &field } else { right };
                        let handle = if i == place { &foreign } else { home };
                        handle.element((i % n + 1 + 100 * (i / n)) as u64)
                    };
                    let (a, b) = ((0..n).map(entry).collect(), (n..2 * n).map(entry).collect());
                    check(&a, &b, place < n, &format!("{n} {place}"));
                }
            }
            let (a, b) = operands(&field, &field, n, None);
            check(
                &a,
                &operands(&foreign, &foreign, n, None).1,
                false,
                &format!("{n} whole"),
            );
            let c = foreign.element(6);
            assert!(rejects(&|| drop(a.scale(&c))), "foreign factor {n}");
            assert!(rejects(&|| a.clone().axpy(&c, &b)), "foreign factor {n}");
        }
    }
}

/// Both update forms panic on a scalar factor of another field, whatever the
/// values of the two factors, on every route.
#[test]
fn a_foreign_scalar_factor_stops_the_update_forms() {
    use crate::field::matrix::{
        gemm_axpy_into_view_diag_with_panel_threshold, gemm_axpy_into_view_with_panel_threshold,
        UnitDiag::{Implicit, Stored},
    };
    use crate::field::panel_gemm::PanelThreshold::{Generic, Structural};
    use crate::gfp::Fp;
    use crate::gfpn::QuotientField;

    fn check<F: FiniteField>(own: &dyn Fn(u64) -> F, foreign: &dyn Fn(u64) -> F, minus_one: u64) {
        let values = [0, 1, minus_one, 5];
        for n in [1, 2, 8, 9, 16, 17, 33] {
            let matrix = |salt: usize| {
                let entries = (0..n * n).map(|i| own(((i * 7 + salt) % 13) as u64));
                FieldMatrix::from_row_major(n, n, entries.collect())
            };
            let (a, b, c) = (matrix(1), matrix(2), matrix(3));
            let rejects = |alpha: &F, beta: &F, threshold, diagonals: Option<[_; 2]>| {
                let mut out = c.clone();
                let run = || {
                    let (alpha, beta) = (alpha.clone(), beta.clone());
                    let out = out.submat_mut(.., ..);
                    if let Some([left, right]) = diagonals {
                        gemm_axpy_into_view_diag_with_panel_threshold(
                            left, alpha, &a, right, &b, beta, out, threshold,
                        );
                    } else {
                        let (a, b) = (a.submat(.., ..), b.submat(.., ..));
                        gemm_axpy_into_view_with_panel_threshold(
                            alpha, &a, &b, beta, out, threshold,
                        );
                    }
                };
                catch_unwind(AssertUnwindSafe(run)).is_err()
            };
            for (x, y) in values.iter().flat_map(|&x| values.map(|y| (x, y))) {
                for threshold in [Structural, Generic] {
                    for diagonals in [None, Some([Stored; 2]), Some([Implicit; 2])] {
                        let at = format!("order {n}, {x} {y}, {threshold:?} {diagonals:?}");
                        let run = |alpha, beta| rejects(&alpha, &beta, threshold, diagonals);
                        assert!(!run(own(x), own(y)), "{at}: own factors");
                        assert!(run(foreign(x), foreign(y)), "{at}: foreign factors");
                        assert!(run(foreign(x), own(y)), "{at}: foreign alpha");
                        assert!(run(own(x), foreign(y)), "{at}: foreign beta");
                    }
                }
            }
        }
    }

    for (policy, other) in FOREIGN_POLICIES {
        let field = Gf2mField::new(8, crate::gf2m::POLY_11D).with_resources(policy);
        let foreign = Gf2mField::new(8, crate::gf2m::POLY_11B).with_resources(other);
        check(&|v| field.element(v), &|v| foreign.element(v), 1);
    }
    for (degree, own, foreign) in [
        (4, 0b10011, 0b11001),
        (16, 0x1100b, crate::gf2m::POLY_DVB_T2_16),
    ] {
        let [own, foreign] = [own, foreign].map(|modulus| Gf2mField::new(degree, modulus));
        check(&|v| own.element(v), &|v| foreign.element(v), 1);
    }
    let [own, foreign] = [2, 5].map(|constant| {
        let modulus = [constant, 0, 1].map(Fp::<13>::new).to_vec();
        QuotientField::new(Fp::<13>::new(0), FieldPoly::new(modulus)).unwrap()
    });
    check(
        &|v| own.element(vec![Fp::new(v)]).unwrap(),
        &|v| foreign.element(vec![Fp::new(v)]).unwrap(),
        12,
    );
}

type Writer = fn([&mut FieldMatrix<Gf2mElement>; 3]);

/// Every matrix form that writes into caller storage panics on a foreign entry
/// it reads, so none returns with a partially written destination.
#[test]
fn a_foreign_entry_stops_every_write_into_caller_storage() {
    use crate::field::batch_ops::{
        batch_inverse_in_place, batch_inverse_skip_zeros_in_place, batch_inverse_with_scratch,
    };
    use crate::field::matrix::{
        gemm_axpy_into_view_diag_with_panel_threshold, gemm_axpy_into_view_with_panel_threshold,
        gemm_into_view_with_panel_threshold, MatView, MatViewMut, UnitDiag,
    };
    use crate::field::panel_gemm::PanelThreshold::Structural;
    use crate::field::triangular::*;

    #[derive(Clone, Copy, PartialEq)]
    enum Read {
        None,
        Full,
        Upper,
        Lower,
        StrictLower,
    }
    use Read::{Full, Lower, StrictLower, Upper};
    impl Read {
        fn covers(self, i: usize, j: usize) -> bool {
            match self {
                Self::None => false,
                Full => true,
                Upper => i <= j,
                Lower => i >= j,
                StrictLower => i > j,
            }
        }
    }
    fn views<R>(
        [a, _, out]: [&mut FieldMatrix<Gf2mElement>; 3],
        run: impl Fn(MatView<'_, Gf2mElement>, MatViewMut<'_, Gf2mElement>) -> R,
    ) -> R {
        run(a.submat(.., ..), out.submat_mut(.., ..))
    }
    fn update(
        diagonals: [UnitDiag; 2],
        [a, b, out]: [&mut FieldMatrix<Gf2mElement>; 3],
        beta: u64,
    ) {
        let scalar = |v| a.get(1, 0).zero_like().with_raw_value(v);
        gemm_axpy_into_view_diag_with_panel_threshold(
            diagonals[0],
            scalar(6),
            &*a,
            diagonals[1],
            &*b,
            scalar(beta),
            out.submat_mut(.., ..),
            Structural,
        );
    }
    use UnitDiag::{Implicit, Stored};

    // Each writer with the cells of `a`, `b` and the destination it reads.
    let writers: [(&str, [Read; 3], Writer); 20] = [
        ("trsm_upper", [Upper, Read::None, Full], |m| {
            views(m, trsm_upper)
        }),
        ("trsm_lower", [Lower, Read::None, Full], |m| {
            views(m, trsm_lower)
        }),
        ("trsm_upper_blocked", [Upper, Read::None, Full], |m| {
            views(m, |a, b| trsm_upper_blocked(a, b, 4))
        }),
        ("trsm_lower_blocked", [Lower, Read::None, Full], |m| {
            views(m, |a, b| trsm_lower_blocked(a, b, 4))
        }),
        ("trmm_upper", [Upper, Read::None, Full], |m| {
            views(m, trmm_upper)
        }),
        ("trmm_lower", [Lower, Read::None, Full], |m| {
            views(m, trmm_lower)
        }),
        ("trtri_upper", [Read::None, Read::None, Upper], |m| {
            views(m, |_, a| trtri_upper(a))
        }),
        ("trtri_lower", [Read::None, Read::None, Lower], |m| {
            views(m, |_, a| trtri_lower(a))
        }),
        ("trtrm", [Upper, Read::None, StrictLower], |m| {
            views(m, |u, l| trtrm(l, u))
        }),
        (
            "product into view",
            [Full, Full, Read::None],
            |[a, b, out]| {
                gemm_into_view_with_panel_threshold(&*a, &*b, out.submat_mut(.., ..), Structural)
            },
        ),
        ("update of view", [Full; 3], |[a, b, out]| {
            let c = a.get(1, 0).with_raw_value(6);
            let (a, b) = (a.submat(.., ..), b.submat(.., ..));
            let out = out.submat_mut(.., ..);
            gemm_axpy_into_view_with_panel_threshold(c.clone(), &a, &b, c, out, Structural)
        }),
        ("diagonal update", [Full; 3], |m| update([Stored; 2], m, 6)),
        ("unit left update", [StrictLower, Full, Full], |m| {
            update([Implicit, Stored], m, 6)
        }),
        ("unit right update", [Full, StrictLower, Full], |m| {
            update([Stored, Implicit], m, 6)
        }),
        ("overwriting update", [Full, Full, Read::None], |m| {
            update([Stored; 2], m, 0)
        }),
        (
            "product evaluate_into",
            [Full, Full, Read::None],
            |[a, b, out]| (&*a * &*b).evaluate_into(out),
        ),
        (
            "scaled evaluate_into",
            [Full, Read::None, Read::None],
            |[a, _, out]| (&*a * a.get(1, 0).with_raw_value(6)).evaluate_into(out),
        ),
        (
            "batch_inverse_in_place",
            [Read::None, Read::None, Full],
            |[_, _, out]| batch_inverse_in_place(out.as_data_mut_slice()).unwrap(),
        ),
        (
            "batch_inverse_with_scratch",
            [Full, Read::None, Read::None],
            |[a, b, out]| {
                let (out, scratch) = (out.as_data_mut_slice(), b.as_data_mut_slice());
                batch_inverse_with_scratch(a.as_data_slice(), out, scratch).unwrap()
            },
        ),
        (
            "batch_inverse_skip_zeros_in_place",
            [Read::None, Read::None, Full],
            |[_, _, out]| batch_inverse_skip_zeros_in_place(out.as_data_mut_slice()),
        ),
    ];
    for (policy, other) in FOREIGN_POLICIES {
        let field = Gf2mField::new(8, crate::gf2m::POLY_11D).with_resources(policy);
        let foreign = Gf2mField::new(8, crate::gf2m::POLY_11B).with_resources(other);
        // Below and above the triangular base case and the packed products.
        for n in [2, 9, 17] {
            let make = |salt: usize| {
                let entry = |i| field.element((i * 7 % 250 + salt) as u64);
                FieldMatrix::from_row_major(n, n, (0..n * n).map(entry).collect())
            };
            for (name, read, run) in &writers {
                for (operand, read) in read.iter().enumerate() {
                    for (i, j) in [
                        (0, 0),
                        (n / 2, n / 2),
                        (n - 1, n - 1),
                        (0, n - 1),
                        (n - 1, 0),
                    ] {
                        // Units reach the arithmetic without a multiplication.
                        for value in [1, 6] {
                            let run = || {
                                let mut m = [make(1), make(2), make(3)];
                                m[operand].set(i, j, foreign.element(value));
                                run(m.each_mut());
                            };
                            let at = format!("{name} {policy:?} {other:?} {n} {operand} {i} {j}");
                            // A write-only or skipped foreign cell is no error.
                            if read.covers(i, j) {
                                assert!(rejects(&run), "{at} {value}");
                            }
                        }
                    }
                }
            }
        }
    }
}

fn skipped_operands() -> impl Iterator<Item = (Gf2mField, Gf2mField, Gf2mField)> {
    FOREIGN_POLICIES.into_iter().map(|(policy, other)| {
        let field = Gf2mField::new(8, crate::gf2m::POLY_11D).with_resources(policy);
        let second = Gf2mField::new(8, crate::gf2m::POLY_11D).with_resources(other);
        let foreign = Gf2mField::new(8, crate::gf2m::POLY_11B).with_resources(other);
        (field, second, foreign)
    })
}

fn check_skipped_operand(run: impl Fn(&Gf2mField, &Gf2mField)) {
    for (field, second, foreign) in skipped_operands() {
        run(&field, &second);
        assert!(rejects(&|| run(&field, &foreign)));
    }
}

#[test]
fn skipped_zero_factor_in_mul_scalar() {
    check_skipped_operand(|f, g| {
        FieldPoly::one_like(&f.one()).mul_scalar(&g.zero());
    });
}

#[test]
fn skipped_zero_factor_in_scale() {
    check_skipped_operand(|f, g| FieldPoly::one_like(&f.one()).scale(&g.zero()));
}

#[test]
fn skipped_point_in_constant_eval() {
    check_skipped_operand(|f, g| {
        FieldPoly::one_like(&f.one()).eval(&g.one());
    });
}

#[test]
fn skipped_points_in_constant_batch_eval() {
    use crate::field::poly::batch_evaluate_subproduct;

    for evaluate in [
        FieldPoly::eval_batch,
        FieldPoly::batch_evaluate,
        batch_evaluate_subproduct,
    ] {
        for (f, second, foreign) in skipped_operands() {
            let p = FieldPoly::constant(f.one());
            let got = evaluate(&p, &[second.one()]);
            assert_eq!(got, [f.one()]);
            assert_eq!(
                got[0].resource_policy(),
                f.resource_policy().meet(second.resource_policy())
            );
            assert!(rejects(&|| drop(evaluate(&p, &[foreign.one()]))));
            assert!(rejects(&|| drop(evaluate(&p, &[f.one(), foreign.zero()]))));
        }
    }
}

#[test]
fn skipped_zero_in_matrix_eval() {
    check_skipped_operand(|f, g| {
        let p = FieldPoly::new(vec![f.one(), g.zero(), f.one()]);
        p.eval_at_matrix(&FieldMatrix::new(1, 1, f.one()));
    });
}

#[test]
fn skipped_zero_leaves_the_result_in_the_operands_field() {
    for (f, _, foreign) in skipped_operands() {
        let p = FieldPoly::new(vec![f.one(), foreign.zero(), f.one()]);
        let clean = FieldPoly::new(vec![f.one(), f.zero(), f.one()]);
        let one = FieldPoly::constant(f.one());
        assert_eq!(p.div_rem(&one), clean.div_rem(&one));
        assert_eq!(p.gcd(&one), one);
        assert_eq!(&p * &one, clean);
    }
}

#[test]
fn skipped_constant_zero_cannot_supply_quotient_padding() {
    for (f, second, foreign) in skipped_operands() {
        for divisor in [
            FieldPoly::constant(f.one()),
            FieldPoly::new(vec![f.one(), f.one()]),
        ] {
            let dividend = |g: &Gf2mField| {
                FieldPoly::new(
                    std::iter::once(g.zero())
                        .chain(divisor.iter().cloned())
                        .collect(),
                )
            };
            let quotient = |g| {
                let (q, r) = dividend(g).div_rem(&divisor);
                assert_eq!(q, FieldPoly::monomial(f.one(), 1));
                assert!(r.is_zero());
                q
            };
            let policy = f.resource_policy().meet(second.resource_policy());
            assert!(quotient(&second)
                .iter()
                .all(|c| c.resource_policy() == policy));
            quotient(&foreign);
            assert!(rejects(&|| drop(&dividend(&foreign) * &divisor)));
        }
    }
}

#[test]
fn skipped_scale_of_monic_gcd() {
    check_skipped_operand(|f, g| {
        let p = FieldPoly::new(vec![f.one(), g.one(), f.one()]);
        p.gcd(&FieldPoly::zero_like(&f.one()));
    });
}

#[test]
fn skipped_unit_lead_in_gcd() {
    check_skipped_operand(|f, g| {
        let p = FieldPoly::new(vec![f.one(), g.one()]);
        FieldPoly::zero_like(&f.one()).gcd(&p);
    });
}

#[test]
fn skipped_zero_in_batch_inverse() {
    check_skipped_operand(|f, g| {
        crate::field::batch_inverse_skip_zeros(&[f.one(), g.zero()]);
    });
    check_skipped_operand(|f, g| {
        crate::field::batch_inverse_skip_zeros_in_place(&mut [f.one(), g.zero()]);
    });
}

#[test]
fn skipped_zeros_around_single_inverse() {
    check_skipped_operand(|f, g| {
        crate::field::batch_inverse_skip_zeros_in_place(&mut [f.zero(), g.one(), f.zero()]);
    });
}

/// A zero ends an ordinary batch inversion before the field check.
#[test]
fn a_zero_precedes_the_field_check_of_batch_inversion() {
    use crate::field::batch_ops::{
        batch_inverse, batch_inverse_in_place, batch_inverse_with_scratch,
    };

    for (policy, other) in FOREIGN_POLICIES {
        let field = Gf2mField::new(8, crate::gf2m::POLY_11D).with_resources(policy);
        let foreign = Gf2mField::new(8, crate::gf2m::POLY_11B).with_resources(other);
        let input = [field.element(6), field.zero(), foreign.one()];
        let [mut output, mut scratch] = [(); 2].map(|()| input.clone());
        assert_eq!(batch_inverse(&input), None);
        assert_eq!(
            batch_inverse_with_scratch(&input, &mut output, &mut scratch),
            None
        );
        let mut unchanged = input.clone();
        assert_eq!(batch_inverse_in_place(&mut unchanged), None);
        assert_eq!(unchanged, input);
    }
}

/// Dense product sums run on the lane of the resolved handle, so a scalar
/// request holds on uniform and winning handles and lapses on a losing one.
#[test]
fn dense_product_sums_take_the_lane_of_the_resolved_handle() {
    use crate::gf2m::{take_last_word_dot_lane as take_lane, WordDotLane::Portable};

    let plain = Gf2mField::new(31, 1 << 31 | 0b1001).with_resources(Prepare);
    let forced = plain.clone().with_scalar_dispatch(true);
    let strict = plain.clone().with_resources(Prohibit);
    let strict_forced = strict.clone().with_scalar_dispatch(true);
    let vector = |f: &Gf2mField| Vector::from(vec![f.element(3), f.element(5)]);
    let run = |a: &Gf2mField, b: &Gf2mField, winner: &Gf2mField| {
        let (a, b) = (vector(a), vector(b));
        let row = FieldMatrix::from_row_major(1, 2, a.clone());
        let check = |v: &Gf2mElement| {
            assert_eq!(v.value(), 20);
            assert!(same(v, &winner.zero()));
            take_lane().expect("the one-word route was not taken")
        };
        take_lane();
        let lane = check(&a.dot(&b));
        assert_eq!(check(row.matvec(&b).get(0)), lane);
        lane
    };
    let host = run(&plain, &plain, &plain);
    assert_eq!(run(&forced, &forced, &forced), Portable);
    for (a, b) in [(&plain, &strict_forced), (&strict_forced, &plain)] {
        assert_eq!(run(a, b, &strict_forced), Portable);
    }
    for (a, b) in [(&forced, &strict), (&strict, &forced)] {
        assert_eq!(run(a, b, &strict), host);
    }
}

/// Orders on both sides of the padded and packed byte products and, at 64,
/// the bit-sliced product of a wider field.
const ORDERS: [usize; 5] = [2, 9, 17, 33, 64];

/// The degree, modulus and a second modulus of the fields in matrix products.
const PRODUCT_FIELDS: [(usize, u64, u64); 2] = [
    (8, crate::gf2m::POLY_11D, crate::gf2m::POLY_11B),
    (16, crate::gf2m::POLY_DVB_T2_16, 0x1100b),
];

/// An `n × n` matrix over `field` whose entry at `place` is over `other`.
fn square(
    n: usize,
    salt: usize,
    field: &Gf2mField,
    place: Option<(usize, &Gf2mField)>,
) -> FieldMatrix<Gf2mElement> {
    let entry = |i: usize| {
        let home = place.filter(|p| p.0 == i).map_or(field, |p| p.1);
        home.element((i * 7 % 250 + salt) as u64)
    };
    FieldMatrix::from_row_major(n, n, (0..n * n).map(entry).collect())
}

type Observed = (
    crate::field::resources::TableObservations,
    Option<crate::gf2m::Gf256GemmRoute>,
    Option<crate::gf2m::WordDotLane>,
);

/// The result of `run` with the optional tables, the byte route and the word
/// lane it used on this thread.
fn observed<R>(run: impl FnOnce() -> R) -> (R, Observed) {
    use crate::gf2m::{take_last_gf256_gemm_route, take_last_word_dot_lane};
    let take = || {
        (
            take_table_observations(),
            take_last_gf256_gemm_route(),
            take_last_word_dot_lane(),
        )
    };
    take();
    (run(), take())
}

/// Whether both matrices hold the same values on the same handles.
fn identical(a: &FieldMatrix<Gf2mElement>, b: &FieldMatrix<Gf2mElement>) -> bool {
    let (left, right) = (a.as_data_slice(), b.as_data_slice());
    a == b && left.iter().zip(right).all(|(x, y)| same(x, y))
}

/// The product panics before it writes into the caller's destination.
#[test]
fn a_foreign_operand_leaves_the_product_destination_untouched() {
    for (degree, modulus, second) in PRODUCT_FIELDS {
        for (policy, other) in FOREIGN_POLICIES {
            let field = Gf2mField::new(degree, modulus).with_resources(policy);
            let foreign = Gf2mField::new(degree, second).with_resources(other);
            for n in ORDERS {
                let before = square(n, 3, &field, None);
                for operand in 0..2 {
                    for place in [0, n * n / 2, n * n - 1] {
                        let plant = |i| (i == operand).then_some((place, &foreign));
                        let a = square(n, 1, &field, plant(0));
                        let b = square(n, 2, &field, plant(1));
                        let mut out = before.clone();
                        let at = format!("{modulus:#x} {policy:?} {other:?} {n} {operand} {place}");
                        let run = AssertUnwindSafe(|| (&a * &b).evaluate_into(&mut out));
                        assert!(catch_unwind(run).is_err(), "{at}");
                        assert!(identical(&out, &before), "{at}: destination");
                        assert!(rejects(&|| drop(gemm(&a, &b))), "{at}");
                    }
                }
            }
        }
    }
}

/// A square product of several handles equals the product over the winning
/// handle in values, handles, tables, route and lane.
#[test]
fn square_products_resolve_policies_and_scalar_requests() {
    use crate::gf2m::WordDotLane;

    let policies = [Ordinary, Prepare, Prohibit];
    let choices = policies.map(|p| [(p, false), (p, true)]).concat();
    for (degree, modulus, _) in PRODUCT_FIELDS {
        let make = |&(policy, scalar): &(ResourcePolicy, bool)| {
            Gf2mField::new(degree, modulus)
                .with_resources(policy)
                .with_scalar_dispatch(scalar)
        };
        for n in ORDERS {
            // The schoolbook sum through scalar arithmetic.
            let plain = make(&(Ordinary, false));
            let [a, b] = [1, 2].map(|salt| square(n, salt, &plain, None));
            let mut expected = FieldMatrix::new(n, n, plain.zero());
            for (i, j) in (0..n).flat_map(|i| (0..n).map(move |j| (i, j))) {
                let terms = (0..n).map(|k| a.get(i, k) * b.get(k, j));
                expected.set(i, j, terms.fold(plain.zero(), |sum, x| sum + x));
            }
            for left in &choices {
                let field = make(left);
                let uniform = |f: &Gf2mField| {
                    let (a, b) = (square(n, 1, f, None), square(n, 2, f, None));
                    observed(|| gemm(&a, &b))
                };
                let (product, used) = uniform(&field);
                let at = format!("{modulus:#x} {n} {left:?}");
                assert_eq!(product, expected, "{at}");
                let entries = product.as_data_slice();
                assert!(entries.iter().all(|v| same(v, &field.zero())), "{at}");
                let byte_tables = degree == 8 && *left != (Prohibit, false) && !left.1;
                assert_eq!(used.0 != Default::default(), byte_tables, "{at}: tables");
                assert_eq!(used.1.is_some(), byte_tables, "{at}: route");
                if left.1 {
                    assert_eq!(used.2, Some(WordDotLane::Portable), "{at}: lane");
                }
                for right in &choices {
                    let other = make(right);
                    let whole = (square(n, 1, &field, None), square(n, 2, &other, None));
                    let single = [0, n * n - 1].into_iter().flat_map(|place| {
                        let place = Some((place, &other));
                        [
                            (square(n, 1, &field, place), square(n, 2, &field, None)),
                            (square(n, 1, &field, None), square(n, 2, &field, place)),
                        ]
                    });
                    for (case, (a, b)) in std::iter::once(whole).chain(single).enumerate() {
                        let at = format!("{at} {right:?} {case}");
                        let (got, mut got_used) = observed(|| gemm(&a, &b));
                        assert_eq!(got, expected, "{at}");
                        let (own, new) = (field.zero(), other.zero());
                        if left.0 == right.0 {
                            // Either handle may carry an entry of one policy.
                            let entries = got.as_data_slice();
                            let known = |v| same(v, &own) || same(v, &new);
                            assert!(entries.iter().all(known), "{at}: handle");
                            if left.0 == Prohibit || left.1 || right.1 {
                                assert_eq!(got_used.0, Default::default(), "{at}: tables");
                            }
                            continue;
                        }
                        let keeps = left.0.meet(right.0) == left.0;
                        let winner = if keeps { &field } else { &other };
                        let (product, used) = uniform(winner);
                        assert!(identical(&got, &product), "{at}: handle");
                        if used.2.is_none() {
                            // The word sum that compared the handles was discarded.
                            got_used.2 = None;
                        }
                        assert_eq!(got_used, used, "{at}: tables, route or lane");
                    }
                }
            }
        }
    }
}

/// An update does not read the entries under an implicit diagonal, whatever
/// their field and policy and whether the read operands agree in policy.
#[test]
fn entries_under_an_implicit_diagonal_change_nothing() {
    use crate::field::matrix::{gemm_axpy_into_view_diag_with_panel_threshold as update, UnitDiag};
    use crate::field::panel_gemm::PanelThreshold::Structural;
    use UnitDiag::{Implicit, Stored};

    for (degree, modulus, second) in PRODUCT_FIELDS {
        let make = |modulus, policy| Gf2mField::new(degree, modulus).with_resources(policy);
        for policy in [Ordinary, Prepare, Prohibit] {
            let field = make(modulus, policy);
            let ordinary = make(modulus, Ordinary);
            let hidden = [
                make(modulus, Prohibit),
                make(second, policy),
                make(second, Prohibit),
            ];
            for n in [2, 9, 17, 33] {
                let run = |diagonals: [UnitDiag; 2], mixed: bool, plant: [Option<_>; 2]| {
                    let mut a = square(n, 1, &field, plant[0]);
                    let b = square(n, 2, &field, plant[1]);
                    if mixed {
                        // Off the diagonal, so the update reads it.
                        a.set(n - 1, 0, ordinary.element(5));
                    }
                    let mut out = square(n, 3, &field, None);
                    let ((), used) = observed(|| {
                        update(
                            diagonals[0],
                            field.element(6),
                            &a,
                            diagonals[1],
                            &b,
                            field.element(7),
                            out.submat_mut(.., ..),
                            Structural,
                        )
                    });
                    (out, used)
                };
                for diagonals in [[Implicit, Stored], [Stored, Implicit], [Implicit; 2]] {
                    for mixed in [false, true] {
                        let (expected, expected_used) = run(diagonals, mixed, [None; 2]);
                        let winner = if mixed && policy == Prepare {
                            &ordinary
                        } else {
                            &field
                        };
                        let carried = |v| same(v, &winner.zero());
                        if policy != Ordinary {
                            assert!(expected.as_data_slice().iter().all(carried));
                        }
                        for (other, d) in hidden
                            .iter()
                            .flat_map(|f| [0, n / 2, n - 1].map(|d| (f, d)))
                        {
                            let cell = Some((d * n + d, other));
                            let plant = diagonals.map(|diag| cell.filter(|_| diag == Implicit));
                            let (got, used) = run(diagonals, mixed, plant);
                            let at = format!(
                                "{modulus:#x} {policy:?} {n} {diagonals:?} {mixed} {d} {other:?}"
                            );
                            assert!(identical(&got, &expected), "{at}");
                            assert_eq!(used, expected_used, "{at}: tables, route or lane");
                        }
                    }
                }
            }
        }
    }
}

/// An update reads a stored diagonal, so one stricter entry there decides it.
#[test]
fn a_stricter_entry_on_a_stored_diagonal_decides_an_update() {
    use crate::field::matrix::{gemm_axpy_into_view_diag_with_panel_threshold as update, UnitDiag};
    use crate::field::panel_gemm::PanelThreshold::Structural;
    use UnitDiag::{Implicit, Stored};

    for (degree, modulus, _) in PRODUCT_FIELDS {
        let make = |policy| Gf2mField::new(degree, modulus).with_resources(policy);
        let strict = make(Prohibit);
        for policy in [Ordinary, Prepare] {
            let field = make(policy);
            for n in [2, 9, 17, 33] {
                for diagonals in [[Stored; 2], [Implicit, Stored], [Stored, Implicit]] {
                    let run = |plant: [Option<_>; 2]| {
                        let a = square(n, 1, &field, plant[0]);
                        let b = square(n, 2, &field, plant[1]);
                        let mut out = square(n, 3, &field, None);
                        let ((), used) = observed(|| {
                            update(
                                diagonals[0],
                                field.element(6),
                                &a,
                                diagonals[1],
                                &b,
                                field.element(7),
                                out.submat_mut(.., ..),
                                Structural,
                            )
                        });
                        (out, used)
                    };
                    let (expected, _) = run([None; 2]);
                    for d in [0, n / 2, n - 1] {
                        for operand in (0..2).filter(|&i| diagonals[i] == Stored) {
                            let mut plant = [None; 2];
                            plant[operand] = Some((d * n + d, &strict));
                            let (got, used) = run(plant);
                            let at =
                                format!("{modulus:#x} {policy:?} {n} {diagonals:?} {operand} {d}");
                            assert_eq!(got, expected, "{at}");
                            assert_eq!(used.0, Default::default(), "{at}: tables");
                            let carried = |v| same(v, &strict.zero());
                            assert!(got.as_data_slice().iter().all(carried), "{at}: handle");
                        }
                    }
                }
            }
        }
    }
}

/// The byte hooks of elimination decline, before writing, an entry of another
/// field, policy or scalar request, and accept another handle of the same. Rows
/// of 17 end in a partial block of the handle comparison.
#[test]
fn elimination_byte_hooks_decline_entries_that_are_not_interchangeable() {
    use crate::field::matrix::UnitDiag::Stored;
    use crate::field::triangular::TriangularBlocks;
    use crate::field::triangular::TriangularOp::{Multiply, MultiplyUnitLower, Solve};
    use crate::reference::Routes;

    const BLOCKS: TriangularBlocks = TriangularBlocks { leaf: 8, panel: 0 };
    type Matrix = FieldMatrix<Gf2mElement>;
    type Hook = fn(&Matrix, &Matrix, &mut Matrix) -> bool;
    // Each hook with the operands it reads.
    let hooks: [(&str, [bool; 3], Hook); 9] = [
        ("schur", [true; 3], |a, b, out| {
            Gf2mElement::try_simd_schur_update(
                Routes::AUTOMATIC,
                &a.submat(.., ..),
                &b.submat(.., ..),
                &mut out.submat_mut(.., ..),
                None,
            )
        }),
        ("upper leaf", [true, false, true], |a, _, out| {
            let out = &mut out.submat_mut(.., ..);
            Gf2mElement::try_triangular_leaf::<true>(
                Routes::AUTOMATIC,
                &a.submat(.., ..),
                out,
                None,
                Stored,
            )
        }),
        ("lower leaf", [true, false, true], |a, _, out| {
            let out = &mut out.submat_mut(.., ..);
            Gf2mElement::try_triangular_leaf::<false>(
                Routes::AUTOMATIC,
                &a.submat(.., ..),
                out,
                None,
                Stored,
            )
        }),
        ("upper solve", [true, false, true], |a, _, out| {
            let out = &mut out.submat_mut(.., ..);
            Gf2mElement::try_packed_triangular::<true>(
                Routes::AUTOMATIC,
                Solve,
                &a.submat(.., ..),
                out,
                None,
                BLOCKS,
            )
        }),
        ("lower solve", [true, false, true], |a, _, out| {
            let out = &mut out.submat_mut(.., ..);
            Gf2mElement::try_packed_triangular::<false>(
                Routes::AUTOMATIC,
                Solve,
                &a.submat(.., ..),
                out,
                None,
                BLOCKS,
            )
        }),
        ("upper product", [true, false, true], |a, _, out| {
            let out = &mut out.submat_mut(.., ..);
            Gf2mElement::try_packed_triangular::<true>(
                Routes::AUTOMATIC,
                Multiply,
                &a.submat(.., ..),
                out,
                None,
                BLOCKS,
            )
        }),
        ("lower product", [true, false, true], |a, _, out| {
            let out = &mut out.submat_mut(.., ..);
            Gf2mElement::try_packed_triangular::<false>(
                Routes::AUTOMATIC,
                Multiply,
                &a.submat(.., ..),
                out,
                None,
                BLOCKS,
            )
        }),
        ("unit lower product", [true, false, true], |a, _, out| {
            let (a, out) = (&a.submat(.., ..), &mut out.submat_mut(.., ..));
            Gf2mElement::try_packed_triangular::<true>(
                Routes::AUTOMATIC,
                MultiplyUnitLower,
                a,
                out,
                None,
                BLOCKS,
            )
        }),
        ("panel", [false, false, true], |_, _, out| {
            let (rows, cols) = (out.rows(), out.cols());
            let mut perm: Vec<_> = (0..rows).collect();
            let cells = out.as_data_mut_slice();
            Gf2mElement::try_simd_ple_panel_base(
                crate::reference::Gf256Product::Automatic,
                cells,
                cols,
                rows,
                0,
                8,
                &mut perm,
                &mut Vec::new(),
                None,
            )
            .is_some()
        }),
    ];
    for policy in [Ordinary, Prepare] {
        let make = |modulus, policy| Gf2mField::new(8, modulus).with_resources(policy);
        let field = make(crate::gf2m::POLY_11D, policy);
        let lane = Gf2mElement::simd_ple_panel_lane(
            crate::reference::Gf256Product::Automatic,
            Some(&field.one()),
        )
        .is_some();
        let forced = field.clone().with_scalar_dispatch(true);
        let mut others = vec![
            (make(crate::gf2m::POLY_11B, policy), false),
            (forced, false),
        ];
        others.extend(
            [Ordinary, Prepare, Prohibit].map(|p| (make(crate::gf2m::POLY_11D, p), p == policy)),
        );
        for ((name, reads, hook), n) in hooks.iter().flat_map(|h| [(h, 64), (h, 17)]) {
            let inputs = |plant: Option<(usize, usize, &Gf2mField)>| {
                [0, 1, 2].map(|i| {
                    let cell = plant.filter(|p| p.0 == i).map(|p| (p.1, p.2));
                    let mut m = square(n, i + 1, &field, cell);
                    // An invertible diagonal, on the handle of its entry.
                    for d in 0..n {
                        let pivot = m.get(d, d).with_raw_value(3);
                        m.set(d, d, pivot);
                    }
                    m
                })
            };
            let [a, b, mut expected] = inputs(None);
            // A host without the panel lane declines every operand.
            let available = hook(&a, &b, &mut expected);
            assert_eq!(available, lane, "{name} {n}");
            for (other, admitted) in &others {
                for operand in (0..3).filter(|&i| reads[i]) {
                    // Diagonal cells lie in both triangles; 7 ends a panel row.
                    for place in [0, n + 1, n * n - 1, 7] {
                        let unread = match *name {
                            "lower leaf" | "lower solve" | "lower product" => {
                                operand == 0 && place == 7
                            }
                            "unit lower product" if operand == 2 => true,
                            "panel" => place == n * n - 1,
                            _ => false,
                        };
                        if unread || !admitted && place == 0 && operand == 0 {
                            // The first entry is the sample the others meet.
                            continue;
                        }
                        let [a, b, before] = inputs(Some((operand, place, other)));
                        let mut out = before.clone();
                        let at = format!("{name} {policy:?} {other:?} {operand} {place}");
                        let ran = hook(&a, &b, &mut out);
                        assert_eq!(ran, available && *admitted, "{at}");
                        if ran {
                            assert_eq!(out, expected, "{at}");
                        } else {
                            assert!(identical(&out, &before), "{at}: destination");
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn owned_and_borrowed_scalar_forms_resolve_alike() {
    type Form = Box<dyn Fn() -> Gf2mElement>;

    /// `mul_to_wide`, then the three ownership forms of `*`, `+` and `-`, in
    /// that order.
    fn forms(a: &Gf2mElement, b: &Gf2mElement) -> Vec<Form> {
        macro_rules! forms {
            ($($op:tt)*) => {
                vec![$(
                    { let (a, b) = (a.clone(), b.clone()); Box::new(move || &a $op &b) as Box<_> },
                    { let (a, b) = (a.clone(), b.clone()); Box::new(move || a.clone() $op &b) },
                    { let (a, b) = (a.clone(), b.clone()); Box::new(move || a.clone() $op b.clone()) },
                )*]
            };
        }
        let mut all: Vec<Form> = forms!(* + -);
        let (a, b) = (a.clone(), b.clone());
        all.insert(0, Box::new(move || a.mul_to_wide(&b)));
        all
    }

    let policies = [Ordinary, Prepare, Prohibit];
    for (degree, modulus) in [(8, crate::gf2m::POLY_11D), (16, 0x1100b)] {
        let make = |policy| Gf2mField::new(degree, modulus).with_resources(policy);
        let foreign = Gf2mField::new(
            degree,
            if degree == 8 {
                0x12b
            } else {
                crate::gf2m::POLY_DVB_T2_16
            },
        );
        for policy in policies {
            let left = make(policy);
            let rights = policies.map(make);
            for right in rights.iter().chain([&left]) {
                for (x, y) in [(6, 45), (0, 45), (6, 0)] {
                    let (a, b) = (left.element(x), right.element(y));
                    let expected = [&a * &left.element(y), left.element(x ^ y)];
                    let winner = if policy.meet(b.resource_policy()) == policy {
                        &a
                    } else {
                        &b
                    };
                    for (i, form) in forms(&a, &b).iter().enumerate() {
                        let got = form();
                        assert_eq!(got, expected[usize::from(i >= 4)], "form {i}");
                        assert!(same(&got, winner), "form {i}: handle");
                    }
                }
            }
            let (own, other) = (left.element(6), foreign.element(6));
            for (a, b) in [(&own, &other), (&other, &own)] {
                for (i, form) in forms(a, b).iter().enumerate() {
                    assert!(catch_unwind(AssertUnwindSafe(form)).is_err(), "form {i}");
                }
            }
        }
    }
}

/// Four entries in every row but the second, which is empty.
fn banded<V: UintExt>(
    n: usize,
    entry: impl Fn(usize, usize) -> Gf2mElement_<V>,
) -> SpFieldMatrix<Gf2mElement_<V>> {
    let columns = |i: usize| (0..4).map(move |j| (i + j * n.div_ceil(4)) % n);
    let rows = (0..n).filter(|&i| i != 1);
    let mut cells: Vec<_> = rows.flat_map(|i| columns(i).map(move |j| (i, j))).collect();
    cells.sort_unstable();
    cells.dedup();
    let triplets = cells.into_iter().map(|(i, j)| (i, j, entry(i, j)));
    SpFieldMatrix::from_coo(n, n, triplets)
}

/// The cells of all rows, computed `step` rows at a time, and the outcomes.
fn rows_in_parts<V: UintExt>(
    a: &SpFieldMatrix<Gf2mElement_<V>>,
    rhs: &[Gf2mElement_<V>],
    width: usize,
    step: usize,
) -> (Vec<Gf2mElement_<V>>, Vec<RowsOutcome>) {
    let csr = a.as_raw_parts();
    let handles = (&csr.2[0], &rhs[csr.1[0] * width]);
    let mut cells = vec![handles.0.zero_like(); a.rows() * width];
    let outcomes = cells
        .chunks_mut(step * width)
        .enumerate()
        .map(|(part, out)| {
            let start = part * step;
            let rows = start..start + out.len() / width;
            Gf2mElement_::try_one_policy_rows_unchecked(csr, rhs, width, handles, rows, out)
        })
        .collect();
    (cells, outcomes)
}

#[test]
fn row_kernel_computes_any_range_of_rows() {
    for field in [Gf2mField::new(8, 0x11d), Gf2mField::new(16, 0x1002d)] {
        check_row_ranges(&field);
    }
}

pub(super) fn check_row_ranges<V: UintExt>(field: &Gf2mField_<V>) {
    let n = 65;
    let limit = V::low_mask((field.params.m as u32).min(8)).as_u64_truncated();
    let element = |k: usize| field.element(V::from_u64(1 + (k as u64 * 37) % limit));
    let a = banded(n, |i, j| element(i * n + j));
    for width in [1, 8, 9] {
        let rhs: Vec<_> = (0..n * width).map(element).collect();
        let expected: Vec<V> = (0..n * width)
            .map(|cell| {
                let (i, c) = (cell / width, cell % width);
                let terms = a.row_iter(i).map(|(j, v)| v * &rhs[j * width + c]);
                terms.fold(V::ZERO, |sum, term| sum ^ term.value())
            })
            .collect();
        for step in [1, 2, 64, 65] {
            let (cells, outcomes) = rows_in_parts(&a, &rhs, width, step);
            assert!(cells
                .iter()
                .map(Gf2mElement_::value)
                .eq(expected.iter().copied()));
            assert!(cells
                .iter()
                .all(|cell| cell.shares_handle(&a.as_raw_parts().2[0])));
            assert!(outcomes.iter().all(|&o| o == RowsOutcome::Matched));
        }
    }
}

/// The kernel has computed almost every row when it meets the one entry that
/// decides the policy of all results.
#[test]
fn stricter_entry_in_the_last_row_and_column_decides_every_sparse_result() {
    let n = 65;
    let prepared = Gf2mField::new(8, 0x11d).with_resources(Prepare);
    prepared.element(1).prepare_resources();
    for policy in [Ordinary, Prohibit] {
        let strict = prepared.clone().with_resources(policy);
        for in_matrix in [true, false] {
            let pick = |last: bool, k: usize| {
                let field = if last { &strict } else { &prepared };
                field.element(1 + k as u64 % 255)
            };
            let entry = |i, j| pick(in_matrix && (i, j) == (n - 1, n - 1), i * n + j);
            let plain = |i, j| prepared.element(1 + (i * n + j) as u64 % 255);
            let mut cells: Vec<_> = (0..n).map(|i| (i, i)).collect();
            cells.push((n - 1, 0));
            let matrix = |entry: &dyn Fn(usize, usize) -> Gf2mElement| {
                let triplets = cells.iter().map(|&(i, j)| (i, j, entry(i, j)));
                SpFieldMatrix::from_coo(n, n, triplets)
            };
            let (a, reference) = (matrix(&entry), matrix(&plain));
            let x: Vector = (0..n).map(|k| pick(!in_matrix && k == n - 1, k)).collect();
            let y: Vector = (0..n)
                .map(|k| prepared.element(1 + k as u64 % 255))
                .collect();
            let right = |v: &Vector| {
                let triplets = v.iter().enumerate().map(|(k, e)| (k, 0, e.clone()));
                SpFieldMatrix::from_coo(n, 1, triplets)
            };
            let (b, b_reference) = (right(&x), right(&y));
            let expected = [
                reference.matvec(&y).as_slice().to_vec(),
                reference.matmat(&two_columns(&y)).as_data_slice().to_vec(),
                reference.matmul(&b_reference).as_raw_parts().2.to_vec(),
            ];

            take_table_observations();
            let (_, outcomes) = rows_in_parts(&a, x.as_slice(), 1, n - 1);
            assert_eq!(outcomes, [RowsOutcome::Matched, RowsOutcome::Mixed]);
            let results = [
                a.matvec(&x).as_slice().to_vec(),
                a.matmat(&two_columns(&x)).as_data_slice().to_vec(),
                a.matmul(&b).as_raw_parts().2.to_vec(),
            ];
            assert_eq!(take_table_observations(), Default::default());
            for (result, expected) in results.iter().zip(&expected) {
                assert_eq!(result, expected);
                assert!(result.iter().all(|v| same(v, &strict.zero())));
            }
        }
    }
}

/// A diagonal matrix and a vector of ones, whose last or first entry in
/// either operand can come from another field.
fn diagonal_pair(
    field: &Gf2mField,
    n: usize,
    in_matrix: bool,
    others: &[(usize, &Gf2mField)],
) -> (SpFieldMatrix<Gf2mElement>, Vector) {
    let pick = |here: bool, i: usize| {
        let other = others.iter().find(|&&(at, _)| here && at == i);
        other.map_or(field, |&(_, other)| other).one()
    };
    let diagonal = (0..n).map(|i| (i, i, pick(in_matrix, i)));
    let a = SpFieldMatrix::from_coo(n, n, diagonal);
    (a, (0..n).map(|i| pick(!in_matrix, i)).collect())
}

/// Entries under several handles of one policy are computed once, a stricter
/// entry has the product computed again.
#[test]
fn interchangeable_handles_keep_the_computed_rows() {
    use crate::gf2m::WORD_DOT_RUNS;
    let n = 65;
    for policy in [Ordinary, Prepare, Prohibit] {
        let make = |policy| Gf2mField::new(8, 0x11d).with_resources(policy);
        let (field, twin, strict) = (make(policy), make(policy), make(Prohibit));
        for in_matrix in [true, false] {
            for other in [&twin, &strict] {
                let (a, x) = diagonal_pair(&field, n, in_matrix, &[(n - 1, other)]);
                let kept = policy.meet(other.one().resource_policy()) == policy;
                let (runs, carrier) = if kept { (1, &field) } else { (2, other) };
                let columns = two_columns(&x);
                let products: [&dyn Fn() -> Vec<Gf2mElement>; 2] =
                    [&|| a.matvec(&x).as_slice().to_vec(), &|| {
                        a.matmat(&columns).as_data_slice().to_vec()
                    }];
                for product in products {
                    WORD_DOT_RUNS.set(0);
                    let cells = product();
                    assert_eq!(WORD_DOT_RUNS.get(), runs);
                    assert!(cells.iter().all(|v| v.is_one() || v.is_zero()));
                    assert!(cells.iter().all(|v| same(v, &carrier.zero())));
                }
            }
        }
    }
}

/// More handles than the kernel remembers, in turn within each operand.
#[test]
fn row_kernel_accepts_any_number_of_interchangeable_handles() {
    use crate::gf2m::WORD_DOT_RUNS;
    let n = 65;
    let fields: [_; 5] = std::array::from_fn(|_| Gf2mField::new(8, 0x11d));
    let element = |handle: usize, k: usize| fields[handle].element(1 + k as u64 % 255);
    let a = banded(n, |i, j| element((i + 2 * j) % 5, i * n + j));
    let x: Vector = (0..n).map(|k| element(k % 5, 7 * k)).collect();
    let reference = banded(n, |i, j| element(0, i * n + j));
    let y: Vector = (0..n).map(|k| element(0, 7 * k)).collect();
    WORD_DOT_RUNS.set(0);
    let product = a.matvec(&x);
    assert_eq!(WORD_DOT_RUNS.get(), 1);
    assert_eq!(product, reference.matvec(&y));
}

/// An entry that ends the kernel's result does so whichever acceptable handles
/// follow it, a new one included.
#[test]
fn acceptable_handles_after_a_refused_entry_change_nothing() {
    let twins: [_; 3] = std::array::from_fn(|_| Gf2mField::new(8, 0x11d));
    let x: Vector = (0..6).map(|_| twins[0].one()).collect();
    let diagonal = |refused: &Gf2mField| {
        let [first, second, third] = &twins;
        let handles = [first, second, refused, first, second, third];
        let entries = handles.iter().enumerate().map(|(i, f)| (i, i, f.one()));
        SpFieldMatrix::from_coo(6, 6, entries)
    };
    let strict = Gf2mField::new(8, 0x11d).with_resources(Prohibit);
    let product = diagonal(&strict).matvec(&x);
    assert!(product.iter().all(|v| v.is_one() && same(v, &strict.one())));
    let foreign = Gf2mField::new(8, 0x11b);
    assert!(rejects(&|| drop(diagonal(&foreign).matvec(&x))));
}

#[test]
fn row_combination_agrees_with_element_arithmetic() {
    let [field, twin] = [(); 2].map(|()| Gf2mField::new(16, 0x1002d));
    let old = Gf2mField::new(4, 0x13);
    let row = |field: &Gf2mField, n: usize, salt: u64| -> Vec<_> {
        let words = (0..n as u64).map(|k| (k * 40503 + salt) % 65536);
        words.map(|word| field.element(word)).collect()
    };
    let (alpha, beta) = (field.element(0x1234), twin.element(0xfedc));
    for n in [0, 1, 63, 64, 65] {
        let (a, b) = (row(&field, n, 3), row(&twin, n, 11));
        // The old contents of the output do not participate.
        let mut out = vec![old.one(); n];
        let terms = [(&alpha, &a[..]), (&beta, &b[..])];
        assert!(Gf2mElement::try_one_policy_combination(terms, &mut out));
        for ((v, a), b) in out.iter().zip(&a).zip(&b) {
            assert_eq!(*v, &alpha * a + &beta * b);
            assert!(same(v, &alpha));
        }
    }
    let a = row(&field, 65, 3);
    let mut out = a.clone();
    for other in [
        old,
        field.clone().with_scalar_dispatch(true),
        field.clone().with_resources(Prohibit),
    ] {
        let mut b = row(&field, 65, 11);
        let one = other.one();
        b[64] = one.clone();
        let terms = [(&alpha, &a[..]), (&beta, &b[..])];
        assert!(!Gf2mElement::try_one_policy_combination(terms, &mut out));
        let terms = [(&alpha, &a[..]), (&one, &a[..])];
        assert!(!Gf2mElement::try_one_policy_combination(terms, &mut out));
    }
    let narrow = Gf2mField_::<u32>::new(8, 0x11d).one();
    let terms = [(&narrow, std::slice::from_ref(&narrow))];
    assert!(!Gf2mElement_::try_one_policy_combination(
        terms,
        &mut [narrow.clone()]
    ));
}

/// The policy alone selects the route of a scaled sum: neither tables built
/// for the same polynomial nor earlier calls change it.
#[test]
fn scaled_sums_take_one_route_whatever_ran_before() {
    use crate::field::expr::Evaluate;
    use crate::gf2m::WORD_DOT_RUNS;
    let n = 5;
    // The element products under Prepare read logarithms through degree 16.
    for (degree, modulus, prepared_runs) in [(8, 0x11d, 0), (16, 0x1002d, 0), (17, 0x20009, n)] {
        for policy in [Ordinary, Prepare, Prohibit] {
            let field = Gf2mField::new(degree, modulus).with_resources(policy);
            let a = FieldMatrix::new(n, n, field.element(7));
            let runs = || {
                let mut out = a.clone();
                WORD_DOT_RUNS.set(0);
                (&a * field.element(3) + &a * field.element(5)).evaluate_into(&mut out);
                WORD_DOT_RUNS.get()
            };
            let fresh = runs();
            assert_eq!(fresh, if policy == Prepare { prepared_runs } else { n });
            let prepared = Gf2mField::new(degree, modulus).with_resources(Prepare);
            prepared.element(3).prepare_resources();
            field.element(3).prepare_resources();
            assert!((prepared.element(3) * prepared.element(5)).inv().is_some());
            assert!((field.element(3) * field.element(5)).inv().is_some());
            assert_eq!(runs(), fresh);
        }
    }
}

/// Whole rows of stored operands give the results of single elements, under
/// one handle, two interchangeable ones and a stricter one.
#[test]
fn stored_rows_agree_with_element_arithmetic() {
    use crate::field::expr::Evaluate;
    let field = Gf2mField::new(8, 0x11d);
    for other in [
        field.clone(),
        Gf2mField::new(8, 0x11d),
        field.clone().with_resources(Prohibit),
        field.clone().with_scalar_dispatch(true),
    ] {
        let matrix = |salt: u64, last: &Gf2mField| {
            let entry = |k: u64| if k == 24 { last } else { &field }.element((k * 53 + salt) % 256);
            FieldMatrix::from_row_major(5, 5, (0..25).map(entry).collect())
        };
        let (a, b, c) = (matrix(3, &field), matrix(90, &field), matrix(7, &other));
        let beta = field.element(0x53);
        let old = Gf2mField::new(4, 0x13).one();
        let evaluate = |write: &dyn Fn(&mut FieldMatrix<Gf2mElement>)| {
            let mut out = FieldMatrix::new(5, 5, old.clone());
            write(&mut out);
            out
        };
        let product = gemm(&a, &b);
        let results = [
            evaluate(&|out| (&a * &b + &c * beta.clone()).evaluate_into(out)),
            evaluate(&|out| (&c * beta.clone() + &a * &b).evaluate_into(out)),
            evaluate(&|out| (-&c).evaluate_into(out)),
            evaluate(&|out| (&c * beta.clone()).evaluate_into(out)),
            evaluate(&|out| (&a * beta.clone() + &c * beta.clone()).evaluate_into(out)),
        ];
        let strict = c.get(4, 4).resource_policy();
        for (i, j) in (0..5).flat_map(|i| (0..5).map(move |j| (i, j))) {
            let scaled = c.get(i, j) * &beta;
            let fused = product.get(i, j) + &scaled;
            let combined = a.get(i, j) * &beta + &scaled;
            let expected = [fused.clone(), fused, c.get(i, j), scaled, combined];
            for (result, expected) in results.iter().zip(expected) {
                assert_eq!(result.get(i, j), expected);
                assert_eq!(result.get(i, j).resource_policy(), strict);
            }
        }
    }
}

/// A foreign entry or factor fails the stored operands of a combination as it
/// fails the arithmetic on single elements.
#[test]
fn foreign_entry_fails_scaled_sums() {
    use crate::field::expr::Evaluate;
    let field = Gf2mField::new(8, 0x11d);
    let foreign = Gf2mField::new(4, 0x13);
    let good = FieldMatrix::new(3, 5, field.element(7));
    let mut bad = good.clone();
    bad.set(2, 4, foreign.one());
    let evaluate = |alpha: &Gf2mField, a: &FieldMatrix<_>, b: &FieldMatrix<_>| {
        let mut out = good.clone();
        let sum = || (a * alpha.one() + b * field.element(3)).evaluate_into(&mut out);
        catch_unwind(AssertUnwindSafe(sum)).is_ok()
    };
    assert!(evaluate(&field, &good, &good));
    assert!(!evaluate(&foreign, &good, &good));
    assert!(!evaluate(&field, &bad, &good));
    assert!(!evaluate(&field, &good, &bad));
    let mut out = good.clone();
    let scale = || (&bad * field.one()).evaluate_into(&mut out);
    assert!(catch_unwind(AssertUnwindSafe(scale)).is_err());
    let square = FieldMatrix::new(3, 3, field.element(9));
    let fused = || (&square * &good + &bad * field.one()).evaluate_into(&mut out);
    assert!(catch_unwind(AssertUnwindSafe(fused)).is_err());
}

/// An empty range tells whether the kernel runs, without reading an entry.
#[test]
fn row_kernel_probe_agrees_with_a_real_call() {
    fn outcomes<V: UintExt>(left: &Gf2mField_<V>, right: &Gf2mField_<V>) -> [RowsOutcome; 2] {
        let (row_ptr, cols) = ([0, 1], [0]);
        let (values, rhs) = ([left.one()], [right.one()]);
        let csr = (&row_ptr[..], &cols[..], &values[..]);
        let handles = (&values[0], &rhs[0]);
        let mut out = [left.zero()];
        let probe =
            Gf2mElement_::try_one_policy_rows_unchecked(csr, &rhs, 1, handles, 0..0, &mut []);
        let real =
            Gf2mElement_::try_one_policy_rows_unchecked(csr, &rhs, 1, handles, 0..1, &mut out);
        assert_eq!(out[0].is_one(), real != RowsOutcome::Declined);
        [probe, real]
    }
    use RowsOutcome::{Declined, Matched};
    let field = Gf2mField::new(8, 0x11d);
    let narrow = Gf2mField_::<u32>::new(8, 0x11d);
    assert_eq!(outcomes(&narrow, &narrow), [Matched; 2]);
    let without_kernel = Gf2mField_::<u128>::new(64, (1 << 64) | 0x1b);
    assert_eq!(outcomes(&field, &field), [Matched; 2]);
    assert_eq!(outcomes(&field, &Gf2mField::new(8, 0x11d)), [Matched; 2]);
    assert_eq!(outcomes(&without_kernel, &without_kernel), [Declined; 2]);
    for other in [
        Gf2mField::new(4, 0x13),
        field.clone().with_resources(Prohibit),
        field.clone().with_scalar_dispatch(true),
    ] {
        assert_eq!(outcomes(&field, &other), [Declined; 2]);
        assert_eq!(outcomes(&other, &field), [Declined; 2]);
    }
}

#[test]
fn foreign_entry_in_the_last_row_fails_sparse_products() {
    let (field, n) = (Gf2mField::new(8, 0x11d), 65);
    let strict = field.clone().with_resources(Prohibit);
    // All bits of a word, beyond the degree of `field`.
    let wide = Gf2mField::new(63, (1 << 63) | 3).with_resources(Prohibit);
    for foreign in [Gf2mField::new(4, 0x13), wide] {
        let last = (n - 1, &foreign);
        for others in [
            vec![last],
            vec![(0, &strict), last],
            vec![(n - 2, &strict), last],
        ] {
            for in_matrix in [true, false] {
                let (a, x) = diagonal_pair(&field, n, in_matrix, &others);
                let columns = two_columns(&x);
                let products: [&dyn Fn(); 2] =
                    [&|| drop(a.matvec(&x)), &|| drop(a.matmat(&columns))];
                for product in products {
                    let panic = catch_unwind(AssertUnwindSafe(product)).unwrap_err();
                    assert_eq!(
                        panic.downcast_ref::<&str>(),
                        Some(&"Cannot multiply elements from different fields")
                    );
                }
                let (_, outcomes) = rows_in_parts(&a, x.as_slice(), 1, n);
                let expected = if others[0].0 == 0 {
                    RowsOutcome::Declined
                } else {
                    RowsOutcome::Mixed
                };
                assert_eq!(outcomes, [expected]);
            }
        }
    }
}

/// One entry under another policy or of another field decides a sparse product
/// from every column of a block of eight, from the columns after the last
/// block, and from every stored position of a row.
#[test]
fn an_entry_in_any_column_of_a_block_decides_a_sparse_product() {
    let (n, common) = (9, Gf2mField::new(8, 0x11d));
    let strict = common.clone().with_resources(Prohibit);
    let foreign = Gf2mField::new(4, 0x13).with_resources(Prohibit);
    let row = 5;
    for width in [1, 8, 19] {
        let element = |k: usize| common.element(1 + (k as u64 * 37) % 255);
        let a = banded(n, |i, j| element(i * n + j));
        let rhs: Vec<_> = (0..n * width).map(element).collect();
        let matrix = |rhs: &[Gf2mElement]| {
            FieldMatrix::from_row_major(n, width, FieldVec::from(rhs.to_vec()))
        };
        let expected = a.matmat(&matrix(&rhs));
        let stored: Vec<usize> = a.row_iter(row).map(|(j, _)| j).collect();
        let in_rhs = (0..width).map(|column| (None, column));
        let positions: Vec<_> = in_rhs.chain(stored.iter().map(|&j| (Some(j), 0))).collect();
        for (in_matrix, column) in positions {
            for other in [&strict, &foreign] {
                // One is an element of either field.
                let replaced = |entry: &Gf2mElement| match entry.value() {
                    value if std::ptr::eq(other, &strict) => other.element(value),
                    _ => other.element(1),
                };
                let a = banded(n, |i, j| {
                    let entry = element(i * n + j);
                    if i == row && in_matrix == Some(j) {
                        replaced(&entry)
                    } else {
                        entry
                    }
                });
                let mut rhs = rhs.clone();
                if in_matrix.is_none() {
                    let cell = &mut rhs[row * width + column];
                    *cell = replaced(cell);
                }
                let (_, outcomes) = rows_in_parts(&a, &rhs, width, n);
                assert_eq!(
                    outcomes,
                    [RowsOutcome::Mixed],
                    "{width} {in_matrix:?} {column}"
                );
                let rhs = matrix(&rhs);
                take_table_observations();
                let product = catch_unwind(AssertUnwindSafe(|| a.matmat(&rhs)));
                assert_eq!(take_table_observations(), Default::default());
                match product {
                    Ok(product) => {
                        assert!(std::ptr::eq(other, &strict));
                        assert_eq!(product, expected);
                        let cells = product.as_data_slice();
                        assert!(cells.iter().all(|v| same(v, &strict.zero())));
                    }
                    Err(panic) => {
                        assert!(std::ptr::eq(other, &foreign));
                        assert_eq!(
                            panic.downcast_ref::<&str>(),
                            Some(&"Cannot multiply elements from different fields")
                        );
                    }
                }
            }
        }
    }
}

/// One entry under another policy or of another field decides a transposed
/// product from every position of either operand. No such product reads a table.
#[test]
fn an_entry_at_any_position_decides_a_transposed_product() {
    for (degree, modulus, second) in PRODUCT_FIELDS {
        for policy in [Ordinary, Prepare, Prohibit] {
            let field = Gf2mField::new(degree, modulus).with_resources(policy);
            let equal = Gf2mField::new(degree, modulus).with_resources(policy);
            let foreign = Gf2mField::new(degree, second);
            for n in [1, 2, 5] {
                let [a, b] = [1, 2].map(|salt| square(n, salt, &field, None));
                let mut expected = FieldMatrix::new(n, n, field.zero());
                for (i, j) in (0..n).flat_map(|i| (0..n).map(move |j| (i, j))) {
                    let terms = (0..n).map(|k| a.get(k, i) * b.get(k, j));
                    expected.set(i, j, terms.fold(field.zero(), |sum, x| sum + x));
                }
                for (operand, place) in (0..2 * n * n).map(|i| (i / (n * n), i % (n * n))) {
                    let at = format!("{modulus:#x} {policy:?} {n} {operand} {place}");
                    let operands = |other: &Gf2mField| {
                        let plant = |i| (i == operand).then_some((place, other));
                        (
                            square(n, 1, &field, plant(0)),
                            square(n, 2, &field, plant(1)),
                        )
                    };
                    // The destination starts under the handle of a foreign field.
                    let run = |other: &Gf2mField| {
                        let (a, b) = operands(other);
                        let mut out = FieldMatrix::new(n, n, foreign.one());
                        let ((), used) = observed(|| (a.t() * &b).evaluate_into(&mut out));
                        (out, used.0)
                    };
                    let (got, _) = run(&equal);
                    assert_eq!(got, expected, "{at}: equal field");
                    let kept = |v: &Gf2mElement| same(v, &field.zero()) || same(v, &equal.zero());
                    assert!(got.as_data_slice().iter().all(kept), "{at}: equal field");
                    for other in [Ordinary, Prepare, Prohibit] {
                        let at = format!("{at}: {other:?}");
                        let (got, tables) = run(&equal.clone().with_resources(other));
                        assert_eq!(got, expected, "{at}");
                        assert_eq!(tables, Default::default(), "{at}");
                        let policy = policy.meet(other);
                        let resolved = |v: &Gf2mElement| v.resource_policy() == policy;
                        assert!(got.as_data_slice().iter().all(resolved), "{at}");
                        let foreign = foreign.clone().with_resources(other);
                        let error = catch_unwind(AssertUnwindSafe(|| run(&foreign))).unwrap_err();
                        let text = error.downcast_ref::<&str>().copied();
                        let product = "Cannot multiply elements from different fields";
                        assert_eq!(text, Some(product), "{at}: foreign");
                    }
                }
            }
        }
    }
}

/// A `rows × cols` matrix over `field` whose values depend on `salt`.
fn filled(rows: usize, cols: usize, salt: usize, field: &Gf2mField) -> FieldMatrix<Gf2mElement> {
    let entry = |i: usize| field.element((i * 31 % 250 + salt) as u64);
    FieldMatrix::from_row_major(rows, cols, (0..rows * cols).map(entry).collect())
}

/// An entry read only by the first tiles decides the cells of all of them.
#[test]
fn an_entry_in_the_first_tile_decides_a_transposed_product() {
    let n = 9;
    // Tiles of at most four rows and columns.
    let inner = crate::tuning::host_caches().l2 / (16 * size_of::<Gf2mElement>());
    let tiles = crate::field::matrix::gemm_tiles::<Gf2mElement>(n, inner, n);
    assert!(tiles.0 <= 4 && tiles.1 <= 4);
    for (degree, modulus, second) in PRODUCT_FIELDS {
        let field = Gf2mField::new(degree, modulus);
        let strict = field.clone().with_resources(Prohibit);
        let foreign = Gf2mField::new(degree, second);
        let operands = [1, 2].map(|salt| filled(inner, n, salt, &field));
        let product = |[a, b]: &[FieldMatrix<Gf2mElement>; 2]| {
            let mut out = FieldMatrix::new(n, n, field.zero());
            (a.t() * b).evaluate_into(&mut out);
            out
        };
        let expected = product(&operands);
        for operand in 0..2 {
            let planted = |other: &Gf2mField| {
                let mut operands = operands.clone();
                let value = operands[operand].get(1, 0).value();
                operands[operand].set(1, 0, other.element(value));
                operands
            };
            let got = product(&planted(&strict));
            assert_eq!(got, expected, "{modulus:#x} {operand}");
            let carried = |v: &Gf2mElement| same(v, &strict.zero());
            assert!(
                got.as_data_slice().iter().all(carried),
                "{modulus:#x} {operand}"
            );
            let foreign = planted(&foreign);
            assert!(rejects(&|| drop(product(&foreign))));
        }
    }
}

/// The destination's own handles take no part, also when its first cell shares
/// the handle of the operands.
#[test]
fn a_transposed_product_replaces_every_destination_handle() {
    for (degree, modulus, second) in PRODUCT_FIELDS {
        let field = Gf2mField::new(degree, modulus);
        let (a, b) = (filled(4, 3, 1, &field), filled(4, 5, 2, &field));
        let mut expected = FieldMatrix::new(3, 5, field.zero());
        (a.t() * &b).evaluate_into(&mut expected);
        let mut out = FieldMatrix::new(3, 5, field.zero());
        out.set(1, 2, Gf2mField::new(degree, second).one());
        out.set(2, 4, field.clone().with_resources(Prohibit).one());
        (a.t() * &b).evaluate_into(&mut out);
        assert!(identical(&out, &expected), "{modulus:#x}");
    }
}

#[test]
fn a_transposed_product_keeps_its_addend() {
    for (degree, modulus, _) in PRODUCT_FIELDS {
        let field = Gf2mField::new(degree, modulus);
        let (a, b) = (filled(4, 3, 1, &field), filled(4, 5, 2, &field));
        let c = filled(3, 5, 3, &field);
        let mut out = FieldMatrix::new(3, 5, field.zero());
        (a.t() * &b + &c).evaluate_into(&mut out);
        for (i, j) in (0..3).flat_map(|i| (0..5).map(move |j| (i, j))) {
            let terms = (0..4).map(|k| a.get(k, i) * b.get(k, j));
            let expected = terms.fold(c.get(i, j), |sum, x| sum + x);
            assert_eq!(out.get(i, j), expected, "{modulus:#x} ({i}, {j})");
        }
    }
}

#[test]
fn wide_products_honor_a_forced_losing_operand() {
    use crate::gf2m::wide::{last_clmul_wide_lane, WideProductLane::Portable};

    let field = Gf2mField_::<u128>::new(65, (1 << 65) | (1 << 18) | 1);
    let forced = field.clone().with_scalar_dispatch(true);
    let strict = field.clone().with_resources(Prohibit);
    // An automatic product before each check replaces the lane it left.
    let automatic = || &field.element(1 << 64) * &field.element(2);
    let expected = automatic();
    for (left, right) in [(&forced, &strict), (&strict, &forced)] {
        let (a, b) = (left.element(1 << 64), right.element(2));
        automatic();
        let product = &a * &b;
        assert_eq!(last_clmul_wide_lane(), Portable);
        automatic();
        let mut sum = strict.zero();
        sum.mul_add_assign(&a, &b, &mut strict.zero());
        assert_eq!(last_clmul_wide_lane(), Portable);
        for x in [&product, &sum] {
            assert_eq!(x, &expected);
            assert!(x.shares_handle(&strict.zero()));
        }
    }
}

#[test]
fn wide_storage_accumulates_like_full_width_shift_and_reduce() {
    for (degree, tail) in [
        (1, 1),
        (63, 3),
        (64, 0x1b),
        (65, (1 << 18) | 1),
        (128, 0x87),
    ] {
        let field = Gf2mField_::<u128>::from_modulus_tail(degree, tail);
        let strict = field.clone().with_resources(Prohibit);
        let high = 1 << (degree - 1);
        let mask = field.unit_group_order();
        for a in [0, 1, high, mask] {
            for b in [0, 1, high, mask] {
                let expected = mask ^ Gf2mField_::<u128>::mul_raw(a, b, degree, tail);
                for dest in [&field, &strict] {
                    let mut sum = dest.element(mask);
                    sum.mul_add_assign(&field.element(a), &field.element(b), &mut field.zero());
                    assert_eq!(sum.value(), expected);
                    assert!(sum.shares_handle(&dest.zero()));
                }
            }
        }
    }
}

#[test]
fn copying_adopts_the_source_handle_and_accumulating_meets_all_three() {
    let ordinary = Gf2mField::gf256();
    let fields = [
        ordinary.clone(),
        Gf2mField::gf256(),
        ordinary.clone().with_resources(Prepare),
        ordinary.clone().with_resources(Prohibit),
        ordinary.clone().with_scalar_dispatch(true),
    ];
    let foreign = Gf2mField::new(4, 0x13);
    for dest in fields.iter().chain([&foreign]) {
        for source in fields.iter().chain([&foreign]) {
            let mut x = dest.element(7);
            let y = source.element(5);
            x.clone_from(&y);
            assert_eq!(x, y);
            assert!(same(&x, &y));
        }
    }
    for dest in &fields {
        for left in &fields {
            for right in &fields {
                let a = left.element(2);
                let b = right.element(3);
                let mut x = dest.element(6);
                let expected = &x + &(&a * &b);
                take_table_observations();
                x.mul_add_assign(&a, &b, &mut foreign.one());
                assert_eq!(
                    take_table_observations() == Default::default(),
                    expected.resource_policy() != Prepare
                );
                assert!(x.is_zero());
                assert!(same(&x, &expected));
            }
        }
    }
    for (a, b) in [
        (foreign.one(), ordinary.zero()),
        (foreign.zero(), foreign.one()),
        (ordinary.one(), foreign.zero()),
    ] {
        let mut x = ordinary.one();
        assert!(catch_unwind(AssertUnwindSafe(|| {
            x.mul_add_assign(&a, &b, &mut ordinary.zero());
        }))
        .is_err());
        assert_eq!(x, ordinary.one());
        assert!(same(&x, &ordinary.one()));
    }
}
