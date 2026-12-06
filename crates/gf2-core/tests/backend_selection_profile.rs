#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::{
    kernels::select_backend_for_size,
    tuning::{self, CoreTuning},
};

support::fresh_tuning_test!(install_does_not_govern_bit_backend_selection, {
    let conservative_threshold = CoreTuning::CONSERVATIVE.bit_backend().simd_min_words();
    #[cfg(not(gf2_tuning_baked))]
    let installed_threshold = 4;
    #[cfg(gf2_tuning_baked)]
    let installed_threshold = conservative_threshold;
    let profile_json = format!(r#"{{"bit_backend": {{"simd_min_words": {installed_threshold}}}}}"#);
    let profile = support::prepared_core_json(&profile_json).unwrap();

    let profile_words = 7;
    assert!(
        profile_words < conservative_threshold,
        "{profile_words} words select Scalar under the conservative profile"
    );
    assert_eq!(tuning::install(profile), Ok(()));
    // The bit-backend threshold is compile-time; the installed value differs
    // from it in both configurations.
    #[cfg(not(gf2_tuning_baked))]
    let compiled_threshold = conservative_threshold;
    #[cfg(gf2_tuning_baked)]
    // This is gf2-core's baked `SIMD_MIN_WORDS` value.
    let compiled_threshold = 4;
    let expected = if profile_words < compiled_threshold {
        "scalar"
    } else {
        "simd"
    };
    assert_eq!(
        select_backend_for_size(profile_words).name(),
        expected,
        "{profile_words} words follow the compile-time threshold {compiled_threshold}"
    );
    assert_eq!(
        select_backend_for_size(compiled_threshold - 1).name(),
        "scalar"
    );
    assert_eq!(select_backend_for_size(compiled_threshold).name(), "simd");
    assert_eq!(
        select_backend_for_size(3).name(),
        "scalar",
        "3 words remain scalar below the baked/default threshold"
    );
});
