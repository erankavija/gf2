use super::*;

fn expected_kernel(scalar_only: bool, words: usize) -> WideProductObservation {
    if cfg!(feature = "simd") && !scalar_only {
        if let Some(fns) = gf2_kernels_simd::gf2m_wide::detect() {
            return WideProductObservation {
                lane: WideProductLane::Kernel(fns.lane),
                kernel_words: words,
            };
        }
    }
    WideProductObservation {
        lane: WideProductLane::Portable,
        kernel_words: 1,
    }
}

fn observed<T>(expected: WideProductObservation, run: impl FnOnce() -> T) -> T {
    LAST_CLMUL_WIDE_LANE.set(None);
    let result = run();
    assert_eq!(LAST_CLMUL_WIDE_LANE.get(), Some(expected));
    result
}

#[test]
fn two_word_product_dispatch() {
    let a = [3, 1 << 63];
    let b = [1 << 63, 3];
    for accumulate in [false, true] {
        let dirty = [u64::MAX, 1, 2, 3];
        let mut expected = if accumulate { dirty } else { [0; 4] };
        clmul_wide_slice_portable(&a, &b, &mut expected);

        let mut padded = dirty;
        observed(expected_kernel(false, 4), || {
            if accumulate {
                clmul_slice(&a, &b, &mut padded);
            } else {
                clmul_slice_overwrite(&a, &b, &mut padded);
            }
        });
        assert_eq!(padded, expected);

        for scalar in [true, false] {
            let mut fixed = dirty;
            observed(expected_kernel(scalar, 2), || {
                clmul_wide_slice_with_choice(&a, &b, &mut fixed, accumulate, scalar);
            });
            assert_eq!(fixed, expected);
        }
    }
}
