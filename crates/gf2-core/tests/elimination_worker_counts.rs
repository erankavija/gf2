//! PLE, RREF, inverse and solve return identical factors, ranks and solutions
//! on one thread, on pools of several threads and outside a pool, over the
//! prime and GF(2^8) carriers whose hooks take the lent elimination scratch.
//! Inputs include full-rank, one-short, half-rank and zero matrices.

use gf2_core::bench_seed::field_matrix_with_rank_from_seed;
use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::{FieldIdentity, FieldVec, FiniteField, Permutation};
use gf2_core::gf2m::{Gf256, Gf2mField, Poly11d};
use gf2_core::gfp::Fp;

type Outcome<F> = (
    Permutation,
    FieldMatrix<F>,
    FieldMatrix<F>,
    (FieldMatrix<F>, usize),
    Option<FieldMatrix<F>>,
    Option<FieldVec<F>>,
);

fn outcome<F: FiniteField + FieldIdentity>(a: &FieldMatrix<F>) -> Outcome<F> {
    let (m, _) = a.shape();
    let ple = a.clone().ple();
    let (rows, l, e) = ple.into_factors();
    let rhs = FieldVec::zeros_from(m, &a.get(0, 0).zero_like());
    (rows, l, e, a.rref(), a.inv(), a.solve(&rhs))
}

fn check<F: FiniteField + FieldIdentity + Send + Sync + std::fmt::Debug>(zero: F)
where
    Outcome<F>: Send,
{
    // Orders 63, 64 and 65, and a blocked size.
    for n in [63, 64, 65, 128] {
        for rank in [n, n - 1, n / 2, 0] {
            let a = field_matrix_with_rank_from_seed(&zero, n, n, rank, 0xe11 ^ n as u64);
            let expected = outcome(&a);
            assert_eq!(a.rank(), rank);
            #[cfg(feature = "parallel")]
            for workers in [1, 2, 3, 6] {
                let pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(workers)
                    .build()
                    .unwrap();
                assert!(
                    pool.install(|| outcome(&a)) == expected,
                    "{workers} workers, order {n}, rank {rank}"
                );
            }
            assert!(outcome(&a) == expected, "order {n}, rank {rank}");
        }
    }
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
    check(Gf2mField::new(8, 0x11d).element(0));
}
