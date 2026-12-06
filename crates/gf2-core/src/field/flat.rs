//! Whole-operation change of basis for compile-time towers.

use super::matrix::FieldMatrix;
use super::packed_powers::PackedLanes;
use super::sparse_matrix::{csr_matvec, SparseFieldMatrix};
use super::FieldVec;
use super::{ConstField, FieldId, FiniteField, PresentationCoordinates};
use crate::gfp::Fp;
use crate::gfpn::{ConstQuotient, ConstQuotientConfig};
use crate::tuning::{self, TowerFlatRoute};
use std::any::Any;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

/// Work and conversion volume at a tower operation's outer boundary.
#[derive(Clone, Copy)]
pub struct FlatShape {
    products: usize,
    elements: usize,
    sparse: bool,
}

impl FlatShape {
    pub(crate) fn gemm(m: usize, k: usize, n: usize) -> Self {
        Self {
            products: m.saturating_mul(k).saturating_mul(n),
            elements: m
                .saturating_mul(k)
                .saturating_add(k.saturating_mul(n))
                .saturating_add(m.saturating_mul(n)),
            sparse: false,
        }
    }

    pub(crate) fn elimination(m: usize, n: usize, output: usize) -> Self {
        Self {
            products: m.saturating_mul(n).saturating_mul(m.min(n)),
            elements: m.saturating_mul(n).saturating_add(output),
            sparse: false,
        }
    }

    pub(crate) fn sparse(products: usize, elements: usize) -> Self {
        Self {
            products,
            elements,
            sparse: true,
        }
    }

    fn admits(self, degree: usize, permutation: bool) -> bool {
        // Panel products amortize maps over the contraction dimension. CSR
        // scalar products save a degree's worth of recursive coefficient work.
        let cost = if self.sparse { 1 } else { degree };
        let cost = if permutation {
            cost
        } else {
            cost.saturating_mul(degree)
        };
        let work = if self.sparse {
            self.products.saturating_mul(degree)
        } else {
            self.products
        };
        work > self
            .elements
            .saturating_mul(cost)
            .saturating_add(degree.saturating_mul(degree))
    }
}

/// Cached linear isomorphism between a tower and its compiled power basis.
/// A permutation costs O(d) coefficient moves per element. A general map
/// costs O(d²) prime operations at absolute degree d.
pub trait FlatPresentation<T: FiniteField> {
    /// Compiled prime-base carrier.
    type Flat: FiniteField;
    /// Converts a contiguous batch to flat coefficients.
    fn enter(&self, values: &[T]) -> Vec<Self::Flat>;
    /// Converts a contiguous batch to tower coordinates.
    fn leave(&self, values: &[Self::Flat]) -> Vec<T>;

    /// Multiplies CSR rows by a flat RHS, mapping nonzeros in the row reduction.
    #[doc(hidden)]
    fn csr_product(
        &self,
        matrix: &SparseFieldMatrix<T>,
        rhs: &[Self::Flat],
        zero: &Self::Flat,
    ) -> FieldVec<Self::Flat> {
        let (rows, cols, values) = matrix.as_raw_parts();
        csr_matvec(rows, cols, &self.enter(values), rhs, zero, |v| v)
    }
}

impl<T: FiniteField> FlatPresentation<T> for std::convert::Infallible {
    type Flat = T;
    fn enter(&self, _: &[T]) -> Vec<T> {
        match *self {}
    }
    fn leave(&self, _: &[T]) -> Vec<T> {
        match *self {}
    }
}

enum LinearMap<const P: u64, const D: usize> {
    Interleave,
    Deinterleave,
    Permutation([usize; D]),
    Packed([u64; D]),
    Dense(FieldMatrix<Fp<P>>),
}

impl<const P: u64, const D: usize> LinearMap<P, D> {
    fn new(matrix: FieldMatrix<Fp<P>>) -> Self {
        let indices = std::array::from_fn(|r| {
            matrix
                .row(r)
                .iter()
                .position(FiniteField::is_one)
                .unwrap_or(D)
        });
        if indices
            .iter()
            .enumerate()
            .all(|(r, &i)| i < D && matrix.row(r).iter().filter(|x| !x.is_zero()).count() == 1)
        {
            if D.is_multiple_of(2) && indices == std::array::from_fn(Self::interleaved) {
                Self::Interleave
            } else if D.is_multiple_of(2) && indices == std::array::from_fn(Self::deinterleaved) {
                Self::Deinterleave
            } else {
                Self::Permutation(indices)
            }
        } else if (2..=64).contains(&D)
            && PackedLanes::new(D).fits(u128::from(P - 1).pow(2).saturating_mul(D as u128))
        {
            let lanes = PackedLanes::new(D);
            Self::Packed(std::array::from_fn(|c| {
                lanes.pack((0..D).map(|r| matrix.get(r, c).value()))
            }))
        } else {
            Self::Dense(matrix)
        }
    }

    #[inline]
    fn interleaved(i: usize) -> usize {
        (i % 2) * (D / 2) + i / 2
    }

    fn deinterleaved(i: usize) -> usize {
        (i % (D / 2)) * 2 + i / (D / 2)
    }

    fn packed(cols: &[u64; D], digits: &[Fp<P>; D]) -> [Fp<P>; D] {
        // Canonical column weights preserve the digits' Montgomery scale.
        // The construction bound keeps each row sum in its own lane.
        let sum: u64 = cols
            .iter()
            .zip(digits)
            .map(|(&col, digit)| col * digit.raw_storage())
            .sum();
        let lanes = PackedLanes::new(D);
        std::array::from_fn(|i| Fp::from_raw_storage(u64::from(lanes.lane_sum(sum, i)) % P))
    }

    fn collect<A, B>(
        &self,
        values: &[A],
        read: impl Fn(&A) -> [Fp<P>; D],
        write: impl Fn([Fp<P>; D]) -> B,
    ) -> Vec<B> {
        match self {
            Self::Interleave => values
                .iter()
                .map(|v| {
                    let a = read(v);
                    write(std::array::from_fn(|i| a[Self::interleaved(i)]))
                })
                .collect(),
            Self::Deinterleave => values
                .iter()
                .map(|v| {
                    let a = read(v);
                    write(std::array::from_fn(|i| a[Self::deinterleaved(i)]))
                })
                .collect(),
            Self::Permutation(order) => values
                .iter()
                .map(|v| {
                    let a = read(v);
                    write(order.map(|i| a[i]))
                })
                .collect(),
            Self::Packed(cols) => values
                .iter()
                .map(|v| write(Self::packed(cols, &read(v))))
                .collect(),
            Self::Dense(rows) => values
                .iter()
                .map(|v| write(Self::dense(rows, &read(v))))
                .collect(),
        }
    }

    fn dense(rows: &FieldMatrix<Fp<P>>, digits: &[Fp<P>; D]) -> [Fp<P>; D] {
        std::array::from_fn(|i| {
            rows.row(i)
                .iter()
                .zip(digits)
                .fold(Fp::zero(), |s, (&a, &b)| s + a * b)
        })
    }
}

struct Basis<const P: u64, const D: usize> {
    enter: LinearMap<P, D>,
    leave: LinearMap<P, D>,
    modulus: [Fp<P>; D],
}

impl<const P: u64, const D: usize> Basis<P, D> {
    fn cached<T: ConstField>(generator: T, codec: &impl PresentationCoordinates<T>) -> Arc<Self> {
        type Plans = HashMap<(FieldId, Vec<u64>), Arc<OnceLock<Arc<dyn Any + Send + Sync>>>>;
        static PLANS: LazyLock<Mutex<Plans>> = LazyLock::new(Default::default);
        let mut digits = vec![0; D];
        codec
            .encode(&generator, &mut digits)
            .expect("same presentation");
        let key = (codec.field_id(), digits);
        let slot = PLANS.lock().unwrap().entry(key).or_default().clone();
        slot.get_or_init(|| Arc::new(Self::build(generator, codec)))
            .clone()
            .downcast::<Self>()
            .expect("field identity fixes prime and degree")
    }

    fn build<T: ConstField>(generator: T, codec: &impl PresentationCoordinates<T>) -> Self {
        let mut powers = FieldMatrix::new(D, D, Fp::zero());
        let mut power = T::one();
        let mut digits = [Fp::zero(); D];
        for col in 0..D {
            codec
                .encode_prime::<P, D>(&power, &mut digits)
                .expect("same presentation");
            for (row, value) in digits.into_iter().enumerate() {
                powers.set(row, col, value);
            }
            power = power * generator;
        }
        let inverse = powers.inv().expect("flat generator must span the tower");
        codec
            .encode_prime::<P, D>(&power, &mut digits)
            .expect("same presentation");
        let relation = inverse.matvec(&digits.to_vec().into());
        Self {
            enter: LinearMap::new(inverse),
            leave: LinearMap::new(powers),
            modulus: std::array::from_fn(|i| -relation[i]),
        }
    }
}

struct PowerBasis<T, C, const P: u64, const D: usize> {
    generator: T,
    basis: Arc<Basis<P, D>>,
    carrier: std::marker::PhantomData<C>,
}

impl<T: ConstField, C, const P: u64, const D: usize> PowerBasis<T, C, P, D> {
    fn digits(&self) -> impl Fn(&T) -> [Fp<P>; D] + '_ {
        let codec = self
            .generator
            .presentation_coordinates()
            .expect("eligible tower");
        move |v| {
            let mut digits = [Fp::zero(); D];
            codec
                .encode_prime::<P, D>(v, &mut digits)
                .expect("same presentation");
            digits
        }
    }
}

impl<T: ConstField, C: ConstQuotientConfig<D, BaseField = Fp<P>>, const P: u64, const D: usize>
    FlatPresentation<T> for PowerBasis<T, C, P, D>
{
    type Flat = ConstQuotient<D, C>;

    fn enter(&self, values: &[T]) -> Vec<Self::Flat> {
        self.basis
            .enter
            .collect(values, self.digits(), ConstQuotient::new)
    }

    fn leave(&self, values: &[Self::Flat]) -> Vec<T> {
        let writer = self
            .generator
            .presentation_coordinates()
            .expect("eligible tower");
        self.basis.leave.collect(
            values,
            |v| *v.coefficients(),
            |digits| {
                let mut tower = T::zero();
                writer.decode_prime(&mut tower, &digits);
                tower
            },
        )
    }

    fn csr_product(
        &self,
        matrix: &SparseFieldMatrix<T>,
        rhs: &[Self::Flat],
        zero: &Self::Flat,
    ) -> FieldVec<Self::Flat> {
        let (rows, cols, values) = matrix.as_raw_parts();
        let reader = self.digits();
        // Select the value reader before the row loop so fixed coefficient
        // offsets fuse with the wide product.
        match &self.basis.enter {
            LinearMap::Interleave => csr_matvec(rows, cols, values, rhs, zero, |v| {
                let a = reader(v);
                ConstQuotient::new(std::array::from_fn(|i| {
                    a[LinearMap::<P, D>::interleaved(i)]
                }))
            }),
            LinearMap::Deinterleave => csr_matvec(rows, cols, values, rhs, zero, |v| {
                let a = reader(v);
                ConstQuotient::new(std::array::from_fn(|i| {
                    a[LinearMap::<P, D>::deinterleaved(i)]
                }))
            }),
            LinearMap::Permutation(order) => csr_matvec(rows, cols, values, rhs, zero, |v| {
                let a = reader(v);
                ConstQuotient::new(order.map(|i| a[i]))
            }),
            LinearMap::Packed(cols_map) => csr_matvec(rows, cols, values, rhs, zero, |v| {
                ConstQuotient::new(LinearMap::packed(cols_map, &reader(v)))
            }),
            LinearMap::Dense(rows_map) => csr_matvec(rows, cols, values, rhs, zero, |v| {
                ConstQuotient::new(LinearMap::dense(rows_map, &reader(v)))
            }),
        }
    }
}

impl<C, const P: u64, const D: usize> ConstQuotient<D, C>
where
    C: ConstQuotientConfig<D, BaseField = Fp<P>>,
{
    /// Selects this compiled flat carrier in a tower configuration's presentation hook.
    /// `generator` is the tower element corresponding to the flat indeterminate.
    /// Its power basis and inverse are computed once per presentation and generator.
    ///
    /// # Panics
    /// Panics if the generator does not span the tower or its minimal polynomial
    /// differs from this carrier's modulus.
    pub fn for_tower<T: ConstField>(
        shape: FlatShape,
        generator: T,
    ) -> Option<impl FlatPresentation<T, Flat = Self>> {
        let policy = tuning::active().extension_field().tower_flat_route();
        if policy == TowerFlatRoute::Native
            || (policy == TowerFlatRoute::Auto && !shape.admits(D, true))
        {
            return None;
        }
        let codec = generator.presentation_coordinates()?;
        assert_eq!((codec.characteristic(), codec.degree()), (P, D));
        let basis = Basis::<P, D>::cached(generator, &codec);
        assert_eq!(
            basis.modulus,
            C::MODULUS,
            "compiled flat modulus differs from the generator's minimal polynomial"
        );
        if policy == TowerFlatRoute::Auto
            && !shape.admits(
                D,
                matches!(
                    basis.enter,
                    LinearMap::Interleave | LinearMap::Deinterleave | LinearMap::Permutation(_)
                ),
            )
        {
            return None;
        }
        Some(PowerBasis::<T, C, P, D> {
            generator,
            basis,
            carrier: std::marker::PhantomData,
        })
    }
}

impl<F: FiniteField> FieldMatrix<F> {
    pub(super) fn map_entries<G: FiniteField>(
        &self,
        map: impl FnOnce(&[F]) -> Vec<G>,
    ) -> FieldMatrix<G> {
        FieldMatrix::from_row_major(self.rows(), self.cols(), map(self.as_data_slice()).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfpn::{ExtConfig, QuadraticExt};

    struct Quadratic<const A: u64>;
    impl<const A: u64> ExtConfig for Quadratic<A> {
        type BaseField = Fp<7>;
        const NON_RESIDUE: Fp<7> = Fp::new(A);
    }

    fn basis<const A: u64>(sign: u64) -> Arc<Basis<7, 2>> {
        let generator = QuadraticExt::<Quadratic<A>>::new(Fp::zero(), Fp::new(sign));
        let codec = generator.presentation_coordinates().unwrap();
        Basis::cached(generator, &codec)
    }

    #[test]
    fn cache_separates_presentations_and_generators() {
        let a = basis::<3>(1);
        assert!(Arc::ptr_eq(&a, &basis::<3>(1)));
        assert!(!Arc::ptr_eq(&a, &basis::<3>(6)));
        assert_ne!(a.modulus, basis::<5>(1).modulus);
    }

    #[test]
    fn packed_and_dense_maps_reduce_full_row_sums() {
        fn check<const P: u64, const D: usize>(packed: bool) {
            let matrix = FieldMatrix::new(D, D, Fp::<P>::new(P - 1));
            let map = LinearMap::<P, D>::new(matrix.clone());
            assert_eq!(matches!(map, LinearMap::Packed(_)), packed);
            let digits: [_; D] = std::array::from_fn(|i| Fp::new(P - 1 - i as u64 % P));
            let expected = matrix.matvec(&digits.to_vec().into());
            assert_eq!(
                map.collect(&[digits], |a| *a, |a| a)[0].as_slice(),
                expected.as_slice()
            );
        }
        check::<5, 4>(true);
        check::<13, 4>(true);
        check::<65537, 4>(false);
    }
}
