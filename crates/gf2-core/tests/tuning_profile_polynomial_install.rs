//! An installed profile routes polynomial arithmetic.

use gf2_core::field::poly::{
    batch_evaluate_route, batch_evaluate_two_adic_route, div_rem_auto_route, mul_route,
    mul_two_adic, mul_two_adic_route, BatchEvaluateRoute, DivRemAutoRoute, FieldPoly, MulRoute,
    MulTwoAdicRoute,
};
#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::gfp::Fp;
use gf2_core::tuning;

type F = Fp<65537>;

support::fresh_tuning_test!(
    installed_polynomial_profile_moves_routes_and_keeps_schoolbook_fallback_reachable,
    {
        let text = r#"
    {
        "polynomial": {
          "karatsuba_min_degree": 33,
          "karatsuba_max_out_len": 127,
          "div_rem_fast_min_len": 1,
          "subproduct_min_len": 1
        }
      }"#;
        let profile = support::prepared_core_json(text).expect("test profile is valid");
        assert_eq!(tuning::install(profile), Ok(()));
        let active_tuning = tuning::active();
        let polynomial = active_tuning.polynomial();
        assert_eq!(polynomial.karatsuba_min_degree(), 33);
        assert_eq!(polynomial.karatsuba_max_out_len(), 127);
        assert_eq!(polynomial.div_rem_fast_min_len(), 1);
        assert_eq!(polynomial.subproduct_min_len(), 1);

        let karatsuba_min_degree = polynomial.karatsuba_min_degree();
        let below_karatsuba_degree = karatsuba_min_degree - 1;
        assert_eq!(
            mul_route(below_karatsuba_degree, below_karatsuba_degree),
            MulRoute::Schoolbook
        );
        assert_eq!(
            mul_route(karatsuba_min_degree, karatsuba_min_degree),
            MulRoute::Karatsuba
        );
        let lhs = FieldPoly::new(vec![Fp::<65537>::new(1); below_karatsuba_degree + 1]);
        let rhs = FieldPoly::new(vec![Fp::<65537>::new(2); below_karatsuba_degree + 1]);
        assert_eq!(lhs.mul(&rhs).len(), lhs.len() + rhs.len() - 1);

        for (rhs_len, route) in [(64, MulTwoAdicRoute::Karatsuba), (65, MulTwoAdicRoute::Ntt)] {
            let a = FieldPoly::new(vec![F::new(3); 64]);
            let b = FieldPoly::new(vec![F::new(4); rhs_len]);
            assert_eq!(mul_two_adic_route::<F>(a.len(), b.len()), route);
            assert_eq!(mul_two_adic(&a, &b), a.mul(&b));
        }
    },
    product_floor_keeps_karatsuba,
    {
        tuning::install(
            support::prepared_core_json(r#"{"polynomial":{"karatsuba_max_out_len":512}}"#).unwrap(),
        )
        .unwrap();
        assert_eq!(
            mul_two_adic_route::<F>(256, 256),
            MulTwoAdicRoute::Karatsuba
        );
        assert_eq!(
            mul_two_adic_route::<F>(256, 257),
            MulTwoAdicRoute::Karatsuba
        );
        assert_eq!(mul_two_adic_route::<F>(256, 258), MulTwoAdicRoute::Ntt);
        assert_eq!(
            batch_evaluate_two_adic_route::<F>(1024, 1024),
            BatchEvaluateRoute::Horner
        );
    },
    division_floor_keeps_long_division,
    {
        tuning::install(
            support::prepared_core_json(r#"{"polynomial":{"div_rem_fast_min_len":8193}}"#).unwrap(),
        )
        .unwrap();
        for (n, m) in [(4096, 1024), (8192, 4096), (16384, 8192)] {
            assert_eq!(div_rem_auto_route::<F>(n, m), DivRemAutoRoute::Schoolbook);
        }
        assert_eq!(div_rem_auto_route::<F>(16384, 8193), DivRemAutoRoute::Fast);
        assert_eq!(
            batch_evaluate_two_adic_route::<F>(8192, 8192),
            BatchEvaluateRoute::Horner
        );
    },
    evaluation_floor_keeps_horner,
    {
        tuning::install(
            support::prepared_core_json(r#"{"polynomial":{"subproduct_min_len":8193}}"#).unwrap(),
        )
        .unwrap();
        assert_eq!(batch_evaluate_route(1, 1), BatchEvaluateRoute::Horner);
        for (n, k) in [(8192, 8192), (8192, 8193), (8193, 8192)] {
            assert_eq!(
                batch_evaluate_two_adic_route::<F>(n, k),
                BatchEvaluateRoute::Horner
            );
        }
        assert_eq!(
            batch_evaluate_two_adic_route::<F>(8193, 8193),
            BatchEvaluateRoute::SubproductTree
        );
    }
);
