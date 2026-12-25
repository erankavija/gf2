//! Extension presentations and their packed powers under the shared
//! resource-policy contract.

use super::operations::{self, observe, Check, Operations};
use super::prime::Cubic;
use super::{
    take_table_observations, Ordinary, Prepare, Prohibit, ResourceMarker, ResourcePolicy,
    TableCounts, TableKind, TableObservations, Wide,
};
use crate::core_tuning as support;
use crate::field::matrix::{gemm, FieldMatrix};
use crate::field::sparse_matrix::SparseFieldMatrix;
use crate::field::{
    ConstField, FieldIdentity, FieldPoly, FieldVec, FiniteField, PresentationCoordinates,
};
use crate::gf2m::wide_config::WordConfig;
use crate::gf2m::{Gf2mElement, Gf2mField};
use crate::gfp::Fp;
use crate::gfpn::{
    ConstQuotient, ConstQuotientConfig, CubicExt, ExtConfig, QuadraticExt, QuotientElement,
    QuotientField,
};
use rayon::{ThreadPool, ThreadPoolBuilder};
use std::marker::PhantomData;
use std::ops::{Add, AddAssign, Div, Mul, MulAssign, Neg, Sub, SubAssign};
use std::sync::Barrier;
use TableKind::{MatrixLogs, PackedPowers};

/// The arithmetic of `F` without coordinates or batch hooks, so every
/// operation takes the generic route.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Plain<F>(F);

macro_rules! plain_op {
    ($trait:ident, $method:ident) => {
        impl<F: FiniteField> $trait for Plain<F> {
            type Output = Self;
            fn $method(self, rhs: Self) -> Self {
                Self(self.0.$method(rhs.0))
            }
        }
        impl<F: FiniteField> $trait<&Self> for Plain<F> {
            type Output = Self;
            fn $method(self, rhs: &Self) -> Self {
                Self(self.0.$method(&rhs.0))
            }
        }
    };
}
plain_op!(Add, add);
plain_op!(Sub, sub);
plain_op!(Mul, mul);
plain_op!(Div, div);

macro_rules! plain_assign {
    ($trait:ident, $method:ident) => {
        impl<F: FiniteField> $trait<&Self> for Plain<F> {
            fn $method(&mut self, rhs: &Self) {
                self.0.$method(&rhs.0);
            }
        }
    };
}
plain_assign!(AddAssign, add_assign);
plain_assign!(SubAssign, sub_assign);
plain_assign!(MulAssign, mul_assign);

impl<F: FiniteField> AddAssign for Plain<F> {
    fn add_assign(&mut self, rhs: Self) {
        self.0 += rhs.0;
    }
}
impl<F: FiniteField> Neg for Plain<F> {
    type Output = Self;
    fn neg(self) -> Self {
        Self(-self.0)
    }
}

impl<F: FiniteField> FiniteField for Plain<F> {
    type Characteristic = F::Characteristic;
    type Wide = F::Wide;
    fn characteristic(&self) -> Self::Characteristic {
        self.0.characteristic()
    }
    fn extension_degree(&self) -> usize {
        self.0.extension_degree()
    }
    fn is_zero(&self) -> bool {
        self.0.is_zero()
    }
    fn is_one(&self) -> bool {
        self.0.is_one()
    }
    fn inv(&self) -> Option<Self> {
        self.0.inv().map(Self)
    }
    fn zero_like(&self) -> Self {
        Self(self.0.zero_like())
    }
    fn one_like(&self) -> Self {
        Self(self.0.one_like())
    }
    fn to_wide(&self) -> Self::Wide {
        self.0.to_wide()
    }
    fn mul_to_wide(&self, rhs: &Self) -> Self::Wide {
        self.0.mul_to_wide(&rhs.0)
    }
    fn reduce_wide(wide: &Self::Wide) -> Self {
        Self(F::reduce_wide(wide))
    }
    fn max_unreduced_additions() -> usize {
        F::max_unreduced_additions()
    }
}

/// One presentation with a table, constructible under each policy.
pub(super) trait Carrier {
    type Element<M: ResourceMarker>: FiniteField;
    /// Presentations with packed powers, this field included, down to the base.
    const LEVELS: usize;
    /// Whether the type fixes the field, so all policies share its table.
    const TYPE_FIXED: bool = true;
    /// Matrix orders of the shared operation list.
    const ORDERS: &'static [usize] = &operations::DEFAULT_ORDERS;
    /// Runtime carriers construct a new descriptor on every call.
    fn one<M: ResourceMarker>() -> Self::Element<M>;
}

macro_rules! type_fixed {
    ($name:ident, $levels:literal, $element:ty) => {
        pub(super) struct $name;
        impl Carrier for $name {
            type Element<M: ResourceMarker> = $element;
            const LEVELS: usize = $levels;
            fn one<M: ResourceMarker>() -> Self::Element<M> {
                ConstField::one()
            }
        }
    };
}

// i² = 2 over GF(3).
pub(super) struct Nine<M>(PhantomData<M>);
impl<M: ResourceMarker> ExtConfig for Nine<M> {
    type BaseField = Fp<3, M>;
    const NON_RESIDUE: Fp<3, M> = Fp::new(2);
}
// 1 + i generates the multiplicative group of GF(9), so it has no root there.
pub(super) struct EightyOne<M>(PhantomData<M>);
impl<M: ResourceMarker> ExtConfig for EightyOne<M> {
    type BaseField = QuadraticExt<Nine<M>>;
    const NON_RESIDUE: Self::BaseField = QuadraticExt::new(Fp::new(1), Fp::new(1));
}
// x³ + 2x + 1 has no root in GF(3).
pub(super) struct TwentySeven<M>(PhantomData<M>);
impl<M: ResourceMarker> ConstQuotientConfig<3> for TwentySeven<M> {
    type BaseField = Fp<3, M>;
    const MODULUS: [Fp<3, M>; 3] = [Fp::new(1), Fp::new(2), Fp::new(0)];
}
// GF(16) by x⁴ + x + 1, then y² + y + x³: x³ has absolute trace one.
type Sixteen<M> = Wide<WordConfig<4, 3>, M>;
pub(super) struct TwoFiftySix<M>(PhantomData<M>);
impl<M: ResourceMarker> ConstQuotientConfig<2> for TwoFiftySix<M> {
    type BaseField = Sixteen<M>;
    const MODULUS: [Sixteen<M>; 2] = [
        Wide::from_words_unchecked([8]),
        Wide::from_words_unchecked([1]),
    ];
}

type_fixed!(Cube, 1, CubicExt<Cubic<M>>);
type_fixed!(Nested, 2, QuadraticExt<EightyOne<M>>);
type_fixed!(Quotient, 1, ConstQuotient<3, TwentySeven<M>>);
type_fixed!(BinaryQuotient, 1, ConstQuotient<2, TwoFiftySix<M>>);

pub(super) fn runtime<F: FieldIdentity>(zero: F, modulus: Vec<F>) -> QuotientElement<F> {
    QuotientField::new(zero, FieldPoly::new(modulus))
        .unwrap()
        .indeterminate()
        .one_like()
}

pub(super) struct RuntimeQuotient;
impl Carrier for RuntimeQuotient {
    type Element<M: ResourceMarker> = QuotientElement<Fp<3, M>>;
    const LEVELS: usize = 1;
    const TYPE_FIXED: bool = false;
    fn one<M: ResourceMarker>() -> Self::Element<M> {
        runtime(Fp::zero(), [1, 2, 0, 1].map(Fp::new).to_vec())
    }
}

/// GF(3⁴) as a runtime quadratic over a runtime quadratic.
pub(super) struct RuntimeNested;
impl Carrier for RuntimeNested {
    type Element<M: ResourceMarker> = QuotientElement<QuotientElement<Fp<3, M>>>;
    const LEVELS: usize = 2;
    const TYPE_FIXED: bool = false;
    // Nested runtime arithmetic allocates for each product.
    const ORDERS: &'static [usize] = &[0, 1, 5, 33];
    fn one<M: ResourceMarker>() -> Self::Element<M> {
        let one = runtime(Fp::<3, M>::zero(), [1, 0, 1].map(Fp::new).to_vec());
        // t² − (1 + i), with −(1 + i) = 2 + 2i.
        let constant = element(&one, 8);
        runtime(
            one.zero_like(),
            vec![constant, one.zero_like(), one.clone()],
        )
    }
}

pub(super) struct RuntimeBinary;
impl Carrier for RuntimeBinary {
    type Element<M: ResourceMarker> = QuotientElement<Gf2mElement>;
    const LEVELS: usize = 1;
    const TYPE_FIXED: bool = false;
    fn one<M: ResourceMarker>() -> Self::Element<M> {
        let base = Gf2mField::new(4, 0b10011).with_resources(M::POLICY);
        runtime(base.element(0), [8, 1, 1].map(|v| base.element(v)).to_vec())
    }
}

/// The element whose canonical base-`p` index is `index`, in the field of `one`.
pub(super) fn element<F: FiniteField>(one: &F, mut index: u64) -> F {
    let codec = one.presentation_coordinates().unwrap();
    let digits: Vec<_> = (0..codec.degree())
        .map(|_| {
            let digit = index % codec.characteristic();
            index /= codec.characteristic();
            digit
        })
        .collect();
    let mut value = one.zero_like();
    codec.decode(&mut value, &digits);
    value
}

pub(super) fn code<F: FiniteField>(value: &F) -> u64 {
    let codec = value.presentation_coordinates().unwrap();
    codec.encode_u16_unchecked(value).unwrap().into()
}

/// Products and reductions at the word boundary, with the complete CSR
/// structure of each sparse result.
fn structured<F: FiniteField>(value: impl Fn(u64) -> F, encode: fn(&F) -> u64) -> Vec<u64> {
    fn csr<F: FiniteField>(m: &SparseFieldMatrix<F>, encode: fn(&F) -> u64) -> Vec<u64> {
        let (rows, cols, values) = m.as_raw_parts();
        let indices = rows.iter().chain(cols).map(|&i| i as u64);
        indices.chain(values.iter().map(encode)).collect()
    }
    let mut out = Vec::new();
    for n in [1, 5, 65] {
        let entry = |i: usize, j: usize| value((7 * i + 3 * j + i * j) as u64 % 8 + 1);
        let mut triplets: Vec<_> = (0..n).map(|i| (i, i, entry(i, i))).collect();
        triplets.extend((1..n).map(|i| (i - 1, i, entry(i - 1, i))));
        let a = SparseFieldMatrix::from_triplets(n, n, triplets.iter().cloned());
        // [A | A] · [I; D] with D = diag(−1, 1, −1, …) cancels every even
        // column of A to structural zeros.
        let doubled = triplets
            .iter()
            .flat_map(|(i, j, v)| [(*i, *j, v.clone()), (*i, n + j, v.clone())]);
        let one = value(1);
        let signs = (0..n).flat_map(|i| {
            let sign = if i % 2 == 0 {
                -one.clone()
            } else {
                one.clone()
            };
            [(i, i, one.clone()), (n + i, i, sign)]
        });
        let cancelled = SparseFieldMatrix::from_triplets(n, 2 * n, doubled)
            .matmul(&SparseFieldMatrix::from_triplets(2 * n, n, signs));
        assert!(cancelled.as_raw_parts().1.iter().all(|j| j % 2 == 1));
        out.extend(csr(&cancelled, encode));
        out.extend(csr(&a.matmul(&a), encode));
        out.extend(csr(&a.rref(), encode));

        let entries: Vec<_> = (0..3 * n).map(|i| value(i as u64 % 9)).collect();
        let x: FieldVec<F> = entries[..n].iter().cloned().collect();
        let block = FieldMatrix::from_row_major(n, 3, entries.into());
        out.extend(a.matvec(&x).as_slice().iter().map(encode));
        for product in [a.matmat(&block), gemm(&a.to_dense(), &block)] {
            out.extend(product.as_data_slice().iter().map(encode));
        }
    }
    out
}

fn case<C: Carrier, M: ResourceMarker>(one: &C::Element<M>, operations: &Operations) {
    operations.run(
        M::POLICY,
        [2, 5].map(|i| element(one, i)),
        code,
        Some(PackedPowers),
    );
}

/// Packed-power observations without a probe of an unpublished slot, a
/// construction or a lock. Only a new matrix over a runtime field clones a
/// reference to the table, once, with the logarithms it builds.
fn assert_steady<F: FiniteField>(counts: TableObservations, context: impl std::fmt::Debug) {
    let retained = if F::zero_hint().is_some() {
        0
    } else {
        counts[MatrixLogs].build
    };
    let expected = TableCounts {
        published: counts[PackedPowers].published,
        clones: retained,
        ..Default::default()
    };
    assert_eq!(counts[PackedPowers], expected, "{context:?}");
    assert!(expected.published > 0, "{context:?}");
}

fn shared<C: Carrier>() {
    let pool = ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    let serial = ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    // Every descriptor exists before the first table.
    take_table_observations();
    let (prohibit, ordinary, prepare) = (
        C::one::<Prohibit>(),
        C::one::<Ordinary>(),
        C::one::<Prepare>(),
    );
    assert_eq!(
        take_table_observations()[PackedPowers],
        TableCounts::default()
    );

    let plain = |i| Plain(element(&prohibit, i));
    let encode = |v: &Plain<_>| code(&v.0);
    let ((expected, products), counts) = observe(&pool, || {
        (
            operations::exercise_at(C::ORDERS, [2, 5].map(plain), encode),
            structured(plain, encode),
        )
    });
    assert_eq!(counts, TableObservations::default(), "table-free oracle");

    let operations = Operations {
        pool: &pool,
        orders: C::ORDERS,
        expected: &expected,
    };
    let prohibited = || {
        case::<C, Prohibit>(&prohibit, &operations);
        for pool in [&pool, &serial] {
            let (actual, counts) = observe(pool, || {
                prohibit.prepare_resources();
                structured(|i| element(&prohibit, i), code)
            });
            assert_eq!(actual, products);
            assert_eq!(counts, TableObservations::default());
        }
    };
    prohibited();

    // Concurrent first operations construct the table once.
    let start = Barrier::new(2);
    let counts = pool
        .broadcast(|_| {
            take_table_observations();
            let a = SparseFieldMatrix::from_triplets(1, 1, [(0, 0, element(&ordinary, 5))]);
            start.wait();
            let five = element(&ordinary, 5);
            let square = a.matvec(&vec![five.clone()].into());
            assert_eq!(square.as_slice(), [five.clone() * &five]);
            take_table_observations()
        })
        .into_iter()
        .fold(TableObservations::default(), Add::add)[PackedPowers];
    assert_eq!((counts.published, counts.build), (2, 1));
    // The other worker may find the table published.
    assert!((1..=2).contains(&counts.lock), "{} locks", counts.lock);

    // Preparation publishes each level that no earlier request published.
    let built = C::LEVELS - usize::from(C::TYPE_FIXED);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            prepare.prepare_resources();
            let expected = TableCounts {
                published: C::LEVELS,
                slow: built,
                build: built,
                lock: built,
                ..Default::default()
            };
            assert_eq!(take_table_observations()[PackedPowers], expected);
        });
    });
    prohibited();

    // Fresh workers find every published table in one request per level.
    pool.broadcast(|_| {
        take_table_observations();
        prepare.prepare_resources();
        let counts = take_table_observations();
        assert_steady::<C::Element<Prepare>>(counts, "preparation");
        assert_eq!(counts[PackedPowers].published, C::LEVELS);
    });
    fn steady<F: FiniteField>(one: &F, pool: &ThreadPool, products: &[u64]) {
        let (actual, counts) = observe(pool, || structured(|i| element(one, i), code));
        assert_eq!(actual, products, "{:?}", one.resource_policy());
        assert_steady::<F>(counts, one.resource_policy());
    }
    case::<C, Ordinary>(&ordinary, &operations);
    case::<C, Prepare>(&prepare, &operations);
    for pool in [&pool, &serial] {
        steady(&ordinary, pool, &products);
        steady(&prepare, pool, &products);
    }
    assert_eq!(prohibit.resource_policy(), ResourcePolicy::Prohibit);
}

/// Matrices whose entries carry separately constructed descriptors of one
/// field combine through the presentation, whichever table came first.
fn distinct_descriptors() {
    for prime_left_first in [true, false] {
        let a = RuntimeQuotient::one::<Ordinary>();
        let matrix = |one: &_, k: u64| {
            // Four entries per row give enough pairs to repay a table.
            let entry = |i: u64| element(one, (5 * i + k) % 26 + 1);
            let entries = (0..4 * 27).map(|i| (i / 4, (i / 4 + 5 * i) % 27, entry(i as u64)));
            SparseFieldMatrix::from_triplets(27, 27, entries.collect::<Vec<_>>())
        };
        let expected = matrix(&a, 0).matmul(&matrix(&a, 3));
        // Fresh descriptors, so one side starts with its own table.
        let [a, c] = [0; 2].map(|_| RuntimeQuotient::one::<Ordinary>());
        let (left, right) = (matrix(&a, 0), matrix(&c, 3));
        let primed = if prime_left_first { &a } else { &c };
        primed.prepare_resources();
        take_table_observations();
        assert_eq!(left.matmul(&right), expected);
        assert_eq!(take_table_observations()[PackedPowers].build, 1);
        assert_eq!(left.matmul(&right), expected);
        // The matrices retain their logarithms and the table with them.
        assert_eq!(take_table_observations()[PackedPowers].build, 0);
    }
}

support::fresh_tuning_test!(
    extension_cubic,
    { shared::<Cube>() },
    extension_nested,
    { shared::<Nested>() },
    extension_quotient,
    { shared::<Quotient>() },
    extension_binary_quotient,
    { shared::<BinaryQuotient>() },
    extension_runtime_quotient,
    { shared::<RuntimeQuotient>() },
    extension_runtime_nested,
    { shared::<RuntimeNested>() },
    extension_runtime_binary,
    { shared::<RuntimeBinary>() },
    extension_distinct_descriptors,
    { distinct_descriptors() }
);
