use super::*;
use crate::gf2m::barrett::reference_reduce_wide;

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

        let mut stack = dirty;
        let write = if accumulate {
            ProductWrite::Accumulate
        } else {
            ProductWrite::Overwrite
        };
        observed(expected_kernel(false, 4), || {
            split::clmul_array_into(&a, &b, &mut stack, ClmulSplit::structural(), write);
        });
        assert_eq!(stack, expected);

        let public = observed(expected_kernel(false, 2), || {
            if accumulate {
                let mut out = dirty;
                clmul_wide_slice(&a, &b, &mut out);
                out
            } else {
                clmul_wide::<2, 4>(&a, &b)
            }
        });
        assert_eq!(public, expected);

        for scalar in [true, false] {
            let mut fixed = dirty;
            observed(expected_kernel(scalar, 2), || {
                clmul_wide_slice_with_choice(&a, &b, &mut fixed, accumulate, scalar);
            });
            assert_eq!(fixed, expected);
        }
    }
}

#[test]
fn two_word_reduction_dispatch() {
    for (m, tail) in [(65, 0x40001), (127, 3), (128, 0x87)] {
        let reducer = BarrettReducerWide::new([tail, 0], m);
        for bit in [m - 1, m, 2 * m - 2] {
            let mut product = [0; 4];
            product[bit as usize / 64] = 1 << (bit % 64);
            let expected = reference_reduce_wide(&product, reducer.modulus(), m);
            assert_eq!(reducer.reduce(&product), expected);
            assert_eq!(reducer.reduce_slice(&product), expected);
            for scalar in [false, true] {
                LAST_CLMUL_WIDE_LANE.set(None);
                assert_eq!(reducer.reduce_slice_routed(&product, scalar), expected);
                assert_eq!(
                    LAST_CLMUL_WIDE_LANE.get(),
                    (bit >= m).then(|| expected_kernel(scalar, 2))
                );
            }
        }
    }
}

fn words(x: u128) -> [u64; 2] {
    [x as u64, (x >> 64) as u64]
}

#[test]
fn two_word_field_product_dispatch() {
    use super::tests::Gf2m128TestConfig as C;
    use crate::field::modulus_select::SelectExtension;
    use crate::field::resources::{Prepare, Prohibit};
    use crate::field::BinaryPrimeExt;
    use crate::gf2m::ScalarDispatch;
    use crate::gfp::Fp;

    fn check_static<T: Gf2mWideConfig<2>, R: ResourceMarker>(a: u128, b: u128, expected: [u64; 2]) {
        let x = Gf2mWide::<2, T, R>::new(words(a));
        let y = Gf2mWide::<2, T, R>::new(words(b));
        let check = || {
            let z = observed(expected_kernel(T::SCALAR_DISPATCH, 2), || x * y);
            assert_eq!(*z.words(), expected);
            assert_eq!(z.resource_policy(), ResourcePolicy::Ordinary);
        };
        check();
        x.prepare_resources();
        y.prepare_resources();
        check();
    }

    let ext = BinaryPrimeExt::<u128>::select(Fp::<2>::new(0), C::M).unwrap();
    let field = ext.field();
    assert_eq!(words(field.modulus_tail()), C::MODULUS);
    let handles: Vec<_> = [
        ResourcePolicy::Ordinary,
        ResourcePolicy::Prepare,
        ResourcePolicy::Prohibit,
    ]
    .into_iter()
    .flat_map(|p| {
        [false, true].map(|s| (field.clone().with_resources(p).with_scalar_dispatch(s), s))
    })
    .collect();
    let top = 1 << 127;
    for (a, b) in [(0, 7), (7, 0), (7, 3), (top, 2), (u128::MAX, u128::MAX)] {
        let mut raw = [0; 4];
        clmul_wide_slice_portable(&words(a), &words(b), &mut raw);
        let expected = reference_reduce_wide(&raw, &C::MODULUS, C::M as u32);
        check_static::<C, Ordinary>(a, b, expected);
        check_static::<C, Prepare>(a, b, expected);
        check_static::<C, Prohibit>(a, b, expected);
        check_static::<ScalarDispatch<C>, Ordinary>(a, b, expected);
        check_static::<ScalarDispatch<C>, Prepare>(a, b, expected);
        check_static::<ScalarDispatch<C>, Prohibit>(a, b, expected);

        for (lhs, sx) in &handles {
            for (rhs, sy) in &handles {
                let x = lhs.element(a);
                let y = rhs.element(b);
                let policy = lhs.resource_policy().meet(rhs.resource_policy());
                let winner = if lhs.resource_policy() == policy {
                    &x
                } else {
                    &y
                };
                for prepared in [false, true] {
                    if prepared {
                        x.prepare_resources();
                        y.prepare_resources();
                    }
                    LAST_CLMUL_WIDE_LANE.set(None);
                    let z = &x * &y;
                    assert_eq!(words(z.value()), expected);
                    assert!(z.shares_handle(winner));
                    assert_eq!(z.resource_policy(), policy);
                    assert_eq!(
                        LAST_CLMUL_WIDE_LANE.get(),
                        (a != 0 && b != 0).then(|| expected_kernel(*sx || *sy, 2))
                    );
                }
            }
        }
    }
}
