//! Direct calls of the lent-scratch hooks on identical inputs with `None` and
//! with a lent part reused across shapes: acceptance and results agree, over
//! the prime and binary carriers the elimination paths lend to. The whole
//! product hooks (`try_simd_gemm_classical`, `try_simd_gemm_row_major`) have
//! their own both-modes suites in `extension_gemm_conformance` and
//! `gf256_gemm_conformance`; the owned panel hook is the extension-carrier
//! product exercised by `fused_panel_conformance`.

use gf2_core::bench_seed::{field_matrix_from_seed, field_matrix_with_rank_from_seed};
use gf2_core::field::matrix::{gemm, FieldMatrix, UnitDiag};
use gf2_core::field::{FieldIdentity, FiniteField};
use gf2_core::gf2m::{Gf256, Gf2mField, Poly11d};
use gf2_core::gfp::Fp;

const ORDERS: [usize; 5] = [0, 1, 63, 64, 65];

/// Orders and ranks: full, one short, half and zero.
fn cases() -> impl Iterator<Item = (usize, usize)> {
    ORDERS.into_iter().flat_map(|n| {
        [n, n.saturating_sub(1), n / 2, 0]
            .into_iter()
            .map(move |rank| (n, rank))
    })
}

#[derive(Default)]
struct Tally {
    accepted: usize,
}

fn check<F: FiniteField + FieldIdentity + std::fmt::Debug>(zero: F) {
    let mut part = Default::default();
    let mut tally = Tally::default();
    for (n, rank) in cases() {
        let a = field_matrix_with_rank_from_seed(&zero, n, n, rank, 0x5eed ^ n as u64);
        let b = field_matrix_from_seed(&zero, n, n, 0xb0b ^ n as u64);
        let c = field_matrix_from_seed(&zero, n, n, 0xc0c ^ n as u64);

        // Schur update: out -= a * b.
        let expected = {
            let mut e = c.clone();
            let product = gemm(&a, &b);
            for i in 0..n {
                for j in 0..n {
                    e.set(i, j, e.get(i, j) - product.get(i, j));
                }
            }
            e
        };
        let [mut without, mut with] = [c.clone(), c.clone()];
        let accepted_without = F::try_simd_schur_update(
            gf2_core::reference::Routes::AUTOMATIC,
            &a.submat(.., ..),
            &b.submat(.., ..),
            &mut without.submat_mut(.., ..),
            None,
        );
        let accepted_with = F::try_simd_schur_update(
            gf2_core::reference::Routes::AUTOMATIC,
            &a.submat(.., ..),
            &b.submat(.., ..),
            &mut with.submat_mut(.., ..),
            Some(&mut part),
        );
        assert_eq!(accepted_without, accepted_with, "Schur {n} rank {rank}");
        assert_eq!(without, with, "Schur {n} rank {rank}");
        if accepted_with {
            assert_eq!(with, expected, "Schur {n} rank {rank}");
            tally.accepted += 1;
        } else {
            assert_eq!(with, c, "declined Schur {n} rank {rank}");
        }

        // Triangular leaves, with a rank-deficient right-hand side.
        let rhs = field_matrix_with_rank_from_seed(&zero, n, n, rank, 0x77 ^ n as u64);
        for upper in [false, true] {
            let mut tri = field_matrix_from_seed(&zero, n, n, 0x1d ^ n as u64);
            for i in 0..n {
                for j in 0..n {
                    if (upper && j < i) || (!upper && j > i) {
                        tri.set(i, j, zero.zero_like());
                    } else if i == j && tri.get(i, j) == zero.zero_like() {
                        tri.set(i, j, zero.one_like());
                    }
                }
            }
            for diagonal in [UnitDiag::Stored, UnitDiag::Implicit] {
                let [mut without, mut with] = [rhs.clone(), rhs.clone()];
                let run = |b: &mut FieldMatrix<F>, loan| {
                    if upper {
                        F::try_triangular_leaf::<true>(
                            gf2_core::reference::Routes::AUTOMATIC,
                            &tri.submat(.., ..),
                            &mut b.submat_mut(.., ..),
                            loan,
                            diagonal,
                        )
                    } else {
                        F::try_triangular_leaf::<false>(
                            gf2_core::reference::Routes::AUTOMATIC,
                            &tri.submat(.., ..),
                            &mut b.submat_mut(.., ..),
                            loan,
                            diagonal,
                        )
                    }
                };
                let accepted_without = run(&mut without, None);
                let accepted_with = run(&mut with, Some(&mut part));
                let context = format!("leaf upper={upper} {diagonal:?} {n} rank {rank}");
                assert_eq!(accepted_without, accepted_with, "{context}");
                assert_eq!(without, with, "{context}");
                if !accepted_with {
                    assert_eq!(with, rhs, "declined {context}");
                } else {
                    tally.accepted += 1;
                    // The solution satisfies the system the hook was offered.
                    let mut system = tri.clone();
                    if diagonal == UnitDiag::Implicit {
                        for i in 0..n {
                            system.set(i, i, zero.one_like());
                        }
                    }
                    assert_eq!(gemm(&system, &with), rhs, "{context}");
                }
            }
        }

        // PLE panel base over the whole width.
        if n > 0 {
            let matrix = field_matrix_with_rank_from_seed(&zero, n, n, rank, 0xa11 ^ n as u64);
            let run = |loan| {
                let mut data = matrix.clone().into_row_major();
                let mut perm: Vec<usize> = (0..n).collect();
                let mut pivots = vec![];
                let rank = F::try_simd_ple_panel_base(
                    gf2_core::reference::Gf256Product::Automatic,
                    data.as_mut_slice(),
                    n,
                    n,
                    0,
                    n,
                    &mut perm,
                    &mut pivots,
                    loan,
                );
                (rank, data, perm, pivots)
            };
            let without = run(None);
            let with = run(Some(&mut part));
            assert_eq!(without, with, "panel base {n} rank {rank}");
            tally.accepted += usize::from(with.0.is_some());
        }
    }
    // On a host with the vector kernels the hooks accept somewhere in the sweep.
    #[cfg(all(feature = "simd", target_arch = "x86_64"))]
    if std::arch::is_x86_feature_detected!("avx2") {
        assert!(tally.accepted > 0, "{}", std::any::type_name::<F>());
    }
    let _ = tally;
}

#[test]
fn byte_prime() {
    check(Fp::<251>::new(0));
}

#[test]
fn medium_prime() {
    check(Fp::<65521>::new(0));
}

#[test]
fn byte_carrier() {
    check(Gf256::<Poly11d>::new(0));
}

#[test]
fn runtime_gf256() {
    check(Gf2mField::gf256().element(0));
}
