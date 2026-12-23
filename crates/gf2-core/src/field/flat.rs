//! Whole-operation change of basis for compile-time towers.

use super::matrix::FieldMatrix;
use super::packed_powers::{PackedLanes, PackedPowers};
use super::panel_gemm::{
    base_product_count, panel_route_with_policy, PanelCarrier, PanelRoute, PanelThreshold,
};
use super::resources::ResourcePolicy;
use super::sparse_matrix::{csr_matvec, SparseFieldMatrix};
use super::FieldVec;
use super::{ConstField, FiniteField, PresentationCoordinates};
use crate::gfp::Fp;
use crate::gfpn::{ConstQuotient, ConstQuotientConfig};
use crate::reference::{Routes, TowerPresentation};
use crate::tuning;
use std::sync::Arc;

/// Work, conversion volume and route choices at a tower operation's outer boundary.
#[derive(Clone, Copy)]
pub struct FlatShape(ProductWork, Routes);

#[derive(Clone, Copy)]
enum ProductWork {
    Gemm(usize, usize, usize),
    Elimination { products: usize, elements: usize },
    Sparse { products: usize, elements: usize },
    SparseElimination { entries: usize, width: usize },
}

fn sparse_table_fits<F: FiniteField>(field: &F) -> bool {
    field
        .presentation_coordinates()
        .and_then(|c| c.small_order())
        .is_some_and(|q| {
            PackedPowers::bytes(q as usize) <= tuning::active().extension_field().log_table_bytes()
        })
}

impl FlatShape {
    pub(super) fn gemm(choice: Routes, m: usize, k: usize, n: usize) -> Self {
        Self(ProductWork::Gemm(m, k, n), choice)
    }

    pub(super) fn sparse(choice: Routes, products: usize, elements: usize) -> Self {
        Self(ProductWork::Sparse { products, elements }, choice)
    }

    pub(super) fn sparse_elimination(
        choice: Routes,
        entries: usize,
        rows: usize,
        cols: usize,
    ) -> Self {
        let width = entries / rows.max(1);
        // Overlapping pivot rows with more than two terms can grow on substitution.
        // In a wide matrix their reduced tails can span all the free columns.
        let width = if width > 2 && entries > cols {
            width.max(cols.saturating_sub(rows))
        } else {
            width
        };
        Self(ProductWork::SparseElimination { entries, width }, choice)
    }

    fn conversion_budget<T: PanelCarrier, F: PanelCarrier>(self, tower: &T, flat: &F) -> usize {
        let degree = flat.relative_degree();
        let square = degree.saturating_mul(degree);
        let (work, elements) = match self.0 {
            ProductWork::Gemm(m, k, n) => {
                let elements = m
                    .saturating_mul(k)
                    .saturating_add(k.saturating_mul(n))
                    .saturating_add(m.saturating_mul(n));
                let volume = m.saturating_mul(k).saturating_mul(n);
                if volume < elements.saturating_mul(degree) {
                    return 0;
                }
                let PanelRoute::Panels {
                    base_products,
                    concurrent,
                    ..
                } = panel_route_with_policy(
                    self.1,
                    flat,
                    m,
                    k,
                    n,
                    PanelThreshold::Structural,
                    false,
                )
                else {
                    return 0;
                };
                let lanes = F::Base::gemm_capability(self.1, m, k, n).lane_width.max(1);
                let kernel_work = volume.saturating_mul(base_products) / lanes;
                let work = if let (
                    false,
                    PanelRoute::Panels {
                        relative_degree,
                        base_products: outer,
                        ..
                    },
                ) = (
                    concurrent,
                    panel_route_with_policy(
                        self.1,
                        tower,
                        m,
                        k,
                        n,
                        PanelThreshold::Structural,
                        false,
                    ),
                ) {
                    // Serial flattening saves intermediate coefficient gathers and
                    // only the base GEMMs eliminated by changing the factorization.
                    let inner = degree / relative_degree;
                    let saved = outer
                        .saturating_mul(base_product_count(inner))
                        .saturating_sub(base_products);
                    let gather = elements.saturating_mul(outer.saturating_mul(inner));
                    kernel_work.min(gather.saturating_add(volume.saturating_mul(saved) / lanes))
                } else {
                    kernel_work
                };
                (work, elements)
            }
            ProductWork::Elimination { products, elements } => (products, elements),
            ProductWork::SparseElimination { entries, width } => {
                // A flat pivot update builds a d-by-d multiplication matrix.
                (
                    entries.saturating_mul(width.saturating_sub(square)),
                    entries.saturating_mul(2),
                )
            }
            ProductWork::Sparse { products, elements } if sparse_table_fits(flat) => {
                (products, elements)
            }
            ProductWork::Sparse { products, elements } => {
                (products.saturating_mul(square), elements)
            }
        };
        work.saturating_sub(square) / elements.max(1)
    }
}

/// Operation-owned linear isomorphism between a tower and its compiled power basis.
/// A permutation costs O(d) coefficient moves per element. A general map
/// costs O(d²) prime operations at absolute degree d.
pub struct FlatPresentation<T: FiniteField, F: FiniteField>(
    pub(super) Arc<dyn BasisConversion<T, F>>,
);

pub(super) trait BasisConversion<T: FiniteField, F: FiniteField>: Send + Sync {
    fn enter(&self, values: &[T]) -> Vec<F>;
    fn leave(&self, values: Vec<F>) -> Vec<T>;

    fn leave_matrix(&self, matrix: FieldMatrix<F>) -> FieldMatrix<T> {
        let (m, n) = matrix.shape();
        FieldMatrix::from_row_major(m, n, self.leave(matrix.into_row_major().into()).into())
    }

    fn gemm(&self, choice: Routes, a: &FieldMatrix<T>, b: &FieldMatrix<T>) -> FieldMatrix<T>;

    fn packed_csr_product(
        &self,
        matrix: &SparseFieldMatrix<T>,
        rhs: &[T],
        width: usize,
    ) -> Option<FieldVec<T>>;

    fn csr_product(&self, matrix: &SparseFieldMatrix<T>, rhs: &[F], zero: &F) -> FieldVec<F>;
}

enum LinearMap<const P: u64, const D: usize> {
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
            Self::Permutation(indices)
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
        values: impl Iterator<Item = A>,
        read: impl Fn(A) -> [Fp<P>; D],
        write: impl Fn([Fp<P>; D]) -> B,
    ) -> Vec<B> {
        match self {
            Self::Permutation(order) => values
                .map(|v| {
                    let a = read(v);
                    write(order.map(|i| a[i]))
                })
                .collect(),
            Self::Packed(cols) => values
                .map(|v| write(Self::packed(cols, &read(v))))
                .collect(),
            Self::Dense(rows) => values.map(|v| write(Self::dense(rows, &read(v)))).collect(),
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
    // In B[z]/(z^r - y), with B = Fp[y]/f, the polynomial for z is
    // f(z^r) and z^(ri+j) is the tower coordinate y^i z^j.
    fn interleaved<T: ConstField + PanelCarrier>(generator: T) -> Option<Self> {
        let r = generator.relative_degree();
        if r < 2
            || !generator.coefficient(1).is_one()
            || (0..r).any(|i| i != 1 && !generator.coefficient(i).is_zero())
            || (1..r).any(|i| !generator.modulus_coefficient(i).is_zero())
        {
            return None;
        }
        let y = -generator.modulus_coefficient(0);
        let codec = y.presentation_coordinates()?;
        let n = codec.degree();
        if n < 2 || n.checked_mul(r) != Some(D) {
            return None;
        }
        let mut power = y.clone();
        let mut unit = y.zero_like();
        for i in 1..n {
            codec.decode_residues(&mut unit, |j| u64::from(j == i));
            if power != unit {
                return None;
            }
            power = power * y.clone();
        }
        let mut relation = [Fp::<P>::zero(); D];
        codec.encode_prime::<P, D>(&power, &mut relation[..n])?;
        Some(Self {
            enter: LinearMap::Permutation(std::array::from_fn(|k| k % r * n + k / r)),
            leave: LinearMap::Permutation(std::array::from_fn(|k| k % n * r + k / n)),
            modulus: std::array::from_fn(|k| {
                if k % r == 0 {
                    -relation[k / r]
                } else {
                    Fp::zero()
                }
            }),
        })
    }

    fn build<T: ConstField>(
        choice: Routes,
        generator: T,
        codec: &impl PresentationCoordinates<T>,
    ) -> Self {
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
        let inverse = powers
            .inv_dispatch(choice)
            .expect("flat generator must span the tower");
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

    fn digits<T: ConstField>(witness: &T) -> impl Fn(&T) -> [Fp<P>; D] + '_ {
        let codec = witness.presentation_coordinates().expect("eligible tower");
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
    BasisConversion<T, ConstQuotient<D, C>> for Basis<P, D>
{
    fn enter(&self, values: &[T]) -> Vec<ConstQuotient<D, C>> {
        self.enter
            .collect(values.iter(), Self::digits(&T::zero()), ConstQuotient::new)
    }

    fn leave(&self, values: Vec<ConstQuotient<D, C>>) -> Vec<T> {
        let zero = T::zero();
        let writer = zero.presentation_coordinates().expect("eligible tower");
        self.leave.collect(
            values.into_iter(),
            |v| *v.coefficients(),
            |digits| {
                let mut tower = T::zero();
                writer.decode_prime(&mut tower, &digits);
                tower
            },
        )
    }

    fn gemm(&self, choice: Routes, a: &FieldMatrix<T>, b: &FieldMatrix<T>) -> FieldMatrix<T> {
        let zero = ConstQuotient::<D, C>::zero();
        let (m, k, n) = (a.rows(), a.cols(), b.cols());
        if let (LinearMap::Permutation(enter), LinearMap::Permutation(leave)) =
            (&self.enter, &self.leave)
        {
            if let PanelRoute::Panels { algorithm, .. } =
                panel_route_with_policy(choice, &zero, m, k, n, PanelThreshold::Structural, false)
            {
                assert_eq!(k, b.rows(), "gemm: inner dimensions must match");
                let witness = T::zero();
                let digits = Self::digits(&witness);
                let writer = witness.presentation_coordinates().expect("eligible tower");
                let gather = |matrix: &FieldMatrix<T>, panels: &mut [FieldMatrix<Fp<P>>]| {
                    let mut destinations: [_; D] = std::array::from_fn(|_| &mut [][..]);
                    for (&coordinate, plane) in enter.iter().zip(panels) {
                        destinations[coordinate] = plane.as_data_mut_slice();
                    }
                    for (i, src) in matrix.as_data_slice().iter().enumerate() {
                        for (dst, digit) in destinations.iter_mut().zip(digits(src)) {
                            dst[i] = digit;
                        }
                    }
                };
                let len = m.checked_mul(n).expect("matrix size overflow");
                let mut result = Vec::with_capacity(len);
                super::panel_gemm::with_panel_parts::<Fp<P>, _>(|workspace| {
                    workspace.set_algorithm(Some(algorithm));
                    super::panel_gemm::panel_product(
                        choice,
                        &zero,
                        (m, k, n),
                        (workspace, None),
                        true,
                        true,
                        (
                            |left: &mut [_]| gather(a, left),
                            |right: &mut [_]| gather(b, right),
                        ),
                        |planes, _| {
                            let planes = leave.map(|i| planes[i].as_data_slice());
                            result.extend((0..len).map(|i| {
                                let mut value = T::zero();
                                writer.decode_prime(&mut value, &planes.map(|p| p[i]));
                                value
                            }));
                        },
                    );
                });
                return FieldMatrix::from_row_major(m, n, result.into());
            }
        }
        let enter = |v: &[T]| <Self as BasisConversion<T, ConstQuotient<D, C>>>::enter(self, v);
        let product =
            super::matrix::gemm_native(choice, &a.map_entries(enter), &b.map_entries(enter));
        <Self as BasisConversion<T, ConstQuotient<D, C>>>::leave_matrix(self, product)
    }

    fn packed_csr_product(
        &self,
        matrix: &SparseFieldMatrix<T>,
        rhs: &[T],
        width: usize,
    ) -> Option<FieldVec<T>> {
        let (LinearMap::Permutation(enter), LinearMap::Permutation(leave)) =
            (&self.enter, &self.leave)
        else {
            return None;
        };
        // Preserve the small-field product's table selection.
        if sparse_table_fits(&ConstQuotient::<D, C>::zero()) {
            return None;
        }
        matrix.permuted_convolution(rhs, width, enter, leave, &self.modulus)
    }

    fn csr_product(
        &self,
        matrix: &SparseFieldMatrix<T>,
        rhs: &[ConstQuotient<D, C>],
        zero: &ConstQuotient<D, C>,
    ) -> FieldVec<ConstQuotient<D, C>> {
        let (rows, cols, values) = matrix.as_raw_parts();
        let witness = T::zero();
        let reader = Self::digits(&witness);
        match &self.enter {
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
    /// The selected operation owns its power basis and inverse. An unavailable
    /// coordinate map declines even when [`TowerPresentation::Flat`] skips the
    /// shape and budget checks. A `generator` under
    /// [`Prohibit`](super::resources::ResourcePolicy::Prohibit) always declines,
    /// since this carrier's base admits optional tables. Preparation takes O(d³) field operations
    /// and O(d²) space at degree d.
    ///
    /// # Panics
    /// When preparation is attempted, panics for mismatched characteristic
    /// or degree, a generator that fails to span the tower, or a minimal
    /// polynomial different from this carrier's modulus.
    #[inline(always)]
    pub fn for_tower<T: ConstField + PanelCarrier>(
        shape: FlatShape,
        generator: T,
    ) -> Option<FlatPresentation<T, Self>> {
        if generator.resource_policy() == ResourcePolicy::Prohibit {
            return None;
        }
        let policy = shape.1.tower;
        let square = D.saturating_mul(D);
        if policy == TowerPresentation::Native {
            return None;
        }
        if policy == TowerPresentation::Automatic {
            let admitted = match shape.0 {
                // The product-to-converted-entry ratio is at most the longest side / 3.
                ProductWork::Gemm(m, k, n) => m.max(k).max(n) >= D.saturating_mul(3),
                ProductWork::Elimination { products, elements } => {
                    products / D.max(1) >= elements.saturating_add(D)
                }
                // Each of the two operands and the result has d coordinates.
                ProductWork::Sparse { products, .. } => products >= D.saturating_mul(3),
                ProductWork::SparseElimination { width, .. } => width > square,
            };
            if !admitted {
                return None;
            }
        }
        Self::prepare(shape, generator, policy)
    }

    #[inline(never)]
    fn prepare<T: ConstField + PanelCarrier>(
        shape: FlatShape,
        generator: T,
        policy: TowerPresentation,
    ) -> Option<FlatPresentation<T, Self>> {
        let budget = if policy == TowerPresentation::Automatic {
            shape.conversion_budget(&generator, &Self::zero())
        } else {
            usize::MAX
        };
        if budget < D {
            return None;
        }
        let codec = generator.presentation_coordinates()?;
        assert_eq!((codec.characteristic(), codec.degree()), (P, D));
        let basis = Basis::<P, D>::interleaved(generator)
            .unwrap_or_else(|| Basis::build(shape.1, generator, &codec));
        assert_eq!(
            basis.modulus,
            C::MODULUS,
            "compiled flat modulus differs from the generator's minimal polynomial"
        );
        if budget < D.saturating_mul(D) && !matches!(basis.enter, LinearMap::Permutation(_)) {
            return None;
        }
        Some(FlatPresentation(Arc::new(basis)))
    }
}

impl<F: FiniteField> FieldMatrix<F> {
    pub(super) fn flat_elimination(
        &self,
        choice: Routes,
        output: usize,
    ) -> Option<FlatPresentation<F, impl FiniteField>> {
        let entries = self.as_data_slice().len();
        F::flat_presentation(FlatShape(
            ProductWork::Elimination {
                products: entries.saturating_mul(self.rows().min(self.cols())),
                elements: entries.saturating_add(output),
            },
            choice,
        ))
    }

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

    fn basis<const A: u64>(sign: u64) -> Basis<7, 2> {
        let generator = QuadraticExt::<Quadratic<A>>::new(Fp::zero(), Fp::new(sign));
        let codec = generator.presentation_coordinates().unwrap();
        Basis::build(Routes::AUTOMATIC, generator, &codec)
    }

    #[test]
    fn unavailable_coordinates_decline_but_invalid_declarations_panic_on_preparation() {
        use crate::field::batch_ops::OpCount;

        struct Opaque;
        impl ExtConfig for Opaque {
            type BaseField = OpCount;
            const NON_RESIDUE: OpCount = OpCount::new(3);
        }

        struct Flat<const P: u64, const D: usize, const A: u64>;
        impl<const P: u64, const D: usize, const A: u64> ConstQuotientConfig<D> for Flat<P, D, A> {
            type BaseField = Fp<P>;
            const MODULUS: [Fp<P>; D] = {
                let mut c = [Fp::new(0); D];
                c[0] = Fp::new(A);
                c
            };
        }

        fn check(choice: Routes) {
            let shape = FlatShape(
                ProductWork::Elimination {
                    products: 1024,
                    elements: 1,
                },
                choice,
            );
            // The same x² − 3 over Fp<65537> on both sides, with the
            // coordinate hook left at its declining default on OpCount.
            let opaque = QuadraticExt::<Opaque>::new(OpCount::zero(), OpCount::one());
            type Matching = ConstQuotient<2, Flat<65537, 2, 65534>>;
            assert!(opaque.presentation_coordinates().is_none());
            assert!(Matching::for_tower(shape, opaque).is_none());

            type T = QuadraticExt<Quadratic<6>>;
            let z = T::new(Fp::zero(), Fp::one());
            type Good = ConstQuotient<2, Flat<7, 2, 1>>;
            assert!(Good::for_tower(shape, z).is_some());
            assert!(std::panic::catch_unwind(|| Good::for_tower(shape, T::one())).is_err());
            assert!(
                std::panic::catch_unwind(|| ConstQuotient::<2, Flat<7, 2, 2>>::for_tower(shape, z))
                    .is_err()
            );
            assert!(
                std::panic::catch_unwind(|| ConstQuotient::<2, Flat<5, 2, 2>>::for_tower(shape, z))
                    .is_err()
            );
            assert!(
                std::panic::catch_unwind(|| ConstQuotient::<3, Flat<7, 3, 4>>::for_tower(shape, z))
                    .is_err()
            );
        }
        check(Routes::AUTOMATIC);
        check(Routes::AUTOMATIC.with_tower(TowerPresentation::Flat));
        let shape = FlatShape::gemm(
            Routes::AUTOMATIC.with_tower(TowerPresentation::Native),
            64,
            64,
            64,
        );
        assert!(ConstQuotient::<2, Flat<7, 2, 1>>::for_tower(
            shape,
            QuadraticExt::<Quadratic<6>>::one()
        )
        .is_none());
    }

    #[test]
    fn basis_depends_on_presentation_and_generator() {
        let a = basis::<3>(1);
        let digit = [Fp::zero(), Fp::one()];
        assert_eq!(a.enter.collect([digit].iter(), |a| *a, |a| a), [digit]);
        assert_eq!(
            basis::<3>(6).enter.collect([digit].iter(), |a| *a, |a| a),
            [[Fp::zero(), -Fp::one()]]
        );
        assert_ne!(a.modulus, basis::<5>(1).modulus);
    }

    #[test]
    fn permuted_flat_product_matches_native_with_each_gemm_loan() {
        struct Beta2;
        impl ExtConfig for Beta2 {
            type BaseField = Fp<5>;
            const NON_RESIDUE: Fp<5> = Fp::new(2);
        }
        type Base = QuadraticExt<Beta2>;

        struct Tower;
        impl ExtConfig for Tower {
            type BaseField = Base;
            const NON_RESIDUE: Base = Base::new(Fp::new(0), Fp::new(1));
        }
        type F = QuadraticExt<Tower>;

        struct Flat;
        impl ConstQuotientConfig<4> for Flat {
            type BaseField = Fp<5>;
            const MODULUS: [Fp<5>; 4] = [Fp::new(3), Fp::new(0), Fp::new(0), Fp::new(0)];
        }

        let generator = F::new(Base::zero(), Base::one());
        let basis = Basis::<5, 4>::interleaved(generator).expect("interleaved tower");
        assert_eq!(basis.modulus, Flat::MODULUS);
        for n in [0, 1, 63, 64, 65] {
            let mut a = FieldMatrix::new(n, n, generator);
            if n > 0 {
                a.row_mut(n - 1).fill(F::zero());
            }
            let b = FieldMatrix::new(n, n, generator + F::one());
            let expected =
                crate::field::matrix::gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
            super::super::matrix::each_gemm_loan(|| {
                let actual = <Basis<5, 4> as BasisConversion<F, ConstQuotient<4, Flat>>>::gemm(
                    &basis,
                    Routes::AUTOMATIC,
                    &a,
                    &b,
                );
                assert_eq!(actual, expected);
            });
        }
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
                map.collect([digits].iter(), |a| *a, |a| a)[0].as_slice(),
                expected.as_slice()
            );
        }
        check::<5, 4>(true);
        check::<13, 4>(true);
        check::<65537, 4>(false);
    }
}
