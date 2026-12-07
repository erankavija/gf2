#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::tuning::{self, CoreTuning, SparseMatmulRoute};

support::fresh_tuning_test!(
    installs_profile_before_active_resolution,
    {
        let text = r#"
        {"bit_backend": {"simd_min_words": 16}, "extension_field": {"log_table_bytes": 2048}}"#;
        let profile = support::prepared_core_json(text).unwrap();
        assert_eq!(tuning::install(profile), Ok(()));
        assert_eq!(tuning::active().bit_backend().simd_min_words(), Some(16));
        assert!(tuning::active()
            .extension_field()
            .fixed_sparse_matvec_coordinates());
        assert!(tuning::active()
            .extension_field()
            .fixed_sparse_matmat_decode());
        assert_eq!(
            tuning::active().extension_field().sparse_matmul_route(),
            SparseMatmulRoute::Auto
        );
        assert!(tuning::install(support::prepared_core(CoreTuning::CONSERVATIVE)).is_err());
    },
    installs_general_sparse_matvec_coordinates,
    {
        let text = r#"{"extension_field":{"fixed_sparse_matvec_coordinates":0}}"#;
        let profile = support::prepared_core_json(text).unwrap();
        assert_eq!(tuning::install(profile), Ok(()));
        assert!(!tuning::active()
            .extension_field()
            .fixed_sparse_matvec_coordinates());
    },
    installs_general_sparse_matmat_decode,
    {
        let text = r#"{"extension_field":{"fixed_sparse_matmat_decode":0}}"#;
        let profile = support::prepared_core_json(text).unwrap();
        assert_eq!(tuning::install(profile), Ok(()));
        assert!(!tuning::active()
            .extension_field()
            .fixed_sparse_matmat_decode());
    },
    installs_generic_sparse_matmul_route,
    {
        let text = r#"{"extension_field":{"sparse_matmul_route":1}}"#;
        let profile = support::prepared_core_json(text).unwrap();
        assert_eq!(tuning::install(profile), Ok(()));
        assert_eq!(
            tuning::active().extension_field().sparse_matmul_route(),
            SparseMatmulRoute::Generic
        );
    }
);
