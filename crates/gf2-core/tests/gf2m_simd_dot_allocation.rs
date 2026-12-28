//! Allocation witnesses for runtime binary-field product sums across handles
//! and policies. A dot allocates nothing. A basis reduction needs only its
//! output and scratch buffers.

#![cfg(feature = "test-support")]

use gf2_core::field::resources::ResourcePolicy::{self, Ordinary, Prepare, Prohibit};
use gf2_core::field::vec::selected_dot_chunk_len;
use gf2_core::field::{FieldVec, FiniteField};
use gf2_core::gf2m::{Gf2mElement, Gf2mField};
use gf2_core::reference::Routes;
use thread_allocations::{count, CountingAllocator};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Entries `1..` over `field`, with the last one over `last`.
fn operand(n: usize, field: &Gf2mField, last: &Gf2mField) -> FieldVec<Gf2mElement> {
    (0..n)
        .map(|i| (if i + 1 == n { last } else { field }).element((i % 255 + 1) as u64))
        .collect()
}

#[test]
fn word_basis_field_checks_need_no_extra_allocation() {
    let f = Gf2mField::new(4, 0x13);
    let equal = Gf2mField::new(4, 0x13);
    let restricted = equal.clone().with_resources(Prohibit);
    for cached in [false, true] {
        let mut basis = Gf2mElement::try_make_basis_reducer(Routes::AUTOMATIC, 3).unwrap();
        let column = [f.element(3), f.one(), f.zero()];
        if cached {
            basis.push_col_with_pivot_row(&column, 0);
        } else {
            basis.push_col(&column);
        }
        let reduce = |last: &Gf2mField| {
            let v = [f.element(3), f.one(), last.one()];
            count(|| basis.reduce(&v, &[0]))
        };
        let (expected, budget) = reduce(&f);
        // Two temporary word buffers and the two returned vectors.
        assert!(budget.allocations + budget.reallocations <= 4, "{budget:?}");
        for last in [&equal, &restricted] {
            let (result, observed) = reduce(last);
            assert_eq!(result, expected);
            assert_eq!(observed, budget);
        }
    }
}

#[test]
fn no_combination_of_handles_allocates() {
    let chunk = selected_dot_chunk_len();
    // A scalar request declines the batch kernel, as a host without it does.
    for scalar in [false, true] {
        let make = |policy: ResourcePolicy| {
            Gf2mField::new(16, 0x1100b)
                .with_resources(policy)
                .with_scalar_dispatch(scalar)
        };
        let field = make(Ordinary);
        for n in [1, 2, 4, 63, 64, 65, chunk - 1, chunk + 1] {
            let a = operand(n, &field, &field);
            let expected = a.simd_dot(&a);
            for other in [field.clone(), make(Ordinary), make(Prepare), make(Prohibit)] {
                for (x, y) in [
                    (&a, operand(n, &other, &other)),
                    (&a, operand(n, &field, &other)),
                    (&operand(n, &field, &other), a.clone()),
                ] {
                    let (sum, allocated) = count(|| x.simd_dot(&y));
                    assert_eq!(sum, expected);
                    assert_eq!(
                        allocated.allocations + allocated.reallocations,
                        0,
                        "{:?}, length {n}, scalar {scalar}",
                        other.resource_policy()
                    );
                }
            }
        }
    }
}
