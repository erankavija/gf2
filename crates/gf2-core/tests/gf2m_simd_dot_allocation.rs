//! Allocation witness for `simd_dot_product`: a call allocates nothing,
//! whichever handles and policies its operands carry.

#![cfg(feature = "test-support")]

use gf2_core::field::resources::ResourcePolicy::{self, Ordinary, Prepare, Prohibit};
use gf2_core::field::vec::selected_dot_chunk_len;
use gf2_core::field::FieldVec;
use gf2_core::gf2m::{Gf2mElement, Gf2mField};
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
            let expected = a.simd_dot_product(&a);
            for other in [field.clone(), make(Ordinary), make(Prepare), make(Prohibit)] {
                for (x, y) in [
                    (&a, operand(n, &other, &other)),
                    (&a, operand(n, &field, &other)),
                    (&operand(n, &field, &other), a.clone()),
                ] {
                    let (sum, allocated) = count(|| x.simd_dot_product(&y));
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
