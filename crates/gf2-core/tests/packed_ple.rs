//! Packed PLE decomposition over GF(2).

use gf2_core::alg::rref::TableSchedule;
use gf2_core::reference::{BitBackend, Routes};
use gf2_core::{BitMatrix, BitVec};

#[test]
fn packed_ple_recovers_square_and_rectangular_factors_at_word_boundaries() {
    for rows in [0, 1, 63, 64, 65] {
        for cols in [0, 1, 63, 64, 65] {
            let mut a = BitMatrix::random_seeded(rows, cols, 13);
            if cols > 1 {
                for r in 0..rows {
                    a.set(r, 0, false);
                }
            }
            let f = a.clone().ple();
            let rank = f.rank();
            assert_eq!(rank, a.rank());
            let (perm, l, e) = f.into_factors();
            assert_eq!((l.rows(), l.cols()), (rows, rank));
            assert_eq!((e.rows(), e.cols()), (rank, cols));
            let le = &l * &e;
            for r in 0..rows {
                assert_eq!(a.row_words(r), le.row_words(perm.indices()[r]));
            }
            for r in 0..rank {
                assert!(l.get(r, r));
                assert!((r + 1..rank).all(|c| !l.get(r, c)));
            }
        }
    }
}

#[test]
fn packed_ple_solves_square_systems_at_word_boundaries() {
    for n in [0, 1, 63, 64, 65, 130] {
        let mut a = BitMatrix::identity(n);
        if n > 1 {
            for i in 0..(2 * n) {
                let r = i % n;
                let s = (7 * i + 1) % n;
                if r != s {
                    let source = a.row_words(s).to_vec();
                    for (dst, src) in a.row_words_mut(r).iter_mut().zip(source) {
                        *dst ^= src;
                    }
                }
            }
            a.swap_rows(0, n - 1);
        }
        let f = a.clone().ple();
        assert_eq!(&a * &f.inv().unwrap(), BitMatrix::identity(n));
        let b = BitVec::random_seeded(n, 27);
        assert_eq!(&a * &f.solve(&b).unwrap(), b);
        for k in [0, 1, 63, 64, 65] {
            let rhs = BitMatrix::random_seeded(n, k, 123);
            assert_eq!(&a * &f.solve_batch(&rhs).unwrap(), rhs);
        }
        if n > 0 {
            a.row_words_mut(0).fill(0);
            let f = a.ple();
            assert!(f.inv().is_none());
            assert!(f.solve(&b).is_none());
            assert!(f.solve_batch(&BitMatrix::zeros(n, 0)).is_none());
        }
    }
}

#[test]
fn packed_ple_inverts_dense_permuted_identity_rhs_across_stripes() {
    let n = 257;
    let a = (0..)
        .map(|seed| BitMatrix::random_seeded(n, n, seed))
        .find(|a| a.rank() == n)
        .unwrap();
    let f = a.clone().ple();
    let inverse = f.inv().unwrap();
    assert_eq!(&a * &inverse, BitMatrix::identity(n));
    assert_eq!(f.solve_batch(&BitMatrix::identity(n)), Some(inverse));
}

#[test]
fn packed_ple_factors_do_not_depend_on_the_table_width_or_backend() {
    for rows in [0, 1, 63, 64, 65] {
        for cols in [0, 1, 63, 64, 65] {
            let mut a = BitMatrix::random_seeded(rows, cols, 17);
            if cols > 1 {
                // A repeated column is dependent on its original.
                for r in 0..rows {
                    let bit = a.get(r, 0);
                    a.set(r, cols - 1, bit);
                }
            }
            let expected = a.clone().ple();
            let rank = expected.rank();
            let (perm, l, e) = expected.into_factors();
            // A zero budget keeps one table; two and four full-width tables
            // are the other first-stripe counts the default selects.
            let row_bytes = cols.div_ceil(64) * 8;
            for (bits, tables) in (1..=10).flat_map(|bits| [0, 2, 4].map(|t| (bits, t))) {
                let schedule = TableSchedule::new(bits, tables * (row_bytes << bits));
                for backend in [
                    BitBackend::Automatic,
                    BitBackend::Scalar,
                    BitBackend::SimdFrom(0),
                ] {
                    let routes = Routes::AUTOMATIC.with_bit_backend(backend);
                    let held = routes.on(&a).ple_with_schedule(schedule);
                    let case = format!("{rows}x{cols} {schedule:?} {backend:?}");
                    assert_eq!(held.rank(), rank, "{case}");
                    let (p, pl, pe) = held.into_factors();
                    assert_eq!(p.indices(), perm.indices(), "{case}");
                    assert_eq!((pl, pe), (l.clone(), e.clone()), "{case}");
                }
            }
        }
    }
}
