//! An installed profile routes the characteristic polynomial.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::test_random_matrix::random_fp;
use gf2_core::gfp::Fp;
use gf2_core::tuning;

const MERSENNE_31: u64 = 2_147_483_647;

support::fresh_tuning_test!(
    keller_gehrig_matches_cubic_under_an_installed_prime_profile,
    {
        let profile = support::prepared_core_json(r#"{"prime_route": {"resident_min_order": 4}}"#)
            .expect("test profile is valid");
        // Trivial and invalid inputs leave process tuning unresolved.
        for n in [0, 1] {
            let a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(n, n);
            assert_eq!(a.charpoly_keller_gehrig(0).unwrap().degree(), Some(n));
        }
        let nonsquare = FieldMatrix::<Fp<MERSENNE_31>>::zeros(2, 0);
        assert!(std::panic::catch_unwind(|| nonsquare.charpoly_keller_gehrig(0)).is_err());
        assert_eq!(tuning::install(profile), Ok(()));

        let a = random_fp::<MERSENNE_31>(8, 8, 0x1234_5678);
        assert_eq!(a.charpoly_keller_gehrig(0), Some(a.charpoly_cubic()));

        let b = random_fp::<MERSENNE_31>(6, 6, 0x9ABC_DEF0);
        assert_eq!(b.charpoly_keller_gehrig(0), Some(b.charpoly_cubic()));

        let panel = random_fp::<65521>(19, 19, 0x5731);
        assert_eq!(
            panel.charpoly_keller_gehrig(0),
            Some(panel.charpoly_cubic())
        );
    }
);
