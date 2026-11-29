//! Raw check-node messages for cross-checking the HIP kernel against a decoder.
use super::{ffi, GpuBpAlgorithm, GpuLdpcBp, HipError, LdpcGraphLayout};
use crate::check_hip;
use crate::host::synchronize_device;
use std::ptr;

/// One host evaluation of the kernel's min-sum reduction per excluded edge.
///
/// # Panics
///
/// Panics if the row length exceeds the kernel's signed 32-bit index range.
pub fn host_check_row(values: &[f32], algorithm: GpuBpAlgorithm) -> Vec<f32> {
    let length = i32::try_from(values.len()).expect("check degree fits i32");
    (0..length)
        .map(|excluded| {
            // SAFETY: the host slice spans length live values, and excluded indexes that slice.
            unsafe {
                ffi::gf2_ldpc_min_sum_contract_reduce(
                    values.as_ptr(),
                    length,
                    excluded,
                    algorithm.code(),
                    algorithm.alpha(),
                    algorithm.beta(),
                )
            }
        })
        .collect()
}

/// Run one degree-three check update per frame and return the edge messages.
///
/// # Panics
///
/// Panics if the number of edge messages exceeds the kernel's signed 32-bit index range.
pub fn device_check_rows(
    rows: &[[f32; 3]],
    algorithm: GpuBpAlgorithm,
) -> Result<Vec<[f32; 3]>, HipError> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let inputs = rows.as_flattened();
    let batch = i32::try_from(inputs.len()).expect("edge count fits i32") / 3;
    let layout = LdpcGraphLayout {
        n: 3,
        m: 1,
        check_row_ptr: vec![0, 3],
        check_edge_var: vec![0, 1, 2],
        check_edge_to_var_edge: vec![0, 1, 2],
        var_col_ptr: vec![0, 1, 2, 3],
        var_edge_to_check_edge: vec![0, 1, 2],
    };
    let decoder = GpuLdpcBp::new(&layout, rows.len(), 0)?;
    decoder.d_v2c.copy_from_host(inputs)?;
    // SAFETY: decoder owns all live buffers. Each input and output frame has
    // three edges in the one-check layout. Null selects the default stream and
    // disables per-frame early termination.
    check_hip(
        unsafe {
            ffi::launch_ldpc_check_update(
                decoder.d_v2c.as_ptr().cast(),
                decoder.d_c2v.as_mut_ptr().cast(),
                decoder.d_check_row_ptr.as_ptr().cast(),
                decoder.d_check_edge_to_var_edge.as_ptr().cast(),
                ptr::null(),
                1,
                3,
                batch,
                algorithm.code(),
                algorithm.alpha(),
                algorithm.beta(),
                ptr::null_mut(),
            )
        },
        "launch_ldpc_check_update",
    )?;
    synchronize_device()?;
    let mut outputs = vec![[0.0; 3]; rows.len()];
    decoder.d_c2v.copy_to_host(outputs.as_flattened_mut())?;
    Ok(outputs)
}
