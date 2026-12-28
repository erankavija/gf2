use super::tests::{MatScalarC7Cfg, MatScalarQ7Cfg};
use super::{CellStore, FieldMatrix};
use crate::field::{ConstField, FieldIdentity, FieldVec, FiniteField};
use crate::gf2m::{Gf256, Gf2mWide, Poly11d};
use crate::gfp::{specialized::GoldilocksFp, Fp};
use crate::gfpn::{quotient::ConstGf125, CubicExt, ExtConfig, QuadraticExt};
use std::alloc::Layout;
use std::mem::{needs_drop, offset_of};

#[test]
fn field_identity_and_extension_bases_inherit_thread_safety() {
    fn send_sync<T: Send + Sync>() {}
    fn check<F: FieldIdentity, C: ExtConfig>() {
        send_sync::<F>();
        send_sync::<C::BaseField>();
    }
    check::<Fp<7>, MatScalarC7Cfg>();
}

fn cells<F: FiniteField>(matrix: &FieldMatrix<F>) -> &F::Cells {
    fn check<F: FiniteField, S: CellStore<F> + Send + Sync>() {}
    check::<F, F::Cells>();
    &matrix.data
}

struct VecMatrix<F: FiniteField> {
    rows: usize,
    cols: usize,
    data: FieldVec<F>,
}

fn check_const_store<F: ConstField<Cells = FieldVec<F>>>() {
    assert_eq!(
        Layout::new::<FieldMatrix<F>>(),
        Layout::new::<VecMatrix<F>>()
    );
    assert_eq!(
        offset_of!(FieldMatrix<F>, rows),
        offset_of!(VecMatrix<F>, rows)
    );
    assert_eq!(
        offset_of!(FieldMatrix<F>, cols),
        offset_of!(VecMatrix<F>, cols)
    );
    assert_eq!(
        offset_of!(FieldMatrix<F>, data),
        offset_of!(VecMatrix<F>, data)
    );
    assert_eq!(needs_drop::<FieldMatrix<F>>(), needs_drop::<VecMatrix<F>>());

    let values = [F::one(), F::zero()];
    let mut data = Vec::with_capacity(5);
    data.extend(values);
    let allocation = (data.as_ptr(), data.capacity());
    let source = VecMatrix {
        rows: 1,
        cols: 2,
        data: data.into(),
    };
    let matrix = FieldMatrix::from_row_major(source.rows, source.cols, source.data);
    assert_eq!(cells(&matrix).as_slice().as_ptr(), allocation.0);
    let returned: Vec<F> = matrix.into_row_major().into();
    assert_eq!((returned.as_ptr(), returned.capacity()), allocation);
    assert_eq!(returned, values);
}

#[test]
fn const_matrices_preserve_vec_layout_and_row_major_allocation() {
    check_const_store::<Fp<7>>();
    check_const_store::<GoldilocksFp>();
    check_const_store::<Gf256<Poly11d>>();
    check_const_store::<Gf2mWide<1, Poly11d>>();
    check_const_store::<QuadraticExt<MatScalarQ7Cfg>>();
    check_const_store::<CubicExt<MatScalarC7Cfg>>();
    check_const_store::<ConstGf125>();
}
