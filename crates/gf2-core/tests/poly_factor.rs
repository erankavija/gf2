//! Polynomial factorization over finite fields.

use gf2_core::field::resources::{Prohibit, ResourcePolicy};
use gf2_core::field::{
    convert_element, factor, factor_with_seed, prove_irreducible, FieldError, FieldIdentity,
    FieldPoly, FiniteField, PolynomialFactor, PolynomialFactorization,
};
use gf2_core::gf2m::{
    DvbT2Degree16, Gf256, Gf2mField, Gf2mField_, Gf2mWide, Gf2mWideConfig, Poly11b, Poly11d,
};
use gf2_core::gfp::Fp;
use gf2_core::rng::splitmix64;
#[cfg(feature = "parallel")]
use std::num::NonZeroUsize;

#[test]
fn separates_prime_power_and_square_free_factors() {
    type F = Fp<3>;
    let linear = FieldPoly::new(vec![F::new(1), F::new(1)]);
    let quadratic = FieldPoly::new(vec![F::new(1), F::new(0), F::new(1)]);
    let cube = &(&linear * &linear) * &linear;
    let input = (&cube * &quadratic).mul_scalar(&F::new(2));
    let expected = PolynomialFactorization {
        unit: F::new(2),
        factors: vec![
            PolynomialFactor {
                polynomial: linear,
                multiplicity: 3usize.try_into().unwrap(),
            },
            PolynomialFactor {
                polynomial: quadratic,
                multiplicity: 1usize.try_into().unwrap(),
            },
        ],
    };
    assert_eq!(factor(&input).unwrap(), expected);
    assert_eq!(factor_with_seed(&input, 42).unwrap(), expected);
}

fn key<F: FieldIdentity>(polynomial: &FieldPoly<F>) -> (usize, Vec<u64>) {
    let mut coordinates = Vec::new();
    let mut coefficient = Vec::new();
    for x in polynomial.iter() {
        x.write_prime_coords(&mut coefficient);
        coordinates.extend_from_slice(&coefficient);
    }
    (polynomial.len(), coordinates)
}

fn check<F: FieldIdentity>(input: &FieldPoly<F>) -> PolynomialFactorization<F> {
    let result = factor(input).unwrap();
    assert_eq!(&result.unit, input.leading_coeff().unwrap());
    assert_eq!(factor_with_seed(input, 0).unwrap(), result);
    assert_eq!(factor_with_seed(input, u64::MAX).unwrap(), result);
    let mut product = FieldPoly::constant(result.unit.clone());
    let mut previous = None;
    for term in &result.factors {
        let f = &term.polynomial;
        assert!(f.len() > 1 && f.leading_coeff().unwrap().is_one());
        prove_irreducible(f, &result.unit).unwrap();
        let k = key(f);
        assert!(previous.is_none_or(|last| last < k));
        previous = Some(k);
        for _ in 0..term.multiplicity.get() {
            product = &product * f;
        }
    }
    assert_eq!(&product, input);
    result
}

fn random_element<F: FieldIdentity>(witness: &F, seed: &mut u64) -> F {
    let coords: Vec<_> = (0..witness.extension_degree())
        .map(|_| splitmix64(seed) % witness.characteristic())
        .collect();
    witness.from_prime_coords(&coords).unwrap()
}

// Build the expected multiset from independently certified irreducibles.
fn contract<F: FieldIdentity>(witness: F) {
    let mut seed = 0x12a3_c312;
    let mut known = Vec::new();
    for degree in 0..=7 {
        let mut coefficients: Vec<_> = (0..=degree)
            .map(|_| random_element(&witness, &mut seed))
            .collect();
        if coefficients[degree].is_zero() {
            coefficients[degree] = witness.one_like();
        }
        let dense = FieldPoly::new(coefficients);
        check(&dense);
    }
    let mut unit = random_element(&witness, &mut seed);
    if unit.is_zero() {
        unit = witness.one_like();
    }
    let mut input = FieldPoly::constant(unit.clone());
    for (degree, exponent) in [(1, 2usize), (1, 4), (2, 3), (3, 1)] {
        let polynomial = (0..256)
            .find_map(|_| {
                let mut coefficients: Vec<_> = (0..degree)
                    .map(|_| random_element(&witness, &mut seed))
                    .collect();
                coefficients.push(witness.one_like());
                let f = FieldPoly::new(coefficients);
                (prove_irreducible(&f, &witness).is_ok()
                    && known
                        .iter()
                        .all(|other: &PolynomialFactor<F>| other.polynomial != f))
                .then_some(f)
            })
            .expect("a distinct irreducible in the fixed stream");
        for _ in 0..exponent {
            input = &input * &polynomial;
        }
        known.push(PolynomialFactor {
            polynomial,
            multiplicity: exponent.try_into().unwrap(),
        });
    }
    known.sort_by_key(|term| key(&term.polynomial));
    assert_eq!(
        check(&input),
        PolynomialFactorization {
            unit,
            factors: known
        }
    );
}

#[test]
fn prime_fields() {
    contract(Fp::<2>::new(0));
    contract(Fp::<3>::new(0));
    contract(Fp::<5>::new(0));
    contract(Fp::<7>::new(0));
    contract(Fp::<65537>::new(0));
    // The least prime above 2^32.
    contract(Fp::<4294967311>::new(0));
}

#[test]
fn binary_carriers_share_the_contract() {
    contract(Gf2mField::gf256().element(0));
    contract(Gf2mField_::<u128>::new(8, 0x100 | u128::from(Poly11d::MODULUS[0])).element(0));
    contract(Gf256::<Poly11d>::new(0));
    contract(Gf256::<Poly11d, Prohibit>::new(0));
    contract(Gf2mWide::<1, Poly11d>::from_u64(0));
    contract(Gf2mWide::<1, DvbT2Degree16>::from_u64(0));
    let one = Fp::<2>::new(1);
    let extension = gf2_core::gfpn::QuotientField::new(one, FieldPoly::new(vec![one; 3])).unwrap();
    contract(extension.indeterminate());
}

#[test]
fn binary_carriers_agree_on_equal_degree_splits_and_inverse_frobenius() {
    let field = Gf2mField::gf256();
    let runtime = FieldPoly::from_roots(&[1, 2, 5, 6, 8, 8, 8, 8].map(|x| field.element(x)));
    let wide = FieldPoly::new(
        runtime
            .iter()
            .map(|x| convert_element(x, &Gf2mWide::<1, Poly11d>::from_u64(0)).unwrap())
            .collect(),
    );
    let a = check(&runtime);
    let b = check(&wide);
    assert_eq!(a.factors.len(), 5);
    assert_eq!(a.factors.len(), b.factors.len());
    for (x, y) in a.factors.iter().zip(&b.factors) {
        assert_eq!(x.multiplicity, y.multiplicity);
        assert_eq!(key(&x.polynomial), key(&y.polynomial));
    }
}

#[test]
fn equivalent_descriptors_work_but_mixed_fields_fail_before_arithmetic() {
    let a = Gf2mField::gf256();
    let b = Gf2mField::gf256().with_resources(ResourcePolicy::Prepare);
    let good = FieldPoly::new(vec![a.element(3), b.element(2), a.element(1)]);
    check(&good);
    let restricted = Gf2mField::gf256().with_resources(ResourcePolicy::Prohibit);
    let mixed = FieldPoly::new(vec![
        b.element(0),
        restricted.element(2),
        a.element(3),
        b.element(1),
    ]);
    let result = check(&mixed);
    assert!(result.unit.shares_handle(&restricted.element(1)));
    for term in result.factors {
        assert!(term
            .polynomial
            .iter()
            .all(|c| c.shares_handle(&result.unit)));
    }
    let c = Gf2mField::new(8, 0x100 | Poly11b::MODULUS[0]);
    let mixed = FieldPoly::new(vec![a.element(3), c.element(1)]);
    assert_eq!(
        factor(&mixed),
        Err(FieldError::IdentityMismatch {
            expected: c.element(1).field_id(),
            found: a.element(3).field_id(),
        })
    );
}

#[test]
#[should_panic(expected = "zero polynomial")]
fn zero_has_no_factorization() {
    let _ = factor(&FieldPoly::constant(Fp::<7>::new(0)));
}

#[test]
fn powers_straddle_word_boundaries() {
    for k in [0, 1, 62, 63, 64, 65] {
        let result = check(&FieldPoly::monomial(Fp::<2>::new(1), k));
        if k == 0 {
            assert!(result.factors.is_empty());
        } else {
            assert_eq!(result.factors.len(), 1);
            assert_eq!(result.factors[0].multiplicity.get(), k);
        }
    }
}

#[test]
fn equal_degree_splits_in_both_characteristics() {
    // All nonzero elements of GF(2^3) occur among these roots.
    let binary = check(&FieldPoly::x_pow_minus_one(&Fp::<2>::new(1), 7));
    assert_eq!(
        binary
            .factors
            .iter()
            .map(|t| t.polynomial.len() - 1)
            .collect::<Vec<_>>(),
        [1, 3, 3]
    );
    // The nonzero elements of GF(3^2) include three conjugate pairs.
    let odd = check(&FieldPoly::x_pow_minus_one(&Fp::<3>::new(1), 8));
    assert_eq!(
        odd.factors
            .iter()
            .map(|t| t.polynomial.len() - 1)
            .collect::<Vec<_>>(),
        [1, 1, 2, 2, 2]
    );
}

#[test]
fn coefficient_degrees_straddle_the_word_boundary() {
    // Match the corresponding runtime presentations, with implicit leading bits.
    struct Wide<const M: usize, const TAIL: u64>;
    impl<const M: usize, const TAIL: u64> Gf2mWideConfig<1> for Wide<M, TAIL> {
        const M: usize = M;
        const MODULUS: [u64; 1] = [TAIL];
    }
    impl<const M: usize, const TAIL: u64> Gf2mWideConfig<2> for Wide<M, TAIL> {
        const M: usize = M;
        const MODULUS: [u64; 2] = [TAIL, 0];
    }
    fn run<F: FieldIdentity>(alpha: F) {
        let roots = [alpha.zero_like(), alpha.one_like(), alpha.clone(), alpha];
        assert_eq!(check(&FieldPoly::from_roots(&roots)).factors.len(), 3);
    }
    run(Gf2mWide::<1, Wide<63, 3>>::from_u64(2));
    run(Gf2mWide::<1, Wide<64, 0x1b>>::from_u64(2));
    run(Gf2mWide::<2, Wide<65, 0x40001>>::from_u64(2));
    run(Gf2mWide::<2, Wide<128, 0x87>>::from_u64(2));
}

#[cfg(feature = "parallel")]
#[test]
fn seeded_splits_agree_across_pools() {
    let input = FieldPoly::x_pow_minus_one(&Fp::<2>::new(1), 31);
    let expected = check(&input);
    for workers in [1, 2, 4] {
        gf2_core::compute::field::run_in_dedicated_parallel_pool(
            NonZeroUsize::new(workers),
            || {
                for seed in [42, 42, 0, u64::MAX] {
                    assert_eq!(factor_with_seed(&input, seed).unwrap(), expected);
                }
            },
        );
    }
}
