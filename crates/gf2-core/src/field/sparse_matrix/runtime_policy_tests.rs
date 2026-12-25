use super::*;
use crate::field::resources::{take_table_observations, ResourcePolicy};
use crate::gf2m::{Gf2mElement, Gf2mElement_, Gf2mField, Gf2mField_, UintExt};

fn check<V: UintExt>(entries: &[Gf2mElement_<V>], expected: &[u64], winner: &Gf2mElement_<V>) {
    assert_eq!(take_table_observations(), Default::default());
    assert_eq!(entries.len(), expected.len());
    for (element, &value) in entries.iter().zip(expected) {
        assert_eq!(element.value().as_u64_truncated(), value);
        assert!(std::ptr::eq(
            element.field_id_cell(),
            winner.field_id_cell()
        ));
    }
}

#[test]
fn products_resolve_the_last_participant_on_either_side() {
    mixed_products::<u64>(); // Word CSR hooks.
    mixed_products::<u32>(); // Per-row fallback.
}

fn mixed_products<V: UintExt>() {
    use ResourcePolicy::*;
    let prepared =
        Gf2mField_::<V>::new(8, V::from_u64(crate::gf2m::POLY_11D)).with_resources(Prepare);
    prepared.element(V::from_u64(1)).prepare_resources();
    let unused = Gf2mField_::<V>::new(4, V::from_u64(0x13))
        .with_resources(Prohibit)
        .element(V::from_u64(5));

    for policy in [Ordinary, Prohibit] {
        let winner = prepared.clone().with_resources(policy);
        let tied = prepared.clone().with_resources(policy);
        let witness = winner.zero();
        for (left, right) in [(&winner, &prepared), (&prepared, &winner), (&winner, &tied)] {
            let a = SparseFieldMatrix::from_triplets(
                3,
                3,
                [
                    (0, 0, prepared.element(V::from_u64(2))),
                    (1, 1, left.element(V::from_u64(3))),
                ],
            );
            let x = FieldVec::from(vec![
                prepared.element(V::from_u64(1)),
                right.element(V::from_u64(2)),
                unused.clone(),
            ]);
            take_table_observations();
            check(a.matvec(&x).as_slice(), &[2, 6, 0], &witness);
            check(a.matvec_transpose(&x).as_slice(), &[2, 6, 0], &witness);

            let b = FieldMatrix::from_row_major(
                3,
                2,
                vec![
                    prepared.element(V::from_u64(2)),
                    prepared.element(V::from_u64(1)),
                    prepared.element(V::from_u64(1)),
                    right.element(V::from_u64(2)),
                    unused.clone(),
                    unused.clone(),
                ]
                .into(),
            );
            check(a.matmat(&b).as_data_slice(), &[4, 2, 3, 6, 0, 0], &witness);

            // The last left entry indexes an empty right row. The last right
            // entry belongs to a row absent from every left column list.
            let a = SparseFieldMatrix::from_triplets(
                3,
                4,
                [
                    (0, 0, prepared.element(V::from_u64(2))),
                    (1, 1, left.element(V::from_u64(3))),
                    (2, 2, unused.clone()),
                ],
            );
            let b = SparseFieldMatrix::from_triplets(
                4,
                2,
                [
                    (0, 0, prepared.element(V::from_u64(1))),
                    (1, 1, right.element(V::from_u64(2))),
                    (3, 0, unused.clone()),
                ],
            );
            let c = a.matmul(&b);
            check(&c.values, &[2, 6], &witness);
            assert_eq!(c.row_ptr, [0, 1, 2, 2]);
            assert_eq!(c.col_idx, [0, 1]);
        }
    }
}

#[test]
fn sparse_rref_resolves_before_first_pivot() {
    use ResourcePolicy::*;
    let prepared = Gf2mField::new(8, crate::gf2m::POLY_11D).with_resources(Prepare);
    prepared.element(1).prepare_resources();
    let strict = prepared.clone().with_resources(Prohibit);
    let a = SparseFieldMatrix::from_triplets(
        2,
        2,
        [(0, 0, prepared.element(2)), (1, 1, strict.element(3))],
    );
    take_table_observations();
    check(&a.rref().values, &[1, 1], &strict.zero());
}

#[test]
#[should_panic(expected = "different fields")]
fn a_participating_foreign_value_still_fails_multiplication() {
    let a = SparseFieldMatrix::from_triplets(
        1,
        1,
        [(0, 0, Gf2mField::new(8, crate::gf2m::POLY_11D).element(2))],
    );
    let other = Gf2mField::new(4, 0x13).with_resources(ResourcePolicy::Prohibit);
    a.matvec(&vec![other.element(2)].into());
}

fn take_lane() -> Option<crate::gf2m::WordDotLane> {
    crate::gf2m::take_last_word_dot_lane()
}

/// Calls both raw word hooks with a three-row CSR whose third row is empty
/// and a right operand whose third row no stored column indexes.
fn raw_hooks(
    values: [&Gf2mElement; 2],
    rhs: [&Gf2mElement; 2],
    unused: &Gf2mElement,
    destinations: &[Gf2mElement; 3],
) -> [Option<Vec<Gf2mElement>>; 2] {
    let (row_ptr, cols) = ([0, 1, 2, 2], [0, 1]);
    let a = [values[0].clone(), values[1].clone()];
    let x = [rhs[0].clone(), rhs[1].clone(), unused.clone()];
    let mut y = destinations.to_vec();
    let spmv = Gf2mElement::try_simd_spmv(&row_ptr, &cols, &a, &x, &mut y).then_some(y);
    let b: Vec<_> = [rhs[0], rhs[0], rhs[0], rhs[1], unused, unused]
        .into_iter()
        .cloned()
        .collect();
    let mut c: Vec<_> = destinations.iter().chain(destinations).cloned().collect();
    let spmm = Gf2mElement::try_simd_spmm(&row_ptr, &cols, &a, &b, 3, 2, &mut c).then_some(c);
    [spmv, spmm]
}

#[test]
fn raw_word_hooks_bind_every_destination_to_the_exact_winner() {
    use ResourcePolicy::*;
    let prepared = Gf2mField::new(8, crate::gf2m::POLY_11D).with_resources(Prepare);
    prepared.element(1).prepare_resources();
    // Neither a forced nor a prohibited unused entry participates.
    let foreign = Gf2mField::new(4, 0x13)
        .with_resources(Prohibit)
        .with_scalar_dispatch(true);
    let unused = prepared
        .clone()
        .with_resources(Prohibit)
        .with_scalar_dispatch(true)
        .element(5);
    for policy in [Ordinary, Prohibit] {
        let winner = prepared.clone().with_resources(policy);
        let tied = prepared.clone().with_resources(policy);
        let destinations = [foreign.zero(), prepared.zero(), tied.zero()];
        for (left, right) in [(&winner, &prepared), (&prepared, &winner), (&winner, &tied)] {
            take_table_observations();
            take_lane();
            let [spmv, spmm] = raw_hooks(
                [&prepared.element(2), &left.element(3)],
                [&prepared.element(1), &right.element(2)],
                &unused,
                &destinations,
            );
            let lane = take_lane().expect("one-word lane");
            if cfg!(not(feature = "simd")) {
                assert_eq!(lane, crate::gf2m::WordDotLane::Portable);
            }
            let witness = winner.zero();
            check(&spmv.expect("word SpMV"), &[2, 6, 0], &witness);
            check(&spmm.expect("word SpMM"), &[2, 2, 3, 6, 0, 0], &witness);
        }
    }
}

#[test]
fn a_forced_losing_operand_takes_the_portable_word_lane() {
    use crate::gf2m::WordDotLane::Portable;
    use ResourcePolicy::*;
    let prepared = Gf2mField::new(8, crate::gf2m::POLY_11D).with_resources(Prepare);
    prepared.element(1).prepare_resources();
    let forced = prepared.clone().with_scalar_dispatch(true);
    for policy in [Ordinary, Prohibit] {
        let winner = prepared.clone().with_resources(policy);
        let destinations = [winner.zero(), winner.zero(), winner.zero()];
        for (left, right) in [(&winner, &forced), (&forced, &winner)] {
            let (a, b) = (
                [left.element(2), left.element(3)],
                [right.element(1), right.element(2)],
            );
            take_table_observations();
            take_lane();
            let hooks = raw_hooks(
                [&a[0], &a[1]],
                [&b[0], &b[1]],
                &winner.zero(),
                &destinations,
            );
            assert_eq!(take_lane(), Some(Portable));
            let [spmv, spmm] = hooks;
            check(&spmv.expect("word SpMV"), &[2, 6, 0], &winner.zero());
            check(
                &spmm.expect("word SpMM"),
                &[2, 2, 3, 6, 0, 0],
                &winner.zero(),
            );

            let a = SparseFieldMatrix::from_triplets(
                3,
                3,
                [(0, 0, a[0].clone()), (1, 1, a[1].clone())],
            );
            let x = FieldVec::from(vec![b[0].clone(), b[1].clone(), winner.zero()]);
            let rhs = FieldMatrix::from_row_major(
                3,
                2,
                vec![
                    b[0].clone(),
                    b[0].clone(),
                    b[0].clone(),
                    b[1].clone(),
                    winner.zero(),
                    winner.zero(),
                ]
                .into(),
            );
            take_table_observations();
            check(a.matvec(&x).as_slice(), &[2, 6, 0], &winner.zero());
            assert_eq!(take_lane(), Some(Portable));
            check(
                a.matmat(&rhs).as_data_slice(),
                &[2, 2, 3, 6, 0, 0],
                &winner.zero(),
            );
            assert_eq!(take_lane(), Some(Portable));
        }
    }
}
