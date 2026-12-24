//! Bitwise LDPC min-sum conformance on host and device.
#![cfg(feature = "hip")]

use gf2_coding::ldpc::{min_sum_check_row, MinSumRule};
use gf2_coding::llr::Llr;
use gf2_kernels_hip::launch_ldpc_bp::test_support::{device_check_rows, host_check_row};
use gf2_kernels_hip::GpuBpAlgorithm;

const RULES: [(GpuBpAlgorithm, MinSumRule); 3] = [
    (GpuBpAlgorithm::MinSum, MinSumRule::Plain),
    (
        GpuBpAlgorithm::NormalizedMinSum(0.75),
        MinSumRule::Normalized(0.75),
    ),
    (GpuBpAlgorithm::OffsetMinSum(0.5), MinSumRule::Offset(0.5)),
];

fn cpu_row(values: &[f32], rule: MinSumRule) -> Vec<u32> {
    let inputs: Vec<_> = values.iter().copied().map(Llr::new).collect();
    let mut outputs = vec![Llr::zero(); values.len()];
    min_sum_check_row(rule, &inputs, &mut outputs);
    outputs.iter().map(|llr| llr.value().to_bits()).collect()
}

fn assert_min_sum_contract_matches_cpu(values: &[f32]) {
    for (algorithm, rule) in RULES {
        let actual: Vec<_> = host_check_row(values, algorithm)
            .into_iter()
            .map(f32::to_bits)
            .collect();
        assert_eq!(actual, cpu_row(values, rule), "{algorithm:?}, {values:?}");
    }
}

#[test]
fn min_sum_host_device_contract_matches_cpu_on_signed_zero_and_nan() {
    let negative_nan = f32::from_bits(f32::NAN.to_bits() | (1_u32 << 31));
    assert_min_sum_contract_matches_cpu(&[-0.0, 1.0, 2.0]);
    assert_min_sum_contract_matches_cpu(&[0.0, -0.0, -3.0]);
    assert_min_sum_contract_matches_cpu(&[f32::NAN, 2.0, -1.0]);
    assert_min_sum_contract_matches_cpu(&[negative_nan, 2.0, -1.0]);
    assert_min_sum_contract_matches_cpu(&[f32::NAN, f32::NAN]);
    assert_min_sum_contract_matches_cpu(&[f32::NAN, -0.0, -2.0]);
}

#[test]
fn device_min_sum_matches_cpu_on_signed_zero_and_nan() {
    match gf2_kernels_hip::host::device_mem_info() {
        Ok((free, total)) => {
            eprintln!("device-memory free={free} total={total}");
        }
        Err(error) if std::env::var_os("GF2_REQUIRE_GPU").is_some() => {
            panic!("GF2_REQUIRE_GPU is set but device discovery failed: {error}");
        }
        Err(error) => {
            eprintln!("skipping device min-sum conformance: {error}");
            return;
        }
    }

    let positive_nan = f32::from_bits(0x7fc0_0000);
    let negative_nan = f32::from_bits(0xffc0_0000);
    let cases = [
        ("negative-zero", [-0.0, 1.0, 2.0]),
        ("both-zeros", [0.0, -0.0, -3.0]),
        ("positive-nan", [positive_nan, 2.0, -1.0]),
        ("negative-nan", [negative_nan, 2.0, -1.0]),
        ("all-nan", [positive_nan, negative_nan, positive_nan]),
        ("nan-and-negative-zero", [positive_nan, -0.0, -2.0]),
    ];

    let rows = cases.map(|(_, values)| values);
    for (algorithm, rule) in RULES {
        let outputs = device_check_rows(&rows, algorithm, 0).expect("run device check update");
        assert_eq!(outputs.len(), cases.len());
        for ((label, values), device_row) in cases.iter().zip(outputs) {
            let actual: Vec<_> = device_row.iter().map(|v| v.to_bits()).collect();
            eprintln!(
                "device-min-sum algorithm={algorithm:?} case={label} output-bits={actual:08x?}"
            );
            assert_eq!(
                actual,
                cpu_row(values, rule),
                "{algorithm:?}, case {label}, inputs {values:?}"
            );
        }
    }
}
