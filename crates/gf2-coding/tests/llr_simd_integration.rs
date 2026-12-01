//! `Llr` batch reductions, saturation and hard decisions against scalar expectations.

use gf2_coding::llr::Llr;

#[test]
fn test_boxplus_minsum_n_scalar_matches_simd() {
    let test_cases = vec![
        vec![Llr::new(1.0f32), Llr::new(2.0f32), Llr::new(3.0f32)],
        vec![Llr::new(-1.0f32), Llr::new(-2.0f32), Llr::new(-3.0f32)],
        vec![
            Llr::new(1.5f32),
            Llr::new(-2.3f32),
            Llr::new(4.7f32),
            Llr::new(-0.8f32),
        ],
        vec![Llr::new(3.0f32), Llr::new(-2.0f32), Llr::new(1.0f32)],
    ];

    for llrs in test_cases {
        let result = Llr::boxplus_minsum_n(&llrs);

        let mut min_abs = f32::INFINITY;
        let mut sign_product = 1.0f32;
        for llr in &llrs {
            let val = llr.value();
            min_abs = min_abs.min(val.abs());
            if val < 0.0 {
                sign_product = -sign_product;
            }
        }
        let expected = sign_product * min_abs;

        let diff = (result.value() - expected).abs();
        assert!(
            diff < 1e-6,
            "boxplus_minsum_n mismatch: got {}, expected {} for {:?}",
            result.value(),
            expected,
            llrs
        );
    }
}

#[test]
fn test_saturate_batch() {
    let llrs = vec![
        Llr::new(100.0f32),
        Llr::new(-100.0f32),
        Llr::new(5.0f32),
        Llr::new(-5.0f32),
    ];

    let saturated = Llr::saturate_batch(&llrs, 10.0);

    assert_eq!(saturated[0].value(), 10.0);
    assert_eq!(saturated[1].value(), -10.0);
    assert_eq!(saturated[2].value(), 5.0);
    assert_eq!(saturated[3].value(), -5.0);
}

#[test]
fn test_hard_decision_batch() {
    let llrs = vec![
        Llr::new(3.0f32),
        Llr::new(-2.0f32),
        Llr::new(0.5f32),
        Llr::new(-0.1f32),
        Llr::new(0.0f32), // bit 0 (tie)
    ];

    let bits = Llr::hard_decision_batch(&llrs);

    assert_eq!(bits, vec![false, true, false, true, false]);
}

#[test]
fn test_large_batch_performance() {
    let llrs: Vec<Llr> = (0..1000)
        .map(|i| {
            let val = (i as f32) * 0.1;
            if i % 3 == 0 {
                Llr::new(-val)
            } else {
                Llr::new(val)
            }
        })
        .collect();

    let result = Llr::boxplus_minsum_n(&llrs);
    assert!(result.value().is_finite());

    let saturated = Llr::saturate_batch(&llrs, 50.0);
    assert_eq!(saturated.len(), llrs.len());

    let bits = Llr::hard_decision_batch(&llrs);
    assert_eq!(bits.len(), llrs.len());
}

#[cfg(feature = "simd")]
#[test]
fn test_simd_detection() {
    let llrs = vec![Llr::new(1.0f32), Llr::new(2.0f32)];
    let _ = Llr::boxplus_minsum_n(&llrs);
}

#[test]
fn llr_batches_match_scalar_at_vector_boundaries() {
    use gf2_kernels_simd::llr::{try_hard_decision_f32_batch, try_saturate_f32_batch};

    let values = [
        f32::NEG_INFINITY,
        -6.0,
        -3.0,
        -f32::from_bits(1),
        -0.0,
        0.0,
        f32::from_bits(1),
        3.0,
        6.0,
        f32::INFINITY,
        f32::from_bits(0x7fc0_1234),
        f32::from_bits(0xff80_1234),
    ];
    for len in [0, 1, 7, 8, 9, 15, 16, 17, 63, 64, 65, 1024, 4097] {
        for offset in 0..values.len() {
            let llrs: Vec<_> = (0..len)
                .map(|i| Llr::new(values[(i + offset) % values.len()]))
                .collect();
            let decisions: Vec<_> = llrs.iter().map(|llr| llr.hard_decision()).collect();
            assert_eq!(Llr::hard_decision_batch(&llrs), decisions);
            if let Some(avx2) = try_hard_decision_f32_batch(&llrs, Llr::value) {
                assert_eq!(avx2, decisions);
            }
            for max in [-0.0, 0.0, 3.0, f32::INFINITY] {
                let expected: Vec<_> = llrs.iter().map(|llr| llr.saturate(max)).collect();
                for (route, actual) in [
                    ("public", Some(Llr::saturate_batch(&llrs, max))),
                    (
                        "avx2",
                        try_saturate_f32_batch(&llrs, max, Llr::value, Llr::new),
                    ),
                ] {
                    let Some(actual) = actual else { continue };
                    assert_eq!(actual.len(), expected.len());
                    for (i, (a, b)) in actual.into_iter().zip(&expected).enumerate() {
                        assert_eq!(
                            a.value().to_bits(),
                            b.value().to_bits(),
                            "{route}, len={len}, max={max}, lane={i}"
                        );
                    }
                }
            }
        }
    }

    let has_avx2 = try_hard_decision_f32_batch(&[], Llr::value).is_some();
    for max in [-1.0, f32::NEG_INFINITY, f32::NAN] {
        assert!(Llr::saturate_batch(&[], max).is_empty());
        if has_avx2 {
            assert!(try_saturate_f32_batch(&[], max, Llr::value, Llr::new)
                .unwrap()
                .is_empty());
        }
        for len in [1, 8, 65] {
            let llrs = vec![Llr::new(0.0); len];
            assert!(std::panic::catch_unwind(|| Llr::saturate_batch(&llrs, max)).is_err());
            if has_avx2 {
                assert!(std::panic::catch_unwind(|| {
                    try_saturate_f32_batch(&llrs, max, Llr::value, Llr::new)
                })
                .is_err());
            }
        }
    }
}
