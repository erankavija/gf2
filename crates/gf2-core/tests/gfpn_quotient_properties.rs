//! Runtime and compile-time quotient-field properties.

use gf2_core::field::axiom_tests::{fp_strategy, quadratic_strategy};
use gf2_core::field::extension::{
    canonical_generator, convert_element, convert_into_const, minimal_polynomial, CertificateBasis,
    FieldExtension, FieldIdentity,
};
use gf2_core::field::{ConstField, FieldPoly, FiniteField, FiniteFieldExt};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{ConstQuotient, ConstQuotientConfig, QuotientField};
use gf2_core::{gfp, gfpn};
use proptest::prelude::*;
use proptest::test_runner::{Config as ProptestConfig, TestRunner};

#[path = "support/quotient_fields.rs"]
mod test_fields;
use test_fields::{Gf125QuotientConfig, Gf16QuotientConfig, Gf81QuotientConfig, Gf9Config};

/// Per-property case budget for the differential suite. Lower than the
/// axiom harness's budget because every case drives a relative Frobenius,
/// an inversion, and a minimal-polynomial orbit in both carriers.
const DIFFERENTIAL_CASES: u32 = 64;

proptest! {
    #[test]
    fn sampled_nonzero_elements_have_multiplicative_inverses(index in 1u64..16) {
        let modulus = ConstQuotient::<4, Gf16QuotientConfig>::modulus();
        let field = QuotientField::new(Fp::<2>::zero(), modulus).unwrap();
        let element = field
            .element((0..4).map(|bit| Fp::new((index >> bit) & 1)).collect())
            .unwrap();
        let inverse = element.inv().expect("a non-zero field element is invertible");
        prop_assert!((element * inverse).is_one());
    }
}

/// Checks the three obligations that make the compile-time and runtime
/// carriers of one declaration the same field.
///
/// 1. Identity agreement: the compile-time hint is the runtime identity.
/// 2. Coordinate agreement: corresponding elements write equal canonical
///    coordinates.
/// 3. Observable equivalence: `convert_element` commutes with addition,
///    subtraction, multiplication, inversion, `pow`, the relative
///    Frobenius, `minimal_polynomial`, and `canonical_generator`.
fn assert_forms_agree<const R: usize, C>(base: BoxedStrategy<C::BaseField>)
where
    C: ConstQuotientConfig<R> + 'static,
    C::BaseField: 'static,
{
    let runtime = ConstQuotient::<R, C>::runtime_field().expect("the declaration is irreducible");
    let extension = ConstQuotient::<R, C>::extension().expect("the declaration is irreducible");

    assert_eq!(
        <ConstQuotient<R, C> as FieldIdentity>::field_id_hint(),
        Some(runtime.ext_id().clone()),
        "the compile-time hint must name the runtime presentation"
    );
    assert_eq!(extension.ext_id(), runtime.ext_id());
    assert_eq!(extension.base_id(), runtime.base_id());
    assert_eq!(extension.certificate().basis(), CertificateBasis::Proved);
    assert_eq!(extension.relative_degree(), R);

    let transport = |value: &ConstQuotient<R, C>| {
        convert_element(value, &runtime.ext_zero()).expect("both carriers name one algebraic field")
    };

    let (const_generator, const_order) =
        canonical_generator(&extension).expect("a finite field has a cyclic unit group");
    let (runtime_generator, runtime_order) =
        canonical_generator(&runtime).expect("a finite field has a cyclic unit group");
    assert_eq!(const_order.order(), runtime_order.order());
    assert_eq!(transport(&const_generator), runtime_generator);

    let coefficients = proptest::collection::vec(base, R);
    let strategy = (coefficients.clone(), coefficients, 0u64..64u64, 0u32..8u32);
    TestRunner::new(ProptestConfig::with_cases(DIFFERENTIAL_CASES))
        .run(&strategy, |(left, right, exponent, steps)| {
            let a = ConstQuotient::<R, C>::reduce(&left);
            let b = ConstQuotient::<R, C>::reduce(&right);
            let a_runtime = runtime
                .element(left)
                .expect("the strategy draws base-field coefficients");
            let b_runtime = runtime
                .element(right)
                .expect("the strategy draws base-field coefficients");

            let mut const_coords = Vec::new();
            let mut runtime_coords = Vec::new();
            a.write_prime_coords(&mut const_coords);
            a_runtime.write_prime_coords(&mut runtime_coords);
            prop_assert_eq!(&const_coords, &runtime_coords);

            prop_assert_eq!(transport(&a), a_runtime.clone());
            prop_assert_eq!(
                convert_into_const::<_, ConstQuotient<R, C>>(&a_runtime).unwrap(),
                a
            );

            prop_assert_eq!(transport(&(a + b)), a_runtime.clone() + b_runtime.clone());
            prop_assert_eq!(transport(&(a - b)), a_runtime.clone() - b_runtime.clone());
            prop_assert_eq!(transport(&(a * b)), a_runtime.clone() * b_runtime.clone());
            prop_assert_eq!(a.inv().map(|x| transport(&x)), a_runtime.inv());
            prop_assert_eq!(transport(&a.pow(exponent)), a_runtime.pow(exponent));
            prop_assert_eq!(
                transport(&extension.relative_frobenius(&a, steps)),
                runtime.relative_frobenius(&a_runtime, steps)
            );
            prop_assert_eq!(
                minimal_polynomial(&extension, &a).unwrap(),
                minimal_polynomial(&runtime, &a_runtime).unwrap()
            );
            Ok(())
        })
        .expect("the two carriers of one field are observably equivalent");
}

#[test]
fn const_and_runtime_forms_agree_on_gf16() {
    assert_forms_agree::<4, Gf16QuotientConfig>(fp_strategy::<2>());
}

#[test]
fn const_and_runtime_forms_agree_on_gf125() {
    assert_forms_agree::<3, Gf125QuotientConfig>(fp_strategy::<5>());
}

#[test]
fn const_and_runtime_forms_agree_on_gf81_over_gf9() {
    assert_forms_agree::<2, Gf81QuotientConfig>(
        quadratic_strategy::<Gf9Config>(fp_strategy::<3>()),
    );
}

/// Checks that reduction depends only on the class of its input: adding any
/// multiple of the modulus leaves the stored vector unchanged, and the
/// stored vector always has exactly `relative_degree()` entries.
///
/// The cofactor is drawn independently of the coefficient vector, so the
/// property covers inputs both below and above the modulus degree.
fn assert_reduction_is_invariant<const R: usize, C>(base: BoxedStrategy<C::BaseField>)
where
    C: ConstQuotientConfig<R> + 'static,
    C::BaseField: 'static,
{
    /// Case budget for the invariance property. Each case runs two
    /// divisions and one polynomial product, so it affords more cases than
    /// the differential suite.
    const INVARIANCE_CASES: u32 = 96;

    let field = ConstQuotient::<R, C>::runtime_field().expect("the declaration is irreducible");
    let modulus = ConstQuotient::<R, C>::modulus();
    let strategy = (
        proptest::collection::vec(base.clone(), 0..=2 * R),
        proptest::collection::vec(base, 0..=R),
    );
    TestRunner::new(ProptestConfig::with_cases(INVARIANCE_CASES))
        .run(&strategy, |(coefficients, cofactor)| {
            let reduced = field
                .element(coefficients.clone())
                .expect("the strategy draws base-field coefficients");
            prop_assert_eq!(reduced.coefficients().len(), field.relative_degree());

            let shifted = &FieldPoly::new(coefficients) + &(&FieldPoly::new(cofactor) * &modulus);
            let shifted_reduced = field
                .element(shifted.iter().cloned().collect())
                .expect("polynomial arithmetic stays in the base field");
            prop_assert_eq!(
                shifted_reduced.coefficients().len(),
                field.relative_degree()
            );
            prop_assert_eq!(reduced, shifted_reduced);
            Ok(())
        })
        .expect("reduction depends only on the class of its input");
}

#[test]
fn reduction_is_invariant_under_multiples_of_the_modulus() {
    assert_reduction_is_invariant::<4, Gf16QuotientConfig>(fp_strategy::<2>());
    assert_reduction_is_invariant::<3, Gf125QuotientConfig>(fp_strategy::<5>());
    assert_reduction_is_invariant::<2, Gf81QuotientConfig>(quadratic_strategy::<Gf9Config>(
        fp_strategy::<3>(),
    ));
}
