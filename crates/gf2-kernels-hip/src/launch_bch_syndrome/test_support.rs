//! The `gf_mul` of the syndrome kernel on arbitrary operands, which binary BCH
//! coefficients cannot supply.

use std::ptr;

use super::BchFieldTables;
use crate::host::{DeviceBuffer, DeviceId};
use crate::{check_hip, check_kernel_sizes, ffi, HipError};

/// Computes `out[j] = a[j] * b[j]` over GF(2^m) on the device with the
/// `gf_mul` of the syndrome kernel. The tables are uploaded on each call.
///
/// # Errors
///
/// Returns [`HipError`] on device allocation, memcpy, launch, or sync failure.
/// A failed device wait retains pending default-stream storage for the life of the
/// process. Later default-stream submissions and device waits on that device return
/// the saved cause.
///
/// # Panics
///
/// Panics if `a.len() != b.len()` or `a.len()` exceeds `i32::MAX`.
pub fn gf_mul_device_batch(
    tables: &BchFieldTables,
    a: &[u16],
    b: &[u16],
    device_id: DeviceId,
) -> Result<Vec<u16>, HipError> {
    assert_eq!(
        a.len(),
        b.len(),
        "gf_mul_device_batch: a.len() {} != b.len() {}",
        a.len(),
        b.len()
    );
    let count = a.len();
    if count == 0 {
        return Ok(Vec::new());
    }

    check_kernel_sizes(&[count]);
    let device = crate::host::DefaultStream::select(device_id)?;
    drop(device.target().state().admit()?);
    let d_log = DeviceBuffer::<u16>::new(tables.log.len(), device_id)?;
    let d_exp = DeviceBuffer::<u16>::new(tables.exp.len(), device_id)?;
    let d_a = DeviceBuffer::<u16>::new(count, device_id)?;
    let d_b = DeviceBuffer::<u16>::new(count, device_id)?;
    let d_out = DeviceBuffer::<u16>::new(count, device_id)?;

    let operands = [
        d_a.owner(),
        d_b.owner(),
        d_log.owner(),
        d_exp.owner(),
        d_out.owner(),
    ];
    device.run(operands, || {
        d_log.copy_from_host(&tables.log)?;
        d_exp.copy_from_host(&tables.exp)?;
        d_a.copy_from_host(a)?;
        d_b.copy_from_host(b)?;

        // SAFETY: all five device buffers were just allocated (`d_a`/`d_b`/`d_out`
        // sized `count`, the tables sized to their slices). The kernel reads the
        // `count` operands and tables and writes `count` products. Null = default
        // stream.
        check_hip(
            unsafe {
                ffi::launch_gf_mul_test(
                    d_a.as_ptr() as *const u16,
                    d_b.as_ptr() as *const u16,
                    d_log.as_ptr() as *const u16,
                    d_exp.as_ptr() as *const u16,
                    d_out.as_mut_ptr() as *mut u16,
                    tables.order,
                    count as i32,
                    ptr::null_mut(),
                )
            },
            "launch_gf_mul_test",
        )
    })?;

    let mut out = vec![0u16; count];
    d_out.copy_to_host(&mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gf2_core::field::resources::ResourcePolicy;
    use gf2_core::gf2m::Gf2mField;

    #[test]
    fn products_wait_on_every_exit() {
        crate::host::completion::seam::check_device_launch("launch_gf_mul_test", 5, 0, || {
            let tables = BchFieldTables::new(1, vec![1], vec![0, 0]);
            gf_mul_device_batch(&tables, &[1], &[1], DeviceId::default())
        });
    }

    #[test]
    fn test_gpu_gf16_mul_exhaustive_matches_cpu() {
        let field = Gf2mField::new(4, 0b10011).with_resources(ResourcePolicy::Prepare);
        let tables = BchFieldTables::new(
            field.extension_degree(),
            field.exp_table().expect("tables").to_vec(),
            field.log_table().expect("tables").to_vec(),
        );

        let mut a_in: Vec<u16> = Vec::with_capacity(256);
        let mut b_in: Vec<u16> = Vec::with_capacity(256);
        for a in 0u16..16 {
            for b in 0u16..16 {
                a_in.push(a);
                b_in.push(b);
            }
        }
        let gpu =
            gf_mul_device_batch(&tables, &a_in, &b_in, DeviceId::default()).expect("device gf_mul");
        assert_eq!(gpu.len(), 256);

        for (idx, (&a, &b)) in a_in.iter().zip(b_in.iter()).enumerate() {
            let cpu = (&field.element(a as u64) * &field.element(b as u64)).value() as u16;
            assert_eq!(
                gpu[idx], cpu,
                "gf_mul({a}, {b}) GPU {} != CPU {cpu}",
                gpu[idx]
            );
        }
    }
}
