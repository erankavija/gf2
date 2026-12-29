use super::*;
use crate::field::resources::{take_table_observations, ResourcePolicy};
use crate::field::FieldPoly;
use crate::gf2m::{Gf2mElement, Gf2mElement_, Gf2mField, Gf2mField_, UintExt};
use crate::gfpn::QuotientField;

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
    mixed_products(Gf2mField::new(8, crate::gf2m::POLY_11D));
    mixed_products(Gf2mField_::<u32>::new(8, 0x11d));
    mixed_products(Gf2mField_::<u128>::new(64, (1 << 64) | 0x1b));
}

fn mixed_products<V: UintExt>(field: Gf2mField_<V>) {
    use ResourcePolicy::*;
    let prepared = field.with_resources(Prepare);
    prepared.element(V::from_u64(1)).prepare_resources();
    let unused = Gf2mField_::<V>::new(4, V::from_u64(0x13))
        .with_resources(Prohibit)
        .element(V::from_u64(5));

    for policy in [Ordinary, Prohibit] {
        let winner = prepared.clone().with_resources(policy);
        let tied = prepared.clone().with_resources(policy);
        let witness = winner.zero();
        for (left, right) in [(&winner, &prepared), (&prepared, &winner), (&winner, &tied)] {
            let a = SpFieldMatrix::from_coo(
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
            let a = SpFieldMatrix::from_coo(
                3,
                4,
                [
                    (0, 0, prepared.element(V::from_u64(2))),
                    (1, 1, left.element(V::from_u64(3))),
                    (2, 2, unused.clone()),
                ],
            );
            let b = SpFieldMatrix::from_coo(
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
    let a = SpFieldMatrix::from_coo(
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
    let a = SpFieldMatrix::from_coo(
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
    let spmv = Gf2mElement::try_simd_spmv(
        (&row_ptr, &cols, &a),
        &x,
        &mut y,
        crate::reference::RowStrips::Serial,
    )
    .then_some(y);
    let b: Vec<_> = [rhs[0], rhs[0], rhs[0], rhs[1], unused, unused]
        .into_iter()
        .cloned()
        .collect();
    let mut c: Vec<_> = destinations.iter().chain(destinations).cloned().collect();
    let spmm = Gf2mElement::try_simd_spmm(
        (&row_ptr, &cols, &a),
        &b,
        2,
        &mut c,
        crate::reference::RowStrips::Serial,
    )
    .then_some(c);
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

            let a = SpFieldMatrix::from_coo(3, 3, [(0, 0, a[0].clone()), (1, 1, a[1].clone())]);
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

#[test]
fn native_rows_adopt_a_stricter_handle_from_either_operand() {
    use crate::primitive_polys::PrimitivePolynomialDatabase;

    for degree in [64, 65] {
        let modulus = if degree == 64 {
            (1 << 64) | 0x1b
        } else {
            PrimitivePolynomialDatabase::standard_u128(degree).unwrap()
        };
        let field = Gf2mField_::<u128>::new(degree, modulus);
        let strict = field.clone().with_resources(ResourcePolicy::Prohibit);
        let high = 1 << (degree - 1);
        for (left, right) in [(&field, &strict), (&strict, &field)] {
            let a = SpFieldMatrix::from_coo(1, 2, [(0, 0, left.one()), (0, 1, left.element(high))]);
            let x = FieldVec::from(vec![right.element(2); 2]);
            let b = FieldMatrix::from_row_major(2, 2, vec![right.element(2); 4].into());
            let expected = &strict.element(high) * &strict.element(2) + strict.element(2);
            let (y, c) = (a.matvec(&x), a.matmat(&b));
            for cell in y.as_slice().iter().chain(c.as_data_slice()) {
                assert_eq!(cell, &expected);
                assert!(cell.shares_handle(&expected));
            }
        }
    }
}

/// Compound operations follow the resolved handle under conflicting settings,
/// as [`Gf2mField_::with_scalar_dispatch`] documents.
#[test]
fn native_rows_take_scalar_dispatch_from_the_resolved_handle() {
    use crate::gf2m::wide::{last_clmul_wide_lane, WideProductLane::Portable};
    use crate::primitive_polys::PrimitivePolynomialDatabase;

    let modulus = PrimitivePolynomialDatabase::standard_u128(65).unwrap();
    let field = Gf2mField_::<u128>::new(65, modulus);
    let strict = field.clone().with_resources(ResourcePolicy::Prohibit);
    let high = 1 << 64;
    let expected = &strict.element(high) * &strict.element(2);
    let automatic = last_clmul_wide_lane();
    for (left, right, lane) in [
        (
            field.clone().with_scalar_dispatch(true),
            strict.clone(),
            automatic,
        ),
        (
            field.clone(),
            strict.clone().with_scalar_dispatch(true),
            Portable,
        ),
    ] {
        let a = SpFieldMatrix::from_coo(1, 1, [(0, 0, left.element(high))]);
        let x = FieldVec::from(vec![right.element(2)]);
        let b = FieldMatrix::from_row_major(1, 2, vec![right.element(2); 2].into());
        let y = a.matvec(&x);
        assert_eq!(last_clmul_wide_lane(), lane);
        let c = a.matmat(&b);
        assert_eq!(last_clmul_wide_lane(), lane);
        for cell in y.as_slice().iter().chain(c.as_data_slice()) {
            assert_eq!(cell, &expected);
            assert!(cell.shares_handle(&right.zero()));
        }
    }
}

#[test]
fn native_rows_keep_the_first_left_handle_on_policy_ties() {
    let field = || Gf2mField_::<u128>::new(64, (1 << 64) | 0x1b);
    let first = field();
    let tied = field().with_scalar_dispatch(true);
    let right = field();
    let a = SpFieldMatrix::from_coo(
        4,
        2,
        [
            (0, 0, first.one()),
            (1, 0, tied.one()),
            (1, 1, first.one()),
            (3, 1, tied.one()),
        ],
    );
    let x = FieldVec::from(vec![right.one(), right.one()]);
    let b = FieldMatrix::from_row_major(2, 2, vec![right.one(); 4].into());
    let y = a.matvec(&x);
    let product = a.matmat(&b);
    for (row, (handle, value)) in [(&first, 1), (&tied, 0), (&first, 0), (&tied, 1)]
        .into_iter()
        .enumerate()
    {
        let expected = handle.element(value);
        for cell in std::iter::once(&y.as_slice()[row])
            .chain(&product.as_data_slice()[row * 2..row * 2 + 2])
        {
            assert_eq!(cell, &expected);
            assert!(cell.shares_handle(&expected));
        }
    }
}

#[test]
fn declined_product_can_leave_dirty_cells_even_in_empty_rows() {
    let field = || Gf2mField_::<u128>::new(64, (1 << 64) | 0x1b);
    let left = field();
    let right = field();
    let stale = field();
    let strict = field().with_resources(ResourcePolicy::Prohibit);
    for stored in [false, true] {
        let a = SpFieldMatrix::from_coo(3, 1, stored.then(|| (1, 0, left.one())));
        let witness = if stored { &left } else { &right };
        for width in [1, 3] {
            for winner in [None, Some(strict.zero())] {
                let mut out = vec![stale.one(); 3 * width];
                out[0] = stale.zero();
                let rhs = vec![right.one(); width];
                for rows in [0..1, 1..3] {
                    a.runtime_rows(
                        &rhs,
                        width,
                        witness.zero(),
                        winner.as_ref(),
                        rows.start,
                        &mut out[rows.start * width..rows.end * width],
                    );
                }
                let handle = if winner.is_some() { &strict } else { witness };
                for (i, cell) in out.iter().enumerate() {
                    let expected = handle.element(u128::from(stored && i / width == 1));
                    assert_eq!(cell, &expected);
                    assert!(cell.shares_handle(&expected));
                }
            }
        }
    }
}

/// The first irreducible $x^2 + x + c$ over `base`.
fn quadratic(base: &Gf2mField) -> QuotientField<Gf2mElement> {
    (1..=255)
        .find_map(|c| {
            let modulus = FieldPoly::new(vec![base.element(c), base.one(), base.one()]);
            QuotientField::new(base.zero(), modulus).ok()
        })
        .unwrap()
}

#[test]
fn quotient_rows_read_no_table_when_one_entry_prohibits_them() {
    use ResourcePolicy::*;
    let base = Gf2mField::gf256();
    let prepared_base = base.clone().with_resources(Prepare);
    let strict_base = base.with_resources(Prohibit);
    let (prepared, strict) = (quadratic(&prepared_base), quadratic(&strict_base));
    let of = |field: &QuotientField<_>, base: &Gf2mField, c: [u64; 2]| {
        field.element(c.map(|v| base.element(v)).to_vec()).unwrap()
    };
    let loose = |c| of(&prepared, &prepared_base, c);
    let tight = |c| of(&strict, &strict_base, c);
    // Row 0 multiplies prepared operands only, row 1 is empty.
    let a = SpFieldMatrix::from_coo(3, 2, [(0, 0, loose([2, 3])), (2, 1, tight([5, 7]))]);
    let x = FieldVec::from(vec![loose([11, 13]), loose([17, 19])]);
    let b = FieldMatrix::from_row_major(
        2,
        2,
        vec![
            loose([11, 13]),
            loose([11, 13]),
            loose([17, 19]),
            loose([17, 19]),
        ]
        .into(),
    );
    let expected = [
        &tight([2, 3]) * &tight([11, 13]),
        tight([0, 0]),
        &tight([5, 7]) * &tight([17, 19]),
    ];
    take_table_observations();
    let (y, c) = (a.matvec(&x), a.matmat(&b));
    assert_eq!(take_table_observations(), Default::default());
    for (row, value) in expected.iter().enumerate() {
        for cell in
            std::iter::once(&y.as_slice()[row]).chain(&c.as_data_slice()[row * 2..row * 2 + 2])
        {
            assert_eq!(cell, value);
            assert_eq!(cell.resource_policy(), Prohibit);
        }
    }
}

#[test]
fn quotient_rows_agree_over_equal_distinct_descriptors() {
    let base = Gf2mField::gf256();
    let (first, second) = (quadratic(&base), quadratic(&base));
    let of = |field: &QuotientField<_>, c: [u64; 2]| {
        field.element(c.map(|v| base.element(v)).to_vec()).unwrap()
    };
    let a = SpFieldMatrix::from_coo(
        3,
        2,
        [
            (0, 0, of(&first, [2, 3])),
            (2, 0, of(&second, [5, 7])),
            (2, 1, of(&first, [1, 0])),
        ],
    );
    let x = FieldVec::from(vec![of(&second, [11, 13]), of(&first, [17, 19])]);
    let expected = [
        &of(&first, [2, 3]) * &of(&first, [11, 13]),
        of(&first, [0, 0]),
        &of(&first, [5, 7]) * &of(&first, [11, 13]) + of(&first, [17, 19]),
    ];
    assert_eq!(a.matvec(&x).as_slice(), &expected);
    let b = FieldMatrix::from_row_major(2, 1, x.as_slice().to_vec().into());
    assert_eq!(a.matmat(&b).as_data_slice(), &expected);
}
