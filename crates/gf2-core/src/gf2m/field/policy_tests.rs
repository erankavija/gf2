//! Handle resolution of bulk operations with one differing entry.

use super::*;
use crate::field::expr::Evaluate;
use crate::field::matrix::FieldMatrix;
use crate::field::poly::FieldPoly;
use crate::field::resources::take_table_observations;
use crate::field::sparse_matrix::SparseFieldMatrix;
use crate::field::{FieldVec, FiniteField};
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

/// The operations over two equal-length vectors and a scalar, each with the
/// entries it reads in written order.
fn operations(
    a: &Vector,
    b: &Vector,
    c: &Gf2mElement,
) -> Vec<(&'static str, Vec<Gf2mElement>, Vector)> {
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
    out.push(("dot_product", ab.clone(), one(a.dot_product(b))));
    out.push(("simd_dot_product", ab.clone(), one(a.simd_dot_product(b))));
    out.push(("matvec", ab.clone(), row(a).matvec(b)));
    let sparse = SparseFieldMatrix::from_dense(&row(a));
    out.push(("sparse matvec", ab.clone(), sparse.matvec(b)));
    let product = sparse.matmat(&two_columns(b));
    out.push(("sparse matmat", ab.clone(), one(product.get(0, 1).clone())));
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

#[test]
fn one_differing_entry_rebinds_every_result() {
    for (degree, modulus) in [(8, 0x11d), (16, 0x1100b)] {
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
                    for ((name, inputs, got), (_, _, expected)) in mixed.iter().zip(&uniform) {
                        assert_eq!(got, expected, "{name} {n} {place}");
                        let policies = inputs.iter().map(FiniteField::resource_policy);
                        let strictest = policies.reduce(ResourcePolicy::meet).unwrap();
                        let winner = inputs
                            .iter()
                            .find(|v| v.resource_policy() == strictest)
                            .unwrap();
                        assert!(
                            got.iter().all(|v| same(v, winner)),
                            "{name} {n} {place}: handle"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn distinct_handles_of_one_policy_are_not_rebound() {
    for (degree, modulus) in [(8, 0x11d), (16, 0x1100b)] {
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

#[test]
fn empty_operands_need_no_witness() {
    let field = Gf2mField::gf256();
    let empty = FieldVec::from(Vec::new());
    for (name, _, got) in operations(&empty, &empty, &field.one()) {
        assert!(got.is_empty(), "{name}");
    }
}

#[test]
fn a_foreign_entry_reaches_the_arithmetic() {
    let field = Gf2mField::new(8, 0x11d);
    for policy in [Ordinary, Prohibit] {
        let foreign = Gf2mField::new(8, 0x11b).with_resources(policy);
        for n in LENGTHS {
            for place in places(n) {
                let (a, b) = operands(&field, &foreign, n, Some(place));
                let c = field.element(6);
                let rejects = |run: &dyn Fn()| catch_unwind(AssertUnwindSafe(run)).is_err();
                assert!(rejects(&|| drop(a.dot_product(&b))), "dot {n} {place}");
                assert!(rejects(&|| drop(a.add_vec(&b))), "add {n} {place}");
                assert!(rejects(&|| drop(a.mul_vec(&b))), "mul {n} {place}");
                assert!(rejects(&|| a.clone().axpy(&c, &b)), "axpy {n} {place}");
                let row = FieldMatrix::from_row_major(1, n, a.clone());
                assert!(rejects(&|| drop(row.matvec(&b))), "matvec {n} {place}");
                let sum = || {
                    row.clone()
                        .add_assign(&FieldMatrix::from_row_major(1, n, b.clone()))
                };
                assert!(rejects(&sum), "matrix += {n} {place}");
                let sparse = SparseFieldMatrix::from_dense(&row);
                assert!(rejects(&|| drop(sparse.matvec(&b))), "spmv {n} {place}");
                let rhs = two_columns(&b);
                assert!(rejects(&|| drop(sparse.matmat(&rhs))), "spmm {n} {place}");
                assert_eq!(rejects(&|| drop(a.scale(&c))), place < n);
            }
        }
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
        let lane = check(&a.dot_product(&b));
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
