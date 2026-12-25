use super::{ConstQuotientConfig, CubicExt, ExtConfig, Fp, QuadraticExt};
use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::{ConstField, FiniteField, FlatPresentation, FlatShape};
use gf2_core::gfpn::ConstQuotient;
use gf2_core::reference::{Routes, TowerPresentation};

#[cfg(test)]
thread_local! {
    pub(super) static SELECTIONS: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0,0)) };
}

#[cfg(test)]
pub(super) fn record_selection(flat: bool) {
    let (calls, selected) = SELECTIONS.get();
    SELECTIONS.set((calls + 1, selected + usize::from(flat)));
}

pub(super) struct CubicBase<const P: u64, const A: u64>;
impl<const P: u64, const A: u64> ExtConfig for CubicBase<P, A> {
    type BaseField = Fp<P>;
    const NON_RESIDUE: Fp<P> = Fp::new(A);
}
pub(super) struct QuadraticOverCubic<const P: u64, const A: u64>;
impl<const P: u64, const A: u64> ExtConfig for QuadraticOverCubic<P, A> {
    fn quadratic_flat(
        shape: FlatShape,
    ) -> Option<FlatPresentation<QuadraticExt<Self>, impl FiniteField>> {
        let generator = QuadraticExt::new(Self::BaseField::zero(), Self::BaseField::one());
        let plan = ConstQuotient::<6, Flat6<P, A>>::for_tower(shape, generator);
        #[cfg(test)]
        record_selection(plan.is_some());
        plan
    }
    type BaseField = CubicExt<CubicBase<P, A>>;
    const NON_RESIDUE: Self::BaseField = CubicExt::new(Fp::new(0), Fp::new(1), Fp::new(0));
}
pub(super) struct Flat6<const P: u64, const A: u64>;
impl<const P: u64, const A: u64> ConstQuotientConfig<6> for Flat6<P, A> {
    type BaseField = Fp<P>;
    const MODULUS: [Fp<P>; 6] = {
        let mut c = [Fp::new(0); 6];
        c[0] = Fp::new(P - A);
        c
    };
}

// y² = 2, z² + z = 1 + y, hence (z² + z - 1)² = 2.
pub(super) struct Base5;
impl ExtConfig for Base5 {
    type BaseField = Fp<5>;
    const NON_RESIDUE: Fp<5> = Fp::new(2);
}
pub(super) type Y = QuadraticExt<Base5>;
pub(super) struct Outer5;
impl ConstQuotientConfig<2> for Outer5 {
    fn quotient_flat(
        shape: FlatShape,
    ) -> Option<FlatPresentation<ConstQuotient<2, Self>, impl FiniteField>> {
        let plan = ConstQuotient::<4, Flat5>::for_tower(shape, ConstQuotient::indeterminate());
        #[cfg(test)]
        record_selection(plan.is_some());
        plan
    }
    type BaseField = Y;
    const MODULUS: [Y; 2] = [
        Y::new(Fp::new(4), Fp::new(4)),
        Y::new(Fp::new(1), Fp::new(0)),
    ];
}
pub(super) struct Flat5;
impl ConstQuotientConfig<4> for Flat5 {
    type BaseField = Fp<5>;
    const MODULUS: [Fp<5>; 4] = [Fp::new(4), Fp::new(3), Fp::new(4), Fp::new(2)];
}

pub(super) fn flat_owned_product() -> [FieldMatrix<impl ConstField>; 2] {
    use gf2_core::bench_seed::field_matrix_from_seed;
    // u² = -1 and z² = 1 + u give z⁴ + z² - 1 = 0 in characteristic three.
    struct Base;
    impl ExtConfig for Base {
        type BaseField = Fp<3>;
        const NON_RESIDUE: Fp<3> = Fp::new(2);
    }
    struct Flat;
    impl ConstQuotientConfig<4> for Flat {
        type BaseField = Fp<3>;
        const MODULUS: [Fp<3>; 4] = [Fp::new(2), Fp::new(0), Fp::new(1), Fp::new(0)];
    }
    struct Tower;
    impl ExtConfig for Tower {
        type BaseField = QuadraticExt<Base>;
        const NON_RESIDUE: Self::BaseField = QuadraticExt::new(Fp::new(1), Fp::new(1));
        fn quadratic_flat(
            shape: FlatShape,
        ) -> Option<FlatPresentation<QuadraticExt<Self>, impl FiniteField>> {
            let plan = ConstQuotient::<4, Flat>::for_tower(
                shape,
                QuadraticExt::new(Self::BaseField::zero(), Self::BaseField::one()),
            );
            record_selection(plan.is_some());
            plan
        }
    }

    let a = field_matrix_from_seed(&QuadraticExt::<Tower>::zero(), 63, 64, 7);
    let b = field_matrix_from_seed(&QuadraticExt::<Tower>::zero(), 64, 65, 41);
    [a, b]
}

pub(super) fn flat_product_routes() -> [(Routes, bool); 3] {
    use gf2_core::reference::{BytePrimeKernel, KaratsubaFold};
    let flat = Routes::AUTOMATIC.with_tower(TowerPresentation::Flat);
    let general = flat
        .with_karatsuba_fold(KaratsubaFold::General)
        .with_byte_prime_kernel(BytePrimeKernel::PortableRegisterBlock);
    [(flat, true), (general, false), (flat, true)]
}
