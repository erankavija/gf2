//! Shared field operations and worker observations for resource-policy families.

use super::carrier_families::diagonal;
use super::{take_table_observations, ResourcePolicy, TableKind, TableObservations};
use crate::field::matrix::gemm;
use crate::field::sparse_matrix::SparseFieldMatrix;
use crate::field::triangular::trsm_upper;
use crate::field::{
    batch_inverse, batch_inverse_in_place, batch_inverse_skip_zeros, batch_inverse_with_scratch,
    FieldPoly, FiniteField,
};
use rayon::ThreadPool;

/// The word boundary and one order between the panel and blocked sizes.
pub const DEFAULT_ORDERS: [usize; 6] = [0, 1, 63, 64, 65, 33];

pub trait Family {
    fn visit(&self, check: &impl Check);
}

/// Each family supplies two nonzero elements and the same encoding as its
/// portable oracle. A runtime family can supply distinct handles of one type.
/// `witness` names a table the ordinary routes must read. `None` requires
/// that they neither construct nor read any optional table.
pub trait Check {
    fn run<F: FiniteField>(
        &self,
        policy: ResourcePolicy,
        inputs: [F; 2],
        encode: fn(&F) -> u64,
        witness: Option<TableKind>,
    );
}

pub fn observe<T: Send>(
    pool: &ThreadPool,
    op: impl FnOnce() -> T + Send,
) -> (T, TableObservations) {
    take_table_observations();
    pool.broadcast(|_| take_table_observations());
    let result = pool.install(op);
    let observations = pool
        .broadcast(|_| take_table_observations())
        .into_iter()
        .fold(take_table_observations(), std::ops::Add::add);
    (result, observations)
}

pub struct Operations<'a> {
    pub pool: &'a ThreadPool,
    pub orders: &'a [usize],
    pub expected: &'a [u64],
}

impl Check for Operations<'_> {
    fn run<F: FiniteField>(
        &self,
        policy: ResourcePolicy,
        inputs: [F; 2],
        encode: fn(&F) -> u64,
        witness: Option<TableKind>,
    ) {
        let (actual, counts) = observe(self.pool, || {
            assert_eq!(inputs[0].resource_policy(), policy);
            exercise_at(self.orders, inputs, encode)
        });
        match witness.filter(|_| policy != ResourcePolicy::Prohibit) {
            Some(kind) => assert!(counts[kind].local + counts[kind].published > 0),
            None => assert_eq!(counts, TableObservations::default()),
        }
        assert_eq!(actual.len(), self.expected.len());
        for (i, (result, reference)) in actual.iter().zip(self.expected).enumerate() {
            assert_eq!(result, reference, "{policy:?}, output {i}");
        }
    }
}

/// Record every coefficient of products, inverses and batch results.
/// Solves and row reductions have prescribed results for this input.
pub fn exercise<F: FiniteField>(inputs: [F; 2], encode: fn(&F) -> u64) -> Vec<u64> {
    exercise_at(&DEFAULT_ORDERS, inputs, encode)
}

pub fn exercise_at<F: FiniteField>(
    orders: &[usize],
    [x, y]: [F; 2],
    encode: fn(&F) -> u64,
) -> Vec<u64> {
    let zero = x.zero_like();
    let one = x.one_like();
    let policy = x.resource_policy();
    let record = |v: &F| {
        assert_eq!(v.resource_policy(), policy);
        encode(v)
    };
    let mut results = Vec::new();
    for &n in orders {
        let values: Vec<_> = (0..n)
            .map(|i| if i % 2 == 0 { x.clone() } else { y.clone() })
            .collect();
        let inverses = batch_inverse(&values).unwrap();
        let mut in_place = values.clone();
        batch_inverse_in_place(&mut in_place).unwrap();
        assert_eq!(in_place, inverses);
        let mut output = vec![zero.clone(); n];
        let mut scratch = output.clone();
        batch_inverse_with_scratch(&values, &mut output, &mut scratch).unwrap();
        assert_eq!(output, inverses);
        results.extend(inverses.iter().map(record));
        let p = FieldPoly::new(vec![x.clone(), y.clone()]);
        let q = FieldPoly::new(values);
        let pq = &p * &q;
        results.extend(pq.iter().map(record));
        let (quotient, remainder) = pq.div_rem(&p);
        assert_eq!(quotient, q);
        assert!(remainder.is_zero());

        let mut a = diagonal(n, &zero, |_| x.clone());
        for i in 1..n {
            a.set(i - 1, i, y.clone());
        }
        let identity = diagonal(n, &zero, |_| one.clone());
        let product = gemm(&a, &a);
        let inverse = a.inv().unwrap();
        for i in 0..n {
            results.extend(product.row(i).iter().map(record));
            results.extend(inverse.row(i).iter().map(record));
        }
        assert_eq!(gemm(&inverse, &a), identity);
        assert_eq!(a.solve_batch(&product).unwrap(), a);
        let mut rhs = product.clone();
        trsm_upper(a.submat(.., ..), rhs.submat_mut(.., ..));
        assert_eq!(rhs, a);

        let sparse = SparseFieldMatrix::from_dense(&a);
        assert_eq!(sparse.matmat(&a), product);
        assert_eq!(
            sparse.matmul(&sparse),
            SparseFieldMatrix::from_dense(&product)
        );
        assert_eq!(sparse.rref().to_dense(), identity);
        if n > 0 {
            a.set(n - 1, n - 1, zero.clone());
            let (transform, reduced) = a.rref_with_transform();
            assert_eq!(gemm(&transform, &a), reduced);
            assert_eq!(a.rank(), n - 1);
        }
    }
    assert_eq!(
        batch_inverse_skip_zeros(&[x.clone(), zero.clone(), y.clone()]),
        [x.inv().unwrap(), zero, y.inv().unwrap()]
    );
    results
}
