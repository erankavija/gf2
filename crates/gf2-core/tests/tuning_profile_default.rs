//! Polynomial routes under the default tuning.

use gf2_core::field::poly::{mul_route, MulRoute, KARATSUBA_THRESHOLD};
#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::tuning::{self, CoreTuning};

support::fresh_tuning_test!(
    conservative_profile_resolves_once_and_rejects_late_install,
    {
        assert_eq!(tuning::active().section, &CoreTuning::CONSERVATIVE);
        let active_tuning = tuning::active();
        let polynomial = active_tuning.polynomial();
        assert_eq!(
            polynomial.karatsuba_min_degree(),
            KARATSUBA_THRESHOLD,
            "karatsuba_min_degree uses the conservative default"
        );
        assert_eq!(polynomial.karatsuba_max_out_len(), 0);
        assert_eq!(polynomial.div_rem_fast_min_len(), 1);
        assert_eq!(polynomial.subproduct_min_len(), 1);

        assert_eq!(
            mul_route(KARATSUBA_THRESHOLD - 1, KARATSUBA_THRESHOLD - 1),
            MulRoute::Schoolbook
        );
        assert_eq!(
            mul_route(KARATSUBA_THRESHOLD, KARATSUBA_THRESHOLD),
            MulRoute::Karatsuba
        );

        let first = tuning::active();
        let second = tuning::active();
        assert_eq!(first.section, second.section);
        assert_eq!(first.resolution, second.resolution);
        assert!(tuning::install(support::prepared_core(CoreTuning::CONSERVATIVE)).is_err());
    }
);
