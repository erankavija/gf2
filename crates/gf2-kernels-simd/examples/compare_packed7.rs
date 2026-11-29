//! Qualifies packed F_7 kernels on the same inputs used for window timings.

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod comparison {
    use gf2_kernels_simd::bipedal::packed7::*;
    use gf2_kernels_simd::contract::require_detected;
    use proptest::prelude::Rng;
    use proptest::test_runner::{RngAlgorithm, TestRng};
    use std::{hint::black_box, time::Instant};

    #[derive(Clone, Copy)]
    enum Kernel {
        Binary(F7BinaryKernelFn),
        Unary(F7UnaryKernelFn),
    }

    impl Kernel {
        fn apply(self, a: &[u64], b: &[u64], out: &mut [u64]) {
            match self {
                Self::Binary(f) => f(a, b, out),
                Self::Unary(f) => f(a, out),
            }
        }
    }

    fn operations(fns: F7AvxFns) -> [Kernel; 4] {
        [
            Kernel::Binary(fns.add_fn),
            Kernel::Binary(fns.sub_fn),
            Kernel::Binary(fns.mul_fn),
            Kernel::Unary(fns.neg_fn),
        ]
    }

    fn input(elements: usize, seed: u8) -> Vec<u64> {
        let mut rng = TestRng::from_seed(RngAlgorithm::ChaCha, &[seed; 32]);
        let mut words = vec![0; elements.div_ceil(16).next_multiple_of(4)];
        for i in 0..elements {
            words[i / 16] |= rng.random_range(0_u64..7) << (4 * (i % 16));
        }
        words
    }

    pub(super) fn run(check_only: bool) {
        let scalar = F7AvxFns {
            add_fn: scalar_add7_batch,
            sub_fn: scalar_sub7_batch,
            mul_fn: scalar_mul7_batch,
            neg_fn: scalar_neg7_batch,
        };
        let routes = [
            ("scalar-lut", operations(scalar)),
            (
                "avx2-default",
                operations(require_detected("avx2-default", detect_avx2_f7())),
            ),
            (
                "avx2-nibble",
                operations(require_detected("avx2-nibble", detect_avx2_f7_nibble())),
            ),
            (
                "avx2-gather",
                operations(require_detected("avx2-gather", detect_avx2_f7_gather())),
            ),
        ];
        let ops = ["add", "sub", "mul", "neg"];
        let fixtures =
            [0, 63, 64, 121, 128, 1024, 16384, 131072].map(|n| (n, input(n, 0xbb), input(n, 0xee)));
        for (n, a, b) in &fixtures {
            for (op, name) in ops.iter().enumerate() {
                let mut expected = vec![0; a.len()];
                routes[0].1[op].apply(a, b, &mut expected);
                for (route, kernels) in &routes {
                    let mut actual = vec![u64::MAX; a.len()];
                    kernels[op].apply(a, b, &mut actual);
                    assert_eq!(actual, expected, "{route} {name} at {n} elements");
                }
            }
        }
        eprintln!("Qualified scalar LUT, AVX2 default, nibble and gather for add/sub/mul/neg on {} slice lengths", fixtures.len());
        if check_only {
            return;
        }
        println!("round\telements\twords\top\troute\tns_per_call\tns_per_element");
        for (n, a, b) in fixtures {
            if n == 0 {
                continue;
            }
            let calls = 262_144_usize.div_ceil(n).max(16);
            let mut out = vec![0; a.len()];
            for (op, name) in ops.iter().enumerate() {
                for round in 0..routes.len() {
                    for slot in 0..routes.len() {
                        let (route, kernels) = routes[(round + slot) % routes.len()];
                        let kernel = kernels[op];
                        kernel.apply(&a, &b, &mut out);
                        let start = Instant::now();
                        for _ in 0..calls {
                            kernel.apply(black_box(&a), black_box(&b), black_box(&mut out));
                        }
                        let ns = start.elapsed().as_nanos() as f64 / calls as f64;
                        black_box(&out);
                        println!(
                            "{round}\t{n}\t{}\t{name}\t{route}\t{ns:.3}\t{:.6}",
                            a.len(),
                            ns / n as f64
                        );
                    }
                }
            }
        }
    }
}

fn main() {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    match std::env::args().nth(1).as_deref() {
        Some("--check") => comparison::run(true),
        Some("--measure") => comparison::run(false),
        _ => panic!("expected --check or --measure"),
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    panic!("the packed F_7 AVX2 comparison requires x86 with AVX2");
}
