//! An F_7 launch before the tables are registered. The registration is
//! process-wide, so this binary holds no test that registers them.
#![cfg(feature = "hip")]

use gf2_kernels_hip::host::DeviceId;
use gf2_kernels_hip::permanent::permanent_gf7_batch_dispatch;
use gf2_kernels_hip::HipError;

#[test]
fn an_f7_launch_without_tables_names_the_missing_registration() {
    let refused = permanent_gf7_batch_dispatch(&[1], 1, 1, DeviceId::default()).unwrap_err();
    assert_eq!(refused, HipError::Gf7LutsUnregistered);
    assert!(!refused.is_recoverable());
}
