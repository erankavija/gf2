//! Violated caller conditions of the kernel entry points: each published
//! pointer panics under its kernel's name instead of reaching an unchecked
//! access, and accepts the shapes with a zero dimension that its contract
//! admits.

#![cfg(any(target_arch = "x86", target_arch = "x86_64"))]

use std::panic::{catch_unwind, AssertUnwindSafe};

use gf2_kernels_simd::bipedal::{self, packed5, packed7};
use gf2_kernels_simd::{fp_medium, fp_medium_f64, fp_medium_ple, fp_small, fp_small_f32};
use gf2_kernels_simd::{fp_small_panel, fp_small_ple, gf2m, mersenne, modem};

/// Dimensions whose three shape products overflow `usize`.
const OVERFLOWING: (usize, usize, usize) = (1 << 63, 2, 2);

/// Requires `call` to panic with a message that opens with `kernel` and
/// names `condition`.
#[track_caller]
fn rejects(kernel: &str, condition: &str, call: impl FnOnce()) {
    let payload = catch_unwind(AssertUnwindSafe(call)).expect_err(&format!(
        "{kernel}: accepted arguments that break `{condition}`"
    ));
    let message = payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| {
            payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_owned())
        })
        .unwrap_or_default();
    assert!(
        message.starts_with(kernel) && message.contains(condition),
        "{kernel}: panic message {message:?} does not name `{condition}`"
    );
}

/// The detected bundle, or a skip line on a host without the features.
macro_rules! detected {
    ($detect:expr) => {
        match $detect {
            Some(fns) => fns,
            None => {
                eprintln!("skipped: the host lacks the kernel's processor features");
                return;
            }
        }
    };
}

#[test]
fn mersenne31_gemm_slab_checks_strides_and_merges_canonical_residues() {
    let fns = detected!(mersenne::detect());
    let run = fns.m31_gemm_slab_unchecked_fn;
    let strip = mersenne::M31_GEMM_STRIP;
    let p = (1u32 << 31) - 1;
    for depth in [1, 3, 4, 5, 63, 64, 65] {
        let rows = 3;
        let stride = depth + 2;
        let mut left = vec![p - 1; (rows - 1) * stride + depth];
        left[stride..stride + depth].fill(p - 2);
        let right: Vec<_> = (0..depth * strip)
            .map(|i| p - 1 - (i % strip) as u32)
            .collect();
        let mut acc = vec![p - 1; rows * strip];
        let mut expected = acc.clone();
        for (i, value) in expected.iter_mut().enumerate() {
            let row = i / strip;
            let col = i % strip;
            let sum: u128 = (0..depth)
                .map(|d| u128::from(left[row * stride + d]) * u128::from(right[d * strip + col]))
                .sum();
            *value = ((sum + u128::from(*value)) % u128::from(p)) as u32;
        }
        run(&left, stride, &right, &mut acc);
        assert_eq!(acc, expected, "depth {depth}");
    }

    let kernel = "m31_gemm_slab";
    rejects(kernel, "left stride", || {
        run(&[0; 8], 1, &[0; 16], &mut [0; 8])
    });
    rejects(kernel, "left extent overflows", || {
        run(&[0; 8], usize::MAX, &[0; 8], &mut [0; 16])
    });
    rejects(kernel, "left extent", || {
        run(&[0; 2], 2, &[0; 8], &mut [0; 16])
    });
    rejects(kernel, "right strip", || {
        run(&[0; 2], 2, &[0; 9], &mut [0; 8])
    });
    rejects(kernel, "output strip", || {
        run(&[0; 2], 2, &[0; 8], &mut [0; 9])
    });
    let mut acc = [7; 8];
    run(&[], 0, &[], &mut acc);
    assert_eq!(acc, [7; 8]);
}

/// One contract for both sparse product lanes: two rows over a two-row `b`,
/// the second row empty.
macro_rules! spmm_rejects_columns_outside_b {
    ($test:ident, $detect:expr, $kernel:literal, $cell:ty, $p:literal) => {
        #[test]
        fn $test() {
            let fns = detected!($detect);
            let b: [$cell; 32] = [1; 32];
            let run = |row_ptr: &[usize], cols: &[usize], vals: &[$cell], b: &[$cell], n| {
                let mut out: Vec<$cell> = vec![9; 32];
                (fns.spmm_fn)(row_ptr, cols, vals, b, n, $p, &mut out);
                out
            };
            let out = run(&[0, 1, 1], &[1], &[1], &b, 16);
            assert_eq!(out[..16], [1; 16]);
            assert_eq!(out[16..], [0; 16]);
            // A zero-width product reads no cell of `b`, whatever the indices.
            for cols in [&[][..], &[0], &[usize::MAX]] {
                let vals: Vec<$cell> = vec![1; cols.len()];
                for b in [&b[..], &[]] {
                    (fns.spmm_fn)(&[0, cols.len(), cols.len()], cols, &vals, b, 0, $p, &mut []);
                }
            }
            // No row, with and without the closing row pointer.
            for row_ptr in [&[][..], &[0]] {
                (fns.spmm_fn)(row_ptr, &[], &[], &b, 16, $p, &mut []);
                (fns.spmm_fn)(row_ptr, &[], &[], &[], 0, $p, &mut []);
            }
            // Rows without a stored index leave an empty `b` unread.
            let mut zeroed: [$cell; 32] = [9; 32];
            (fns.spmm_fn)(&[0, 0, 0], &[], &[], &[], 16, $p, &mut zeroed);
            assert_eq!(zeroed, [0; 32]);
            for col in [2, usize::MAX] {
                rejects($kernel, "column index", || {
                    run(&[0, 1, 1], &[col], &[1], &b, 16);
                });
            }
            rejects($kernel, "column index", || {
                run(&[0, 1, 1], &[0], &[1], &b[..8], 16);
            });
            // An index no row range names is checked as well.
            rejects($kernel, "column index", || {
                run(&[0, 1, 1], &[0, 2], &[1, 1], &b, 16);
            });
            rejects($kernel, "a_vals/a_cols length mismatch", || {
                run(&[0, 1, 1], &[0], &[1, 1], &b, 16);
            });
            rejects($kernel, "out shape", || {
                run(&[0, 1, 1], &[0], &[1], &b, 8);
            });
            rejects($kernel, "shape of out overflows", || {
                (fns.spmm_fn)(&[0, 0, 0], &[], &[], &b, usize::MAX, $p, &mut []);
            });
        }
    };
}

spmm_rejects_columns_outside_b!(
    small_prime_spmm_rejects_columns_outside_b,
    fp_small::detect(),
    "fp_small_spmm",
    u8,
    7
);
spmm_rejects_columns_outside_b!(
    medium_prime_spmm_rejects_columns_outside_b,
    fp_medium::detect(),
    "fp_medium_spmm",
    u16,
    257
);

#[test]
fn small_prime_ple_panel_rejects_window_and_table() {
    let fns = detected!(fp_small_ple::detect());
    let kernel = "ple_panel_base_canonical";
    let inv_table = [0u8, 1, 4, 5, 2, 3, 6];
    let run = |window: &mut [u8], m: usize, win: usize, table: &[u8]| {
        (fns.ple_panel_base_fn)(window, m, win, 7, table, &mut [0, 1], &mut Vec::new())
    };
    assert_eq!(run(&mut [1, 0, 0, 1], 2, 2, &inv_table), 2);
    // A panel without a cell holds no pivot.
    for (m, win) in [(0, 0), (0, 2), (2, 0)] {
        let mut row_perm: Vec<usize> = (0..m).collect();
        let pivots = (fns.ple_panel_base_fn)(
            &mut [],
            m,
            win,
            7,
            &inv_table,
            &mut row_perm,
            &mut Vec::new(),
        );
        assert_eq!(pivots, 0);
    }
    rejects(kernel, "m * win cells", || {
        run(&mut [1, 0, 0], 2, 2, &inv_table);
    });
    rejects(kernel, "overflows", || {
        run(&mut [], usize::MAX, 2, &inv_table);
    });
    rejects(kernel, "not below p", || {
        run(&mut [1, 0, 7, 1], 2, 2, &inv_table);
    });
    rejects(kernel, "shorter than p", || {
        run(&mut [1, 0, 0, 1], 2, 2, &inv_table[..6]);
    });
    // A pivot in column 0 above a second row copies a tail of `win - 1`
    // columns into the scratch row.
    let wide = |win: usize| {
        let mut window = vec![0u8; 2 * win];
        window[0] = 1;
        (fns.ple_panel_base_fn)(
            &mut window,
            2,
            win,
            7,
            &inv_table,
            &mut [0, 1],
            &mut Vec::new(),
        )
    };
    assert_eq!(wide(fp_small_ple::PANEL_SCRATCH_COLS + 1), 1);
    rejects(kernel, "PANEL_SCRATCH_COLS", || {
        wide(fp_small_ple::PANEL_SCRATCH_COLS + 2);
    });
}

#[test]
fn medium_prime_ple_panel_rejects_window_and_table() {
    let fns = detected!(fp_medium_ple::detect());
    let kernel = "ple_panel_base_canonical_u16";
    let mut inv_table = vec![0u16; 257];
    inv_table[1] = 1;
    let run = |window: &mut [u16], m: usize, win: usize, table: &[u16]| {
        (fns.ple_panel_base_fn)(window, m, win, 257, table, &mut [0, 1], &mut Vec::new())
    };
    assert_eq!(run(&mut [1, 0, 0, 1], 2, 2, &inv_table), 2);
    // A panel without a cell holds no pivot.
    for (m, win) in [(0, 0), (0, 2), (2, 0)] {
        let mut row_perm: Vec<usize> = (0..m).collect();
        let pivots = (fns.ple_panel_base_fn)(
            &mut [],
            m,
            win,
            257,
            &inv_table,
            &mut row_perm,
            &mut Vec::new(),
        );
        assert_eq!(pivots, 0);
    }
    rejects(kernel, "m * win cells", || {
        run(&mut [1, 0, 0], 2, 2, &inv_table);
    });
    rejects(kernel, "overflows", || {
        run(&mut [], usize::MAX, 2, &inv_table);
    });
    rejects(kernel, "not below p", || {
        run(&mut [1, 0, 257, 1], 2, 2, &inv_table);
    });
    rejects(kernel, "shorter than p", || {
        run(&mut [1, 0, 0, 1], 2, 2, &inv_table[..256]);
    });
    // A pivot in column 0 above a second row copies a tail of `win - 1`
    // columns into the scratch row.
    let wide = |win: usize| {
        let mut window = vec![0u16; 2 * win];
        window[0] = 1;
        (fns.ple_panel_base_fn)(
            &mut window,
            2,
            win,
            257,
            &inv_table,
            &mut [0, 1],
            &mut Vec::new(),
        )
    };
    assert_eq!(wide(fp_medium_ple::PANEL_SCRATCH_COLS + 1), 1);
    rejects(kernel, "PANEL_SCRATCH_COLS", || {
        wide(fp_medium_ple::PANEL_SCRATCH_COLS + 2);
    });
}

#[test]
fn gf2m_mul_kernel_rejects_degrees_outside_its_domain() {
    let fns = detected!(gf2m::detect());
    assert_eq!((fns.mul_fn)(1, 1, 1, 1), 1);
    assert_eq!((fns.mul_fn)(1, 1, 64, 0x1B), 1);
    for m in [0, 65, 128, usize::MAX] {
        rejects("gf2m mul kernel", "degree m must be in 1..=64", || {
            (fns.mul_fn)(1, 1, m, 1);
        });
    }
}

#[test]
fn bipedal_binary_kernels_reject_slice_shapes() {
    let fns = detected!(bipedal::detect_avx2());
    let (four, eight, three) = ([0u64; 4], [0u64; 8], [0u64; 3]);
    for (name, kernel) in [
        ("add", fns.add_fn),
        ("sub", fns.sub_fn),
        ("mul", fns.mul_fn),
    ] {
        let label = format!("bipedal {name} kernel");
        kernel(&four, &four, &four, &four, &mut [0; 4], &mut [0; 4]);
        kernel(&[], &[], &[], &[], &mut [], &mut []);
        rejects(&label, "lengths differ", || {
            kernel(&eight, &four, &eight, &eight, &mut [0; 8], &mut [0; 8])
        });
        rejects(&label, "lengths differ", || {
            kernel(&four, &four, &four, &four, &mut [0; 4], &mut [0; 8])
        });
        rejects(&label, "multiple of four", || {
            kernel(&three, &three, &three, &three, &mut [0; 3], &mut [0; 3])
        });
    }
}

#[test]
fn bipedal_unary_kernel_rejects_slice_shapes() {
    let fns = detected!(bipedal::detect_avx2());
    let label = "bipedal neg kernel";
    (fns.neg_fn)(&[0; 4], &[0; 4], &mut [0; 4], &mut [0; 4]);
    (fns.neg_fn)(&[], &[], &mut [], &mut []);
    rejects(label, "lengths differ", || {
        (fns.neg_fn)(&[0; 8], &[0; 4], &mut [0; 8], &mut [0; 8])
    });
    rejects(label, "multiple of four", || {
        (fns.neg_fn)(&[0; 3], &[0; 3], &mut [0; 3], &mut [0; 3])
    });
}

#[test]
fn f5_binary_kernels_reject_slice_shapes() {
    let fns = detected!(packed5::detect_avx2_f5());
    let (four, eight, three) = ([0u64; 4], [0u64; 8], [0u64; 3]);
    for (name, kernel) in [
        ("add", fns.add_fn),
        ("sub", fns.sub_fn),
        ("mul", fns.mul_fn),
    ] {
        let label = format!("F_5 {name} kernel");
        let (mut o0, mut o1, mut o2) = ([0u64; 4], [0u64; 4], [0u64; 4]);
        kernel(
            &four, &four, &four, &four, &four, &four, &mut o0, &mut o1, &mut o2,
        );
        kernel(&[], &[], &[], &[], &[], &[], &mut [], &mut [], &mut []);
        rejects(&label, "lengths differ", || {
            let (mut o0, mut o1, mut o2) = ([0u64; 8], [0u64; 8], [0u64; 8]);
            kernel(
                &eight, &eight, &eight, &eight, &four, &eight, &mut o0, &mut o1, &mut o2,
            )
        });
        rejects(&label, "multiple of four", || {
            let (mut o0, mut o1, mut o2) = ([0u64; 3], [0u64; 3], [0u64; 3]);
            kernel(
                &three, &three, &three, &three, &three, &three, &mut o0, &mut o1, &mut o2,
            )
        });
    }
}

#[test]
fn f5_unary_kernel_rejects_slice_shapes() {
    let fns = detected!(packed5::detect_avx2_f5());
    let label = "F_5 neg kernel";
    (fns.neg_fn)(
        &[0; 4],
        &[0; 4],
        &[0; 4],
        &mut [0; 4],
        &mut [0; 4],
        &mut [0; 4],
    );
    (fns.neg_fn)(&[], &[], &[], &mut [], &mut [], &mut []);
    rejects(label, "lengths differ", || {
        (fns.neg_fn)(
            &[0; 8],
            &[0; 8],
            &[0; 4],
            &mut [0; 8],
            &mut [0; 8],
            &mut [0; 8],
        )
    });
    rejects(label, "multiple of four", || {
        (fns.neg_fn)(
            &[0; 3],
            &[0; 3],
            &[0; 3],
            &mut [0; 3],
            &mut [0; 3],
            &mut [0; 3],
        )
    });
}

#[test]
fn f7_binary_kernels_reject_slice_shapes() {
    let fns = detected!(packed7::detect_avx2_f7());
    for (name, kernel) in [
        ("add", fns.add_fn),
        ("sub", fns.sub_fn),
        ("mul", fns.mul_fn),
    ] {
        let label = format!("F_7 {name} kernel");
        kernel(&[0; 4], &[0; 4], &mut [0; 4]);
        kernel(&[], &[], &mut []);
        rejects(&label, "lengths differ", || {
            kernel(&[0; 8], &[0; 4], &mut [0; 8])
        });
        rejects(&label, "lengths differ", || {
            kernel(&[0; 4], &[0; 4], &mut [0; 8])
        });
        rejects(&label, "multiple of four", || {
            kernel(&[0; 3], &[0; 3], &mut [0; 3])
        });
    }
}

#[test]
fn f7_unary_kernel_rejects_slice_shapes() {
    let fns = detected!(packed7::detect_avx2_f7());
    let label = "F_7 neg kernel";
    (fns.neg_fn)(&[0; 4], &mut [0; 4]);
    (fns.neg_fn)(&[], &mut []);
    rejects(label, "lengths differ", || {
        (fns.neg_fn)(&[0; 8], &mut [0; 4])
    });
    rejects(label, "multiple of four", || {
        (fns.neg_fn)(&[0; 3], &mut [0; 3])
    });
}

#[test]
fn small_prime_gemm_row_panel_rejects_wrapping_shape() {
    let fns = detected!(fp_small::detect());
    let kernel = "fp_small_gemm_row_panel";
    let mut out = [0u8; 2];
    (fns.gemm_row_panel_fn)(&[1, 2], &[1, 1, 2, 2], 2, 2, 7, &mut out);
    assert_eq!(out, [3, 6]);
    // An empty sum is zero; a product without a column writes nothing.
    let mut empty_sum = [9u8; 2];
    (fns.gemm_row_panel_fn)(&[], &[], 0, 2, 7, &mut empty_sum);
    assert_eq!(empty_sum, [0, 0]);
    (fns.gemm_row_panel_fn)(&[1, 2], &[], 2, 0, 7, &mut []);
    (fns.gemm_row_panel_fn)(&[], &[], 0, 0, 7, &mut []);
    rejects(kernel, "overflows", || {
        (fns.gemm_row_panel_fn)(&[1, 2], &[], 2, usize::MAX, 7, &mut [])
    });
    rejects(kernel, "bt shape", || {
        (fns.gemm_row_panel_fn)(&[1, 2], &[1, 1, 2], 2, 2, 7, &mut [0; 2])
    });
}

/// Runs the whole-product cases over one pointer of the shape
/// `(a, bt, m, k, n, p, c)`.
macro_rules! whole_gemm_cases {
    ($kernel:expr, $name:expr, $one:expr, $p:expr, $zero:expr) => {{
        let kernel = $kernel;
        let (m, k, n) = OVERFLOWING;
        let mut c = [$zero; 1];
        kernel(&[$one; 1], &[$one; 1], 1, 1, 1, $p, &mut c);
        // Shapes with a zero dimension pass the shape checks; an empty sum
        // is zero.
        let mut empty_sum = [$zero + 1; 4];
        kernel(&[], &[], 2, 0, 2, $p, &mut empty_sum);
        assert_eq!(empty_sum, [$zero; 4], "{}: k == 0 output", $name);
        kernel(&[], &[$one; 4], 0, 2, 2, $p, &mut []);
        kernel(&[$one; 4], &[], 2, 2, 0, $p, &mut []);
        kernel(&[], &[], 0, 0, 0, $p, &mut []);
        rejects($name, "overflows", || {
            kernel(&[], &[$one; 4], m, k, n, $p, &mut [])
        });
        rejects($name, "a shape", || {
            kernel(&[$one; 3], &[$one; 4], 2, 2, 2, $p, &mut [$zero; 4])
        });
        rejects($name, "c shape", || {
            kernel(&[$one; 4], &[$one; 4], 2, 2, 2, $p, &mut [$zero; 3])
        });
    }};
}

#[test]
fn small_prime_panel_gemm_rejects_wrapping_shape() {
    let fns = detected!(fp_small_panel::detect());
    whole_gemm_cases!(fns.batch_gemm_fn, "fp_small_panel_gemm", 1u8, 7u8, 0u8);
}

#[test]
fn small_prime_f32_gemm_rejects_wrapping_shape() {
    let fns = detected!(fp_small_f32::detect());
    for (kernel, name) in [
        (fns.batch_gemm_fn, "fp_small_f32_gemm"),
        (fns.batch_gemm_route_a_fn, "fp_small_f32_gemm_route_a"),
    ] {
        let capped = |a: &[f32], bt: &[f32], m, k, n, p, c: &mut [u8]| {
            kernel(a, bt, m, k, n, p, fp_small_f32::K_CHUNK_CAP, c)
        };
        whole_gemm_cases!(capped, name, 1f32, 7u8, 0u8);
        rejects(name, "k_chunk_cap", || {
            kernel(&[1f32; 1], &[1f32; 1], 1, 1, 1, 7, 0, &mut [0u8; 1])
        });
    }
}

#[test]
fn medium_prime_gemm_panel_rejects_wrapping_shape() {
    let fns = detected!(fp_medium::detect());
    let kernel = fns.gemm_panel_fn;
    let with_pack = |a: &[u16], bt: &[u16], m, k, n, p, c: &mut [u16]| {
        kernel(a, bt, m, k, n, p, c, &mut Vec::new())
    };
    whole_gemm_cases!(with_pack, "fp_medium_gemm_panel", 1u16, 257u16, 0u16);
}

#[test]
fn medium_prime_f64_gemm_rejects_wrapping_shape() {
    let fns = detected!(fp_medium_f64::detect());
    let kernel = fns.batch_gemm_fn;
    let capped = |a: &[f64], bt: &[f64], m, k, n, p, c: &mut [u16]| {
        kernel(a, bt, m, k, n, p, fp_medium_f64::K_CHUNK_CAP, c)
    };
    whole_gemm_cases!(capped, "fp_medium_f64_gemm", 1f64, 257u16, 0u16);
    for cap in [0, fp_medium_f64::K_CHUNK_CAP_MAX + 1] {
        rejects("fp_medium_f64_gemm", "k_chunk_cap", || {
            kernel(&[1f64; 1], &[1f64; 1], 1, 1, 1, 257, cap, &mut [0u16; 1])
        });
    }
}

/// One contract for both precisions, over the scalar and the detected bundle.
macro_rules! pam_cases {
    ($cell:ty, $($fns:expr),+) => {
        let levels: [$cell; 4] = [-3.0, -1.0, 1.0, 3.0];
        for fns in [$($fns),+] {
            let kernel = fns.pam_sq_distances_fn;
            kernel(&[0.5], &[1.0], &[2.0], &levels, &mut [0.0; 4]);
            kernel(&[], &[], &[], &levels, &mut []);
            kernel(&[0.5], &[1.0], &[2.0], &[], &mut []);
            let short_output = catch_unwind(AssertUnwindSafe(|| {
                kernel(&[0.5], &[1.0], &[2.0], &levels, &mut [0.0; 3])
            }));
            assert!(short_output.is_err());
        }
    };
}

/// The wrapped product of two slice lengths needs operands no test holds, so
/// these cases cover the length assertion the checked product feeds; the unit
/// test of `entry_check::checked_cells` covers the overflow branch. The
/// scalar kernels index with bounds checks, so the cases require a panic and
/// no message.
#[test]
fn pam_distance_kernels_reject_output_shape() {
    pam_cases!(f32, modem::scalar_fns_f32(), modem::detect_f32());
    pam_cases!(f64, modem::scalar_fns_f64(), modem::detect_f64());
}

#[test]
fn batched_parity_checks_the_output_word_and_group_depth() {
    let kernel = detected!(gf2_kernels_simd::detect()).batched_parity_fn;
    let mut out = [7; 2];
    kernel(&[1, 1], 1, &[], &mut out);
    assert_eq!(out, [0; 2]);
    kernel(&[1, 0], 1, &[[1; 4]; 16], &mut out);
    assert_eq!(out, [u64::MAX, 0]);
    let mut groups = Vec::new();
    gf2_kernels_simd::batched_parity_groups(&[1; 64], 1, &mut groups);
    assert_eq!(groups, [[1; 4]; 16]);
    gf2_kernels_simd::batched_parity_groups(&[1; 5], 1, &mut groups);
    kernel(&[1], 1, &groups, &mut out[..1]);
    assert_eq!(out[0], 0b11111);
    rejects("batched_parity", "depth", || {
        kernel(&[], 0, &[[0; 4]], &mut []);
    });
    rejects("batched_parity", "depth", || {
        kernel(&[0; 2], 2, &[[0; 4]; 3], &mut [0]);
    });
    rejects("batched_parity", "depth", || {
        kernel(&[0; 3], 2, &[[0; 4]; 2], &mut [0; 2]);
    });
    rejects("batched_parity", "64", || {
        kernel(&[0], 1, &[[0; 4]; 17], &mut [0]);
    });
    rejects("batched_parity", "output", || {
        kernel(&[0; 2], 1, &[[0; 4]], &mut [0]);
    });
    rejects("batched_parity_groups", "depth", || {
        gf2_kernels_simd::batched_parity_groups(&[0; 3], 2, &mut groups);
    });
    rejects("batched_parity_groups", "64", || {
        gf2_kernels_simd::batched_parity_groups(&[0; 65], 1, &mut groups);
    });
}
