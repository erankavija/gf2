//! Allocation witness for the `FieldMatrix` compound assignments: `+=`, `-=`
//! and `*=` allocate nothing over fixed-size fields and over a quotient of one.

#![cfg(feature = "test-support")]

use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::{FieldPoly, FieldVec, FiniteField};
use gf2_core::gf2m::{Gf256, Poly11d};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{QuotientElement, QuotientField};
use thread_allocations::{count, CountingAllocator};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn assert_no_allocation<F: FiniteField>(element: impl Fn(u64) -> F) {
    let (rows, cols) = (17, 65);
    let data = |seed: u64| -> FieldVec<F> {
        (0..(rows * cols) as u64)
            .map(|i| element(i * 7 + seed))
            .collect()
    };
    let mut a = FieldMatrix::from_row_major(rows, cols, data(1));
    let b = FieldMatrix::from_row_major(rows, cols, data(2));
    let factor = element(3);

    let ((), add) = count(|| a += &b);
    let ((), sub) = count(|| a -= &b);
    let ((), mul) = count(|| a *= factor);

    for (name, counts) in [("+=", add), ("-=", sub), ("*=", mul)] {
        assert_eq!(counts.allocations + counts.reallocations, 0, "{name}");
    }
}

#[test]
fn compound_assignments_do_not_allocate_over_a_word_prime_field() {
    assert_no_allocation(Fp::<251>::new);
}

#[test]
fn compound_assignments_do_not_allocate_over_gf256() {
    assert_no_allocation(|v| Gf256::<Poly11d>::new(v as u8));
}

fn quotient<const P: u64>(modulus: &[u64]) -> impl Fn(u64) -> QuotientElement<Fp<P>> {
    let field = QuotientField::new(
        Fp::<P>::new(0),
        FieldPoly::new(modulus.iter().copied().map(Fp::new).collect()),
    )
    .unwrap();
    let degree = modulus.len() - 1;
    move |v| {
        field
            .element(
                (0..degree as u64)
                    .map(|i| Fp::new(v * 5 + i * 3 + 1))
                    .collect(),
            )
            .unwrap()
    }
}

#[test]
fn compound_assignments_do_not_allocate_over_a_quotient_of_a_prime_field() {
    assert_no_allocation(quotient::<7>(&[1, 0, 1]));
    assert_no_allocation(quotient::<5>(&[1, 1, 0, 1]));
    assert_no_allocation(quotient::<2>(&[1, 1, 0, 1, 1, 0, 0, 0, 1]));
}
