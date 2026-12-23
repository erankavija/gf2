//! Matrix inversion, linear-system solving, and determinant over an
//! arbitrary [`FiniteField`], composed from the PLE decomposition and the
//! triangular kernels (`@/citation/DumasPernet2012` §2.3, Table 2).
//!
//! Runtime binary solves resolve the [resource policy](super::resources::ResourcePolicy)
//! across the matrix and all right-hand sides before factorization. A stricter
//! right-hand side uses a temporary `O(n²)` copy of previously held factors.

#[cfg(not(verify_lean))]
use super::FlatPresentation;
#[cfg(any(test, feature = "test-support"))]
use crate::field::matrix::QuietObservations;
use crate::field::matrix::{FieldMatrix, SchurProduct, UnitDiag, UpdateWorkspace};
use crate::field::matrix::{ObservationPolicy, RecordObservations};
use crate::field::ple::EliminationWorkspace;
use crate::field::resources::{mixed_slices, mixed_witness, rebind_all};
#[cfg(test)]
use crate::field::triangular::TRSM_BLOCKED_PANEL_SIZE;
#[cfg(test)]
use crate::field::triangular::{trsm_lower, trsm_lower_blocked, trsm_upper, trsm_upper_blocked};
use crate::field::triangular::{
    trsm_lower_blocked_with_policy, trsm_lower_identity, trsm_lower_with_product,
    trsm_route_resolved, trsm_upper_blocked_with_policy, trsm_upper_with_policy,
    trtri_lower_with_scratch, trtri_upper_with_scratch, trtrm_with_workspace, TrsmRoute,
};
use crate::field::vec::{clone_slice, FieldVec};
use crate::field::FiniteField;
use crate::field::Ple;
use crate::reference::Routes;
use crate::tuning;

/// Conservative default for `dense_inverse.blocked_min_dim()`, consumed
/// by [`crate::tuning::CoreTuning::CONSERVATIVE`].
pub(crate) const BLOCKED_INVERT_THRESHOLD: usize = 16;

/// The selected arm of the [`FieldMatrix::inv`] dispatcher.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InvRoute {
    /// Use the scalar-pivot PLE + `trtri` + `trtrm` driver.
    ScalarPle,
    /// Solve the triangular factors against the identity.
    BlockedPanelized,
}

/// Reports the [`FieldMatrix::inv`] arm for a matrix of dimension `n`.
///
/// The comparison uses the active `dense_inverse.blocked_min_dim()` profile
/// value: matrices with `n` at or above it take the panelized blocked path,
/// below it the scalar-pivot path.
#[must_use]
pub fn inv_route(n: usize) -> InvRoute {
    inv_route_resolved(tuning::active().dense_inverse().blocked_min_dim(), n)
}

fn inv_route_resolved(blocked_min_dim: usize, n: usize) -> InvRoute {
    if n >= blocked_min_dim {
        InvRoute::BlockedPanelized
    } else {
        InvRoute::ScalarPle
    }
}

/// Solves the two triangular systems after full-rank PLE and RHS permutation.
fn solve_ple_factors<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    compact: &FieldMatrix<F>,
    y: &mut FieldMatrix<F>,
    witness: Option<&F>,
    triangular: &tuning::TriangularSelectors,
    mut updates: Option<&mut super::matrix::UpdateWorkspace<'_, F>>,
) {
    // Fresh factors already carry the winning policy. Held factors may
    // need a private copy for this RHS, leaving the next solve unaffected.
    let rebound;
    let compact = if let Some(w) = witness {
        rebind_all(y.as_data_mut_slice(), w);
        if compact.as_data_slice()[0].resource_policy() == w.resource_policy() {
            compact
        } else {
            rebound = compact.rebind_like(w);
            &rebound
        }
    } else {
        compact
    };
    let n = compact.rows();
    let trsm_blocked_min_dim = triangular.trsm_blocked_min_dim();
    let trsm_panel_rows = triangular.trsm_panel_rows();

    let blocked = n > 0
        && y.cols() > 0
        && trsm_route_resolved(trsm_blocked_min_dim, n) == TrsmRoute::Blocked
        && {
            let sample = &compact.as_data_slice()[0];
            // TRSM asks for shape-independent classical support. Its trailing
            // updates have different shapes from the complete solve.
            sample.gemm_capability_for(choice, 0, 0, 0).classical
                && (trsm_blocked_min_dim == 0 || y.cols() >= sample.trsm_blocked_min_rhs())
        };

    // Solve L · Y' = Y in place. L is n×n unit lower-triangular at
    // full rank.
    if blocked {
        trsm_lower_blocked_with_policy::<F, O>(
            choice,
            compact.submat(.., ..),
            y.submat_mut(.., ..),
            trsm_panel_rows,
            updates.as_deref_mut(),
            UnitDiag::Implicit,
        );
    } else {
        trsm_lower_with_product::<F, O>(
            choice,
            compact.submat(.., ..),
            y.submat_mut(.., ..),
            SchurProduct::Fused,
            updates.as_deref_mut(),
            UnitDiag::Implicit,
        );
    }

    // Solve E · X = Y' in place. E is n×n upper-triangular at full
    // rank (pivots on the leading diagonal because rank == n).
    if blocked {
        trsm_upper_blocked_with_policy::<F, O>(
            choice,
            compact.submat(.., ..),
            y.submat_mut(.., ..),
            trsm_panel_rows,
            updates,
        );
    } else {
        trsm_upper_with_policy::<F, O>(
            choice,
            compact.submat(.., ..),
            y.submat_mut(.., ..),
            updates,
        );
    }
}

impl<F: FiniteField> FieldMatrix<F> {
    /// Returns the inverse, or `None` if singular, using one PLE and its
    /// triangular factors in `O(n³)` field operations. On the blocked
    /// [`inv_route`], the unit-lower solve skips the zero prefix of the
    /// identity in groups of columns. Primes admitted as for
    /// [`rref`](Self::rref) can instead keep the factors in f64 panels while
    /// `(p-1) + n(p-1)²` stays below 2⁵³, subject to the
    /// [resident order threshold](crate::tuning::PrimeRouteSelectors::resident_min_order).
    ///
    /// # Panics
    /// Panics if the matrix is not square.
    pub fn inv(&self) -> Option<Self> {
        self.inv_dispatch(Routes::AUTOMATIC)
    }

    pub(crate) fn inv_dispatch(&self, choice: Routes) -> Option<Self> {
        #[cfg(not(verify_lean))]
        if let Some(FlatPresentation(plan)) =
            self.flat_elimination(choice, self.as_data_slice().len())
        {
            return self
                .map_entries(|v| plan.enter(v))
                .inv_native(choice)
                .map(|m| plan.leave_matrix(m));
        }

        self.inv_native(choice)
    }

    fn inv_native(&self, choice: Routes) -> Option<Self> {
        #[cfg(all(feature = "simd", not(verify_lean)))]
        if self.rows() == self.cols() && inv_route(self.rows()) == InvRoute::BlockedPanelized {
            if let Some(factors) = super::prime_panels::factor(self) {
                return factors.inverse();
            }
        }
        EliminationWorkspace::<F>::with(|w, updates| {
            let (held, _) = self.ple_for_solve::<RecordObservations>(
                choice,
                &[],
                SchurProduct::Fused,
                &mut w.block,
                updates,
            );
            held.inv_in(choice, &mut w.block, updates)
        })
    }

    // Keep factorization scratch live until the solves finish, even if it
    // exceeds the thread's retention bound between calls.
    fn ple_for_solve<'a, O: ObservationPolicy>(
        &'a self,
        choice: Routes,
        rhs: &'a [F],
        product: SchurProduct,
        block: &mut Self,
        updates: &mut UpdateWorkspace<'_, F>,
    ) -> (Ple<Self>, Option<&'a F>) {
        if self.is_empty() {
            return (self.clone().ple_with_policy::<O>(choice, product), None);
        }
        let witness = mixed_slices([self.as_data_slice(), rhs]);
        let matrix = witness.map_or_else(|| self.clone(), |w| self.rebind_like(w));
        (
            matrix.ple_in_resolved::<O>(choice, product, block, updates),
            witness,
        )
    }

    /// Solves `A · x = b` using one PLE. Returns `None` if singular.
    /// Primes admitted as for [`rref`](Self::rref) keep the factors in f64
    /// panels through both triangular solves while `(p-1) + n(p-1)²` stays below 2⁵³, subject to the
    /// [resident order threshold](crate::tuning::PrimeRouteSelectors::resident_min_order).
    ///
    /// # Panics
    /// Panics if the matrix is not square or `b.len() != self.rows()`.
    pub fn solve(&self, b: &FieldVec<F>) -> Option<FieldVec<F>> {
        self.solve_dispatch(Routes::AUTOMATIC, b)
    }

    pub(crate) fn solve_dispatch(&self, choice: Routes, b: &FieldVec<F>) -> Option<FieldVec<F>> {
        #[cfg(not(verify_lean))]
        if let Some(FlatPresentation(plan)) =
            self.flat_elimination(choice, b.len().saturating_add(self.cols()))
        {
            return self
                .map_entries(|v| plan.enter(v))
                .solve_with_product(
                    choice,
                    &plan.enter(b.as_slice()).into(),
                    SchurProduct::Fused,
                )
                .map(|v| plan.leave(v.into()).into());
        }

        self.solve_with_product(choice, b, SchurProduct::Fused)
    }

    pub(super) fn solve_with_product(
        &self,
        choice: Routes,
        b: &FieldVec<F>,
        product: SchurProduct,
    ) -> Option<FieldVec<F>> {
        #[cfg(all(feature = "simd", not(verify_lean)))]
        if product == SchurProduct::Fused && self.rows() == self.cols() && b.len() == self.rows() {
            if let Some(factors) = super::prime_panels::factor(self) {
                return factors.solve(b);
            }
        }
        if self.is_empty() {
            let held = self
                .clone()
                .ple_with_policy::<RecordObservations>(choice, product);
            return EliminationWorkspace::<F>::with_local(|_, u| held.solve_in(choice, b, None, u));
        }
        EliminationWorkspace::<F>::with(|w, updates| {
            let (held, witness) = self.ple_for_solve::<RecordObservations>(
                choice,
                b.as_slice(),
                product,
                &mut w.block,
                updates,
            );
            held.solve_in(choice, b, witness, updates)
        })
    }

    /// Solves `A · X = B` using one PLE for all columns. Returns `None`
    /// if singular. Costs `O(n³ + n² · k)` field operations for `k` columns.
    ///
    /// # Panics
    /// Panics if the matrix is not square or the row counts differ.
    pub fn solve_batch(&self, b: &Self) -> Option<Self> {
        self.solve_batch_dispatch(Routes::AUTOMATIC, b)
    }

    pub(crate) fn solve_batch_dispatch(&self, choice: Routes, b: &Self) -> Option<Self> {
        #[cfg(not(verify_lean))]
        if let Some(held) = self.flat_ple(choice) {
            // Flat PLE checks out scratch over a different field.
            return EliminationWorkspace::<F>::with(|_, u| {
                held.solve_batch_with_policy::<RecordObservations>(
                    choice,
                    b,
                    tuning::active().triangular(),
                    u,
                )
            });
        }
        self.solve_batch_native::<RecordObservations>(choice, b)
    }

    fn solve_batch_native<O: ObservationPolicy>(&self, choice: Routes, b: &Self) -> Option<Self> {
        EliminationWorkspace::<F>::with(|w, updates| {
            let (held, witness) = self.ple_for_solve::<O>(
                choice,
                b.as_data_slice(),
                SchurProduct::Fused,
                &mut w.block,
                updates,
            );
            held.solve_batch_resolved::<O>(
                choice,
                b,
                witness,
                tuning::active().triangular(),
                updates,
            )
        })
    }

    /// Computes [`solve_batch`](Self::solve_batch) without matrix route observations.
    #[cfg(any(test, feature = "test-support"))]
    pub fn solve_batch_quiet_for_test(&self, b: &Self) -> Option<Self> {
        self.solve_batch_native::<QuietObservations>(Routes::AUTOMATIC, b)
    }

    /// Computes the determinant using one PLE.
    ///
    /// # Panics
    /// Panics if the matrix is not square or a runtime-context field cannot
    /// supply the unit of an empty product.
    pub fn det(&self) -> F {
        self.clone().ple().det()
    }
}

impl<F: FiniteField> Ple<FieldMatrix<F>> {
    fn full_rank(&self) -> bool {
        let (m, n) = self.matrix.shape();
        assert_eq!(m, n, "coefficient matrix must be square");
        self.rank() == n
    }

    /// Solves `A · x = b` in `O(n²)` field operations, or returns `None`
    /// for a singular matrix.
    ///
    /// # Panics
    /// Panics if the matrix is not square or the right-hand side has a different length.
    pub fn solve(&self, b: &FieldVec<F>) -> Option<FieldVec<F>> {
        EliminationWorkspace::<F>::with_local(|_, u| {
            self.solve_in(Routes::AUTOMATIC, b, self.solve_witness(b.as_slice()), u)
        })
    }

    fn solve_witness<'a>(&'a self, rhs: &'a [F]) -> Option<&'a F> {
        // Factorization resolves the entire compact matrix to one policy.
        if self.rank() != self.matrix.rows() {
            return None;
        }
        mixed_witness(self.matrix.as_data_slice().iter().take(1).chain(rhs))
    }

    fn solve_in(
        &self,
        choice: Routes,
        b: &FieldVec<F>,
        witness: Option<&F>,
        updates: &mut UpdateWorkspace<'_, F>,
    ) -> Option<FieldVec<F>> {
        let n = self.matrix.rows();
        assert_eq!(b.len(), n, "right-hand side length must match matrix order");
        if !self.full_rank() {
            return None;
        }
        if n == 0 {
            return Some(FieldVec::new());
        }
        let mut y = FieldMatrix::from_raw_parts(
            n,
            1,
            self.rows
                .indices()
                .iter()
                .map(|&src| b[src].clone())
                .collect(),
        );
        solve_ple_factors::<F, RecordObservations>(
            choice,
            &self.matrix,
            &mut y,
            witness,
            tuning::active().triangular(),
            Some(updates),
        );
        Some(y.into_row_major())
    }

    /// Solves `A · X = B` in `O(n² · k)` field operations for `k`
    /// columns, or returns `None` for a singular matrix.
    ///
    /// # Panics
    /// Panics if the matrix is not square or the row counts differ.
    pub fn solve_batch(&self, b: &FieldMatrix<F>) -> Option<FieldMatrix<F>> {
        EliminationWorkspace::<F>::with_local(|_, u| {
            self.solve_batch_with_policy::<RecordObservations>(
                Routes::AUTOMATIC,
                b,
                tuning::active().triangular(),
                u,
            )
        })
    }

    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn solve_batch_with_selectors_for_test(
        &self,
        b: &FieldMatrix<F>,
        selectors: &tuning::TriangularSelectors,
        record: bool,
    ) -> Option<FieldMatrix<F>> {
        EliminationWorkspace::<F>::with_local(|_, u| {
            if record {
                self.solve_batch_with_policy::<RecordObservations>(
                    Routes::AUTOMATIC,
                    b,
                    selectors,
                    u,
                )
            } else {
                self.solve_batch_with_policy::<QuietObservations>(
                    Routes::AUTOMATIC,
                    b,
                    selectors,
                    u,
                )
            }
        })
    }

    fn solve_batch_with_policy<O: ObservationPolicy>(
        &self,
        choice: Routes,
        b: &FieldMatrix<F>,
        selectors: &tuning::TriangularSelectors,
        updates: &mut UpdateWorkspace<'_, F>,
    ) -> Option<FieldMatrix<F>> {
        self.solve_batch_resolved::<O>(
            choice,
            b,
            self.solve_witness(b.as_data_slice()),
            selectors,
            updates,
        )
    }

    fn solve_batch_resolved<O: ObservationPolicy>(
        &self,
        choice: Routes,
        b: &FieldMatrix<F>,
        witness: Option<&F>,
        selectors: &tuning::TriangularSelectors,
        updates: &mut UpdateWorkspace<'_, F>,
    ) -> Option<FieldMatrix<F>> {
        let (n, k) = b.shape();
        assert_eq!(
            n,
            self.matrix.rows(),
            "right-hand side rows must match matrix order"
        );
        if !self.full_rank() {
            return None;
        }
        if n == 0 || k == 0 {
            return Some(b.clone());
        }
        let mut y = FieldMatrix::new(n, k, b.get(0, 0).zero_like());
        for (r, &src) in self.rows.indices().iter().enumerate() {
            y.row_mut(r).clone_from_slice(b.row(src));
        }
        solve_ple_factors::<F, O>(
            choice,
            &self.matrix,
            &mut y,
            witness,
            selectors,
            Some(updates),
        );
        Some(y)
    }

    /// Returns the inverse from the held factors in `O(n³)` operations,
    /// or `None` for a singular matrix.
    ///
    /// # Panics
    /// Panics if the matrix is not square.
    pub fn inv(&self) -> Option<FieldMatrix<F>> {
        EliminationWorkspace::<F>::with_local(|w, u| {
            self.inv_in(Routes::AUTOMATIC, &mut w.block, u)
        })
    }

    fn inv_in(
        &self,
        choice: Routes,
        block: &mut FieldMatrix<F>,
        updates: &mut UpdateWorkspace<'_, F>,
    ) -> Option<FieldMatrix<F>> {
        if !self.full_rank() {
            return None;
        }
        let n = self.matrix.rows();
        if n == 0 {
            return Some(self.matrix.clone());
        }
        let zero = self.matrix.get(0, 0).zero_like();
        let one = zero.one_like();
        let mut out = FieldMatrix::new(n, n, zero);
        match inv_route(n) {
            InvRoute::BlockedPanelized => {
                for i in 0..n {
                    out.set(i, i, one.clone());
                }
                trsm_lower_identity(
                    choice,
                    self.matrix.submat(.., ..),
                    out.submat_mut(.., ..),
                    updates,
                );
                trsm_upper_with_policy::<F, RecordObservations>(
                    choice,
                    self.matrix.submat(.., ..),
                    out.submat_mut(.., ..),
                    Some(updates),
                );
                // P A = L E, so A⁻¹ = E⁻¹ L⁻¹ P.
                let perm = self.rows.indices();
                if perm.iter().copied().ne(0..n) {
                    let mut scratch = clone_slice(out.row(0), 0);
                    for row in out.as_data_mut_slice().chunks_exact_mut(n) {
                        scratch.clone_from_slice(row);
                        for (&col, value) in perm.iter().zip(&scratch) {
                            row[col].clone_from(value);
                        }
                    }
                }
            }
            InvRoute::ScalarPle => {
                let (_, mut l, mut e) = self.clone().into_factors();
                trtri_lower_with_scratch(choice, l.submat_mut(.., ..), block, Some(updates));
                trtri_upper_with_scratch(choice, e.submat_mut(.., ..), block, Some(updates));
                trtrm_with_workspace(
                    choice,
                    l.submat_mut(.., ..),
                    e.submat(.., ..),
                    Some(updates),
                );
                for i in 0..n {
                    for (&j, value) in self.rows.indices().iter().zip(l.row(i)) {
                        out.row_mut(i)[j] = value.clone();
                    }
                }
            }
        }
        Some(out)
    }

    /// Returns the signed product of the upper pivots at full rank and zero
    /// at lower rank. The determinant of the empty square matrix is one.
    ///
    /// # Panics
    /// Panics if the matrix is not square or an empty product has no field witness.
    pub fn det(&self) -> F {
        let full = self.full_rank();
        let n = self.matrix.rows();
        if n == 0 {
            return F::zero_hint()
                .expect(
                    "cannot synthesise det = 1 for an empty matrix over a runtime-context field",
                )
                .one_like();
        }
        let zero = self.matrix.get(0, 0).zero_like();
        if !full {
            return zero;
        }
        let mut det = zero.one_like();
        for r in 0..n {
            det = det * self.matrix.get(r, r);
        }
        if permutation_sign_is_negative(self.rows.indices()) {
            -det
        } else {
            det
        }
    }
}

/// A cycle of length k contributes k − 1 transpositions.
fn permutation_sign_is_negative(perm: &[usize]) -> bool {
    let mut visited = vec![false; perm.len()];
    let mut odd = false;
    for start in 0..perm.len() {
        if visited[start] {
            continue;
        }
        let mut next = perm[start];
        visited[start] = true;
        while next != start {
            visited[next] = true;
            odd = !odd;
            next = perm[next];
        }
    }
    odd
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::matrix::{fieldmatrix_new_count, gemm, reset_fieldmatrix_new_count};
    use crate::field::test_random_matrix::{
        random_fp, random_fp_invertible, random_fp_rank_deficient, random_gf2m_wide_1,
        random_gf2m_wide_1_invertible,
    };
    use crate::gf2m::{Gf2mWide, Gf2mWideConfig, Poly11b};
    use crate::gfp::Fp;
    use proptest::prelude::*;
    use serial_test::serial;

    const MERSENNE_31: u64 = 2_147_483_647;

    type Gf2m8 = Gf2mWide<1, Poly11b>;

    /// GF(2^16) with the Conway polynomial (`@/citation/Lubeck2024`).
    struct InvGf2m16Cfg;
    impl Gf2mWideConfig<1> for InvGf2m16Cfg {
        const M: usize = 16;
        const MODULUS: [u64; 1] = [0x002D];
        const NAME: &'static str = "InvGf2m16Cfg";
    }
    type Gf2m16 = Gf2mWide<1, InvGf2m16Cfg>;

    fn random_gf2m8(rows: usize, cols: usize, seed: u64) -> FieldMatrix<Gf2m8> {
        random_gf2m_wide_1::<Poly11b>(rows, cols, seed)
    }
    fn random_gf2m8_invertible(n: usize, seed: u64) -> FieldMatrix<Gf2m8> {
        random_gf2m_wide_1_invertible::<Poly11b>(n, seed)
    }
    fn random_gf2m16_invertible(n: usize, seed: u64) -> FieldMatrix<Gf2m16> {
        random_gf2m_wide_1_invertible::<InvGf2m16Cfg>(n, seed)
    }

    fn check_inv_round_trip<F: FiniteField>(a: &FieldMatrix<F>) {
        let n = a.rows();
        let inverse = a.inv().expect("input must be invertible");
        let prod = gemm(a, &inverse);
        let zero = a.get(0, 0).zero_like();
        let one = zero.one_like();
        for i in 0..n {
            for j in 0..n {
                let expected = if i == j { one.clone() } else { zero.clone() };
                assert_eq!(prod.get(i, j), expected, "A·A⁻¹[{}, {}] != I", i, j);
            }
        }
        let prod2 = gemm(&inverse, a);
        for i in 0..n {
            for j in 0..n {
                let expected = if i == j { one.clone() } else { zero.clone() };
                assert_eq!(prod2.get(i, j), expected, "A⁻¹·A[{}, {}] != I", i, j);
            }
        }
    }

    #[test]
    fn test_inv_random_fp7() {
        for seed in 0..5u64 {
            let a = random_fp_invertible::<7>(4, seed);
            check_inv_round_trip(&a);
        }
    }

    #[test]
    fn test_inv_random_fp65521() {
        for seed in 0..5u64 {
            let a = random_fp_invertible::<65521>(5, seed);
            check_inv_round_trip(&a);
        }
    }

    #[test]
    fn test_inv_random_mersenne31() {
        for seed in 0..5u64 {
            let a = random_fp_invertible::<MERSENNE_31>(6, seed);
            check_inv_round_trip(&a);
        }
    }

    #[test]
    fn test_inv_random_gf2m8() {
        for seed in 0..5u64 {
            let a = random_gf2m8_invertible(5, seed);
            check_inv_round_trip(&a);
        }
    }

    #[test]
    fn test_inv_random_gf2m16() {
        for seed in 0..3u64 {
            let a = random_gf2m16_invertible(4, seed);
            check_inv_round_trip(&a);
        }
    }

    #[test]
    fn test_inv_singular_zero_matrix() {
        let a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(4, 4);
        assert!(a.inv().is_none());
    }

    #[test]
    fn test_inv_singular_duplicated_row() {
        let mut a = random_fp::<MERSENNE_31>(4, 4, 0xDEAD);
        for j in 0..4 {
            let v = a.get(0, j);
            a.set(2, j, v);
        }
        assert!(a.rank() < 4);
        assert!(a.inv().is_none());
    }

    #[test]
    fn test_inv_singular_zero_column() {
        let mut a = random_fp::<MERSENNE_31>(4, 4, 0xBEEF);
        for i in 0..4 {
            a.set(i, 2, Fp::<MERSENNE_31>::new(0));
        }
        assert!(a.rank() < 4);
        assert!(a.inv().is_none());
    }

    #[test]
    fn test_inv_singular_outer_product() {
        let f1 = random_fp::<MERSENNE_31>(4, 1, 0x11);
        let f2 = random_fp::<MERSENNE_31>(1, 4, 0x22);
        let a = gemm(&f1, &f2);
        if a.rank() < 4 {
            assert!(a.inv().is_none());
        }
    }

    fn check_solve<F: FiniteField>(a: &FieldMatrix<F>, b: &FieldVec<F>) {
        let x = a.solve(b).expect("invertible");
        let bb = a.matvec(&x);
        assert_eq!(bb, *b, "A · x != b");
    }

    #[test]
    fn test_winograd_solve_preserves_pivot_permutation_and_rank() {
        let n = 17;
        let mut a = random_fp::<MERSENNE_31>(n, n, 0x5343);
        // A reversed unit upper triangle requires pivot swaps and has full rank.
        for i in 0..n {
            for j in 0..n - 1 - i {
                a.set(i, j, Fp::new(0));
            }
            a.set(i, n - 1 - i, Fp::new(1));
        }
        let expected: FieldVec<_> = (1..=n).map(|i| Fp::new(i as u64)).collect();
        let rhs = a.matvec(&expected);
        let product = SchurProduct::Winograd(crate::field::winograd::WinogradAdmission::MinDim(4));
        assert_eq!(
            a.solve_with_product(Routes::AUTOMATIC, &rhs, product),
            Some(expected.clone())
        );
        assert_eq!(a.solve(&rhs), Some(expected));
        for i in 0..n {
            a.set(i, 0, Fp::new(0));
        }
        assert!(a
            .solve_with_product(Routes::AUTOMATIC, &rhs, product)
            .is_none());
    }

    #[test]
    fn test_solve_random_fp7() {
        for seed in 0..5u64 {
            let a = random_fp_invertible::<7>(4, seed);
            let b: FieldVec<Fp<7>> = (0..4)
                .map(|i| Fp::<7>::new((seed + i as u64) % 7))
                .collect();
            check_solve(&a, &b);
        }
    }

    #[test]
    fn test_solve_random_mersenne31() {
        for (seed, n) in [6, 64, 65].into_iter().enumerate() {
            let seed = seed as u64;
            let a = random_fp_invertible::<MERSENNE_31>(n, seed);
            let b: FieldVec<Fp<MERSENNE_31>> = (0..n)
                .map(|i| Fp::<MERSENNE_31>::new((seed + i as u64) * 3 + 1))
                .collect();
            check_solve(&a, &b);
        }
    }

    #[test]
    fn test_solve_random_gf2m8() {
        for seed in 0..3u64 {
            let a = random_gf2m8_invertible(5, seed);
            let b: FieldVec<Gf2m8> = (0..5)
                .map(|i| Gf2m8::new([(seed + i as u64) & 0xFF]))
                .collect();
            check_solve(&a, &b);
        }
    }

    #[test]
    fn test_solve_singular_returns_none() {
        let a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(4, 4);
        let b: FieldVec<Fp<MERSENNE_31>> =
            (0..4).map(|i| Fp::<MERSENNE_31>::new(i as u64)).collect();
        assert!(a.solve(&b).is_none());
    }

    /// Rank-2 4×4 matrix: rows 0 and 2 hold `[1, 2, 3, 4]`, rows 1 and 3
    /// hold `[5, 6, 7, 8]`.
    fn rank_deficient_nonzero_4x4_fp_m31() -> FieldMatrix<Fp<MERSENNE_31>> {
        let mut a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(4, 4);
        for j in 0..4usize {
            a.set(0, j, Fp::<MERSENNE_31>::new(j as u64 + 1));
            a.set(2, j, Fp::<MERSENNE_31>::new(j as u64 + 1));
            a.set(1, j, Fp::<MERSENNE_31>::new(j as u64 + 5));
            a.set(3, j, Fp::<MERSENNE_31>::new(j as u64 + 5));
        }
        debug_assert_eq!(a.rank(), 2, "rank_deficient_nonzero_4x4_fp_m31 invariant");
        a
    }

    #[test]
    fn test_solve_rank_deficient_nonzero_returns_none() {
        let a = rank_deficient_nonzero_4x4_fp_m31();
        assert_eq!(a.rank(), 2, "setup: expected rank-2 matrix");
        let b: FieldVec<Fp<MERSENNE_31>> = (0..4)
            .map(|i| Fp::<MERSENNE_31>::new(i as u64 + 1))
            .collect();
        assert!(a.solve(&b).is_none());
    }

    #[test]
    fn test_solve_batch_rank_deficient_nonzero_returns_none() {
        let a = rank_deficient_nonzero_4x4_fp_m31();
        assert_eq!(a.rank(), 2, "setup: expected rank-2 matrix");
        let b = random_fp::<MERSENNE_31>(4, 3, 0xABCDEF);
        assert!(a.solve_batch(&b).is_none());
    }

    /// Determinant by cofactor expansion along row 0, `O(n!)`.
    fn det_oracle<F: FiniteField>(a: &FieldMatrix<F>) -> F {
        let n = a.rows();
        assert_eq!(n, a.cols());
        if n == 0 {
            // Convention: empty product = 1.
            return F::zero_hint().unwrap().one_like();
        }
        if n == 1 {
            return a.get(0, 0);
        }
        let zero = a.get(0, 0).zero_like();
        let mut acc = zero.clone();
        for j in 0..n {
            let aij = a.get(0, j);
            if aij == zero {
                continue;
            }
            let mut minor = FieldMatrix::new(n - 1, n - 1, zero.clone());
            for r in 1..n {
                let mut cc = 0;
                for c in 0..n {
                    if c == j {
                        continue;
                    }
                    minor.set(r - 1, cc, a.get(r, c));
                    cc += 1;
                }
            }
            let m_det = det_oracle(&minor);
            let term = aij * m_det;
            if j % 2 == 0 {
                acc += term;
            } else {
                acc = acc - term;
            }
        }
        acc
    }

    #[test]
    fn test_det_random_fp7_n3() {
        for seed in 0..6u64 {
            let a = random_fp::<7>(3, 3, seed);
            let d = a.det();
            let oracle = det_oracle(&a);
            assert_eq!(d, oracle, "det mismatch on seed {}", seed);
        }
    }

    #[test]
    fn test_det_random_fp65521_n4() {
        for seed in 0..4u64 {
            let a = random_fp::<65521>(4, 4, seed);
            let d = a.det();
            let oracle = det_oracle(&a);
            assert_eq!(d, oracle);
        }
    }

    #[test]
    fn test_det_random_gf2m8_n3() {
        for seed in 0..3u64 {
            let a = random_gf2m8(3, 3, seed);
            let d = a.det();
            let oracle = det_oracle(&a);
            assert_eq!(d, oracle);
        }
    }

    #[test]
    fn test_det_zero_iff_singular() {
        let a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(4, 4);
        assert_eq!(a.det(), Fp::<MERSENNE_31>::new(0));
        let b = random_fp_invertible::<MERSENNE_31>(5, 0xC0FFEE);
        assert_ne!(b.det(), Fp::<MERSENNE_31>::new(0));
    }

    #[test]
    fn test_det_zero_for_rank_deficient_nonzero() {
        let a = rank_deficient_nonzero_4x4_fp_m31();
        assert_eq!(a.rank(), 2, "setup: expected rank-2 matrix");
        assert_eq!(a.det(), Fp::<MERSENNE_31>::new(0));
    }

    #[test]
    fn test_inv_rank_deficient_nonzero_returns_none() {
        let a = rank_deficient_nonzero_4x4_fp_m31();
        assert_eq!(a.rank(), 2, "setup: expected rank-2 matrix");
        assert!(a.inv().is_none());
    }

    #[test]
    fn test_det_identity() {
        let a = FieldMatrix::<Fp<7>>::identity(5);
        assert_eq!(a.det(), Fp::<7>::new(1));
    }

    #[test]
    fn test_det_diagonal() {
        let mut a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(4, 4);
        a.set(0, 0, Fp::<MERSENNE_31>::new(2));
        a.set(1, 1, Fp::<MERSENNE_31>::new(3));
        a.set(2, 2, Fp::<MERSENNE_31>::new(5));
        a.set(3, 3, Fp::<MERSENNE_31>::new(7));
        // Product 2·3·5·7 = 210.
        assert_eq!(a.det(), Fp::<MERSENNE_31>::new(210));
    }

    #[test]
    fn test_det_permutation_matrix_signed() {
        // 3-cycle permutation matrix:
        //   row 0 ← col 2, row 1 ← col 0, row 2 ← col 1
        // [[0, 0, 1], [1, 0, 0], [0, 1, 0]]
        // 3-cycle = product of 2 transpositions ⇒ even ⇒ sign = +1.
        // All pivots are 1 ⇒ det = 1.
        let mut a = FieldMatrix::<Fp<7>>::zeros(3, 3);
        a.set(0, 2, Fp::<7>::new(1));
        a.set(1, 0, Fp::<7>::new(1));
        a.set(2, 1, Fp::<7>::new(1));
        let d = a.det();
        let oracle = det_oracle(&a);
        assert_eq!(d, oracle);
        assert_eq!(d, Fp::<7>::new(1));
    }

    #[test]
    fn test_det_single_swap_negative_sign() {
        // [[0, 1], [1, 0]]: one swap ⇒ sign = −1, pivots = 1 each ⇒
        // det = −1 ≡ 6 (mod 7).
        let mut a = FieldMatrix::<Fp<7>>::zeros(2, 2);
        a.set(0, 1, Fp::<7>::new(1));
        a.set(1, 0, Fp::<7>::new(1));
        assert_eq!(a.det(), Fp::<7>::new(6));
    }

    #[test]
    fn test_solve_batch_matches_per_column() {
        let n = 5;
        let k = 3;
        let a = random_fp_invertible::<MERSENNE_31>(n, 0xABCDE);
        let b = random_fp::<MERSENNE_31>(n, k, 0x12345);
        let x_batch = a.solve_batch(&b).expect("invertible");
        for col in 0..k {
            let mut bv = FieldVec::zeros_from(n, &Fp::<MERSENNE_31>::new(0));
            for i in 0..n {
                bv.set(i, b.get(i, col));
            }
            let x_col = a.solve(&bv).expect("invertible");
            for i in 0..n {
                assert_eq!(x_batch.get(i, col), *x_col.get(i), "col {}", col);
            }
        }
    }

    #[test]
    fn test_solve_batch_singular_returns_none() {
        let a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(3, 3);
        let b = FieldMatrix::<Fp<MERSENNE_31>>::zeros(3, 2);
        assert!(a.solve_batch(&b).is_none());
    }

    #[test]
    fn test_solve_batch_with_identity_yields_inverse() {
        let a = random_fp_invertible::<MERSENNE_31>(4, 0x9999);
        let id = FieldMatrix::<Fp<MERSENNE_31>>::identity(4);
        let x = a.solve_batch(&id).expect("invertible");
        let a_inv = a.inv().expect("invertible");
        assert_eq!(x, a_inv);
    }

    #[test]
    fn test_inv_n_eq_0() {
        let a = FieldMatrix::<Fp<7>>::zeros(0, 0);
        let inv = a.inv().expect("0×0 is invertible");
        assert_eq!(inv.shape(), (0, 0));
    }

    #[test]
    fn test_inv_n_eq_1_invertible() {
        let mut a = FieldMatrix::<Fp<7>>::zeros(1, 1);
        a.set(0, 0, Fp::<7>::new(3));
        let inv = a.inv().expect("3 ≠ 0");
        // 3 · 5 = 15 ≡ 1 (mod 7).
        assert_eq!(inv.get(0, 0), Fp::<7>::new(5));
    }

    #[test]
    fn test_inv_n_eq_1_singular() {
        let a = FieldMatrix::<Fp<7>>::zeros(1, 1);
        assert!(a.inv().is_none());
    }

    #[test]
    fn test_inv_identity() {
        let a = FieldMatrix::<Fp<7>>::identity(5);
        assert_eq!(a.inv().unwrap(), a);
    }

    #[test]
    fn test_inv_diagonal() {
        let mut a = FieldMatrix::<Fp<7>>::zeros(3, 3);
        a.set(0, 0, Fp::<7>::new(2));
        a.set(1, 1, Fp::<7>::new(3));
        a.set(2, 2, Fp::<7>::new(5));
        let inv = a.inv().expect("non-zero diag");
        let prod = gemm(&a, &inv);
        assert_eq!(prod, FieldMatrix::<Fp<7>>::identity(3));
    }

    #[test]
    fn test_inv_permutation_matrix() {
        let mut a = FieldMatrix::<Fp<7>>::zeros(3, 3);
        a.set(0, 1, Fp::<7>::new(1));
        a.set(1, 2, Fp::<7>::new(1));
        a.set(2, 0, Fp::<7>::new(1));
        let inv = a.inv().expect("permutation matrices are invertible");
        let prod = gemm(&a, &inv);
        assert_eq!(prod, FieldMatrix::<Fp<7>>::identity(3));
    }

    #[test]
    fn test_inv_near_singular_single_zero_pivot() {
        // The zero leading entry forces a row swap.
        let mut a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(3, 3);
        a.set(0, 0, Fp::<MERSENNE_31>::new(0));
        a.set(0, 1, Fp::<MERSENNE_31>::new(1));
        a.set(0, 2, Fp::<MERSENNE_31>::new(2));
        a.set(1, 0, Fp::<MERSENNE_31>::new(3));
        a.set(1, 1, Fp::<MERSENNE_31>::new(4));
        a.set(1, 2, Fp::<MERSENNE_31>::new(5));
        a.set(2, 0, Fp::<MERSENNE_31>::new(6));
        a.set(2, 1, Fp::<MERSENNE_31>::new(0));
        a.set(2, 2, Fp::<MERSENNE_31>::new(1));
        if a.rank() == 3 {
            check_inv_round_trip(&a);
        }
    }

    #[test]
    fn test_solve_n_eq_0() {
        let a = FieldMatrix::<Fp<7>>::zeros(0, 0);
        let b = FieldVec::<Fp<7>>::new();
        let x = a.solve(&b).unwrap();
        assert_eq!(x.len(), 0);
    }

    #[test]
    fn test_solve_n_eq_1() {
        let mut a = FieldMatrix::<Fp<7>>::zeros(1, 1);
        a.set(0, 0, Fp::<7>::new(3));
        let b = FieldVec::from(vec![Fp::<7>::new(2)]);
        // 3·x = 2 mod 7 ⇒ x = 2·3⁻¹ = 2·5 = 10 ≡ 3 (mod 7).
        let x = a.solve(&b).unwrap();
        assert_eq!(*x.get(0), Fp::<7>::new(3));
    }

    #[test]
    fn test_det_n_eq_0() {
        let a = FieldMatrix::<Fp<7>>::zeros(0, 0);
        // Empty product = 1.
        assert_eq!(a.det(), Fp::<7>::new(1));
    }

    #[test]
    fn test_det_n_eq_1() {
        let mut a = FieldMatrix::<Fp<7>>::zeros(1, 1);
        a.set(0, 0, Fp::<7>::new(4));
        assert_eq!(a.det(), Fp::<7>::new(4));
    }

    // Reference driver (`@/citation/DumasPernet2012` §2.3, Table 2): PLE,
    // two `trtri`, one dense `gemm`, column permutation.
    fn inv_reference_dumas_pernet<F: FiniteField>(a: &FieldMatrix<F>) -> Option<FieldMatrix<F>> {
        use crate::field::matrix::gemm_into_view;
        use crate::field::triangular::{trtri_lower, trtri_upper};
        let (m, n) = a.shape();
        assert_eq!(m, n);
        if n == 0 {
            return Some(a.clone());
        }
        let held = a.clone().ple();
        let rank = held.rank();
        let (perm, mut l, mut e) = held.into_factors();
        if rank < n {
            return None;
        }
        trtri_lower(l.submat_mut(.., ..));
        trtri_upper(e.submat_mut(.., ..));
        let zero = a.get(0, 0).zero_like();
        let mut temp = FieldMatrix::new(n, n, zero.clone());
        gemm_into_view(Routes::AUTOMATIC, &e, &l, temp.submat_mut(.., ..));
        let mut out = FieldMatrix::new(n, n, zero);
        let perm_idx = perm.indices();
        for i in 0..n {
            for (j, &src_col) in perm_idx.iter().enumerate() {
                out.set(i, j, temp.get(i, src_col));
            }
        }
        Some(out)
    }

    fn assert_inv_matches_reference<F: FiniteField>(a: &FieldMatrix<F>) {
        let new_inv = a.inv().expect("input must be invertible");
        let ref_inv = inv_reference_dumas_pernet(a).expect("input must be invertible");
        assert_eq!(
            new_inv, ref_inv,
            "in-place inv() differs from Dumas–Pernet reference"
        );
    }

    #[test]
    fn test_inv_matches_reference_fp7() {
        for n in [2usize, 4, 8, 16, 32] {
            for seed in 0..3u64 {
                let a = random_fp_invertible::<7>(n, seed * 13 + n as u64);
                assert_inv_matches_reference(&a);
            }
        }
    }

    #[test]
    fn test_inv_matches_reference_fp251() {
        for n in [2usize, 4, 8, 16, 32] {
            for seed in 0..3u64 {
                let a = random_fp_invertible::<251>(n, seed * 17 + n as u64);
                assert_inv_matches_reference(&a);
            }
        }
    }

    #[test]
    fn test_inv_matches_reference_fp65521() {
        for n in [2usize, 4, 8, 16, 32] {
            for seed in 0..3u64 {
                let a = random_fp_invertible::<65521>(n, seed * 19 + n as u64);
                assert_inv_matches_reference(&a);
            }
        }
    }

    #[test]
    fn test_inv_matches_reference_mersenne31() {
        for n in [2usize, 4, 8, 16, 32, 63, 64, 65] {
            for seed in 0..3u64 {
                let a = random_fp_invertible::<MERSENNE_31>(n, seed * 23 + n as u64);
                assert_inv_matches_reference(&a);
            }
        }
    }

    #[test]
    fn test_inv_matches_reference_gf2m8() {
        for n in [2usize, 4, 8, 16, 32] {
            for seed in 0..3u64 {
                let a = random_gf2m8_invertible(n, seed * 29 + n as u64);
                assert_inv_matches_reference(&a);
            }
        }
    }

    #[test]
    fn test_inv_matches_reference_gf2m16() {
        for n in [2usize, 4, 8, 16, 32] {
            for seed in 0..3u64 {
                let a = random_gf2m16_invertible(n, seed * 31 + n as u64);
                assert_inv_matches_reference(&a);
            }
        }
    }

    #[test]
    #[serial]
    fn test_inv_allocation_budget_n4_fp_m31() {
        let a = random_fp_invertible::<MERSENNE_31>(4, 0xC0DE);
        crate::field::panel_gemm::release_thread_scratch();
        reset_fieldmatrix_new_count();
        let _ = a.inv();
        let allocs = fieldmatrix_new_count();
        assert_eq!(
            allocs, EXPECTED_INV_N4,
            "inv(4×4) allocs should be exactly {EXPECTED_INV_N4}; got {allocs}"
        );
    }

    #[test]
    #[serial]
    fn test_inv_allocation_budget_n64_fp_m31() {
        let a = random_fp_invertible::<MERSENNE_31>(64, 0xC0DF);
        crate::field::panel_gemm::release_thread_scratch();
        reset_fieldmatrix_new_count();
        let _ = a.inv();
        let allocs = fieldmatrix_new_count();
        assert_eq!(
            allocs, EXPECTED_INV_N64,
            "inv(64×64) allocs should be exactly {EXPECTED_INV_N64}; got {allocs}"
        );
    }

    #[test]
    #[serial]
    #[ignore = "slow: inv(1024×1024) over Fp<MERSENNE_31>"]
    fn test_inv_allocation_budget_n1024_fp_m31() {
        let a = random_fp_invertible::<MERSENNE_31>(1024, 0xC0E0);
        crate::field::panel_gemm::release_thread_scratch();
        reset_fieldmatrix_new_count();
        let _ = a.inv();
        let allocs = fieldmatrix_new_count();
        assert!(
            allocs <= MAX_INV_N1024,
            "cold matrix allocations {allocs} exceed {MAX_INV_N1024}"
        );
    }

    #[test]
    #[serial]
    fn test_solve_allocation_budget_n64_fp_m31() {
        let a = random_fp_invertible::<MERSENNE_31>(64, 0xC0E1);
        let b: FieldVec<Fp<MERSENNE_31>> = (0..64u64).map(Fp::<MERSENNE_31>::new).collect();
        crate::field::panel_gemm::release_thread_scratch();
        reset_fieldmatrix_new_count();
        let _ = a.solve(&b);
        let allocs = fieldmatrix_new_count();
        assert_eq!(
            allocs, EXPECTED_SOLVE_N64,
            "solve(64×64) allocs should be exactly {EXPECTED_SOLVE_N64}; got {allocs}"
        );
    }

    #[test]
    #[serial]
    fn test_det_allocation_budget_n64_fp_m31() {
        let a = random_fp_invertible::<MERSENNE_31>(64, 0xC0E2);
        crate::field::panel_gemm::release_thread_scratch();
        reset_fieldmatrix_new_count();
        let _ = a.det();
        let allocs = fieldmatrix_new_count();
        assert_eq!(
            allocs, EXPECTED_DET_N64,
            "det(64×64) allocs should be exactly {EXPECTED_DET_N64}; got {allocs}"
        );
    }

    // Cold matrix construction and growth counts at the default selectors.
    const EXPECTED_INV_N4: u64 = 8;
    const EXPECTED_INV_N64: u64 = 17;
    const MAX_INV_N1024: u64 = 5246;
    const EXPECTED_SOLVE_N64: u64 = 15;
    const EXPECTED_DET_N64: u64 = 15;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        #[test]
        fn proptest_inv_round_trip_fp_m31(
            n in 1usize..=6,
            seed in any::<u64>(),
        ) {
            let a = random_fp_invertible::<MERSENNE_31>(n, seed);
            let inv = a.inv().expect("full-rank");
            let prod = gemm(&a, &inv);
            let id = FieldMatrix::<Fp<MERSENNE_31>>::identity(n);
            prop_assert_eq!(prod, id);
        }

        #[test]
        fn proptest_inv_round_trip_gf2m8(
            n in 1usize..=6,
            seed in any::<u64>(),
        ) {
            let a = random_gf2m8_invertible(n, seed);
            let inv = a.inv().expect("full-rank");
            let prod = gemm(&a, &inv);
            let prod2 = gemm(&inv, &a);
            let zero = Gf2m8::new([0]);
            let one = Gf2m8::new([1]);
            for i in 0..n {
                for j in 0..n {
                    let expected = if i == j { one } else { zero };
                    prop_assert_eq!(prod.get(i, j), expected);
                    prop_assert_eq!(prod2.get(i, j), expected);
                }
            }
        }

        #[test]
        fn proptest_solve_round_trip_fp_m31(
            n in 1usize..=6,
            seed_a in any::<u64>(),
            seed_b in any::<u64>(),
        ) {
            let a = random_fp_invertible::<MERSENNE_31>(n, seed_a);
            let b = crate::field::test_random_matrix::random_fp_vec::<MERSENNE_31>(n, seed_b);
            let x = a.solve(&b).expect("full-rank");
            let bb = a.matvec(&x);
            prop_assert_eq!(bb, b);
        }

        /// Holds for singular factors too: both sides are then zero.
        #[test]
        fn proptest_det_multiplicative_fp_m31(
            n in 1usize..=5,
            seed_a in any::<u64>(),
            seed_b in any::<u64>(),
        ) {
            let a = random_fp::<MERSENNE_31>(n, n, seed_a);
            let b = random_fp::<MERSENNE_31>(n, n, seed_b);
            let ab = gemm(&a, &b);
            let lhs = ab.det();
            let rhs = a.det() * b.det();
            prop_assert_eq!(lhs, rhs);
        }

        #[test]
        fn proptest_det_zero_iff_singular_fp_m31(
            n in 1usize..=5,
            seed in any::<u64>(),
        ) {
            let a = random_fp::<MERSENNE_31>(n, n, seed);
            let d = a.det();
            let r = a.rank();
            let zero = Fp::<MERSENNE_31>::new(0);
            if r < n {
                prop_assert_eq!(d, zero, "rank {} < n {} but det != 0", r, n);
            } else {
                prop_assert_ne!(d, zero, "rank == n but det == 0");
            }
        }

        #[test]
        fn proptest_det_zero_iff_singular_gf2m8(
            n in 1usize..=5,
            seed in any::<u64>(),
        ) {
            let a = random_gf2m8(n, n, seed);
            let d = a.det();
            let r = a.rank();
            let zero = a.get(0, 0).zero_like();
            if r < n {
                prop_assert_eq!(d, zero, "rank {} < n {} but det != 0", r, n);
            } else {
                prop_assert_ne!(d, zero, "rank == n but det == 0");
            }
        }
    }

    /// Sizes on both sides of `BLOCKED_INVERT_THRESHOLD` and of 64.
    const INV_BOUNDARY_LENS: &[usize] = &[1, 15, 16, 17, 63, 64, 65];

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config { cases: 8, .. proptest::test_runner::Config::default() })]

        #[test]
        fn prop_blocked_inv_product_fp7(seed in 0u64..1_000_000) {
            for &n in INV_BOUNDARY_LENS {
                let mseed = seed
                    .wrapping_add((n as u64).wrapping_mul(0x9E37_79B9));
                let a = random_fp_invertible::<7>(n, mseed);
                let a_inv = a.inv();
                proptest::prop_assert!(a_inv.is_some(), "inv returned None for n={}", n);
                let a_inv = a_inv.unwrap();
                let prod = gemm(&a, &a_inv);
                let id = FieldMatrix::<Fp<7>>::identity(n);
                proptest::prop_assert_eq!(&prod, &id,
                    "A·A⁻¹ != I for GF(7) n={} seed={}", n, seed);
                let prod2 = gemm(&a_inv, &a);
                proptest::prop_assert_eq!(&prod2, &id,
                    "A⁻¹·A != I for GF(7) n={} seed={}", n, seed);
            }
        }

        #[test]
        fn prop_blocked_inv_product_fp31(seed in 0u64..1_000_000) {
            for &n in INV_BOUNDARY_LENS {
                let mseed = seed
                    .wrapping_add((n as u64).wrapping_mul(0x9E37_79B9));
                let a = random_fp_invertible::<31>(n, mseed);
                let a_inv = a.inv();
                proptest::prop_assert!(a_inv.is_some(), "inv returned None for n={}", n);
                let a_inv = a_inv.unwrap();
                let prod = gemm(&a, &a_inv);
                let id = FieldMatrix::<Fp<31>>::identity(n);
                proptest::prop_assert_eq!(&prod, &id,
                    "A·A⁻¹ != I for GF(31) n={} seed={}", n, seed);
                let prod2 = gemm(&a_inv, &a);
                proptest::prop_assert_eq!(&prod2, &id,
                    "A⁻¹·A != I for GF(31) n={} seed={}", n, seed);
            }
        }

        #[test]
        fn prop_blocked_inv_product_fp127(seed in 0u64..1_000_000) {
            for &n in INV_BOUNDARY_LENS {
                let mseed = seed
                    .wrapping_add((n as u64).wrapping_mul(0x9E37_79B9));
                let a = random_fp_invertible::<127>(n, mseed);
                let a_inv = a.inv();
                proptest::prop_assert!(a_inv.is_some(), "inv returned None for n={}", n);
                let a_inv = a_inv.unwrap();
                let prod = gemm(&a, &a_inv);
                let id = FieldMatrix::<Fp<127>>::identity(n);
                proptest::prop_assert_eq!(&prod, &id,
                    "A·A⁻¹ != I for GF(127) n={} seed={}", n, seed);
                let prod2 = gemm(&a_inv, &a);
                proptest::prop_assert_eq!(&prod2, &id,
                    "A⁻¹·A != I for GF(127) n={} seed={}", n, seed);
            }
        }

        #[test]
        fn prop_blocked_inv_product_fp241(seed in 0u64..1_000_000) {
            for &n in INV_BOUNDARY_LENS {
                let mseed = seed
                    .wrapping_add((n as u64).wrapping_mul(0x9E37_79B9));
                let a = random_fp_invertible::<241>(n, mseed);
                let a_inv = a.inv();
                proptest::prop_assert!(a_inv.is_some(), "inv returned None for n={}", n);
                let a_inv = a_inv.unwrap();
                let prod = gemm(&a, &a_inv);
                let id = FieldMatrix::<Fp<241>>::identity(n);
                proptest::prop_assert_eq!(&prod, &id,
                    "A·A⁻¹ != I for GF(241) n={} seed={}", n, seed);
                let prod2 = gemm(&a_inv, &a);
                proptest::prop_assert_eq!(&prod2, &id,
                    "A⁻¹·A != I for GF(241) n={} seed={}", n, seed);
            }
        }

        #[test]
        fn prop_blocked_inv_product_fp251(seed in 0u64..1_000_000) {
            for &n in INV_BOUNDARY_LENS {
                let mseed = seed
                    .wrapping_add((n as u64).wrapping_mul(0x9E37_79B9));
                let a = random_fp_invertible::<251>(n, mseed);
                let a_inv = a.inv();
                proptest::prop_assert!(a_inv.is_some(), "inv returned None for n={}", n);
                let a_inv = a_inv.unwrap();
                let prod = gemm(&a, &a_inv);
                let id = FieldMatrix::<Fp<251>>::identity(n);
                proptest::prop_assert_eq!(&prod, &id,
                    "A·A⁻¹ != I for GF(251) n={} seed={}", n, seed);
                let prod2 = gemm(&a_inv, &a);
                proptest::prop_assert_eq!(&prod2, &id,
                    "A⁻¹·A != I for GF(251) n={} seed={}", n, seed);
            }
        }

        #[test]
        fn prop_blocked_inv_product_fp65521(seed in 0u64..1_000_000) {
            for &n in INV_BOUNDARY_LENS {
                let mseed = seed
                    .wrapping_add((n as u64).wrapping_mul(0x9E37_79B9));
                let a = random_fp_invertible::<65521>(n, mseed);
                let a_inv = a.inv();
                proptest::prop_assert!(a_inv.is_some(), "inv returned None for n={}", n);
                let a_inv = a_inv.unwrap();
                let prod = gemm(&a, &a_inv);
                let id = FieldMatrix::<Fp<65521>>::identity(n);
                proptest::prop_assert_eq!(&prod, &id,
                    "A·A⁻¹ != I for GF(65521) n={} seed={}", n, seed);
                let prod2 = gemm(&a_inv, &a);
                proptest::prop_assert_eq!(&prod2, &id,
                    "A⁻¹·A != I for GF(65521) n={} seed={}", n, seed);
            }
        }
    }

    #[test]
    fn test_blocked_inv_rank_deficient_fp7() {
        for &n in &[16usize, 32, 64] {
            let mut a = random_fp::<7>(n, n, 0x000D_EAD7_u64.wrapping_add(n as u64));
            for j in 0..n {
                let v = a.get(0, j);
                a.set(n / 2, j, v);
            }
            assert!(
                a.inv().is_none(),
                "blocked inv should return None for rank-deficient GF(7) n={}",
                n
            );
        }
    }

    #[test]
    fn test_blocked_inv_rank_deficient_fp251() {
        for &n in &[16usize, 32, 64] {
            let mut a = random_fp::<251>(n, n, 0x0DEA_D251_u64.wrapping_add(n as u64));
            for j in 0..n {
                let v = a.get(0, j);
                a.set(n / 2, j, v);
            }
            assert!(
                a.inv().is_none(),
                "blocked inv should return None for rank-deficient GF(251) n={}",
                n
            );
        }
    }

    #[test]
    fn test_blocked_inv_rank_deficient_fp65521() {
        for &n in &[16usize, 32, 64] {
            let mut a = random_fp::<65521>(n, n, 0xDEAD_6552_1000_u64.wrapping_add(n as u64));
            for j in 0..n {
                let v = a.get(0, j);
                a.set(n / 2, j, v);
            }
            assert!(
                a.inv().is_none(),
                "blocked inv should return None for rank-deficient GF(65521) n={}",
                n
            );
        }
    }

    #[test]
    fn test_blocked_inv_dispatch_boundary_fp7() {
        let threshold = super::BLOCKED_INVERT_THRESHOLD;
        let n_below = threshold - 1;
        if n_below >= 1 {
            for seed in 0..3u64 {
                let a = random_fp_invertible::<7>(n_below, seed * 37 + n_below as u64);
                let new_inv = a.inv().expect("invertible");
                let ref_inv = inv_reference_dumas_pernet(&a).expect("invertible");
                assert_eq!(
                    new_inv, ref_inv,
                    "dispatch-boundary: inv differs from reference at n={} (below threshold)",
                    n_below
                );
            }
        }
        let n_above = threshold + 1;
        for seed in 0..3u64 {
            let a = random_fp_invertible::<7>(n_above, seed * 41 + n_above as u64);
            let new_inv = a.inv().expect("invertible");
            let ref_inv = inv_reference_dumas_pernet(&a).expect("invertible");
            assert_eq!(
                new_inv, ref_inv,
                "dispatch-boundary: inv differs from reference at n={} (above threshold)",
                n_above
            );
        }
    }

    #[test]
    fn test_blocked_inv_dispatch_boundary_fp251() {
        let threshold = super::BLOCKED_INVERT_THRESHOLD;
        let n_below = threshold - 1;
        if n_below >= 1 {
            for seed in 0..3u64 {
                let a = random_fp_invertible::<251>(n_below, seed * 43 + n_below as u64);
                let new_inv = a.inv().expect("invertible");
                let ref_inv = inv_reference_dumas_pernet(&a).expect("invertible");
                assert_eq!(
                    new_inv, ref_inv,
                    "dispatch-boundary fp251: at n={} (below threshold)",
                    n_below
                );
            }
        }
        let n_above = threshold + 1;
        for seed in 0..3u64 {
            let a = random_fp_invertible::<251>(n_above, seed * 47 + n_above as u64);
            let new_inv = a.inv().expect("invertible");
            let ref_inv = inv_reference_dumas_pernet(&a).expect("invertible");
            assert_eq!(
                new_inv, ref_inv,
                "dispatch-boundary fp251: at n={} (above threshold)",
                n_above
            );
        }
    }

    #[test]
    #[serial]
    fn test_blocked_inv_allocation_budget_n64_fp7() {
        let a = random_fp_invertible::<7>(64, 0x000B_10C7_u64);
        crate::field::panel_gemm::release_thread_scratch();
        reset_fieldmatrix_new_count();
        let _ = a.inv();
        let allocs = fieldmatrix_new_count();
        assert!(
            allocs <= 700,
            "blocked inv(64×64 Fp<7>) allocs={} exceeds upper bound 700",
            allocs
        );
    }

    const SOLVE_BOUNDARY_LENS: &[usize] = &[1, 15, 16, 17, 63, 64, 65];

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(8))]

        #[test]
        fn prop_blocked_solve_boundary_sweep_fp7(seed in 0u64..1_000_000) {
            for &n in SOLVE_BOUNDARY_LENS {
                for &k in SOLVE_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((n as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((k as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp_invertible::<7>(n, mseed);
                    let b = random_fp::<7>(n, k, mseed.wrapping_add(0xC1));
                    let x = a.solve_batch(&b).expect("full-rank");
                    let recon = gemm(&a, &x);
                    proptest::prop_assert_eq!(&recon, &b, "Fp<7> n={} k={}", n, k);
                }
            }
        }

        #[test]
        fn prop_blocked_solve_boundary_sweep_fp31(seed in 0u64..1_000_000) {
            for &n in SOLVE_BOUNDARY_LENS {
                for &k in SOLVE_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((n as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((k as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp_invertible::<31>(n, mseed);
                    let b = random_fp::<31>(n, k, mseed.wrapping_add(0xC2));
                    let x = a.solve_batch(&b).expect("full-rank");
                    let recon = gemm(&a, &x);
                    proptest::prop_assert_eq!(&recon, &b, "Fp<31> n={} k={}", n, k);
                }
            }
        }

        #[test]
        fn prop_blocked_solve_boundary_sweep_fp127(seed in 0u64..1_000_000) {
            for &n in SOLVE_BOUNDARY_LENS {
                for &k in SOLVE_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((n as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((k as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp_invertible::<127>(n, mseed);
                    let b = random_fp::<127>(n, k, mseed.wrapping_add(0xC3));
                    let x = a.solve_batch(&b).expect("full-rank");
                    let recon = gemm(&a, &x);
                    proptest::prop_assert_eq!(&recon, &b, "Fp<127> n={} k={}", n, k);
                }
            }
        }

        #[test]
        fn prop_blocked_solve_boundary_sweep_fp241(seed in 0u64..1_000_000) {
            for &n in SOLVE_BOUNDARY_LENS {
                for &k in SOLVE_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((n as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((k as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp_invertible::<241>(n, mseed);
                    let b = random_fp::<241>(n, k, mseed.wrapping_add(0xC4));
                    let x = a.solve_batch(&b).expect("full-rank");
                    let recon = gemm(&a, &x);
                    proptest::prop_assert_eq!(&recon, &b, "Fp<241> n={} k={}", n, k);
                }
            }
        }

        #[test]
        fn prop_blocked_solve_boundary_sweep_fp251(seed in 0u64..1_000_000) {
            for &n in SOLVE_BOUNDARY_LENS {
                for &k in SOLVE_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((n as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((k as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp_invertible::<251>(n, mseed);
                    let b = random_fp::<251>(n, k, mseed.wrapping_add(0xC5));
                    let x = a.solve_batch(&b).expect("full-rank");
                    let recon = gemm(&a, &x);
                    proptest::prop_assert_eq!(&recon, &b, "Fp<251> n={} k={}", n, k);
                }
            }
        }

        #[test]
        fn prop_blocked_solve_boundary_sweep_fp65521(seed in 0u64..1_000_000) {
            for &n in SOLVE_BOUNDARY_LENS {
                for &k in SOLVE_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((n as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((k as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp_invertible::<65521>(n, mseed);
                    let b = random_fp::<65521>(n, k, mseed.wrapping_add(0xC6));
                    let x = a.solve_batch(&b).expect("full-rank");
                    let recon = gemm(&a, &x);
                    proptest::prop_assert_eq!(&recon, &b, "Fp<65521> n={} k={}", n, k);
                }
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(8))]

        #[test]
        fn prop_blocked_solve_rank_deficient_fp7(seed in 0u64..1_000_000) {
            for &n in SOLVE_BOUNDARY_LENS {
                let rank = n / 2;
                if rank == 0 {
                    continue;
                }
                let mseed = seed
                    .wrapping_add((n as u64).wrapping_mul(0xDEAD_BEEF))
                    .wrapping_add(7);
                let a = random_fp_rank_deficient::<7>(n, n, rank, mseed);
                let b = random_fp::<7>(n, n, mseed.wrapping_add(0xD1));
                proptest::prop_assert!(
                    a.solve_batch(&b).is_none(),
                    "Fp<7> n={n} rank={rank}: expected None (singular A)"
                );
            }
        }

        #[test]
        fn prop_blocked_solve_rank_deficient_fp31(seed in 0u64..1_000_000) {
            for &n in SOLVE_BOUNDARY_LENS {
                let rank = n / 2;
                if rank == 0 {
                    continue;
                }
                let mseed = seed
                    .wrapping_add((n as u64).wrapping_mul(0xDEAD_BEEF))
                    .wrapping_add(31);
                let a = random_fp_rank_deficient::<31>(n, n, rank, mseed);
                let b = random_fp::<31>(n, n, mseed.wrapping_add(0xD2));
                proptest::prop_assert!(
                    a.solve_batch(&b).is_none(),
                    "Fp<31> n={n} rank={rank}: expected None (singular A)"
                );
            }
        }

        #[test]
        fn prop_blocked_solve_rank_deficient_fp127(seed in 0u64..1_000_000) {
            for &n in SOLVE_BOUNDARY_LENS {
                let rank = n / 2;
                if rank == 0 {
                    continue;
                }
                let mseed = seed
                    .wrapping_add((n as u64).wrapping_mul(0xDEAD_BEEF))
                    .wrapping_add(127);
                let a = random_fp_rank_deficient::<127>(n, n, rank, mseed);
                let b = random_fp::<127>(n, n, mseed.wrapping_add(0xD3));
                proptest::prop_assert!(
                    a.solve_batch(&b).is_none(),
                    "Fp<127> n={n} rank={rank}: expected None (singular A)"
                );
            }
        }

        #[test]
        fn prop_blocked_solve_rank_deficient_fp241(seed in 0u64..1_000_000) {
            for &n in SOLVE_BOUNDARY_LENS {
                let rank = n / 2;
                if rank == 0 {
                    continue;
                }
                let mseed = seed
                    .wrapping_add((n as u64).wrapping_mul(0xDEAD_BEEF))
                    .wrapping_add(241);
                let a = random_fp_rank_deficient::<241>(n, n, rank, mseed);
                let b = random_fp::<241>(n, n, mseed.wrapping_add(0xD4));
                proptest::prop_assert!(
                    a.solve_batch(&b).is_none(),
                    "Fp<241> n={n} rank={rank}: expected None (singular A)"
                );
            }
        }

        #[test]
        fn prop_blocked_solve_rank_deficient_fp251(seed in 0u64..1_000_000) {
            for &n in SOLVE_BOUNDARY_LENS {
                let rank = n / 2;
                if rank == 0 {
                    continue;
                }
                let mseed = seed
                    .wrapping_add((n as u64).wrapping_mul(0xDEAD_BEEF))
                    .wrapping_add(251);
                let a = random_fp_rank_deficient::<251>(n, n, rank, mseed);
                let b = random_fp::<251>(n, n, mseed.wrapping_add(0xD5));
                proptest::prop_assert!(
                    a.solve_batch(&b).is_none(),
                    "Fp<251> n={n} rank={rank}: expected None (singular A)"
                );
            }
        }

        #[test]
        fn prop_blocked_solve_rank_deficient_fp65521(seed in 0u64..1_000_000) {
            for &n in SOLVE_BOUNDARY_LENS {
                let rank = n / 2;
                if rank == 0 {
                    continue;
                }
                let mseed = seed
                    .wrapping_add((n as u64).wrapping_mul(0xDEAD_BEEF))
                    .wrapping_add(65521);
                let a = random_fp_rank_deficient::<65521>(n, n, rank, mseed);
                let b = random_fp::<65521>(n, n, mseed.wrapping_add(0xD6));
                proptest::prop_assert!(
                    a.solve_batch(&b).is_none(),
                    "Fp<65521> n={n} rank={rank}: expected None (singular A)"
                );
            }
        }
    }

    #[test]
    fn test_solve_batch_fp65521_n64_single_rhs_correctness() {
        let a = random_fp_invertible::<65521>(64, 0xDEAD_9138_D86C_0001);
        let b = random_fp::<65521>(64, 1, 0xBEEF_9138_D86C_0001);
        let x = a.solve_batch(&b).expect("full-rank 64×64 GF(65521)");
        let recon = gemm(&a, &x);
        assert_eq!(recon, b, "A·X != B for GF(65521) n=64 k=1");
    }

    #[test]
    fn test_solve_batch_fp65521_n64_square_rhs_correctness() {
        let a = random_fp_invertible::<65521>(64, 0xDEAD_9138_D86C_0002);
        let b = random_fp::<65521>(64, 64, 0xBEEF_9138_D86C_0002);
        let x = a.solve_batch(&b).expect("full-rank 64×64 GF(65521)");
        let recon = gemm(&a, &x);
        assert_eq!(recon, b, "A·X != B for GF(65521) n=64 k=64");
    }

    #[test]
    fn test_solve_batch_fp65521_n64_rank_deficient_returns_none() {
        let a = random_fp_rank_deficient::<65521>(64, 64, 32, 0xDEAD_9138_D86C_0003);
        let b = random_fp::<65521>(64, 1, 0xBEEF_9138_D86C_0003);
        assert!(
            a.solve_batch(&b).is_none(),
            "GF(65521) n=64 rank-deficient: expected None"
        );
    }

    fn build_borderline_input<const P: u64>(n: usize, regime: &str) -> FieldMatrix<Fp<P>> {
        let seed = P
            .wrapping_mul(0x9E37_79B9)
            .wrapping_add(n as u64)
            .wrapping_add(if regime == "deficient" { 0x1234 } else { 0 });
        if regime == "deficient" {
            let rank = (n / 2).max(1);
            let f = random_fp::<P>(n, rank, seed);
            let g = random_fp::<P>(rank, n, seed.wrapping_add(0xCAFE));
            gemm(&f, &g)
        } else {
            random_fp_invertible::<P>(n, seed)
        }
    }

    /// Times the phases of `row_echelon`.
    fn decompose_echelon<const P: u64>(a: &FieldMatrix<Fp<P>>, regime: &str, trial: usize) {
        let n = a.rows();
        let t = std::time::Instant::now();
        let held = a.clone().ple();
        let _r = held.rank();
        let (p, l, e) = held.into_factors();
        let ns_ple = t.elapsed().as_nanos();
        let t = std::time::Instant::now();
        let l_full = {
            let zero = a.get(0, 0).zero_like();
            let one = zero.one_like();
            let mut lf = FieldMatrix::new(n, n, zero);
            for i in 0..l.rows() {
                for j in 0..l.cols() {
                    lf.set(i, j, l.get(i, j));
                }
            }
            for j in l.cols()..n {
                lf.set(j, j, one);
            }
            lf
        };
        let ns_pad_l = t.elapsed().as_nanos();
        let t = std::time::Instant::now();
        let mut p_t = {
            let zero = a.get(0, 0).zero_like();
            let one = zero.one_like();
            let mut pt = FieldMatrix::new(n, n, zero);
            for (i, &src) in p.indices().iter().enumerate() {
                pt.set(src, i, one);
            }
            pt
        };
        let ns_build_pt = t.elapsed().as_nanos();
        let t = std::time::Instant::now();
        trsm_lower(l_full.submat(.., ..), p_t.submat_mut(.., ..));
        let ns_trsm = t.elapsed().as_nanos();
        let t = std::time::Instant::now();
        let _e_full = {
            let zero = a.get(0, 0).zero_like();
            let r = e.rows();
            let mut ef = FieldMatrix::new(n, n, zero);
            for i in 0..r {
                for j in 0..n {
                    ef.set(i, j, e.get(i, j));
                }
            }
            ef
        };
        let ns_build_e = t.elapsed().as_nanos();
        eprintln!("decomp,echelon,ple,GF(251),{n},{regime},{trial},{ns_ple}");
        eprintln!("decomp,echelon,pad_l_full,GF(251),{n},{regime},{trial},{ns_pad_l}");
        eprintln!("decomp,echelon,build_pt,GF(251),{n},{regime},{trial},{ns_build_pt}");
        eprintln!("decomp,echelon,trsm_lower,GF(251),{n},{regime},{trial},{ns_trsm}");
        eprintln!("decomp,echelon,build_e_full,GF(251),{n},{regime},{trial},{ns_build_e}");
    }

    /// Times the phases of the blocked `inv` route.
    fn decompose_invert<const P: u64>(a: &FieldMatrix<Fp<P>>, regime: &str, trial: usize) {
        let n = a.rows();
        let t = std::time::Instant::now();
        let held = a.clone().ple();
        let rank = held.rank();
        let (perm, l, e) = held.into_factors();
        let ns_ple = t.elapsed().as_nanos();
        if rank < n {
            eprintln!("decomp,invert,ple,GF(251),{n},{regime},{trial},{ns_ple}");
            eprintln!("decomp,invert,rank_deficient_early_exit,GF(251),{n},{regime},{trial},0");
            return;
        }
        let t = std::time::Instant::now();
        let zero = a.get(0, 0).zero_like();
        let one = zero.one_like();
        let mut y = FieldMatrix::new(n, n, zero);
        for i in 0..n {
            y.set(i, i, one);
        }
        let ns_build_i = t.elapsed().as_nanos();
        let t = std::time::Instant::now();
        trsm_lower(l.submat(.., ..), y.submat_mut(.., ..));
        let ns_trsm_lower = t.elapsed().as_nanos();
        let t = std::time::Instant::now();
        trsm_upper(e.submat(.., ..), y.submat_mut(.., ..));
        let ns_trsm_upper = t.elapsed().as_nanos();
        let t = std::time::Instant::now();
        let perm_idx = perm.indices();
        let mut out = FieldMatrix::new(n, n, zero);
        for i in 0..n {
            for (j, &src_col) in perm_idx.iter().enumerate() {
                out.set(i, j, y.get(i, src_col));
            }
        }
        let ns_col_perm = t.elapsed().as_nanos();
        eprintln!("decomp,invert,ple,GF(251),{n},{regime},{trial},{ns_ple}");
        eprintln!("decomp,invert,build_identity,GF(251),{n},{regime},{trial},{ns_build_i}");
        eprintln!("decomp,invert,trsm_lower,GF(251),{n},{regime},{trial},{ns_trsm_lower}");
        eprintln!("decomp,invert,trsm_upper,GF(251),{n},{regime},{trial},{ns_trsm_upper}");
        eprintln!("decomp,invert,col_perm,GF(251),{n},{regime},{trial},{ns_col_perm}");
    }

    /// Times the phases of `solve`.
    fn decompose_solve<const P: u64>(
        a: &FieldMatrix<Fp<P>>,
        b: &FieldVec<Fp<P>>,
        regime: &str,
        trial: usize,
    ) {
        let n = a.rows();
        let t = std::time::Instant::now();
        let zero = b.get(0).zero_like();
        let mut b_mat = FieldMatrix::new(n, 1, zero);
        for i in 0..n {
            b_mat.set(i, 0, *b.get(i));
        }
        let ns_wrap = t.elapsed().as_nanos();
        let t = std::time::Instant::now();
        let held = a.clone().ple();
        let rank = held.rank();
        let (perm, l, e) = held.into_factors();
        let ns_ple = t.elapsed().as_nanos();
        if rank < n {
            eprintln!("decomp,solve,wrap_b,GF(251),{n},{regime},{trial},{ns_wrap}");
            eprintln!("decomp,solve,ple,GF(251),{n},{regime},{trial},{ns_ple}");
            eprintln!("decomp,solve,rank_deficient_early_exit,GF(251),{n},{regime},{trial},0");
            return;
        }
        let t = std::time::Instant::now();
        let mut y = perm.inverse().apply(&b_mat);
        let ns_perm = t.elapsed().as_nanos();
        let t = std::time::Instant::now();
        if <Fp<P> as FiniteField>::gemm_capability(Routes::AUTOMATIC, 0, 0, 0).classical
            && n >= TRSM_BLOCKED_PANEL_SIZE
        {
            trsm_lower_blocked(
                l.submat(.., ..),
                y.submat_mut(.., ..),
                TRSM_BLOCKED_PANEL_SIZE,
            );
        } else {
            trsm_lower(l.submat(.., ..), y.submat_mut(.., ..));
        }
        let ns_trsm_lower = t.elapsed().as_nanos();
        let t = std::time::Instant::now();
        if <Fp<P> as FiniteField>::gemm_capability(Routes::AUTOMATIC, 0, 0, 0).classical
            && n >= TRSM_BLOCKED_PANEL_SIZE
        {
            trsm_upper_blocked(
                e.submat(.., ..),
                y.submat_mut(.., ..),
                TRSM_BLOCKED_PANEL_SIZE,
            );
        } else {
            trsm_upper(e.submat(.., ..), y.submat_mut(.., ..));
        }
        let ns_trsm_upper = t.elapsed().as_nanos();
        let t = std::time::Instant::now();
        let mut x = FieldVec::zeros_from(n, b.get(0));
        for i in 0..n {
            x.set(i, y.get(i, 0));
        }
        let ns_unwrap = t.elapsed().as_nanos();
        eprintln!("decomp,solve,wrap_b,GF(251),{n},{regime},{trial},{ns_wrap}");
        eprintln!("decomp,solve,ple,GF(251),{n},{regime},{trial},{ns_ple}");
        eprintln!("decomp,solve,row_perm,GF(251),{n},{regime},{trial},{ns_perm}");
        eprintln!("decomp,solve,trsm_lower,GF(251),{n},{regime},{trial},{ns_trsm_lower}");
        eprintln!("decomp,solve,trsm_upper,GF(251),{n},{regime},{trial},{ns_trsm_upper}");
        eprintln!("decomp,solve,unwrap,GF(251),{n},{regime},{trial},{ns_unwrap}");
    }

    /// Prints per-phase and whole-operation wall times as CSV on stderr.
    #[test]
    #[ignore = "slow: GF(251)/n=64 cost decomposition for d36cc414"]
    fn test_gf251_n64_borderline_cost_decomposition() {
        const ECHELON_CELLS: &[(usize, &str)] = &[(64, "deficient")];
        const INVERT_CELLS: &[(usize, &str)] = &[(64, "uniform"), (256, "deficient")];
        const SOLVE_CELLS: &[(usize, &str)] = &[(64, "uniform"), (64, "deficient")];

        eprintln!("--- d36cc414-decomp BEGIN ---");
        eprintln!("op,phase,field,n,regime,trial,wall_ns");

        for &(n, regime) in ECHELON_CELLS {
            let a = build_borderline_input::<251>(n, regime);
            // Warm up
            for _ in 0..3 {
                let _ = a.row_echelon();
            }
            for trial in 1..=5 {
                decompose_echelon::<251>(&a, regime, trial);
            }
        }
        for &(n, regime) in INVERT_CELLS {
            let a = build_borderline_input::<251>(n, regime);
            for _ in 0..3 {
                let _ = a.inv();
            }
            for trial in 1..=5 {
                decompose_invert::<251>(&a, regime, trial);
            }
        }
        for &(n, regime) in SOLVE_CELLS {
            let a = build_borderline_input::<251>(n, regime);
            let zero = a.get(0, 0).zero_like();
            let mut b = FieldVec::zeros_from(n, &zero);
            for i in 0..n {
                b.set(i, Fp::<251>::new(((i as u64).wrapping_mul(13) + 7) % 251));
            }
            for _ in 0..3 {
                let _ = a.solve(&b);
            }
            for trial in 1..=5 {
                decompose_solve::<251>(&a, &b, regime, trial);
            }
        }
        eprintln!("--- d36cc414-decomp END ---");

        eprintln!("--- d36cc414-whole BEGIN ---");
        eprintln!("op,field,n,regime,trial,wall_ns");
        for &(n, regime) in ECHELON_CELLS {
            let a = build_borderline_input::<251>(n, regime);
            for _ in 0..3 {
                let _ = a.row_echelon();
            }
            for trial in 1..=5 {
                let t = std::time::Instant::now();
                let _ = a.row_echelon();
                let ns = t.elapsed().as_nanos();
                eprintln!("echelon,GF(251),{n},{regime},{trial},{ns}");
            }
        }
        for &(n, regime) in INVERT_CELLS {
            let a = build_borderline_input::<251>(n, regime);
            for _ in 0..3 {
                let _ = a.inv();
            }
            for trial in 1..=5 {
                let t = std::time::Instant::now();
                let _ = a.inv();
                let ns = t.elapsed().as_nanos();
                eprintln!("invert,GF(251),{n},{regime},{trial},{ns}");
            }
        }
        for &(n, regime) in SOLVE_CELLS {
            let a = build_borderline_input::<251>(n, regime);
            let zero = a.get(0, 0).zero_like();
            let mut b = FieldVec::zeros_from(n, &zero);
            for i in 0..n {
                b.set(i, Fp::<251>::new(((i as u64).wrapping_mul(13) + 7) % 251));
            }
            for _ in 0..3 {
                let _ = a.solve(&b);
            }
            for trial in 1..=5 {
                let t = std::time::Instant::now();
                let _ = a.solve(&b);
                let ns = t.elapsed().as_nanos();
                eprintln!("solve,GF(251),{n},{regime},{trial},{ns}");
            }
        }
        eprintln!("--- d36cc414-whole END ---");
    }

    #[test]
    fn test_det_n_zero_returns_one_fp7() {
        let a = FieldMatrix::<Fp<7>>::zeros(0, 0);
        let d = a.det();
        assert_eq!(d, Fp::<7>::new(1), "det(0×0) must equal 1");
    }

    #[test]
    fn mixed_runtime_solves_resolve_rhs_before_factorization_or_substitution() {
        use crate::field::resources::{take_table_observations, ResourcePolicy::*};
        use crate::gf2m::Gf2mField;

        let field = Gf2mField::gf256().with_resources(Prepare);
        field.one().prepare_resources();
        let prohibited = Gf2mField::gf256().with_resources(Prohibit);
        let mut a = FieldMatrix::new(2, 2, field.zero());
        a.set(0, 0, field.element(2));
        a.set(1, 1, field.element(2));
        let held = a.clone().ple();
        let v = FieldVec::from(vec![field.element(6), prohibited.element(6)]);
        let mut b = FieldMatrix::new(2, 2, field.element(6));
        b.set(1, 1, prohibited.element(6));
        take_table_observations();
        for x in [a.solve(&v), held.solve(&v)] {
            let x = x.unwrap();
            assert_eq!(x, FieldVec::from(vec![field.element(3); 2]));
            assert!(x.iter().all(|v| v.resource_policy() == Prohibit));
        }
        for x in [a.solve_batch(&b), held.solve_batch(&b)] {
            let x = x.unwrap();
            assert_eq!(x, FieldMatrix::new(2, 2, field.element(3)));
            assert!(x
                .as_data_slice()
                .iter()
                .all(|v| v.resource_policy() == Prohibit));
        }
        assert_eq!(take_table_observations(), Default::default());

        let prepared = FieldVec::from(vec![field.element(6); 2]);
        let x = held.solve(&prepared).unwrap();
        assert!(x.iter().all(|v| v.resource_policy() == Prepare));
        assert_ne!(take_table_observations(), Default::default());
    }

    #[test]
    #[should_panic(expected = "different fields")]
    fn mixed_runtime_solve_preserves_foreign_rhs_error() {
        use crate::field::resources::ResourcePolicy;
        use crate::gf2m::Gf2mField;

        let field = Gf2mField::gf256().with_resources(ResourcePolicy::Prepare);
        let foreign = Gf2mField::new(8, 0x11b).with_resources(ResourcePolicy::Prohibit);
        let a = FieldMatrix::new(1, 1, field.element(2));
        let _ = a.solve(&FieldVec::from(vec![foreign.one()]));
    }

    #[test]
    fn held_ple_solves_empty_rhs_for_runtime_fields() {
        let field = crate::gf2m::Gf2mField::new(4, 0b10011);
        let empty = FieldMatrix::new(0, 0, field.element(0));
        let rhs = FieldMatrix::new(0, 7, field.element(0));
        assert_eq!(empty.ple().solve_batch(&rhs), Some(rhs));
        let a = FieldMatrix::new(1, 1, field.element(1));
        let b = FieldMatrix::new(1, 0, field.element(0));
        assert_eq!(a.ple().solve_batch(&b), Some(b.clone()));
        let singular = FieldMatrix::new(1, 1, field.element(0));
        assert!(singular.ple().solve_batch(&b).is_none());
    }

    #[test]
    fn empty_inverse_and_batch_solve_skip_factorization() {
        use crate::field::ple::{
            last_effective_ple_base_route, reset_last_effective_ple_base_route,
        };

        let a = FieldMatrix::<Fp<7>>::zeros(0, 0);
        let b = FieldMatrix::<Fp<7>>::zeros(0, 3);
        reset_last_effective_ple_base_route();
        assert_eq!(a.inv(), Some(a.clone()));
        assert_eq!(a.solve_batch(&b), Some(b));
        assert_eq!(last_effective_ple_base_route(), None);
    }

    #[test]
    fn test_solve_batch_k_zero_returns_empty_solution_fp7() {
        let a = random_fp_invertible::<7>(4, 0xEE01);
        let b = FieldMatrix::<Fp<7>>::zeros(4, 0);
        let x = a
            .solve_batch(&b)
            .expect("invertible A, k=0 has a unique empty solution");
        assert_eq!(x.rows(), 4);
        assert_eq!(x.cols(), 0);
    }
}
