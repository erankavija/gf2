//! Expression-template proxy algebra over [`FieldMatrix<F>`]: operators on
//! matrix references build lazy proxies that [`Evaluate`] writes into a
//! single destination, as in `(&a * &b + &c).into()`. Converting a
//! subexpression to a [`FieldMatrix<F>`] evaluates it and ends the fusion.

use std::cell::Cell;
use std::ops::{Add, AddAssign, Mul, MulAssign, Neg, Sub, SubAssign};
use std::slice::from_ref;

use crate::field::matrix::{
    gemm_column_tiles, gemm_tiles, try_whole_gemm, FieldMatrix, GemmTileSite, ObservationPolicy,
    RecordObservations, Transposed,
};
use crate::field::resources::{mixed_slices, rebind_all, resolved_get, PolicyWitness};
use crate::field::vec::{dot_product_slices, scale_slice};
use crate::field::{ConstField, FieldVec, FiniteField};
use crate::matrix_like::MatrixLike;
use crate::reference::Routes;

/// Snapshot of kernel-call counts across all evaluator paths, read by
/// [`kernel_counts`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct KernelCounts {
    /// Calls to the plain `A·B` kernel.
    pub gemm: u64,
    /// Calls to the fused `A·B + β·C` kernel.
    pub gemm_with_beta: u64,
    /// Calls to the fused `Aᵀ·B` kernel.
    pub gemm_trans_a: u64,
    /// Calls to the fused `α·Aᵀ·B + β·C` kernel.
    pub gemm_trans_a_with_beta: u64,
    /// Calls to the fused `α·A + β·B` axpy-linear kernel.
    pub axpy_linear: u64,
    /// Calls to the scalar-scale kernel.
    pub scale_into: u64,
    /// Calls to the element-wise negation kernel.
    pub neg_into: u64,
    /// Calls to the plain copy kernel (includes materialising [`Transposed`]).
    pub copy_into: u64,
}

// Thread-local: `bump` fires on the calling thread at the kernel dispatch
// entry, so a `reset -> op -> kernel_counts` sequence on one thread is exact.
thread_local! {
    // Restored by field::matrix::observation_cells.
    pub(crate) static KC_GEMM: Cell<u64> = const { Cell::new(0) };
    // Restored by field::matrix::observation_cells.
    pub(crate) static KC_GEMM_BETA: Cell<u64> = const { Cell::new(0) };
    // Restored by field::matrix::observation_cells.
    pub(crate) static KC_GEMM_TA: Cell<u64> = const { Cell::new(0) };
    // Restored by field::matrix::observation_cells.
    pub(crate) static KC_GEMM_TA_BETA: Cell<u64> = const { Cell::new(0) };
    // Restored by field::matrix::observation_cells.
    pub(crate) static KC_AXPY: Cell<u64> = const { Cell::new(0) };
    // Restored by field::matrix::observation_cells.
    pub(crate) static KC_SCALE: Cell<u64> = const { Cell::new(0) };
    // Restored by field::matrix::observation_cells.
    pub(crate) static KC_NEG: Cell<u64> = const { Cell::new(0) };
    // Restored by field::matrix::observation_cells.
    pub(crate) static KC_COPY: Cell<u64> = const { Cell::new(0) };
}

#[inline(always)]
fn bump(key: &'static std::thread::LocalKey<Cell<u64>>) {
    key.with(|c| c.set(c.get() + 1));
}

/// Returns the kernel-call counters of the current thread since its last
/// [`reset_kernel_counts`].
///
/// Each kernel increments its counter on the calling thread at dispatch
/// entry, so a `reset_kernel_counts -> op -> kernel_counts` sequence on one
/// thread is exact while other threads run kernels.
///
/// # Examples
///
/// ```
/// use gf2_core::field::expr::{kernel_counts, reset_kernel_counts};
/// use gf2_core::field::matrix::FieldMatrix;
/// use gf2_core::gfp::Fp;
///
/// reset_kernel_counts();
/// let a = FieldMatrix::<Fp<7>>::identity(3);
/// let b = FieldMatrix::<Fp<7>>::identity(3);
/// let c = FieldMatrix::<Fp<7>>::identity(3);
/// let before = kernel_counts();
/// let _r: FieldMatrix<Fp<7>> = (&a * &b + &c).into();
/// let after = kernel_counts();
/// // Exactly one fused gemm_with_beta, no plain gemm, no axpy.
/// assert_eq!(after.gemm_with_beta - before.gemm_with_beta, 1);
/// assert_eq!(after.gemm - before.gemm, 0);
/// assert_eq!(after.axpy_linear - before.axpy_linear, 0);
/// ```
pub fn kernel_counts() -> KernelCounts {
    KernelCounts {
        gemm: KC_GEMM.with(Cell::get),
        gemm_with_beta: KC_GEMM_BETA.with(Cell::get),
        gemm_trans_a: KC_GEMM_TA.with(Cell::get),
        gemm_trans_a_with_beta: KC_GEMM_TA_BETA.with(Cell::get),
        axpy_linear: KC_AXPY.with(Cell::get),
        scale_into: KC_SCALE.with(Cell::get),
        neg_into: KC_NEG.with(Cell::get),
        copy_into: KC_COPY.with(Cell::get),
    }
}

/// Resets the current thread's kernel-call counters to zero.
pub fn reset_kernel_counts() {
    KC_GEMM.with(|c| c.set(0));
    KC_GEMM_BETA.with(|c| c.set(0));
    KC_GEMM_TA.with(|c| c.set(0));
    KC_GEMM_TA_BETA.with(|c| c.set(0));
    KC_AXPY.with(|c| c.set(0));
    KC_SCALE.with(|c| c.set(0));
    KC_NEG.with(|c| c.set(0));
    KC_COPY.with(|c| c.set(0));
}

/// Consumer side of the expression-template algebra, implemented by every
/// lazy proxy in this module and by
/// [`Transposed<&FieldMatrix<F>>`](crate::field::matrix::Transposed), but
/// not by `&FieldMatrix<F>` or by `FieldMatrix<F>`, whose impl would make the
/// `From<E: Evaluate<F>> for FieldMatrix<F>` bridge overlap the reflexive
/// `impl<T> From<T> for T`.
///
/// `evaluate_into` overwrites `out`. Implementors must assert
/// `out.shape() == self.shape()`.
///
/// For operands of one runtime field the built-in expressions settle the
/// policy of all participating entries, scalar factors included, before they
/// read an optional table. When policies differ, the most restrictive handle
/// wins, the first one in written order on ties. A product can compare the
/// handles while it computes; other expressions, and a product whose entries
/// disagree in field, policy or scalar request, first visit the leaves (see
/// [`MatrixLike::visit_leaves`]). Equal policies leave the operand that
/// supplies each result handle
/// [unspecified](crate::field::resources::ResourcePolicy). A mixed product can
/// also use linear temporary storage for its operands. Overwritten entries of
/// `out` do not participate. For a product with no inputs, `out` supplies
/// the zero witness.
pub trait Evaluate<F: FiniteField> {
    /// Consumes the expression and writes its value into `out`.
    ///
    /// # Panics
    ///
    /// Panics if `out.shape() != self.shape()`.
    ///
    /// Panics if operands it reads belong to different runtime fields, leaving
    /// the destination's contents unspecified.
    fn evaluate_into(self, out: &mut FieldMatrix<F>);

    /// Entry for [`crate::reference::Owned::evaluate_into`]. Only products
    /// that bind a matrix kernel or materialize a transpose consume routes.
    #[doc(hidden)]
    fn evaluate_into_dispatch(self, _choice: Routes, out: &mut FieldMatrix<F>)
    where
        Self: Sized,
    {
        self.evaluate_into(out);
    }

    /// Logical shape of the expression, in rows × cols.
    fn shape(&self) -> (usize, usize);
}

fn evaluate_entries<F: FiniteField, E: MatrixLike<F>>(
    expr: &E,
    out: &mut FieldMatrix<F>,
    shape_error: &str,
    check_common_field: bool,
) {
    evaluate_rows(expr, out, shape_error, check_common_field, |_, _| false);
}

/// [`evaluate_entries`] with a `row_kernel` that may write a whole row once the
/// leaves of a runtime field are known to have one policy. On `false` the cells
/// of the row are evaluated one by one.
fn evaluate_rows<F: FiniteField, E: MatrixLike<F>>(
    expr: &E,
    out: &mut FieldMatrix<F>,
    shape_error: &str,
    check_common_field: bool,
    row_kernel: impl Fn(usize, &mut [F]) -> bool,
) {
    assert_eq!(out.shape(), expr.shape(), "{shape_error}");
    let mut policy = PolicyWitness::new();
    policy.observe_matrix(expr);
    // Unscaled sums use one common field even when each entry's inputs
    // are pairwise compatible. Keep the cross-entry compatibility check.
    let one = if check_common_field {
        policy.winner().map(FiniteField::one_like)
    } else {
        None
    };
    let witness = policy.mixed();
    for r in 0..expr.rows() {
        if F::zero_hint().is_none() && witness.is_none() && row_kernel(r, out.row_mut(r)) {
            continue;
        }
        for c in 0..expr.cols() {
            let value = resolved_get(expr, r, c, witness.as_ref());
            out.set(
                r,
                c,
                match &one {
                    // The entry comes first so that it keeps its handle on
                    // ties. An entry on the handle of `one` is in its field.
                    Some(one) if !one.shares_handle(&value) => value * one,
                    _ => value,
                },
            );
        }
    }
}

/// Writes the zero matrix into a non-empty `out`, the product of operands
/// with inner dimension 0. The zero comes from `out`: such operands hold no
/// element, and a runtime-context field has no `zero_hint`.
fn fill_zero<F: FiniteField>(out: &mut FieldMatrix<F>) {
    let zero = <FieldMatrix<F> as MatrixLike<F>>::get(out, 0, 0).zero_like();
    out.as_data_mut_slice().fill(zero);
}

/// Written position of a fused addend relative to its product, as a type so
/// that the cell loops carry no order branch.
trait Written: Copy {
    const ADDEND_FIRST: bool;

    /// Adds `addend` to a product cell in written order, whose first term
    /// supplies the handle on a policy tie. Compile-time carriers have no
    /// handle and use one order.
    #[inline(always)]
    fn add_to<F: FiniteField>(self, cell: &mut F, addend: F) {
        if Self::ADDEND_FIRST && F::zero_hint().is_none() {
            let product = std::mem::replace(cell, addend);
            *cell += product;
        } else {
            *cell += addend;
        }
    }
}

/// `A · B + C`.
#[derive(Clone, Copy)]
struct ProductFirst;
impl Written for ProductFirst {
    const ADDEND_FIRST: bool = false;
}

/// `C + A · B`.
#[derive(Clone, Copy)]
struct AddendFirst;
impl Written for AddendFirst {
    const ADDEND_FIRST: bool = true;
}

/// Scan the complete product, including any addend, in written order before
/// reading even the first value of a proxy. The addend can itself be a
/// scaled expression.
fn product_witness<F: FiniteField, W: Written>(
    alpha: Option<&F>,
    a: &impl MatrixLike<F>,
    b: &impl MatrixLike<F>,
    addend: Option<&impl MatrixLike<F>>,
    _order: W,
) -> Option<F> {
    if F::zero_hint().is_some() {
        return None;
    }
    let mut policy = PolicyWitness::new();
    match addend {
        Some(c) if W::ADDEND_FIRST => policy.observe_matrix(c),
        _ => {}
    }
    if let Some(alpha) = alpha {
        policy.push::<F>(alpha.clone());
    }
    policy.observe_matrix(a);
    policy.observe_matrix(b);
    match addend {
        Some(c) if !W::ADDEND_FIRST => policy.observe_matrix(c),
        _ => {}
    }
    policy.mixed()
}

fn gemm_matrixlike<F: FiniteField>(
    transposed: bool,
    alpha: Option<F>,
    a: &impl MatrixLike<F>,
    b: &impl MatrixLike<F>,
    addend: Option<&impl MatrixLike<F>>,
    order: impl Written,
    out: &mut FieldMatrix<F>,
) {
    let (m, k) = if transposed {
        (a.cols(), a.rows())
    } else {
        a.shape()
    };
    let n = b.cols();
    assert_eq!(k, b.rows(), "gemm_matrixlike: inner dimensions must match");
    assert_eq!(
        out.shape(),
        (m, n),
        "gemm_matrixlike: output shape mismatch"
    );
    if let Some(c) = addend {
        assert_eq!(c.shape(), (m, n), "gemm_matrixlike: addend shape mismatch");
    }
    if m == 0 || n == 0 {
        return;
    }
    if k == 0 {
        if let Some(c) = addend {
            evaluate_entries(c, out, "gemm_matrixlike: output shape mismatch", true);
        } else {
            fill_zero(out);
        }
        return;
    }
    let witness = product_witness(alpha.as_ref(), a, b, addend, order);
    // Materialise mixed operands once, outside the dot products.
    let rebound = witness.as_ref().map(|w| {
        (
            FieldMatrix::materialise_resolved(a, Some(w)),
            FieldMatrix::materialise_resolved(b, Some(w)),
        )
    });
    let alpha = alpha.map(|x| match &witness {
        Some(w) => x.rebind_like(w),
        None => x,
    });
    let entry = |i, t, j| {
        let (r, c) = if transposed { (t, i) } else { (i, t) };
        if let Some((a, b)) = &rebound {
            MatrixLike::get(a, r, c) * MatrixLike::get(b, t, j)
        } else {
            resolved_get(a, r, c, None) * resolved_get(b, t, j, None)
        }
    };
    for i in 0..m {
        for j in 0..n {
            let mut acc = entry(i, 0, j);
            for t in 1..k {
                acc += entry(i, t, j);
            }
            if let Some(alpha) = &alpha {
                acc = alpha.clone() * acc;
            }
            if let Some(c) = addend {
                order.add_to(&mut acc, resolved_get(c, i, j, witness.as_ref()));
            }
            out.set(i, j, acc);
        }
    }
}

/// Kernel `out <- A · B` for concrete operands, through the blocked gemm.
fn gemm_concrete<F: FiniteField>(
    choice: Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    out: &mut FieldMatrix<F>,
) {
    bump(&KC_GEMM);
    let (m, k1) = (
        <FieldMatrix<F> as MatrixLike<F>>::rows(a),
        <FieldMatrix<F> as MatrixLike<F>>::cols(a),
    );
    let (k2, n) = (
        <FieldMatrix<F> as MatrixLike<F>>::rows(b),
        <FieldMatrix<F> as MatrixLike<F>>::cols(b),
    );
    assert_eq!(
        k1, k2,
        "gemm_concrete: inner dimensions must match ({} vs {})",
        k1, k2
    );
    assert_eq!(
        <FieldMatrix<F> as MatrixLike<F>>::shape(out),
        (m, n),
        "gemm_concrete: output shape mismatch"
    );
    if m == 0 || n == 0 {
        return;
    }
    if k1 == 0 {
        fill_zero(out);
        return;
    }
    // `gemm` returns a fresh matrix; the O(m·n) move into `out` is
    // dominated by the O(m·k·n) multiplies.
    let prod = crate::field::matrix::gemm_dispatch(&choice, a, b);
    for r in 0..m {
        for c in 0..n {
            out.set(r, c, <FieldMatrix<F> as MatrixLike<F>>::get(&prod, r, c));
        }
    }
}

/// Kernel `out <- A · B + C`, where `C` can include a scalar factor.
/// `add_row` is that of [`product_plus`].
fn gemm_with_beta_concrete<F: FiniteField, LC: MatrixLike<F>>(
    choice: Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    c: &LC,
    order: impl Written,
    out: &mut FieldMatrix<F>,
    add_row: impl Fn(usize, &mut [F]) -> bool,
) {
    bump(&KC_GEMM_BETA);
    let (m, k) = (
        <FieldMatrix<F> as MatrixLike<F>>::rows(a),
        <FieldMatrix<F> as MatrixLike<F>>::cols(a),
    );
    let (bk, n) = (
        <FieldMatrix<F> as MatrixLike<F>>::rows(b),
        <FieldMatrix<F> as MatrixLike<F>>::cols(b),
    );
    assert_eq!(
        k, bk,
        "gemm_with_beta: inner dimensions must match ({} vs {})",
        k, bk
    );
    assert_eq!(
        c.shape(),
        (m, n),
        "gemm_with_beta: C shape must equal A·B shape ({}×{} vs {}×{})",
        c.rows(),
        c.cols(),
        m,
        n,
    );
    assert_eq!(
        <FieldMatrix<F> as MatrixLike<F>>::shape(out),
        (m, n),
        "gemm_with_beta: output shape mismatch"
    );
    if m == 0 || n == 0 {
        return;
    }
    if k == 0 {
        evaluate_entries(c, out, "gemm_with_beta: output shape mismatch", true);
        return;
    }
    let witness = product_witness(None, a, b, Some(c), order);
    let rebound;
    let (a, b) = if let Some(w) = &witness {
        rebound = (a.rebind_like(w), b.rebind_like(w));
        (&rebound.0, &rebound.1)
    } else {
        (a, b)
    };
    // A whole-product kernel can write values into the destination's
    // own handles, which do not participate.
    if F::zero_hint().is_none() {
        let zero = a.as_data_slice()[0].zero_like();
        out.as_data_mut_slice().fill(zero);
    }
    let b_t = match try_whole_gemm(choice, a, b, out) {
        Ok(()) => {
            for (i, row) in out.as_data_mut_slice().chunks_exact_mut(n).enumerate() {
                if witness.is_none() && add_row(i, row) {
                    continue;
                }
                for (j, cell) in row.iter_mut().enumerate() {
                    order.add_to(cell, resolved_get(c, i, j, witness.as_ref()));
                }
            }
            return;
        }
        Err(b_t) => b_t,
    };
    let zero: F = <FieldMatrix<F> as MatrixLike<F>>::get(a, 0, 0).zero_like();
    let out_cols = n;
    let (row_tile, col_tile) = gemm_tiles::<F>(m, k, n);
    for i_blk in (0..m).step_by(row_tile) {
        let i_end = (i_blk + row_tile).min(m);
        for j_blk in (0..n).step_by(col_tile) {
            let j_end = (j_blk + col_tile).min(n);
            for i in i_blk..i_end {
                let a_row = &a.as_data_slice()[i * k..(i + 1) * k];
                let out_row = &mut out.as_data_mut_slice()[i * out_cols..(i + 1) * out_cols];
                for (j, out_cell) in out_row.iter_mut().enumerate().take(j_end).skip(j_blk) {
                    let b_col = &b_t.as_data_slice()[j * k..(j + 1) * k];
                    debug_assert_eq!(a_row.len(), b_col.len());
                    let mut prod = dot_product_slices(a_row, b_col, &zero);
                    order.add_to(&mut prod, resolved_get(c, i, j, witness.as_ref()));
                    *out_cell = prod;
                }
            }
        }
    }
    RecordObservations::gemm_tiles(GemmTileSite::ExprGemmWithBeta, row_tile, col_tile);
}

/// Writes `Aᵀ · B` tile by tile while the kernel compares the handles it reads,
/// which spares a scan of the operands. Unless all entries have one field,
/// policy and scalar request, `out` is unspecified and the error holds `Aᵀ` and
/// `Bᵀ` with their entries unchanged, if they were built.
fn one_policy_transposed_product<F: FiniteField>(
    choice: Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    site: GemmTileSite,
    out: &mut FieldMatrix<F>,
) -> Result<(), Option<[FieldMatrix<F>; 2]>> {
    if !a.as_data_slice()[0].product_resolves_policy() {
        return Err(None);
    }
    let ((k, m), n) = (a.shape(), b.cols());
    let (a_t, b_t) = (
        a.transpose_reusing(choice, None),
        b.transpose_reusing(choice, None),
    );
    let (row_tile, col_tile) = gemm_tiles::<F>(m, k, n);
    let (a, b) = (a_t.as_data_slice(), b_t.as_data_slice());
    let out = out.as_data_mut_slice();
    for cell in out.iter_mut().filter(|cell| !a[0].shares_handle(cell)) {
        *cell = a[0].zero_like();
    }
    let matched = (0..m).step_by(row_tile).all(|i| {
        (0..n).step_by(col_tile).all(|j| {
            let cells = (i..(i + row_tile).min(m), j..(j + col_tile).min(n));
            F::try_one_policy_products(a, b, k, cells, out)
        })
    });
    if !matched {
        return Err(Some([a_t, b_t]));
    }
    RecordObservations::gemm_tiles(site, row_tile, col_tile);
    Ok(())
}

/// Transpose both operands once so each dot product uses contiguous rows.
fn gemm_trans_a_concrete<F: FiniteField, LC: MatrixLike<F>>(
    choice: Routes,
    alpha: Option<F>,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    addend: Option<&LC>,
    order: impl Written,
    out: &mut FieldMatrix<F>,
) {
    let site = if alpha.is_some() || addend.is_some() {
        bump(&KC_GEMM_TA_BETA);
        GemmTileSite::ExprGemmTransAWithBeta
    } else {
        bump(&KC_GEMM_TA);
        GemmTileSite::ExprGemmTransA
    };
    let (k, m) = a.shape();
    let n = b.cols();
    assert_eq!(k, b.rows(), "gemm_trans_a: inner dimensions must match");
    if let Some(c) = addend {
        assert_eq!(
            c.shape(),
            (m, n),
            "gemm_trans_a: C shape must equal Aᵀ·B shape"
        );
    }
    assert_eq!(out.shape(), (m, n), "gemm_trans_a: output shape mismatch");
    if m == 0 || n == 0 {
        return;
    }
    if k == 0 {
        if let Some(c) = addend {
            evaluate_entries(c, out, "gemm_trans_a: output shape mismatch", true);
        } else {
            fill_zero(out);
        }
        return;
    }
    // Only runtime fields enter, which keeps the loops below as compact as
    // they are without this route.
    let mut transposes = None;
    if F::zero_hint().is_none() && alpha.is_none() && addend.is_none() {
        match one_policy_transposed_product(choice, a, b, site, out) {
            Ok(()) => return,
            Err(built) => transposes = built,
        }
    }
    let witness = product_witness(alpha.as_ref(), a, b, addend, order);
    let [mut a_t, mut b_t] = transposes.unwrap_or_else(|| {
        [
            a.transpose_reusing(choice, None),
            b.transpose_reusing(choice, None),
        ]
    });
    let alpha = if let Some(w) = &witness {
        rebind_all(a_t.as_data_mut_slice(), w);
        rebind_all(b_t.as_data_mut_slice(), w);
        alpha.map(|x| x.rebind_like(w))
    } else {
        alpha
    };
    let zero = a_t.as_data_slice()[0].zero_like();
    let (row_tile, col_tile) = gemm_tiles::<F>(m, k, n);
    for i_blk in (0..m).step_by(row_tile) {
        let i_end = (i_blk + row_tile).min(m);
        for (j_blk, j_end) in gemm_column_tiles(n, col_tile) {
            for i in i_blk..i_end {
                let a_row = &a_t.as_data_slice()[i * k..(i + 1) * k];
                let out_row = &mut out.as_data_mut_slice()[i * n..(i + 1) * n];
                for (j, out_cell) in out_row.iter_mut().enumerate().take(j_end).skip(j_blk) {
                    let b_col = &b_t.as_data_slice()[j * k..(j + 1) * k];
                    let mut prod = dot_product_slices(a_row, b_col, &zero);
                    if let Some(alpha) = &alpha {
                        prod = alpha.clone() * prod;
                    }
                    if let Some(c) = addend {
                        order.add_to(&mut prod, resolved_get(c, i, j, witness.as_ref()));
                    }
                    *out_cell = prod;
                }
            }
        }
    }
    RecordObservations::gemm_tiles(site, row_tile, col_tile);
}

/// Deferred matrix multiplication `A · B`.
///
/// # Panics
///
/// The `Mul` impl panics at construction if `a.cols() != b.rows()`.
/// `evaluate_into` panics if `out.shape() != (a.rows(), b.cols())`.
///
/// # Complexity
///
/// Construction is O(1). Evaluation is O(m·k·n).
#[must_use = "Product is a lazy expression; call `.into()` or bind without an annotation to materialise"]
#[derive(Debug, Clone, Copy)]
pub struct Product<A, B>(pub A, pub B);

/// Deferred element-wise addition `A + B`.
///
/// # Panics
///
/// Construction panics if `a.shape() != b.shape()`.
///
/// # Complexity
///
/// Construction is O(1). Evaluation is O(m·n).
#[must_use = "Sum is a lazy expression; call `.into()` or bind without an annotation to materialise"]
#[derive(Debug, Clone, Copy)]
pub struct Sum<A, B>(pub A, pub B);

/// Deferred scalar-times-matrix `α · M`.
///
/// Built by `alpha * &a` or `&a * alpha`; a scaled [`Product`] is also a
/// `Scale`. Over a runtime field, `&a * alpha` binds `alpha` to the first
/// most restrictive handle among the entries of `a` and `alpha`, so a mixed
/// expression resolves in written order. Equal policies leave the result
/// handle [unspecified](crate::field::resources::ResourcePolicy).
///
/// # Panics
///
/// Evaluation asserts `out.shape() == self.shape()`.
///
/// # Complexity
///
/// Construction is O(1), except that binding a runtime scalar written after
/// a matrix scans its entries without arithmetic. Evaluation is O(m·n).
#[must_use = "Scale is a lazy expression; call `.into()` or bind without an annotation to materialise"]
#[derive(Debug, Clone, Copy)]
pub struct Scale<F: FiniteField, M>(pub F, pub M);

/// Deferred element-wise negation `-M`.
///
/// Named `NegProxy` rather than `Neg` to avoid colliding with
/// [`std::ops::Neg`]. Built by `-&a` or `-a`.
///
/// # Panics
///
/// Evaluation asserts `out.shape() == self.shape()`.
///
/// # Complexity
///
/// Construction is O(1). Evaluation is O(m·n).
#[must_use = "NegProxy is a lazy expression; call `.into()` or bind without an annotation to materialise"]
#[derive(Debug, Clone, Copy)]
pub struct NegProxy<M>(pub M);

/// Canonical fusion: `A · B + C` (β = 1).
///
/// Built by `Product<A, B> + &c`. The commuted `&c + Product<A, B>` keeps the
/// written order as `FusedProductPlus(&c, product)`. When the product
/// dispatch selects a whole-matrix kernel for concrete operands, it writes
/// into the destination and a single pass adds `C`. The per-cell path adds
/// `C` as each cell is computed.
///
/// # Panics
///
/// Construction panics if the product shape differs from the addend shape.
/// Evaluation panics if the destination shape differs from the product shape.
///
/// # Complexity
///
/// Construction is O(1). Evaluation is O(m·n·(k + 1)).
#[must_use = "FusedProductPlus is a lazy expression; call `.into()` to materialise"]
#[derive(Debug, Clone, Copy)]
pub struct FusedProductPlus<P, C>(pub P, pub C);

/// Canonical fusion: `A · B + β · C`.
///
/// Built by `Product<A, B> + Scale<F, &c>` or with a scaled transposed
/// product. Commuted sums keep the written order with the scaled addend
/// first. Uses the [`FusedProductPlus`] evaluation strategy with the scaled
/// addend `β · C`.
///
/// # Panics
///
/// Construction panics if the product shape differs from the addend shape.
/// Evaluation panics if the destination shape differs from the product shape.
///
/// # Complexity
///
/// Construction is O(1). Evaluation is O(m·n·(k + 1)).
#[must_use = "FusedProductPlusScaled is a lazy expression; call `.into()` to materialise"]
#[derive(Debug, Clone, Copy)]
pub struct FusedProductPlusScaled<P, SS>(pub P, pub SS);

/// Canonical fusion: `α · A + β · B`.
///
/// Built by `Scale<F, A> + Scale<F, B>`.
///
/// # Panics
///
/// Construction panics on shape mismatch.
///
/// # Complexity
///
/// Construction is O(1). Evaluation is O(m·n).
#[must_use = "FusedLinear is a lazy expression; call `.into()` to materialise"]
#[derive(Debug, Clone, Copy)]
pub struct FusedLinear<A, B>(pub A, pub B);

/// Canonical fusion: `Aᵀ · B`.
///
/// Built by `a.t() * &b`. Evaluates in a single `gemm_trans_a` kernel call.
///
/// # Panics
///
/// Construction panics if `a.rows() != b.rows()`.
///
/// # Complexity
///
/// Construction is O(1). Evaluation is O(m·k·n).
#[must_use = "TransposedProduct is a lazy expression; call `.into()` to materialise"]
#[derive(Debug, Clone, Copy)]
pub struct TransposedProduct<A, B>(pub A, pub B);

/// Canonical fusion: `α · Aᵀ · B`.
///
/// Built by `(alpha * a.t()) * &b`. A distinct proxy rather than
/// `Scale<F, TransposedProduct<A, B>>`, so that the
/// `Scale<F, X> + Scale<F, Y> → FusedLinear` add impl does not match it.
///
/// # Panics
///
/// Construction panics if `a.rows() != b.rows()`.
///
/// # Complexity
///
/// Construction is O(1). Evaluation is O(m·k·n).
#[must_use = "ScaledTransposedProduct is a lazy expression; call `.into()` to materialise"]
#[derive(Debug, Clone, Copy)]
pub struct ScaledTransposedProduct<F: FiniteField, A, B>(pub F, pub A, pub B);

impl<A, B> Product<A, B> {
    /// Constructs the proxy after checking that inner dimensions match.
    ///
    /// # Panics
    ///
    /// Panics if `a.cols() != b.rows()` with the standard
    /// `FieldMatrix::mul: inner dimensions must match` message.
    pub fn new<F>(a: A, b: B) -> Self
    where
        F: FiniteField,
        A: MatrixLike<F>,
        B: MatrixLike<F>,
    {
        assert_eq!(
            a.cols(),
            b.rows(),
            "FieldMatrix::mul: inner dimensions must match ({} vs {})",
            a.cols(),
            b.rows()
        );
        Product(a, b)
    }
}

impl<A, B> Sum<A, B> {
    /// Constructs the proxy after checking that shapes match.
    ///
    /// # Panics
    ///
    /// Panics if `a.shape() != b.shape()`.
    pub fn new<F>(a: A, b: B) -> Self
    where
        F: FiniteField,
        A: MatrixLike<F>,
        B: MatrixLike<F>,
    {
        assert_eq!(
            a.shape(),
            b.shape(),
            "FieldMatrix::add: shape mismatch ({}×{} vs {}×{})",
            a.rows(),
            a.cols(),
            b.rows(),
            b.cols()
        );
        Sum(a, b)
    }
}

impl<A, B> TransposedProduct<A, B> {
    /// Constructs the `Aᵀ·B` proxy from the un-transposed `a` after
    /// checking that inner dims match.
    ///
    /// # Panics
    ///
    /// Panics if `a.rows() != b.rows()`.
    pub fn new<F>(a: A, b: B) -> Self
    where
        F: FiniteField,
        A: MatrixLike<F>,
        B: MatrixLike<F>,
    {
        assert_eq!(
            a.rows(),
            b.rows(),
            "FieldMatrix::mul: inner dimensions must match ({} vs {})",
            a.rows(),
            b.rows()
        );
        TransposedProduct(a, b)
    }
}

// Products and their fused forms have O(k) `get` cost and stay outside
// `MatrixLike`.

/// A direct proxy read resolves just the entries needed for this cell.
/// Whole expressions call `resolved_get` with the result of their own scan.
fn runtime_cell<F: FiniteField>(expr: &impl MatrixLike<F>, r: usize, c: usize) -> F {
    let mut policy = PolicyWitness::new();
    policy.observe_cell(expr, r, c);
    resolved_get(expr, r, c, policy.mixed().as_ref())
}

impl<F, A, B> MatrixLike<F> for Sum<A, B>
where
    F: FiniteField,
    A: MatrixLike<F>,
    B: MatrixLike<F>,
{
    type Owned = FieldMatrix<F>;
    #[inline]
    fn rows(&self) -> usize {
        self.0.rows()
    }
    #[inline]
    fn cols(&self) -> usize {
        self.0.cols()
    }
    #[inline]
    fn get(&self, r: usize, c: usize) -> F {
        if F::zero_hint().is_some() {
            self.0.get(r, c) + self.1.get(r, c)
        } else {
            runtime_cell(self, r, c)
        }
    }
    fn get_with(&self, r: usize, c: usize, leaf: &mut dyn FnMut(F) -> Option<F>) -> Option<F> {
        self.0
            .get_with(r, c, leaf)
            .zip(self.1.get_with(r, c, leaf))
            .map(|(a, b)| a + b)
    }
    #[inline]
    fn get_one_policy_unchecked(&self, r: usize, c: usize) -> F {
        self.0.get_one_policy_unchecked(r, c) + &self.1.get_one_policy_unchecked(r, c)
    }
    fn visit_leaves(&self, leaf: &mut dyn FnMut(&[F])) {
        self.0.visit_leaves(leaf);
        self.1.visit_leaves(leaf);
    }
    fn transpose(&self) -> FieldMatrix<F> {
        materialise(self).transpose()
    }
}

impl<F, M> MatrixLike<F> for Scale<F, M>
where
    F: FiniteField,
    M: MatrixLike<F>,
{
    type Owned = FieldMatrix<F>;
    #[inline]
    fn rows(&self) -> usize {
        self.1.rows()
    }
    #[inline]
    fn cols(&self) -> usize {
        self.1.cols()
    }
    #[inline]
    fn get(&self, r: usize, c: usize) -> F {
        if F::zero_hint().is_some() {
            self.0.clone() * self.1.get(r, c)
        } else {
            runtime_cell(self, r, c)
        }
    }
    fn get_with(&self, r: usize, c: usize, leaf: &mut dyn FnMut(F) -> Option<F>) -> Option<F> {
        leaf(self.0.clone())
            .zip(self.1.get_with(r, c, leaf))
            .map(|(alpha, a)| alpha * a)
    }
    /// The entry comes first because its product reuses its own handle.
    #[inline]
    fn get_one_policy_unchecked(&self, r: usize, c: usize) -> F {
        self.1.get_one_policy_unchecked(r, c) * &self.0
    }
    fn visit_leaves(&self, leaf: &mut dyn FnMut(&[F])) {
        leaf(from_ref(&self.0));
        self.1.visit_leaves(leaf);
    }
    fn transpose(&self) -> FieldMatrix<F> {
        materialise(self).transpose()
    }
}

impl<F, M> MatrixLike<F> for NegProxy<M>
where
    F: FiniteField,
    M: MatrixLike<F>,
{
    type Owned = FieldMatrix<F>;
    #[inline]
    fn rows(&self) -> usize {
        self.0.rows()
    }
    #[inline]
    fn cols(&self) -> usize {
        self.0.cols()
    }
    #[inline]
    fn get(&self, r: usize, c: usize) -> F {
        -self.0.get(r, c)
    }
    fn get_with(&self, r: usize, c: usize, leaf: &mut dyn FnMut(F) -> Option<F>) -> Option<F> {
        self.0.get_with(r, c, leaf).map(Neg::neg)
    }
    #[inline]
    fn get_one_policy_unchecked(&self, r: usize, c: usize) -> F {
        -self.0.get_one_policy_unchecked(r, c)
    }
    fn visit_leaves(&self, leaf: &mut dyn FnMut(&[F])) {
        self.0.visit_leaves(leaf);
    }
    fn transpose(&self) -> FieldMatrix<F> {
        materialise(self).transpose()
    }
}

impl<F: FiniteField> MatrixLike<F> for Transposed<&FieldMatrix<F>> {
    type Owned = FieldMatrix<F>;
    #[inline]
    fn rows(&self) -> usize {
        <FieldMatrix<F> as MatrixLike<F>>::cols(self.0)
    }
    #[inline]
    fn cols(&self) -> usize {
        <FieldMatrix<F> as MatrixLike<F>>::rows(self.0)
    }
    #[inline]
    fn get(&self, r: usize, c: usize) -> F {
        <FieldMatrix<F> as MatrixLike<F>>::get(self.0, c, r)
    }
    fn get_with(&self, r: usize, c: usize, leaf: &mut dyn FnMut(F) -> Option<F>) -> Option<F> {
        self.0.get_with(c, r, leaf)
    }
    /// Visits the stored matrix in its own row-major order.
    fn visit_leaves(&self, leaf: &mut dyn FnMut(&[F])) {
        self.0.visit_leaves(leaf);
    }
    fn transpose(&self) -> FieldMatrix<F> {
        self.0.clone()
    }
}

impl<F, A, B> MatrixLike<F> for FusedLinear<Scale<F, A>, Scale<F, B>>
where
    F: FiniteField,
    A: MatrixLike<F>,
    B: MatrixLike<F>,
{
    type Owned = FieldMatrix<F>;
    #[inline]
    fn rows(&self) -> usize {
        self.0.rows()
    }
    #[inline]
    fn cols(&self) -> usize {
        self.0.cols()
    }
    #[inline]
    fn get(&self, r: usize, c: usize) -> F {
        Sum(&self.0, &self.1).get(r, c)
    }
    fn get_with(&self, r: usize, c: usize, leaf: &mut dyn FnMut(F) -> Option<F>) -> Option<F> {
        Sum(&self.0, &self.1).get_with(r, c, leaf)
    }
    #[inline]
    fn get_one_policy_unchecked(&self, r: usize, c: usize) -> F {
        Sum(&self.0, &self.1).get_one_policy_unchecked(r, c)
    }
    fn visit_leaves(&self, leaf: &mut dyn FnMut(&[F])) {
        Sum(&self.0, &self.1).visit_leaves(leaf);
    }
    fn transpose(&self) -> FieldMatrix<F> {
        materialise(self).transpose()
    }
}

/// Materialises a `MatrixLike<F>` proxy as an owned [`FieldMatrix<F>`].
fn materialise<F, E>(expr: &E) -> FieldMatrix<F>
where
    F: FiniteField,
    E: MatrixLike<F>,
{
    let mut policy = PolicyWitness::new();
    policy.observe_matrix(expr);
    FieldMatrix::materialise_resolved(expr, policy.mixed().as_ref())
}

impl<F: FiniteField> Evaluate<F> for Transposed<&FieldMatrix<F>> {
    fn evaluate_into(self, out: &mut FieldMatrix<F>) {
        bump(&KC_COPY);
        evaluate_entries(&self, out, "copy_into: shape mismatch", false);
    }
    fn shape(&self) -> (usize, usize) {
        (
            <FieldMatrix<F> as MatrixLike<F>>::cols(self.0),
            <FieldMatrix<F> as MatrixLike<F>>::rows(self.0),
        )
    }
}

impl<F, A, B> Evaluate<F> for Product<A, B>
where
    F: FiniteField,
    A: MatrixLike<F> + ConcreteRef<F>,
    B: MatrixLike<F> + ConcreteRef<F>,
{
    fn evaluate_into(self, out: &mut FieldMatrix<F>) {
        self.evaluate_into_dispatch(Routes::AUTOMATIC, out);
    }
    fn evaluate_into_dispatch(self, choice: Routes, out: &mut FieldMatrix<F>) {
        match (A::as_concrete(&self.0), B::as_concrete(&self.1)) {
            (Some(a), Some(b)) => gemm_concrete(choice, a, b, out),
            _ => {
                bump(&KC_GEMM);
                gemm_matrixlike(
                    false,
                    None,
                    &self.0,
                    &self.1,
                    None::<&FieldMatrix<F>>,
                    ProductFirst,
                    out,
                );
            }
        }
    }
    fn shape(&self) -> (usize, usize) {
        (self.0.rows(), self.1.cols())
    }
}

/// Lets a `MatrixLike` operand expose itself as a concrete
/// `&FieldMatrix<F>` so the evaluator can route through the blocked gemm.
/// The default returns `None`; `&FieldMatrix<F>` returns `Some(self)`.
#[doc(hidden)]
pub trait ConcreteRef<F: FiniteField>: MatrixLike<F> {
    /// Returns `Some(self)` when `Self` is `&FieldMatrix<F>`, else `None`.
    fn as_concrete(&self) -> Option<&FieldMatrix<F>> {
        None
    }
}

impl<F: FiniteField> ConcreteRef<F> for &FieldMatrix<F> {
    fn as_concrete(&self) -> Option<&FieldMatrix<F>> {
        Some(self)
    }
}

impl<F, A, B> ConcreteRef<F> for Sum<A, B>
where
    F: FiniteField,
    A: MatrixLike<F>,
    B: MatrixLike<F>,
{
}

impl<F, M> ConcreteRef<F> for Scale<F, M>
where
    F: FiniteField,
    M: MatrixLike<F>,
{
}

impl<F, M> ConcreteRef<F> for NegProxy<M>
where
    F: FiniteField,
    M: MatrixLike<F>,
{
}

impl<F: FiniteField> ConcreteRef<F> for Transposed<&FieldMatrix<F>> {}

impl<F, A, B> ConcreteRef<F> for FusedLinear<Scale<F, A>, Scale<F, B>>
where
    F: FiniteField,
    A: MatrixLike<F>,
    B: MatrixLike<F>,
{
}

impl<F, A, B> Evaluate<F> for Sum<A, B>
where
    F: FiniteField,
    A: MatrixLike<F>,
    B: MatrixLike<F>,
{
    fn evaluate_into(self, out: &mut FieldMatrix<F>) {
        assert_eq!(
            self.0.shape(),
            self.1.shape(),
            "Sum::evaluate_into: operand shape mismatch"
        );
        if self.0.rows() == 0 || self.0.cols() == 0 {
            assert_eq!(
                <FieldMatrix<F> as MatrixLike<F>>::shape(out),
                self.0.shape(),
                "Sum::evaluate_into: output shape mismatch"
            );
            return;
        }
        bump(&KC_AXPY);
        evaluate_entries(&self, out, "axpy_linear: output shape mismatch", true);
    }
    fn shape(&self) -> (usize, usize) {
        self.0.shape()
    }
}

impl<F, M> Evaluate<F> for Scale<F, M>
where
    F: FiniteField,
    M: MatrixLike<F>,
{
    fn evaluate_into(self, out: &mut FieldMatrix<F>) {
        bump(&KC_SCALE);
        evaluate_rows(&self, out, "scale_into: shape mismatch", false, |r, out| {
            let row = self.1.stored_row(r);
            row.is_some_and(|row| F::try_one_policy_combination([(&self.0, row)], out))
        });
    }
    fn shape(&self) -> (usize, usize) {
        self.1.shape()
    }
}

impl<F, M> Evaluate<F> for NegProxy<M>
where
    F: FiniteField,
    M: MatrixLike<F>,
{
    fn evaluate_into(self, out: &mut FieldMatrix<F>) {
        bump(&KC_NEG);
        evaluate_rows(&self, out, "neg_into: shape mismatch", false, |r, out| {
            let Some(row) = self.0.stored_row(r) else {
                return false;
            };
            for (cell, v) in out.iter_mut().zip(row) {
                *cell = -v.clone();
            }
            true
        });
    }
    fn shape(&self) -> (usize, usize) {
        self.0.shape()
    }
}

/// `A · B + C` in either written order. When the operands have one policy,
/// `add_row` may add a whole row of `C` to that of the product; on
/// `false` it left the row unchanged and the cells are added one by one.
fn product_plus<F, A, B, C>(
    choice: Routes,
    product: Product<A, B>,
    c: &C,
    order: impl Written,
    out: &mut FieldMatrix<F>,
    shape_error: &str,
    add_row: impl Fn(usize, &mut [F]) -> bool,
) where
    F: FiniteField,
    A: MatrixLike<F> + ConcreteRef<F>,
    B: MatrixLike<F> + ConcreteRef<F>,
    C: MatrixLike<F>,
{
    let Product(a, b) = product;
    assert_eq!(
        <FieldMatrix<F> as MatrixLike<F>>::shape(out),
        (a.rows(), b.cols()),
        "{shape_error}"
    );
    match (A::as_concrete(&a), B::as_concrete(&b)) {
        (Some(ar), Some(br)) => gemm_with_beta_concrete(choice, ar, br, c, order, out, add_row),
        _ => {
            bump(&KC_GEMM_BETA);
            gemm_matrixlike(false, None, &a, &b, Some(c), order, out);
        }
    }
}

/// Adds row `r` of `c` to `out`, a row of the product over a compile-time
/// field, when `c` stores it. Runtime fields add cell by cell, which settles
/// the handle of each sum.
fn add_stored_row<F: FiniteField>(c: &impl MatrixLike<F>, r: usize, out: &mut [F]) -> bool {
    if F::zero_hint().is_none() {
        return false;
    }
    let Some(row) = c.stored_row(r) else {
        return false;
    };
    add_slices(out, row);
    true
}

/// Adds row `r` of `c` to `out`, a row of the product, when `c` stores it and
/// all handles agree. The sum keeps the handles of `out`, so an addend written
/// first must share them.
fn add_scaled_row<F: FiniteField, W: Written>(
    c: &Scale<F, impl MatrixLike<F>>,
    r: usize,
    _order: W,
    out: &mut [F],
) -> bool {
    let Some(row) = c.1.stored_row(r) else {
        return false;
    };
    if F::zero_hint().is_some() {
        FieldVec::axpy_entries(out, &c.0, row);
        return true;
    }
    let handle_decides = W::ADDEND_FIRST && !out[0].shares_handle(&row[0]);
    !handle_decides && F::try_one_policy_axpy(out, &c.0, row)
}

impl<F, A, B, C> Evaluate<F> for FusedProductPlus<Product<A, B>, C>
where
    F: FiniteField,
    A: MatrixLike<F> + ConcreteRef<F>,
    B: MatrixLike<F> + ConcreteRef<F>,
    C: MatrixLike<F>,
{
    fn evaluate_into(self, out: &mut FieldMatrix<F>) {
        self.evaluate_into_dispatch(Routes::AUTOMATIC, out);
    }
    fn evaluate_into_dispatch(self, choice: Routes, out: &mut FieldMatrix<F>) {
        product_plus(
            choice,
            self.0,
            &self.1,
            ProductFirst,
            out,
            "FusedProductPlus::evaluate_into: output shape mismatch",
            |r, out| add_stored_row(&self.1, r, out),
        );
    }
    fn shape(&self) -> (usize, usize) {
        (self.0 .0.rows(), self.0 .1.cols())
    }
}

impl<F, A, B> Evaluate<F> for FusedProductPlus<&FieldMatrix<F>, Product<A, B>>
where
    F: FiniteField,
    A: MatrixLike<F> + ConcreteRef<F>,
    B: MatrixLike<F> + ConcreteRef<F>,
{
    fn evaluate_into(self, out: &mut FieldMatrix<F>) {
        self.evaluate_into_dispatch(Routes::AUTOMATIC, out);
    }
    fn evaluate_into_dispatch(self, choice: Routes, out: &mut FieldMatrix<F>) {
        product_plus(
            choice,
            self.1,
            &self.0,
            AddendFirst,
            out,
            "FusedProductPlus::evaluate_into: output shape mismatch",
            |r, out| add_stored_row(&self.0, r, out),
        );
    }
    fn shape(&self) -> (usize, usize) {
        (self.1 .0.rows(), self.1 .1.cols())
    }
}

impl<F, A, B, C> Evaluate<F> for FusedProductPlusScaled<Product<A, B>, Scale<F, C>>
where
    F: FiniteField,
    A: MatrixLike<F> + ConcreteRef<F>,
    B: MatrixLike<F> + ConcreteRef<F>,
    C: MatrixLike<F>,
{
    fn evaluate_into(self, out: &mut FieldMatrix<F>) {
        self.evaluate_into_dispatch(Routes::AUTOMATIC, out);
    }
    fn evaluate_into_dispatch(self, choice: Routes, out: &mut FieldMatrix<F>) {
        product_plus(
            choice,
            self.0,
            &self.1,
            ProductFirst,
            out,
            "FusedProductPlusScaled::evaluate_into: output shape mismatch",
            |r, out| add_scaled_row(&self.1, r, ProductFirst, out),
        );
    }
    fn shape(&self) -> (usize, usize) {
        (self.0 .0.rows(), self.0 .1.cols())
    }
}

impl<F, A, B, C> Evaluate<F> for FusedProductPlusScaled<Scale<F, C>, Product<A, B>>
where
    F: FiniteField,
    A: MatrixLike<F> + ConcreteRef<F>,
    B: MatrixLike<F> + ConcreteRef<F>,
    C: MatrixLike<F>,
{
    fn evaluate_into(self, out: &mut FieldMatrix<F>) {
        self.evaluate_into_dispatch(Routes::AUTOMATIC, out);
    }
    fn evaluate_into_dispatch(self, choice: Routes, out: &mut FieldMatrix<F>) {
        product_plus(
            choice,
            self.1,
            &self.0,
            AddendFirst,
            out,
            "FusedProductPlusScaled::evaluate_into: output shape mismatch",
            |r, out| add_scaled_row(&self.0, r, AddendFirst, out),
        );
    }
    fn shape(&self) -> (usize, usize) {
        (self.1 .0.rows(), self.1 .1.cols())
    }
}

impl<F, A, B> Evaluate<F> for FusedLinear<Scale<F, A>, Scale<F, B>>
where
    F: FiniteField,
    A: MatrixLike<F>,
    B: MatrixLike<F>,
{
    fn evaluate_into(self, out: &mut FieldMatrix<F>) {
        bump(&KC_AXPY);
        assert_eq!(
            self.0 .1.shape(),
            self.1 .1.shape(),
            "axpy_linear: operand shape mismatch"
        );
        evaluate_rows(
            &self,
            out,
            "axpy_linear: output shape mismatch",
            false,
            |r, out| {
                let Scale(alpha, a) = &self.0;
                let Scale(beta, b) = &self.1;
                let rows = a.stored_row(r).zip(b.stored_row(r));
                rows.is_some_and(|(a, b)| {
                    F::try_one_policy_combination([(alpha, a), (beta, b)], out)
                })
            },
        );
    }
    fn shape(&self) -> (usize, usize) {
        self.0 .1.shape()
    }
}

impl<F, A, B> Evaluate<F> for TransposedProduct<A, B>
where
    F: FiniteField,
    A: MatrixLike<F> + ConcreteRef<F>,
    B: MatrixLike<F> + ConcreteRef<F>,
{
    fn evaluate_into(self, out: &mut FieldMatrix<F>) {
        self.evaluate_into_dispatch(Routes::AUTOMATIC, out);
    }
    fn evaluate_into_dispatch(self, choice: Routes, out: &mut FieldMatrix<F>) {
        let (m, n) = (self.0.cols(), self.1.cols());
        assert_eq!(
            <FieldMatrix<F> as MatrixLike<F>>::shape(out),
            (m, n),
            "TransposedProduct::evaluate_into: output shape mismatch"
        );
        match (A::as_concrete(&self.0), B::as_concrete(&self.1)) {
            (Some(ar), Some(br)) => gemm_trans_a_concrete(
                choice,
                None,
                ar,
                br,
                None::<&FieldMatrix<F>>,
                ProductFirst,
                out,
            ),
            _ => {
                bump(&KC_GEMM_TA);
                gemm_matrixlike(
                    true,
                    None,
                    &self.0,
                    &self.1,
                    None::<&FieldMatrix<F>>,
                    ProductFirst,
                    out,
                );
            }
        }
    }
    fn shape(&self) -> (usize, usize) {
        (self.0.cols(), self.1.cols())
    }
}

impl<F, A, B, C> Evaluate<F> for FusedProductPlus<TransposedProduct<A, B>, C>
where
    F: FiniteField,
    A: MatrixLike<F> + ConcreteRef<F>,
    B: MatrixLike<F> + ConcreteRef<F>,
    C: MatrixLike<F>,
{
    fn evaluate_into(self, out: &mut FieldMatrix<F>) {
        self.evaluate_into_dispatch(Routes::AUTOMATIC, out);
    }
    fn evaluate_into_dispatch(self, choice: Routes, out: &mut FieldMatrix<F>) {
        let (m, n) = (self.0 .0.cols(), self.0 .1.cols());
        assert_eq!(
            <FieldMatrix<F> as MatrixLike<F>>::shape(out),
            (m, n),
            "FusedProductPlus<TransposedProduct, C>: output shape mismatch"
        );
        let TransposedProduct(a, b) = self.0;
        match (A::as_concrete(&a), B::as_concrete(&b)) {
            (Some(ar), Some(br)) => {
                gemm_trans_a_concrete(choice, None, ar, br, Some(&self.1), ProductFirst, out)
            }
            _ => {
                bump(&KC_GEMM_TA_BETA);
                gemm_matrixlike(true, None, &a, &b, Some(&self.1), ProductFirst, out);
            }
        }
    }
    fn shape(&self) -> (usize, usize) {
        (self.0 .0.cols(), self.0 .1.cols())
    }
}

impl<F, A, B> Evaluate<F> for ScaledTransposedProduct<F, A, B>
where
    F: FiniteField,
    A: MatrixLike<F> + ConcreteRef<F>,
    B: MatrixLike<F> + ConcreteRef<F>,
{
    fn evaluate_into(self, out: &mut FieldMatrix<F>) {
        self.evaluate_into_dispatch(Routes::AUTOMATIC, out);
    }
    fn evaluate_into_dispatch(self, choice: Routes, out: &mut FieldMatrix<F>) {
        let ScaledTransposedProduct(alpha, a, b) = self;
        let (m, n) = (a.cols(), b.cols());
        assert_eq!(
            <FieldMatrix<F> as MatrixLike<F>>::shape(out),
            (m, n),
            "ScaledTransposedProduct::evaluate_into: output shape mismatch"
        );
        match (A::as_concrete(&a), B::as_concrete(&b)) {
            (Some(ar), Some(br)) => gemm_trans_a_concrete(
                choice,
                Some(alpha),
                ar,
                br,
                None::<&FieldMatrix<F>>,
                ProductFirst,
                out,
            ),
            _ => {
                bump(&KC_GEMM_TA_BETA);
                gemm_matrixlike(
                    true,
                    Some(alpha),
                    &a,
                    &b,
                    None::<&FieldMatrix<F>>,
                    ProductFirst,
                    out,
                );
            }
        }
    }
    fn shape(&self) -> (usize, usize) {
        (self.1.cols(), self.2.cols())
    }
}

/// `α · Aᵀ · B + β · C` in either written order.
fn scaled_transposed_plus<F, A, B, C>(
    choice: Routes,
    product: ScaledTransposedProduct<F, A, B>,
    c: &Scale<F, C>,
    order: impl Written,
    out: &mut FieldMatrix<F>,
) where
    F: FiniteField,
    A: MatrixLike<F> + ConcreteRef<F>,
    B: MatrixLike<F> + ConcreteRef<F>,
    C: MatrixLike<F>,
{
    let ScaledTransposedProduct(alpha, a, b) = product;
    assert_eq!(
        <FieldMatrix<F> as MatrixLike<F>>::shape(out),
        (a.cols(), b.cols()),
        "FusedProductPlusScaled<ScaledTransposedProduct, Scale<C>>: output shape mismatch"
    );
    match (A::as_concrete(&a), B::as_concrete(&b)) {
        (Some(ar), Some(br)) => {
            gemm_trans_a_concrete(choice, Some(alpha), ar, br, Some(c), order, out)
        }
        _ => {
            bump(&KC_GEMM_TA_BETA);
            gemm_matrixlike(true, Some(alpha), &a, &b, Some(c), order, out);
        }
    }
}

impl<F, A, B, C> Evaluate<F>
    for FusedProductPlusScaled<ScaledTransposedProduct<F, A, B>, Scale<F, C>>
where
    F: FiniteField,
    A: MatrixLike<F> + ConcreteRef<F>,
    B: MatrixLike<F> + ConcreteRef<F>,
    C: MatrixLike<F>,
{
    fn evaluate_into(self, out: &mut FieldMatrix<F>) {
        self.evaluate_into_dispatch(Routes::AUTOMATIC, out);
    }
    fn evaluate_into_dispatch(self, choice: Routes, out: &mut FieldMatrix<F>) {
        scaled_transposed_plus(choice, self.0, &self.1, ProductFirst, out);
    }
    fn shape(&self) -> (usize, usize) {
        (self.0 .1.cols(), self.0 .2.cols())
    }
}

impl<F, A, B, C> Evaluate<F>
    for FusedProductPlusScaled<Scale<F, C>, ScaledTransposedProduct<F, A, B>>
where
    F: FiniteField,
    A: MatrixLike<F> + ConcreteRef<F>,
    B: MatrixLike<F> + ConcreteRef<F>,
    C: MatrixLike<F>,
{
    fn evaluate_into(self, out: &mut FieldMatrix<F>) {
        self.evaluate_into_dispatch(Routes::AUTOMATIC, out);
    }
    fn evaluate_into_dispatch(self, choice: Routes, out: &mut FieldMatrix<F>) {
        scaled_transposed_plus(choice, self.1, &self.0, AddendFirst, out);
    }
    fn shape(&self) -> (usize, usize) {
        (self.1 .1.cols(), self.1 .2.cols())
    }
}

// The bridge is sealed through `sealed::ProxyExpr`: a blanket over
// `E: Evaluate<F>` alone is rejected with E0119 because downstream crates
// may implement `Evaluate<F>` for `FieldMatrix<F>`.
mod sealed {
    /// Marker for the `From<E> for FieldMatrix<F>` bridge.
    pub trait ProxyExpr {}
}

impl<A, B> sealed::ProxyExpr for Product<A, B> {}
impl<A, B> sealed::ProxyExpr for Sum<A, B> {}
impl<F: FiniteField, M> sealed::ProxyExpr for Scale<F, M> {}
impl<M> sealed::ProxyExpr for NegProxy<M> {}
impl<F: FiniteField> sealed::ProxyExpr for Transposed<&FieldMatrix<F>> {}
impl<P, C> sealed::ProxyExpr for FusedProductPlus<P, C> {}
impl<P, SS> sealed::ProxyExpr for FusedProductPlusScaled<P, SS> {}
impl<A, B> sealed::ProxyExpr for FusedLinear<A, B> {}
impl<A, B> sealed::ProxyExpr for TransposedProduct<A, B> {}
impl<F: FiniteField, A, B> sealed::ProxyExpr for ScaledTransposedProduct<F, A, B> {}

impl<F, E> From<E> for FieldMatrix<F>
where
    F: ConstField,
    E: Evaluate<F> + sealed::ProxyExpr,
{
    fn from(expr: E) -> Self {
        let (rows, cols) = expr.shape();
        let mut out = FieldMatrix::<F>::zeros(rows, cols);
        expr.evaluate_into(&mut out);
        out
    }
}

impl<F: ConstField> FieldMatrix<F> {
    /// Evaluates a proxy expression into a fresh owned matrix; equivalent
    /// to `expr.into()`.
    ///
    /// # Panics
    ///
    /// Panics if the operand shapes of `expr` are inconsistent.
    ///
    /// # Complexity
    ///
    /// Allocates storage for the result. Evaluation cost depends on the expression.
    pub fn eval<E>(expr: E) -> FieldMatrix<F>
    where
        E: Evaluate<F> + sealed::ProxyExpr,
    {
        FieldMatrix::<F>::from(expr)
    }
}

impl<'a, 'b, F: FiniteField> Mul<&'b FieldMatrix<F>> for &'a FieldMatrix<F> {
    type Output = Product<&'a FieldMatrix<F>, &'b FieldMatrix<F>>;
    fn mul(self, rhs: &'b FieldMatrix<F>) -> Self::Output {
        Product::new::<F>(self, rhs)
    }
}

impl<'b, F: FiniteField> Mul<&'b FieldMatrix<F>> for FieldMatrix<F> {
    type Output = FieldMatrix<F>;
    fn mul(self, rhs: &'b FieldMatrix<F>) -> Self::Output {
        crate::field::matrix::gemm(&self, rhs)
    }
}

impl<F: FiniteField> Mul<FieldMatrix<F>> for &FieldMatrix<F> {
    type Output = FieldMatrix<F>;
    fn mul(self, rhs: FieldMatrix<F>) -> Self::Output {
        crate::field::matrix::gemm(self, &rhs)
    }
}

impl<F: FiniteField> Mul<FieldMatrix<F>> for FieldMatrix<F> {
    type Output = FieldMatrix<F>;
    fn mul(self, rhs: FieldMatrix<F>) -> Self::Output {
        crate::field::matrix::gemm(&self, &rhs)
    }
}

impl<'a, 'b, F: FiniteField> Mul<&'b FieldMatrix<F>> for Transposed<&'a FieldMatrix<F>> {
    type Output = TransposedProduct<&'a FieldMatrix<F>, &'b FieldMatrix<F>>;
    fn mul(self, rhs: &'b FieldMatrix<F>) -> Self::Output {
        TransposedProduct::new::<F>(self.0, rhs)
    }
}

impl<'a, 'b, F: FiniteField> Mul<&'b FieldMatrix<F>> for Scale<F, Transposed<&'a FieldMatrix<F>>> {
    type Output = ScaledTransposedProduct<F, &'a FieldMatrix<F>, &'b FieldMatrix<F>>;
    fn mul(self, rhs: &'b FieldMatrix<F>) -> Self::Output {
        // Aᵀ·B requires a.rows() == b.rows().
        assert_eq!(
            <FieldMatrix<F> as MatrixLike<F>>::rows(self.1 .0),
            <FieldMatrix<F> as MatrixLike<F>>::rows(rhs),
            "FieldMatrix::mul: inner dimensions must match ({} vs {})",
            <FieldMatrix<F> as MatrixLike<F>>::rows(self.1 .0),
            <FieldMatrix<F> as MatrixLike<F>>::rows(rhs)
        );
        ScaledTransposedProduct(self.0, self.1 .0, rhs)
    }
}

impl<'a, 'b, F: FiniteField> Mul<&'b FieldMatrix<F>> for Scale<F, &'a FieldMatrix<F>> {
    type Output = Scale<F, Product<&'a FieldMatrix<F>, &'b FieldMatrix<F>>>;
    fn mul(self, rhs: &'b FieldMatrix<F>) -> Self::Output {
        let p = Product::new::<F>(self.1, rhs);
        Scale(self.0, p)
    }
}

impl<'a, 'b, F: FiniteField> Mul<Scale<F, &'b FieldMatrix<F>>> for &'a FieldMatrix<F> {
    type Output = Scale<F, Product<&'a FieldMatrix<F>, &'b FieldMatrix<F>>>;
    fn mul(self, rhs: Scale<F, &'b FieldMatrix<F>>) -> Self::Output {
        let p = Product::new::<F>(self, rhs.1);
        Scale(rhs.0, p)
    }
}

/// [`Scale`] visits its factor first. A factor written after a matrix is
/// bound to the first most restrictive handle among its entries and itself,
/// which keeps the written-order winner of mixed policies. Compile-time
/// carriers skip the scan.
fn trailing_scalar<F: FiniteField>(scalar: F, before: &FieldMatrix<F>) -> F {
    if F::zero_hint().is_some() {
        return scalar;
    }
    let mut policy = PolicyWitness::new();
    policy.observe_matrix(before);
    policy.push::<F>(scalar.clone());
    let winner = policy.winner().expect("the scalar was pushed");
    scalar.rebind_like(winner)
}

impl<F: FiniteField> Mul<&FieldVec<F>> for &FieldMatrix<F> {
    type Output = FieldVec<F>;

    /// Matrix-vector product `A · x`, evaluated by [`FieldMatrix::matvec`].
    ///
    /// # Panics
    ///
    /// As [`FieldMatrix::matvec`]: if `x.len() != self.cols()`, or for a
    /// matrix with rows and no columns over a field without a zero witness,
    /// or if the entries belong to different runtime fields.
    fn mul(self, x: &FieldVec<F>) -> FieldVec<F> {
        self.matvec(x)
    }
}

// Slice parameters let the vectorized loop assume `dst` and `src` do not
// overlap; through the matrix references it checks overlap at run time.
#[inline]
pub(crate) fn add_slices<F: FiniteField>(dst: &mut [F], src: &[F]) {
    for (x, y) in dst.iter_mut().zip(src) {
        *x += y;
    }
}

#[cfg(not(verify_lean))]
#[inline]
pub(super) fn extend_with_sums<F: FiniteField>(dst: &mut Vec<F>, x: &[F], y: &[F]) {
    dst.extend(x.iter().zip(y).map(|(x, y)| {
        let mut sum = x.clone();
        sum += y;
        sum
    }));
}

#[inline]
pub(crate) fn sub_slices<F: FiniteField>(dst: &mut [F], src: &[F]) {
    for (x, y) in dst.iter_mut().zip(src) {
        *x -= y;
    }
}

fn assign_entries<F: FiniteField>(dst: &mut [F], src: &[F], subtract: bool) {
    let done = F::add_one_policy_prefix(dst, src, subtract);
    if done == dst.len() {
        return;
    }
    // Finished entries keep their handles, so the resolution is unchanged.
    let mixed = mixed_slices([&*dst, src]).cloned();
    if let Some(w) = &mixed {
        rebind_all(dst, w);
    }
    let (dst, src) = (&mut dst[done..], &src[done..]);
    if let Some(w) = mixed {
        for (x, y) in dst.iter_mut().zip(src) {
            let y = y.rebind_like(&w);
            if subtract {
                *x -= &y;
            } else {
                *x += &y;
            }
        }
    } else if subtract {
        sub_slices(dst, src);
    } else {
        add_slices(dst, src);
    }
}

impl<F: FiniteField> AddAssign<&FieldMatrix<F>> for FieldMatrix<F> {
    /// Adds `rhs` entry-wise in place, without allocating.
    ///
    /// Over a quotient of a quotient, each entry allocates in its own arithmetic.
    ///
    /// # Panics
    ///
    /// Panics if `self.shape() != rhs.shape()`.
    ///
    /// Panics if operands it reads belong to different runtime fields, leaving
    /// the destination's contents unspecified.
    fn add_assign(&mut self, rhs: &FieldMatrix<F>) {
        assert!(
            self.shape() == rhs.shape(),
            "FieldMatrix += : shape mismatch ({:?} vs {:?})",
            self.shape(),
            rhs.shape()
        );
        assign_entries(self.as_data_mut_slice(), rhs.as_data_slice(), false);
    }
}

impl<F: FiniteField> SubAssign<&FieldMatrix<F>> for FieldMatrix<F> {
    /// Subtracts `rhs` entry-wise in place, without allocating.
    ///
    /// Over a quotient of a quotient, each entry allocates in its own arithmetic.
    ///
    /// # Panics
    ///
    /// Panics if `self.shape() != rhs.shape()`.
    ///
    /// Panics if operands it reads belong to different runtime fields, leaving
    /// the destination's contents unspecified.
    fn sub_assign(&mut self, rhs: &FieldMatrix<F>) {
        assert!(
            self.shape() == rhs.shape(),
            "FieldMatrix -= : shape mismatch ({:?} vs {:?})",
            self.shape(),
            rhs.shape()
        );
        assign_entries(self.as_data_mut_slice(), rhs.as_data_slice(), true);
    }
}

impl<F: FiniteField> MulAssign<F> for FieldMatrix<F> {
    /// Multiplies every entry by `factor` in place, without allocating.
    ///
    /// Over a quotient of a quotient, each entry allocates in its own arithmetic.
    ///
    /// # Panics
    ///
    /// Panics if operands it reads belong to different runtime fields, leaving
    /// the destination's contents unspecified.
    fn mul_assign(&mut self, factor: F) {
        let entries = self.as_data_mut_slice();
        let factor = if let Some(w) = mixed_slices([&*entries, from_ref(&factor)]).cloned() {
            rebind_all(entries, &w);
            factor.rebind_like(&w)
        } else {
            factor
        };
        scale_slice(entries, &factor);
    }
}

impl<'a, F: FiniteField> Mul<F> for &'a FieldMatrix<F> {
    type Output = Scale<F, &'a FieldMatrix<F>>;
    fn mul(self, rhs: F) -> Self::Output {
        Scale(trailing_scalar(rhs, self), self)
    }
}

impl<F: FiniteField> Mul<F> for FieldMatrix<F> {
    type Output = Scale<F, FieldMatrix<F>>;
    fn mul(self, rhs: F) -> Self::Output {
        Scale(trailing_scalar(rhs, &self), self)
    }
}

impl<F: FiniteField, A, B> Mul<F> for Product<A, B> {
    type Output = Scale<F, Product<A, B>>;
    fn mul(self, rhs: F) -> Self::Output {
        Scale(rhs, self)
    }
}

/// Stamps out `F * &M`, `F * M` and `F * Transposed<&M>` returning [`Scale`]
/// proxies for one concrete `ConstField` type. The orphan rule forbids a
/// blanket `impl<F: ConstField> Mul<&M<F>> for F`.
macro_rules! impl_left_scalar_mul_proxy {
    ($field_ty:ty $(, $($generics:tt)+)?) => {
        impl<'a $(, $($generics)+)?> Mul<&'a FieldMatrix<$field_ty>> for $field_ty {
            type Output = Scale<$field_ty, &'a FieldMatrix<$field_ty>>;
            #[inline]
            fn mul(self, rhs: &'a FieldMatrix<$field_ty>) -> Self::Output {
                Scale(self, rhs)
            }
        }

        impl$(<$($generics)+>)? Mul<FieldMatrix<$field_ty>> for $field_ty {
            type Output = Scale<$field_ty, FieldMatrix<$field_ty>>;
            #[inline]
            fn mul(self, rhs: FieldMatrix<$field_ty>) -> Self::Output {
                Scale(self, rhs)
            }
        }

        // Makes `alpha * a.t()` a proxy for the `αAᵀ·B + βC` fusion.
        impl<'a $(, $($generics)+)?> Mul<Transposed<&'a FieldMatrix<$field_ty>>> for $field_ty {
            type Output = Scale<$field_ty, Transposed<&'a FieldMatrix<$field_ty>>>;
            #[inline]
            fn mul(self, rhs: Transposed<&'a FieldMatrix<$field_ty>>) -> Self::Output {
                Scale(self, rhs)
            }
        }
    };
}

impl_left_scalar_mul_proxy!(
    crate::gfp::Fp<P, M>,
    const P: u64,
    M: crate::field::resources::ResourceMarker
);
impl_left_scalar_mul_proxy!(crate::gfp::specialized::GoldilocksFp);
impl_left_scalar_mul_proxy!(
    crate::gfpn::QuadraticExt<C>,
    C: crate::gfpn::ExtConfig
);
impl_left_scalar_mul_proxy!(
    crate::gfpn::CubicExt<C>,
    C: crate::gfpn::ExtConfig
);
impl_left_scalar_mul_proxy!(
    crate::gf2m::Gf2mWide<N, Cfg, R>,
    const N: usize,
    Cfg: crate::gf2m::Gf2mWideConfig<N> + Send + Sync + 'static,
    R: crate::field::resources::ResourceMarker
);

impl<'a, 'b, F: FiniteField> Add<&'b FieldMatrix<F>> for &'a FieldMatrix<F> {
    type Output = Sum<&'a FieldMatrix<F>, &'b FieldMatrix<F>>;
    fn add(self, rhs: &'b FieldMatrix<F>) -> Self::Output {
        Sum::new::<F>(self, rhs)
    }
}

impl<F: FiniteField> Add<FieldMatrix<F>> for FieldMatrix<F> {
    type Output = FieldMatrix<F>;
    fn add(self, rhs: FieldMatrix<F>) -> Self::Output {
        elementwise_add_owned(self, rhs)
    }
}

impl<'b, F: FiniteField> Add<&'b FieldMatrix<F>> for FieldMatrix<F> {
    type Output = FieldMatrix<F>;
    fn add(self, rhs: &'b FieldMatrix<F>) -> Self::Output {
        elementwise_add_owned(self, rhs.clone())
    }
}

impl<F: FiniteField> Add<FieldMatrix<F>> for &FieldMatrix<F> {
    type Output = FieldMatrix<F>;
    fn add(self, rhs: FieldMatrix<F>) -> Self::Output {
        elementwise_add_owned(self.clone(), rhs)
    }
}

fn elementwise_add_owned<F: FiniteField>(a: FieldMatrix<F>, b: FieldMatrix<F>) -> FieldMatrix<F> {
    assert_eq!(
        <FieldMatrix<F> as MatrixLike<F>>::shape(&a),
        <FieldMatrix<F> as MatrixLike<F>>::shape(&b),
        "FieldMatrix::add: shape mismatch"
    );
    let mut out = a;
    out += &b;
    out
}

impl<'c, F, A, B> Add<&'c FieldMatrix<F>> for Product<A, B>
where
    F: FiniteField,
    A: MatrixLike<F>,
    B: MatrixLike<F>,
{
    type Output = FusedProductPlus<Product<A, B>, &'c FieldMatrix<F>>;
    fn add(self, rhs: &'c FieldMatrix<F>) -> Self::Output {
        let m = self.0.rows();
        let n = self.1.cols();
        assert_eq!(
            <FieldMatrix<F> as MatrixLike<F>>::shape(rhs),
            (m, n),
            "FieldMatrix::add: product·addend shape mismatch"
        );
        FusedProductPlus(self, rhs)
    }
}

impl<'a, F, A, B> Add<Product<A, B>> for &'a FieldMatrix<F>
where
    F: FiniteField,
    A: MatrixLike<F>,
    B: MatrixLike<F>,
{
    type Output = FusedProductPlus<&'a FieldMatrix<F>, Product<A, B>>;
    fn add(self, rhs: Product<A, B>) -> Self::Output {
        let m = rhs.0.rows();
        let n = rhs.1.cols();
        assert_eq!(
            <FieldMatrix<F> as MatrixLike<F>>::shape(self),
            (m, n),
            "FieldMatrix::add: addend·product shape mismatch"
        );
        FusedProductPlus(self, rhs)
    }
}

impl<'c, F, A, B> Add<Scale<F, &'c FieldMatrix<F>>> for Product<A, B>
where
    F: FiniteField,
    A: MatrixLike<F>,
    B: MatrixLike<F>,
{
    type Output = FusedProductPlusScaled<Product<A, B>, Scale<F, &'c FieldMatrix<F>>>;
    fn add(self, rhs: Scale<F, &'c FieldMatrix<F>>) -> Self::Output {
        let m = self.0.rows();
        let n = self.1.cols();
        assert_eq!(
            <FieldMatrix<F> as MatrixLike<F>>::shape(rhs.1),
            (m, n),
            "FieldMatrix::add: product·scaled-addend shape mismatch"
        );
        FusedProductPlusScaled(self, rhs)
    }
}

impl<'a, F, A, B> Add<Product<A, B>> for Scale<F, &'a FieldMatrix<F>>
where
    F: FiniteField,
    A: MatrixLike<F>,
    B: MatrixLike<F>,
{
    type Output = FusedProductPlusScaled<Scale<F, &'a FieldMatrix<F>>, Product<A, B>>;
    fn add(self, rhs: Product<A, B>) -> Self::Output {
        let m = rhs.0.rows();
        let n = rhs.1.cols();
        assert_eq!(
            <FieldMatrix<F> as MatrixLike<F>>::shape(self.1),
            (m, n),
            "FieldMatrix::add: scaled-addend·product shape mismatch"
        );
        FusedProductPlusScaled(self, rhs)
    }
}

impl<F, A, B> Add<Scale<F, B>> for Scale<F, A>
where
    F: FiniteField,
    A: MatrixLike<F>,
    B: MatrixLike<F>,
{
    type Output = FusedLinear<Scale<F, A>, Scale<F, B>>;
    fn add(self, rhs: Scale<F, B>) -> Self::Output {
        assert_eq!(
            self.1.shape(),
            rhs.1.shape(),
            "FieldMatrix::add: shape mismatch between scaled operands"
        );
        FusedLinear(self, rhs)
    }
}

impl<'c, F, A, B> Add<&'c FieldMatrix<F>> for TransposedProduct<A, B>
where
    F: FiniteField,
    A: MatrixLike<F>,
    B: MatrixLike<F>,
{
    type Output = FusedProductPlus<TransposedProduct<A, B>, &'c FieldMatrix<F>>;
    fn add(self, rhs: &'c FieldMatrix<F>) -> Self::Output {
        let m = self.0.cols();
        let n = self.1.cols();
        assert_eq!(
            <FieldMatrix<F> as MatrixLike<F>>::shape(rhs),
            (m, n),
            "FieldMatrix::add: Aᵀ·B shape mismatch"
        );
        FusedProductPlus(self, rhs)
    }
}

impl<'c, F, A, B> Add<Scale<F, &'c FieldMatrix<F>>> for ScaledTransposedProduct<F, A, B>
where
    F: FiniteField,
    A: MatrixLike<F>,
    B: MatrixLike<F>,
{
    type Output =
        FusedProductPlusScaled<ScaledTransposedProduct<F, A, B>, Scale<F, &'c FieldMatrix<F>>>;
    fn add(self, rhs: Scale<F, &'c FieldMatrix<F>>) -> Self::Output {
        let m = self.1.cols();
        let n = self.2.cols();
        assert_eq!(
            <FieldMatrix<F> as MatrixLike<F>>::shape(rhs.1),
            (m, n),
            "FieldMatrix::add: scaled-Aᵀ·B · scaled-addend shape mismatch"
        );
        FusedProductPlusScaled(self, rhs)
    }
}

impl<'a, F, A, B> Add<ScaledTransposedProduct<F, A, B>> for Scale<F, &'a FieldMatrix<F>>
where
    F: FiniteField,
    A: MatrixLike<F>,
    B: MatrixLike<F>,
{
    type Output =
        FusedProductPlusScaled<Scale<F, &'a FieldMatrix<F>>, ScaledTransposedProduct<F, A, B>>;
    fn add(self, rhs: ScaledTransposedProduct<F, A, B>) -> Self::Output {
        let m = rhs.1.cols();
        let n = rhs.2.cols();
        assert_eq!(
            <FieldMatrix<F> as MatrixLike<F>>::shape(self.1),
            (m, n),
            "FieldMatrix::add: scaled-addend · scaled-Aᵀ·B shape mismatch"
        );
        FusedProductPlusScaled(self, rhs)
    }
}

impl<F: FiniteField> Sub<&FieldMatrix<F>> for &FieldMatrix<F> {
    type Output = FieldMatrix<F>;
    fn sub(self, rhs: &FieldMatrix<F>) -> Self::Output {
        elementwise_sub(self, rhs)
    }
}

impl<F: FiniteField> Sub<&FieldMatrix<F>> for FieldMatrix<F> {
    type Output = FieldMatrix<F>;
    fn sub(self, rhs: &FieldMatrix<F>) -> Self::Output {
        elementwise_sub(&self, rhs)
    }
}

impl<F: FiniteField> Sub<FieldMatrix<F>> for &FieldMatrix<F> {
    type Output = FieldMatrix<F>;
    fn sub(self, rhs: FieldMatrix<F>) -> Self::Output {
        elementwise_sub(self, &rhs)
    }
}

impl<F: FiniteField> Sub<FieldMatrix<F>> for FieldMatrix<F> {
    type Output = FieldMatrix<F>;
    fn sub(self, rhs: FieldMatrix<F>) -> Self::Output {
        elementwise_sub(&self, &rhs)
    }
}

fn elementwise_sub<F: FiniteField>(a: &FieldMatrix<F>, b: &FieldMatrix<F>) -> FieldMatrix<F> {
    let (ar, ac) = <FieldMatrix<F> as MatrixLike<F>>::shape(a);
    let (br, bc) = <FieldMatrix<F> as MatrixLike<F>>::shape(b);
    assert_eq!(
        (ar, ac),
        (br, bc),
        "FieldMatrix::sub: shape mismatch ({}×{} vs {}×{})",
        ar,
        ac,
        br,
        bc
    );
    let mut out = a.clone();
    out -= b;
    out
}

impl<'c, F, A, B> Sub<&'c FieldMatrix<F>> for Product<A, B>
where
    F: FiniteField,
    A: MatrixLike<F>,
    B: MatrixLike<F>,
{
    type Output = FusedProductPlus<Product<A, B>, NegProxy<&'c FieldMatrix<F>>>;
    fn sub(self, rhs: &'c FieldMatrix<F>) -> Self::Output {
        let m = self.0.rows();
        let n = self.1.cols();
        assert_eq!(
            <FieldMatrix<F> as MatrixLike<F>>::shape(rhs),
            (m, n),
            "FieldMatrix::sub: product·addend shape mismatch"
        );
        FusedProductPlus(self, NegProxy(rhs))
    }
}

impl<'a, F: FiniteField> Neg for &'a FieldMatrix<F> {
    type Output = NegProxy<&'a FieldMatrix<F>>;
    fn neg(self) -> Self::Output {
        NegProxy(self)
    }
}

impl<F: FiniteField> Neg for FieldMatrix<F> {
    type Output = NegProxy<FieldMatrix<F>>;
    fn neg(self) -> Self::Output {
        NegProxy(self)
    }
}

impl<M> Neg for NegProxy<M> {
    type Output = M;
    fn neg(self) -> Self::Output {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::test_random_matrix::{random_fp, random_gf2m_wide_1};
    use crate::gf2m::{Gf2mWide, Poly11b};
    use crate::gfp::Fp;

    const MERSENNE_31: u64 = 2_147_483_647;
    type M31 = Fp<MERSENNE_31>;

    type Gf2m8 = Gf2mWide<1, Poly11b>;

    /// A leaf as another crate writes it, with the required methods only.
    struct ExternalLeaf<F: FiniteField>(FieldMatrix<F>);
    impl<F: FiniteField> MatrixLike<F> for ExternalLeaf<F> {
        type Owned = FieldMatrix<F>;
        fn rows(&self) -> usize {
            self.0.rows()
        }
        fn cols(&self) -> usize {
            self.0.cols()
        }
        fn get(&self, r: usize, c: usize) -> F {
            MatrixLike::get(&self.0, r, c)
        }
        fn transpose(&self) -> FieldMatrix<F> {
            self.0.transpose()
        }
    }

    #[test]
    fn entries_of_one_policy_equal_resolved_entries() {
        use crate::field::resources::ResourcePolicy;
        use crate::gf2m::{Gf2mElement, Gf2mField};

        // `get` resolves the policies of its cell, `evaluate_into` those of all.
        fn check<E: MatrixLike<Gf2mElement> + Evaluate<Gf2mElement>>(
            expr: E,
            policy: ResourcePolicy,
        ) {
            let (rows, cols) = MatrixLike::shape(&expr);
            let cells = || (0..rows).flat_map(|r| (0..cols).map(move |c| (r, c)));
            let expected: Vec<_> = cells().map(|(r, c)| MatrixLike::get(&expr, r, c)).collect();
            let one_policy: Vec<_> = cells()
                .map(|(r, c)| expr.get_one_policy_unchecked(r, c))
                .collect();
            assert_eq!(one_policy, expected);
            let mut out = FieldMatrix::new(rows, cols, expected[0].zero_like());
            expr.evaluate_into(&mut out);
            assert_eq!(out.as_data_slice(), expected);
            for v in one_policy.iter().chain(out.as_data_slice()) {
                assert_eq!(v.resource_policy(), policy);
            }
        }

        for policy in [
            ResourcePolicy::Ordinary,
            ResourcePolicy::Prepare,
            ResourcePolicy::Prohibit,
        ] {
            // Separately built fields carry different handles.
            let [f, g] = [(); 2].map(|()| Gf2mField::gf256().with_resources(policy));
            let matrix = |field: &Gf2mField, salt: u64| {
                let cells = (0..15).map(|i| field.element((i * 53 + salt) % 256));
                FieldMatrix::from_row_major(3, 5, cells.collect())
            };
            let (a, b) = (matrix(&f, 7), matrix(&g, 100));
            let (x, y) = (ExternalLeaf(a.clone()), ExternalLeaf(b.clone()));
            let (alpha, beta) = (f.element(3), g.element(29));

            check(Sum(&a, &y), policy);
            check(Scale(beta.clone(), &x), policy);
            check(NegProxy(&y), policy);
            check(a.t(), policy);
            check(Scale(alpha.clone(), &a) + Scale(beta.clone(), &b), policy);
            check(Scale(alpha.clone(), &x) + Scale(beta.clone(), &y), policy);
            let nested = Sum(Scale(alpha.clone(), NegProxy(&x)), Sum(&b, &y));
            check(Scale(beta.clone(), nested), policy);

            // The external leaves give the results of the stored matrices.
            let mut stored = FieldMatrix::new(3, 5, f.zero());
            let mut external = stored.clone();
            (Scale(alpha.clone(), &a) + Scale(beta.clone(), &b)).evaluate_into(&mut stored);
            (Scale(alpha, &x) + Scale(beta, &y)).evaluate_into(&mut external);
            assert_eq!(stored, external);
        }
    }

    #[test]
    fn nested_expression_resolves_before_multiplication() {
        use crate::field::resources::{take_table_observations, ResourcePolicy, TableKind};
        use crate::gf2m::Gf2mField;

        let field = Gf2mField::gf256().with_resources(ResourcePolicy::Prepare);
        let prohibited = Gf2mField::gf256().with_resources(ResourcePolicy::Prohibit);
        let a = FieldMatrix::new(1, 2, field.element(3));
        let b = FieldMatrix::new(1, 2, field.element(4));
        let mut c = FieldMatrix::new(1, 2, field.element(5));
        let scaled = Scale(field.element(2), &a) + Scale(field.element(3), &b);
        let mut out = FieldMatrix::new(1, 2, prohibited.zero());
        take_table_observations();
        Sum(&scaled, &c).evaluate_into(&mut out);
        assert!(take_table_observations()[TableKind::BinaryLogs].local > 0);
        c.set(0, 1, prohibited.element(5));
        let nested = Sum(NegProxy(&scaled), &c);
        let mut leaves = 0;
        assert!(nested
            .get_with(0, 1, &mut |_| {
                leaves += 1;
                None
            })
            .is_none());
        assert_eq!(leaves, 5);
        assert_eq!(take_table_observations(), Default::default());
        let expected = prohibited.element(15);
        assert_eq!(nested.get(0, 1), expected);
        let transposed = nested.transpose();
        nested.evaluate_into(&mut out);
        assert_eq!(take_table_observations(), Default::default());
        for v in out.as_data_slice().iter().chain(transposed.as_data_slice()) {
            assert_eq!(v, &expected);
            assert_eq!(v.resource_policy(), ResourcePolicy::Prohibit);
        }
    }

    #[test]
    fn fused_products_resolve_factors_and_addend_before_access() {
        use crate::field::resources::{take_table_observations, ResourcePolicy};
        use crate::gf2m::Gf2mField;

        let field = Gf2mField::gf256().with_resources(ResourcePolicy::Prepare);
        let prohibited = Gf2mField::gf256().with_resources(ResourcePolicy::Prohibit);
        let a = FieldMatrix::new(1, 1, field.element(3));
        let b = FieldMatrix::new(1, 2, field.element(4));
        let mut c = FieldMatrix::new(1, 2, field.element(5));
        c.set(0, 1, prohibited.element(5));
        let mut out = FieldMatrix::new(1, 2, field.zero());
        take_table_observations();
        let check = |out: &FieldMatrix<_>, value| {
            assert_eq!(take_table_observations(), Default::default());
            assert_eq!(out, &FieldMatrix::new(1, 2, prohibited.element(value)));
            assert!(out
                .as_data_slice()
                .iter()
                .all(|v| v.resource_policy() == ResourcePolicy::Prohibit));
        };
        (&a * &b + &c).evaluate_into(&mut out);
        check(&out, 9);
        let scaled = || Scale(field.element(2), &a);
        FusedProductPlus(Product(scaled(), &b), &c).evaluate_into(&mut out);
        check(&out, 29);
        FusedProductPlus(TransposedProduct(scaled(), &b), &c).evaluate_into(&mut out);
        check(&out, 29);
        let product = ScaledTransposedProduct(field.element(2), &a, &b);
        FusedProductPlusScaled(product, Scale(field.one(), &c)).evaluate_into(&mut out);
        check(&out, 29);
        let product = ScaledTransposedProduct(prohibited.element(2), &a, &b);
        product.evaluate_into(&mut out);
        check(&out, 24);
        FusedProductPlusScaled(Product(&a, &b), Scale(prohibited.zero(), &b))
            .evaluate_into(&mut out);
        check(&out, 12);
    }

    #[test]
    fn eager_operators_resolve_the_whole_matrix() {
        use crate::field::resources::{take_table_observations, ResourcePolicy};
        use crate::gf2m::Gf2mField;

        let field = Gf2mField::gf256().with_resources(ResourcePolicy::Prepare);
        let prohibited = Gf2mField::gf256().with_resources(ResourcePolicy::Prohibit);
        let a = FieldMatrix::new(1, 2, field.element(3));
        let mut b = FieldMatrix::new(1, 2, field.element(4));
        b.set(0, 1, prohibited.element(4));
        take_table_observations();
        let sum = a.clone() + &b;
        let diff = &a - &b;
        b *= field.element(2);
        assert_eq!(take_table_observations(), Default::default());
        for (m, value) in [(sum, 7), (diff, 7), (b, 8)] {
            assert_eq!(m, FieldMatrix::new(1, 2, prohibited.element(value)));
            assert!(m
                .as_data_slice()
                .iter()
                .all(|v| v.resource_policy() == ResourcePolicy::Prohibit));
        }
    }

    #[test]
    #[should_panic(expected = "different fields")]
    fn mixed_expression_rejects_foreign_field() {
        use crate::field::resources::ResourcePolicy;
        use crate::gf2m::Gf2mField;

        let field = Gf2mField::gf256().with_resources(ResourcePolicy::Prepare);
        let foreign =
            Gf2mField::new(8, crate::gf2m::POLY_11B).with_resources(ResourcePolicy::Prohibit);
        let mut out = FieldMatrix::new(1, 1, field.zero());
        Scale(foreign.one(), FieldMatrix::new(1, 1, field.one())).evaluate_into(&mut out);
    }

    #[test]
    #[should_panic(expected = "different fields")]
    fn sum_checks_compatibility_across_cells() {
        use crate::gf2m::Gf2mField;

        let field = Gf2mField::gf256();
        let mut a = FieldMatrix::new(1, 2, field.one());
        a.set(0, 1, Gf2mField::new(8, crate::gf2m::POLY_11B).one());
        let mut out = a.clone();
        Sum(&a, &a).evaluate_into(&mut out);
    }

    #[test]
    fn zero_inner_dimension_uses_only_the_addend() {
        use crate::field::resources::ResourcePolicy;
        use crate::gf2m::Gf2mField;

        let field = Gf2mField::gf256().with_resources(ResourcePolicy::Prepare);
        let foreign =
            Gf2mField::new(8, crate::gf2m::POLY_11B).with_resources(ResourcePolicy::Prohibit);
        let a = FieldMatrix::new(0, 1, field.zero());
        let b = FieldMatrix::new(0, 2, field.zero());
        let c = FieldMatrix::new(1, 2, field.element(2));
        let product = ScaledTransposedProduct(foreign.one(), &a, &b);
        let mut out = FieldMatrix::new(1, 2, foreign.zero());
        FusedProductPlusScaled(product, Scale(field.element(3), &c)).evaluate_into(&mut out);
        assert_eq!(out, FieldMatrix::new(1, 2, field.element(6)));
        assert!(out
            .as_data_slice()
            .iter()
            .all(|v| v.resource_policy() == ResourcePolicy::Prepare));
    }

    #[test]
    fn test_fusion_product_plus_one_gemm_with_beta_call() {
        let a = random_fp::<MERSENNE_31>(8, 6, 0x101);
        let b = random_fp::<MERSENNE_31>(6, 7, 0x102);
        let c = random_fp::<MERSENNE_31>(8, 7, 0x103);
        reset_kernel_counts();
        let before = kernel_counts();
        let _r: FieldMatrix<M31> = (&a * &b + &c).into();
        let after = kernel_counts();
        assert_eq!(after.gemm_with_beta - before.gemm_with_beta, 1);
        assert_eq!(after.gemm - before.gemm, 0);
        assert_eq!(after.axpy_linear - before.axpy_linear, 0);
    }

    #[test]
    fn test_fusion_product_plus_scaled_one_gemm_with_beta_call() {
        let a = random_fp::<MERSENNE_31>(5, 4, 0x201);
        let b = random_fp::<MERSENNE_31>(4, 6, 0x202);
        let c = random_fp::<MERSENNE_31>(5, 6, 0x203);
        let beta = M31::new(42);
        reset_kernel_counts();
        let before = kernel_counts();
        let _r: FieldMatrix<M31> = (&a * &b + beta * &c).into();
        let after = kernel_counts();
        assert_eq!(after.gemm_with_beta - before.gemm_with_beta, 1);
        assert_eq!(after.gemm - before.gemm, 0);
        assert_eq!(after.axpy_linear - before.axpy_linear, 0);
    }

    #[test]
    fn test_fusion_product_plus_scaled_right_one_gemm_with_beta_call() {
        let a = random_fp::<MERSENNE_31>(5, 4, 0x301);
        let b = random_fp::<MERSENNE_31>(4, 6, 0x302);
        let c = random_fp::<MERSENNE_31>(5, 6, 0x303);
        let beta = M31::new(17);
        reset_kernel_counts();
        let before = kernel_counts();
        let _r: FieldMatrix<M31> = (&a * &b + &c * beta).into();
        let after = kernel_counts();
        assert_eq!(after.gemm_with_beta - before.gemm_with_beta, 1);
        assert_eq!(after.gemm - before.gemm, 0);
    }

    #[test]
    fn test_fusion_linear_one_axpy_call() {
        let a = random_fp::<MERSENNE_31>(6, 9, 0x401);
        let b = random_fp::<MERSENNE_31>(6, 9, 0x402);
        let alpha = M31::new(3);
        let beta = M31::new(5);
        reset_kernel_counts();
        let before = kernel_counts();
        let _r: FieldMatrix<M31> = (alpha * &a + beta * &b).into();
        let after = kernel_counts();
        assert_eq!(after.axpy_linear - before.axpy_linear, 1);
        assert_eq!(after.gemm - before.gemm, 0);
        assert_eq!(after.gemm_with_beta - before.gemm_with_beta, 0);
    }

    #[test]
    fn test_fusion_transposed_product_one_gemm_trans_a_call() {
        let a = random_fp::<MERSENNE_31>(6, 5, 0x501); // k=6, m=5 → Aᵀ is 5×6
        let b = random_fp::<MERSENNE_31>(6, 7, 0x502); // Aᵀ·B ⇒ 5×7
        reset_kernel_counts();
        let before = kernel_counts();
        let _r: FieldMatrix<M31> = (a.t() * &b).into();
        let after = kernel_counts();
        assert_eq!(after.gemm_trans_a - before.gemm_trans_a, 1);
        assert_eq!(after.gemm - before.gemm, 0);
    }

    #[test]
    fn test_fusion_alpha_transposed_product_plus_beta_c_one_call() {
        let a = random_fp::<MERSENNE_31>(6, 5, 0x601); // a is 6×5 → a.t() is 5×6
        let b = random_fp::<MERSENNE_31>(6, 7, 0x602); // Aᵀ·B is 5×7
        let c = random_fp::<MERSENNE_31>(5, 7, 0x603);
        let alpha = M31::new(3);
        let beta = M31::new(5);
        reset_kernel_counts();
        let _r: FieldMatrix<M31> = ((alpha * a.t()) * &b + beta * &c).into();
        let kc = kernel_counts();
        assert_eq!(kc.gemm_trans_a_with_beta, 1);
        assert_eq!(kc.gemm_trans_a, 0);
        assert_eq!(kc.gemm_with_beta, 0);
        assert_eq!(kc.gemm, 0);
        assert_eq!(kc.axpy_linear, 0);
        assert_eq!(kc.scale_into, 0);
    }

    #[test]
    fn test_fusion_alpha_transposed_product_plus_beta_c_commuted_one_call() {
        let a = random_fp::<MERSENNE_31>(6, 5, 0x611);
        let b = random_fp::<MERSENNE_31>(6, 7, 0x612);
        let c = random_fp::<MERSENNE_31>(5, 7, 0x613);
        let alpha = M31::new(4);
        let beta = M31::new(9);
        reset_kernel_counts();
        let _r: FieldMatrix<M31> = (beta * &c + (alpha * a.t()) * &b).into();
        let kc = kernel_counts();
        assert_eq!(kc.gemm_trans_a_with_beta, 1);
        assert_eq!(kc.gemm_trans_a, 0);
        assert_eq!(kc.gemm_with_beta, 0);
        assert_eq!(kc.gemm, 0);
    }

    #[test]
    fn test_alpha_transposed_product_plus_beta_c_bit_exact() {
        let a = random_fp::<MERSENNE_31>(6, 5, 0x621);
        let b = random_fp::<MERSENNE_31>(6, 7, 0x622);
        let c = random_fp::<MERSENNE_31>(5, 7, 0x623);
        let alpha = M31::new(3);
        let beta = M31::new(5);

        let fused: FieldMatrix<M31> = ((alpha * a.t()) * &b + beta * &c).into();

        let at_b: FieldMatrix<M31> = (a.t() * &b).into();
        let mut expected = FieldMatrix::<M31>::zeros(5, 7);
        for i in 0..5 {
            for j in 0..7 {
                expected.set(i, j, alpha * at_b.get(i, j) + beta * c.get(i, j));
            }
        }
        assert_eq!(fused, expected);
    }

    fn bit_exact_fused_vs_eager_m31(n: usize) {
        let a = random_fp::<MERSENNE_31>(n, n, 0x700 ^ n as u64);
        let b = random_fp::<MERSENNE_31>(n, n, 0x701 ^ n as u64);
        let c = random_fp::<MERSENNE_31>(n, n, 0x702 ^ n as u64);
        let fused: FieldMatrix<M31> = (&a * &b + &c).into();
        let t: FieldMatrix<M31> = (&a * &b).into();
        let eager: FieldMatrix<M31> = (&t + &c).into();
        assert_eq!(fused, eager, "fused != eager at n={}", n);
    }

    fn bit_exact_fused_vs_eager_gf2m8(n: usize) {
        let a = random_gf2m_wide_1::<Poly11b>(n, n, 0x800 ^ n as u64);
        let b = random_gf2m_wide_1::<Poly11b>(n, n, 0x801 ^ n as u64);
        let c = random_gf2m_wide_1::<Poly11b>(n, n, 0x802 ^ n as u64);
        let fused: FieldMatrix<Gf2m8> = (&a * &b + &c).into();
        let t: FieldMatrix<Gf2m8> = (&a * &b).into();
        let eager: FieldMatrix<Gf2m8> = (&t + &c).into();
        assert_eq!(fused, eager, "fused != eager at n={}", n);
    }

    #[test]
    fn test_fused_bit_exact_m31_n7() {
        bit_exact_fused_vs_eager_m31(7);
    }

    #[test]
    fn test_fused_bit_exact_m31_n64() {
        bit_exact_fused_vs_eager_m31(64);
    }

    #[test]
    fn test_fused_bit_exact_m31_n256() {
        bit_exact_fused_vs_eager_m31(256);
    }

    #[test]
    fn test_fused_bit_exact_gf2m8_n7() {
        bit_exact_fused_vs_eager_gf2m8(7);
    }

    #[test]
    fn test_fused_bit_exact_gf2m8_n64() {
        bit_exact_fused_vs_eager_gf2m8(64);
    }

    #[test]
    fn test_fused_bit_exact_gf2m8_n256() {
        bit_exact_fused_vs_eager_gf2m8(256);
    }

    #[test]
    #[should_panic(expected = "FieldMatrix::mul: inner dimensions must match")]
    fn test_product_construction_panics_on_dim_mismatch() {
        let a = FieldMatrix::<M31>::zeros(3, 4);
        let b = FieldMatrix::<M31>::zeros(5, 6);
        let _p = &a * &b;
    }

    #[test]
    #[should_panic(expected = "FieldMatrix::add: shape mismatch")]
    fn test_sum_construction_panics_on_shape_mismatch() {
        let a = FieldMatrix::<M31>::zeros(3, 4);
        let b = FieldMatrix::<M31>::zeros(4, 3);
        let _s = &a + &b;
    }

    #[test]
    #[should_panic(expected = "FieldMatrix::mul: inner dimensions must match")]
    fn test_transposed_product_construction_panics_on_dim_mismatch() {
        // The inner dimension of Aᵀ·B is a.rows() vs b.rows().
        let a = FieldMatrix::<M31>::zeros(3, 4);
        let b = FieldMatrix::<M31>::zeros(5, 6);
        let _p = a.t() * &b;
    }

    #[test]
    #[should_panic(expected = "FieldMatrix::add")]
    fn test_fused_product_plus_construction_panics_on_shape_mismatch() {
        // Product is 3×5, addend is 3×6 → shape mismatch.
        let a = FieldMatrix::<M31>::zeros(3, 4);
        let b = FieldMatrix::<M31>::zeros(4, 5);
        let c = FieldMatrix::<M31>::zeros(3, 6);
        let _f = &a * &b + &c;
    }

    #[test]
    #[should_panic(expected = "copy_into: shape mismatch")]
    fn test_evaluate_into_copy_panics_on_shape_mismatch() {
        let a = FieldMatrix::<M31>::zeros(3, 4); // transpose shape: 4×3
        let mut out = FieldMatrix::<M31>::zeros(5, 6);
        a.t().evaluate_into(&mut out);
    }

    #[test]
    #[should_panic(expected = "scale_into: shape mismatch")]
    fn test_evaluate_into_scale_panics_on_shape_mismatch() {
        let a = FieldMatrix::<M31>::zeros(3, 4);
        let mut out = FieldMatrix::<M31>::zeros(5, 6);
        let s = M31::new(7) * &a;
        s.evaluate_into(&mut out);
    }

    #[test]
    #[should_panic(expected = "neg_into: shape mismatch")]
    fn test_evaluate_into_neg_panics_on_shape_mismatch() {
        let a = FieldMatrix::<M31>::zeros(3, 4);
        let mut out = FieldMatrix::<M31>::zeros(5, 6);
        let n = -&a;
        n.evaluate_into(&mut out);
    }

    #[test]
    #[should_panic(expected = "axpy_linear: output shape mismatch")]
    fn test_evaluate_into_axpy_linear_panics_on_shape_mismatch() {
        let a = FieldMatrix::<M31>::zeros(3, 4);
        let b = FieldMatrix::<M31>::zeros(3, 4);
        let mut out = FieldMatrix::<M31>::zeros(5, 6);
        let s = &a + &b;
        s.evaluate_into(&mut out);
    }

    #[test]
    #[should_panic(expected = "gemm_concrete: output shape mismatch")]
    fn test_evaluate_into_gemm_panics_on_shape_mismatch() {
        // Concrete operands route through `gemm_concrete`.
        let a = FieldMatrix::<M31>::zeros(3, 4);
        let b = FieldMatrix::<M31>::zeros(4, 5);
        let mut out = FieldMatrix::<M31>::zeros(4, 4);
        let p = &a * &b;
        p.evaluate_into(&mut out);
    }

    #[test]
    #[should_panic(expected = "FusedProductPlus::evaluate_into: output shape mismatch")]
    fn test_evaluate_into_gemm_with_beta_panics_on_shape_mismatch() {
        let a = FieldMatrix::<M31>::zeros(3, 4);
        let b = FieldMatrix::<M31>::zeros(4, 5);
        let c = FieldMatrix::<M31>::zeros(3, 5);
        let mut out = FieldMatrix::<M31>::zeros(6, 6);
        let f = &a * &b + &c;
        f.evaluate_into(&mut out);
    }

    #[test]
    #[should_panic(expected = "TransposedProduct::evaluate_into: output shape mismatch")]
    fn test_evaluate_into_gemm_trans_a_panics_on_shape_mismatch() {
        let a = FieldMatrix::<M31>::zeros(6, 5); // a.t() is 5×6
        let b = FieldMatrix::<M31>::zeros(6, 7); // Aᵀ·B is 5×7
        let mut out = FieldMatrix::<M31>::zeros(4, 4);
        let tp = a.t() * &b;
        tp.evaluate_into(&mut out);
    }

    #[test]
    #[should_panic(expected = "FusedProductPlus<TransposedProduct, C>: output shape mismatch")]
    fn test_evaluate_into_gemm_trans_a_with_beta_panics_on_shape_mismatch() {
        let a = FieldMatrix::<M31>::zeros(6, 5);
        let b = FieldMatrix::<M31>::zeros(6, 7);
        let c = FieldMatrix::<M31>::zeros(5, 7);
        let mut out = FieldMatrix::<M31>::zeros(4, 4);
        let fused = a.t() * &b + &c;
        fused.evaluate_into(&mut out);
    }

    #[test]
    #[should_panic(
        expected = "FusedProductPlusScaled<ScaledTransposedProduct, Scale<C>>: output shape mismatch"
    )]
    fn test_evaluate_into_alpha_trans_a_with_beta_panics_on_shape_mismatch() {
        let a = FieldMatrix::<M31>::zeros(6, 5);
        let b = FieldMatrix::<M31>::zeros(6, 7);
        let c = FieldMatrix::<M31>::zeros(5, 7);
        let alpha = M31::new(3);
        let beta = M31::new(4);
        let mut out = FieldMatrix::<M31>::zeros(4, 4);
        let fused = (alpha * a.t()) * &b + beta * &c;
        fused.evaluate_into(&mut out);
    }

    #[test]
    #[should_panic(expected = "FusedProductPlusScaled::evaluate_into: output shape mismatch")]
    fn test_evaluate_into_product_plus_scaled_panics_on_shape_mismatch() {
        let a = FieldMatrix::<M31>::zeros(3, 4);
        let b = FieldMatrix::<M31>::zeros(4, 5);
        let c = FieldMatrix::<M31>::zeros(3, 5);
        let beta = M31::new(2);
        let mut out = FieldMatrix::<M31>::zeros(6, 6);
        let f = &a * &b + beta * &c;
        f.evaluate_into(&mut out);
    }

    #[test]
    fn test_fused_path_allocates_fewer_matrices_than_eager() {
        let a = random_fp::<MERSENNE_31>(16, 16, 0x1101);
        let b = random_fp::<MERSENNE_31>(16, 16, 0x1102);
        let c = random_fp::<MERSENNE_31>(16, 16, 0x1103);

        reset_kernel_counts();
        let _fused: FieldMatrix<M31> = (&a * &b + &c).into();
        let fused_counts = kernel_counts();
        let fused_owned_matrices = fused_counts.gemm
            + fused_counts.gemm_with_beta
            + fused_counts.gemm_trans_a
            + fused_counts.gemm_trans_a_with_beta
            + fused_counts.axpy_linear
            + fused_counts.scale_into
            + fused_counts.neg_into
            + fused_counts.copy_into;

        reset_kernel_counts();
        let t: FieldMatrix<M31> = (&a * &b).into();
        let _eager: FieldMatrix<M31> = (&t + &c).into();
        let eager_counts = kernel_counts();
        let eager_owned_matrices = eager_counts.gemm
            + eager_counts.gemm_with_beta
            + eager_counts.gemm_trans_a
            + eager_counts.gemm_trans_a_with_beta
            + eager_counts.axpy_linear
            + eager_counts.scale_into
            + eager_counts.neg_into
            + eager_counts.copy_into;

        assert_eq!(
            fused_owned_matrices, 1,
            "fused path must produce exactly one owned FieldMatrix (one kernel call)"
        );
        assert!(
            eager_owned_matrices >= 2,
            "eager path must produce at least two owned FieldMatrices; got {}",
            eager_owned_matrices
        );
        assert!(
            fused_owned_matrices < eager_owned_matrices,
            "fused ({}) must allocate fewer owned matrices than eager ({})",
            fused_owned_matrices,
            eager_owned_matrices
        );
    }

    #[test]
    fn test_scale_into_matches_eager_scalar_mul() {
        let a = random_fp::<MERSENNE_31>(5, 7, 0x900);
        let alpha = M31::new(11);
        let lazy: FieldMatrix<M31> = (alpha * &a).into();
        let mut eager = FieldMatrix::<M31>::zeros(5, 7);
        for r in 0..5 {
            for c in 0..7 {
                eager.set(r, c, alpha * a.get(r, c));
            }
        }
        assert_eq!(lazy, eager);
    }

    #[test]
    fn test_neg_proxy_into_matches_eager_neg() {
        let a = random_fp::<MERSENNE_31>(4, 6, 0xA00);
        let lazy: FieldMatrix<M31> = (-&a).into();
        let mut eager = FieldMatrix::<M31>::zeros(4, 6);
        for r in 0..4 {
            for c in 0..6 {
                eager.set(r, c, -a.get(r, c));
            }
        }
        assert_eq!(lazy, eager);
    }

    #[test]
    fn test_double_negation_normalises() {
        // `-(-&a)` unwraps the `NegProxy` back to `&FieldMatrix<F>`.
        let a = random_fp::<MERSENNE_31>(3, 3, 0xB00);
        let twice: &FieldMatrix<M31> = -(-&a);
        assert_eq!(twice.clone(), a);
    }

    #[test]
    fn test_sum_matrix_like_get_is_operand_sum() {
        use crate::matrix_like::MatrixLike;
        let a = random_fp::<MERSENNE_31>(3, 4, 0xC00);
        let b = random_fp::<MERSENNE_31>(3, 4, 0xC01);
        let s = &a + &b;
        for r in 0..3 {
            for c in 0..4 {
                assert_eq!(
                    <_ as MatrixLike<M31>>::get(&s, r, c),
                    a.get(r, c) + b.get(r, c)
                );
            }
        }
        assert_eq!(<_ as MatrixLike<M31>>::shape(&s), (3, 4));
    }

    #[test]
    fn test_scale_matrix_like_get_is_scalar_times_operand() {
        use crate::matrix_like::MatrixLike;
        let a = random_fp::<MERSENNE_31>(3, 4, 0xD00);
        let alpha = M31::new(5);
        let s = alpha * &a;
        for r in 0..3 {
            for c in 0..4 {
                assert_eq!(<_ as MatrixLike<M31>>::get(&s, r, c), alpha * a.get(r, c));
            }
        }
    }

    #[test]
    fn test_neg_proxy_matrix_like_get_is_negated_operand() {
        use crate::matrix_like::MatrixLike;
        let a = random_fp::<MERSENNE_31>(3, 4, 0xE00);
        let n = -&a;
        for r in 0..3 {
            for c in 0..4 {
                assert_eq!(<_ as MatrixLike<M31>>::get(&n, r, c), -a.get(r, c));
            }
        }
    }

    #[test]
    fn test_fused_linear_matrix_like_get_matches_alpha_a_plus_beta_b() {
        use crate::matrix_like::MatrixLike;
        let a = random_fp::<MERSENNE_31>(3, 5, 0xF00);
        let b = random_fp::<MERSENNE_31>(3, 5, 0xF01);
        let alpha = M31::new(2);
        let beta = M31::new(3);
        let fl = alpha * &a + beta * &b;
        for r in 0..3 {
            for c in 0..5 {
                assert_eq!(
                    <_ as MatrixLike<M31>>::get(&fl, r, c),
                    alpha * a.get(r, c) + beta * b.get(r, c)
                );
            }
        }
    }

    #[test]
    fn test_field_matrix_eval_sugar_equals_into() {
        let a = random_fp::<MERSENNE_31>(5, 5, 0x1234);
        let b = random_fp::<MERSENNE_31>(5, 5, 0x5678);
        let c = random_fp::<MERSENNE_31>(5, 5, 0x9ABC);
        let via_eval = FieldMatrix::<M31>::eval(&a * &b + &c);
        let via_into: FieldMatrix<M31> = (&a * &b + &c).into();
        assert_eq!(via_eval, via_into);
    }

    #[test]
    fn test_product_minus_matrix_fuses_with_neg_proxy() {
        let a = random_fp::<MERSENNE_31>(4, 3, 0x2001);
        let b = random_fp::<MERSENNE_31>(3, 5, 0x2002);
        let c = random_fp::<MERSENNE_31>(4, 5, 0x2003);
        let fused: FieldMatrix<M31> = (&a * &b - &c).into();
        let t: FieldMatrix<M31> = (&a * &b).into();
        let mut expected = FieldMatrix::<M31>::zeros(4, 5);
        for r in 0..4 {
            for cc in 0..5 {
                expected.set(r, cc, t.get(r, cc) - c.get(r, cc));
            }
        }
        assert_eq!(fused, expected);
    }

    #[test]
    fn test_transposed_proxy_evaluates_to_transpose() {
        let a = random_fp::<MERSENNE_31>(3, 5, 0x3001);
        let t = a.t();
        let t_mat: FieldMatrix<M31> = t.into();
        assert_eq!(t_mat, a.transpose());
    }

    #[test]
    fn test_sum_proxy_transpose_via_matrixlike() {
        use crate::matrix_like::MatrixLike;
        let a = random_fp::<MERSENNE_31>(3, 4, 0x4001);
        let b = random_fp::<MERSENNE_31>(3, 4, 0x4002);
        let s = &a + &b;
        let t = MatrixLike::transpose(&s);
        let eager: FieldMatrix<M31> = (&a + &b).into();
        assert_eq!(t, eager.transpose());
    }

    #[test]
    fn test_scale_proxy_transpose_via_matrixlike() {
        use crate::matrix_like::MatrixLike;
        let a = random_fp::<MERSENNE_31>(3, 4, 0x4101);
        let alpha = M31::new(5);
        let s = alpha * &a;
        let t = MatrixLike::transpose(&s);
        let eager: FieldMatrix<M31> = (alpha * &a).into();
        assert_eq!(t, eager.transpose());
    }

    #[test]
    fn test_neg_proxy_transpose_via_matrixlike() {
        use crate::matrix_like::MatrixLike;
        let a = random_fp::<MERSENNE_31>(3, 4, 0x4201);
        let n = -&a;
        let t = MatrixLike::transpose(&n);
        let eager: FieldMatrix<M31> = (-&a).into();
        assert_eq!(t, eager.transpose());
    }

    #[test]
    fn test_transposed_ref_proxy_transpose_returns_clone() {
        use crate::matrix_like::MatrixLike;
        let a = random_fp::<MERSENNE_31>(3, 5, 0x4301);
        let t = a.t(); // Transposed<&FM>
        let tt = MatrixLike::transpose(&t);
        assert_eq!(tt, a);
    }

    // `Scale<F, &FM>` returns `None` from `as_concrete`, which routes
    // evaluation through the generic `MatrixLike` loops.

    #[test]
    fn test_product_scale_operand_uses_gemm_matrixlike() {
        let a = random_fp::<MERSENNE_31>(4, 3, 0x5001);
        let b = random_fp::<MERSENNE_31>(3, 5, 0x5002);
        let scale_a = M31::new(2) * &a; // Scale<M31, &FM>
        let p = Product(scale_a, &b);
        let result: FieldMatrix<M31> = p.into();
        // Reference: 2·(A·B)
        let ab: FieldMatrix<M31> = (&a * &b).into();
        let mut expected = FieldMatrix::<M31>::zeros(4, 5);
        for r in 0..4 {
            for c in 0..5 {
                expected.set(r, c, M31::new(2) * ab.get(r, c));
            }
        }
        assert_eq!(result, expected);
    }

    #[test]
    fn test_transposed_product_scale_a_generic_path() {
        // a is (k=4)×(m=3), b is (k=4)×(n=5), the output is (m=3)×(n=5).
        let a = random_fp::<MERSENNE_31>(4, 3, 0x6001);
        let b = random_fp::<MERSENNE_31>(4, 5, 0x6002);
        let scale_a = M31::new(3) * &a; // Scale<M31, &FM>, shape (4, 3)
        let tp = TransposedProduct(scale_a, &b);
        let result: FieldMatrix<M31> = tp.into();
        // Reference: (3·A)ᵀ · B = 3 · (Aᵀ · B)
        let at_b: FieldMatrix<M31> = (a.t() * &b).into();
        let mut expected = FieldMatrix::<M31>::zeros(3, 5);
        for r in 0..3 {
            for c in 0..5 {
                expected.set(r, c, M31::new(3) * at_b.get(r, c));
            }
        }
        assert_eq!(result, expected);
    }

    #[test]
    fn test_fused_product_plus_transposed_generic_path() {
        let a = random_fp::<MERSENNE_31>(4, 3, 0x7001);
        let b = random_fp::<MERSENNE_31>(4, 5, 0x7002);
        let c = random_fp::<MERSENNE_31>(3, 5, 0x7003);
        let scale_a = M31::new(2) * &a;
        let tp = TransposedProduct(scale_a, &b);
        let fused = FusedProductPlus(tp, &c);
        let result: FieldMatrix<M31> = fused.into();
        // Reference: (2·Aᵀ)·B + C = 2·(Aᵀ·B) + C
        let at_b: FieldMatrix<M31> = (a.t() * &b).into();
        let mut expected = FieldMatrix::<M31>::zeros(3, 5);
        for r in 0..3 {
            for c_idx in 0..5 {
                expected.set(r, c_idx, M31::new(2) * at_b.get(r, c_idx) + c.get(r, c_idx));
            }
        }
        assert_eq!(result, expected);
    }

    #[test]
    fn test_scaled_transposed_product_generic_path() {
        let a = random_fp::<MERSENNE_31>(4, 3, 0x8001);
        let b = random_fp::<MERSENNE_31>(4, 5, 0x8002);
        let inner_scale = M31::new(2) * &a; // Scale<M31, &FM>
        let alpha = M31::new(5);
        let stp = ScaledTransposedProduct(alpha, inner_scale, &b);
        let result: FieldMatrix<M31> = stp.into();
        // Reference: 5 · ((2·Aᵀ)·B) = 10 · (Aᵀ·B)
        let at_b: FieldMatrix<M31> = (a.t() * &b).into();
        let mut expected = FieldMatrix::<M31>::zeros(3, 5);
        for r in 0..3 {
            for c in 0..5 {
                expected.set(r, c, M31::new(10) * at_b.get(r, c));
            }
        }
        assert_eq!(result, expected);
    }

    #[test]
    fn test_gemm_matrixlike_empty_m_returns_zero_matrix() {
        let a = random_fp::<MERSENNE_31>(0, 3, 0x9001); // 0×3
        let b = random_fp::<MERSENNE_31>(3, 4, 0x9002);
        let scale_a = M31::new(2) * &a; // Scale<M31, &FM(0×3)>
        let p = Product(scale_a, &b);
        let result: FieldMatrix<M31> = p.into();
        assert_eq!(result.shape(), (0, 4));
    }

    #[test]
    fn test_gemm_concrete_empty_m_returns_zero_matrix() {
        let a = random_fp::<MERSENNE_31>(0, 3, 0x9101); // 0×3
        let b = random_fp::<MERSENNE_31>(3, 5, 0x9102);
        let p = Product(&a, &b);
        let result: FieldMatrix<M31> = p.into();
        assert_eq!(result.shape(), (0, 5));
    }

    #[test]
    fn test_gemm_with_beta_k_zero_path() {
        let a = random_fp::<MERSENNE_31>(3, 0, 0x9201); // 3×0
        let b = random_fp::<MERSENNE_31>(0, 4, 0x9202); // 0×4
        let c = random_fp::<MERSENNE_31>(3, 4, 0x9203);
        let beta = M31::new(3);
        // (A·B) + β·C = 0 + β·C = β·C  (A·B is zero because k=0)
        let fused: FieldMatrix<M31> = (&a * &b + beta * &c).into();
        let mut expected = FieldMatrix::<M31>::zeros(3, 4);
        for r in 0..3 {
            for c_idx in 0..4 {
                expected.set(r, c_idx, beta * c.get(r, c_idx));
            }
        }
        assert_eq!(fused, expected);
    }

    #[test]
    fn test_sum_evaluate_into_empty_rows_is_noop() {
        let a = random_fp::<MERSENNE_31>(0, 4, 0x9301);
        let b = random_fp::<MERSENNE_31>(0, 4, 0x9302);
        let s = &a + &b;
        let result: FieldMatrix<M31> = s.into();
        assert_eq!(result.shape(), (0, 4));
    }

    #[test]
    fn test_transposed_matrixlike_rows_cols_get() {
        let a = random_fp::<MERSENNE_31>(4, 3, 0x9401); // a.t() is 3×4
        let _b = random_fp::<MERSENNE_31>(3, 5, 0x9402);
        let t = a.t();
        let rows = <_ as crate::matrix_like::MatrixLike<M31>>::rows(&t);
        let cols = <_ as crate::matrix_like::MatrixLike<M31>>::cols(&t);
        let v = <_ as crate::matrix_like::MatrixLike<M31>>::get(&t, 0, 0);
        assert_eq!(rows, 3);
        assert_eq!(cols, 4);
        assert_eq!(v, a.get(0, 0));
        let _tt: FieldMatrix<M31> = <_ as crate::matrix_like::MatrixLike<M31>>::transpose(&t);
    }

    #[test]
    fn test_fused_linear_matrixlike_rows_cols_get_transpose() {
        let a = random_fp::<MERSENNE_31>(3, 4, 0x9501);
        let b = random_fp::<MERSENNE_31>(3, 4, 0x9502);
        let fl = M31::new(2) * &a + M31::new(3) * &b;
        let rows = <_ as crate::matrix_like::MatrixLike<M31>>::rows(&fl);
        let cols = <_ as crate::matrix_like::MatrixLike<M31>>::cols(&fl);
        assert_eq!(rows, 3);
        assert_eq!(cols, 4);
        let v = <_ as crate::matrix_like::MatrixLike<M31>>::get(&fl, 1, 2);
        assert_eq!(v, M31::new(2) * a.get(1, 2) + M31::new(3) * b.get(1, 2));
        let t: FieldMatrix<M31> = <_ as crate::matrix_like::MatrixLike<M31>>::transpose(&fl);
        assert_eq!(t.shape(), (4, 3));
    }

    #[test]
    fn test_fused_product_plus_product_scale_generic_path() {
        let a = random_fp::<MERSENNE_31>(4, 3, 0x9601);
        let b = random_fp::<MERSENNE_31>(3, 5, 0x9602);
        let c = random_fp::<MERSENNE_31>(4, 5, 0x9603);
        let scale_a = M31::new(2) * &a; // Scale<M31, &FM>, as_concrete = None
        let p = Product(scale_a, &b); // Product<Scale<M31,&FM>, &FM>
        let fused = FusedProductPlus(p, &c);
        let result: FieldMatrix<M31> = fused.into();
        // Reference: 2·(A·B) + C
        let ab: FieldMatrix<M31> = (&a * &b).into();
        let mut expected = FieldMatrix::<M31>::zeros(4, 5);
        for r in 0..4 {
            for cc in 0..5 {
                expected.set(r, cc, M31::new(2) * ab.get(r, cc) + c.get(r, cc));
            }
        }
        assert_eq!(result, expected);
    }

    #[test]
    fn test_fused_product_plus_scaled_product_scale_generic_path() {
        let a = random_fp::<MERSENNE_31>(4, 3, 0x9701);
        let b = random_fp::<MERSENNE_31>(3, 5, 0x9702);
        let c = random_fp::<MERSENNE_31>(4, 5, 0x9703);
        let scale_a = M31::new(2) * &a; // Scale<M31, &FM>, as_concrete = None
        let beta = M31::new(3);
        let p = Product(scale_a, &b); // Product<Scale<M31,&FM>, &FM>
        let fused = FusedProductPlusScaled(p, beta * &c);
        let result: FieldMatrix<M31> = fused.into();
        // Reference: 2·(A·B) + 3·C
        let ab: FieldMatrix<M31> = (&a * &b).into();
        let mut expected = FieldMatrix::<M31>::zeros(4, 5);
        for r in 0..4 {
            for cc in 0..5 {
                expected.set(
                    r,
                    cc,
                    M31::new(2) * ab.get(r, cc) + M31::new(3) * c.get(r, cc),
                );
            }
        }
        assert_eq!(result, expected);
    }

    #[test]
    fn test_transposed_product_generic_empty_output() {
        // k = 0: Aᵀ·B has shape (3, 5) and is zero.
        let a = random_fp::<MERSENNE_31>(0, 3, 0x9801); // 0×3 → a.t() is 3×0 (k=0)
        let b = random_fp::<MERSENNE_31>(0, 5, 0x9802); // 0×5
        let scale_a = M31::new(2) * &a; // Scale<M31, &FM(0×3)>, as_concrete=None
        let tp = TransposedProduct(scale_a, &b);
        let result: FieldMatrix<M31> = tp.into();
        assert_eq!(result.shape(), (3, 5));
        for r in 0..3 {
            for c in 0..5 {
                assert_eq!(result.get(r, c), M31::new(0));
            }
        }
    }

    /// `A · B` with `A: m×k`, `B: k×n`, by definition.
    fn naive_product(a: &FieldMatrix<M31>, b: &FieldMatrix<M31>) -> FieldMatrix<M31> {
        let (m, k) = a.shape();
        let n = b.shape().1;
        let mut out = FieldMatrix::<M31>::zeros(m, n);
        for i in 0..m {
            for j in 0..n {
                let mut acc = M31::new(0);
                for t in 0..k {
                    acc += a.get(i, t) * b.get(t, j);
                }
                out.set(i, j, acc);
            }
        }
        out
    }

    /// Evaluates `expr` into an `out` holding stale non-zero values, so a
    /// kernel that skips its writes is observable.
    fn evaluate_over_stale<E: Evaluate<M31>>(expr: E) -> FieldMatrix<M31> {
        let (m, n) = expr.shape();
        let mut out = FieldMatrix::new(m, n, M31::new(7));
        expr.evaluate_into(&mut out);
        out
    }

    #[test]
    fn test_products_overwrite_out_for_inner_dim_0_and_1() {
        let (m, n) = (3, 4);
        for k in [0usize, 1] {
            let a = random_fp::<MERSENNE_31>(m, k, 0xA001);
            let b = random_fp::<MERSENNE_31>(k, n, 0xA002);
            let at = a.transpose();
            let ab = naive_product(&a, &b);
            let alpha = M31::new(5);
            let mut alpha_ab = ab.clone();
            for i in 0..m {
                for j in 0..n {
                    alpha_ab.set(i, j, alpha * ab.get(i, j));
                }
            }
            let one = M31::new(1);
            assert_eq!(
                evaluate_over_stale(Product(&a, &b)),
                ab,
                "concrete A·B, k={k}"
            );
            assert_eq!(
                evaluate_over_stale(Product(one * &a, &b)),
                ab,
                "generic A·B, k={k}"
            );
            assert_eq!(
                evaluate_over_stale(TransposedProduct(&at, &b)),
                ab,
                "concrete Aᵀ·B, k={k}"
            );
            assert_eq!(
                evaluate_over_stale(TransposedProduct(one * &at, &b)),
                ab,
                "generic Aᵀ·B, k={k}"
            );
            assert_eq!(
                evaluate_over_stale(ScaledTransposedProduct(alpha, &at, &b)),
                alpha_ab,
                "concrete α·Aᵀ·B, k={k}"
            );
            assert_eq!(
                evaluate_over_stale(ScaledTransposedProduct(alpha, one * &at, &b)),
                alpha_ab,
                "generic α·Aᵀ·B, k={k}"
            );
        }
    }

    /// A runtime-context field has no `zero_hint`; `out` supplies the zero.
    #[test]
    fn test_concrete_product_inner_dim_0_runtime_field_writes_zero() {
        let field = crate::gf2m::Gf2mField::new(4, 0b1_0011);
        let a = FieldMatrix::new(2, 0, field.one());
        let b = FieldMatrix::new(0, 3, field.one());
        let mut out = FieldMatrix::new(2, 3, field.one());
        Product(&a, &b).evaluate_into(&mut out);
        assert_eq!(out, FieldMatrix::new(2, 3, field.zero()));
    }

    #[test]
    #[should_panic(expected = "output shape mismatch")]
    fn test_sum_evaluate_into_empty_operands_checks_out_shape() {
        let a = random_fp::<MERSENNE_31>(0, 4, 0xA101);
        let b = random_fp::<MERSENNE_31>(0, 4, 0xA102);
        let mut out = FieldMatrix::<M31>::zeros(2, 2);
        (&a + &b).evaluate_into(&mut out);
    }
}
