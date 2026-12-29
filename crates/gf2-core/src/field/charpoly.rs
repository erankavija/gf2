//! Characteristic polynomial, minimal polynomial, and Frobenius normal
//! form of a square [`FieldMatrix`] over an arbitrary [`FiniteField`].
//! Singular inputs are accepted.

#[cfg(not(verify_lean))]
use super::FlatPresentation;
use crate::field::matrix::SchurProduct;
use crate::field::matrix::{BasisReducer, ChainPolyArith, FieldMatrix, PackedMatvec};
use crate::field::poly::FieldPoly;
use crate::field::resources::mixed_slices;
#[cfg(any(test, feature = "test-support"))]
use crate::field::resources::mixed_witness;
use crate::field::vec::{clone_slice, FieldVec};
use crate::field::FiniteField;
use crate::reference::{OfferWindow, Routes};
use crate::rng::splitmix64;

#[cfg(all(feature = "simd", not(verify_lean)))]
#[path = "block_krylov.rs"]
mod block_krylov;

/// Matrix–vector products against one matrix, through the field's
/// `try_prepack_matvec` form when it has one, so the matrix is packed
/// once per driver.
struct MatvecDriver<'a, F: FiniteField> {
    a: &'a FieldMatrix<F>,
    packed: Option<Box<dyn PackedMatvec<F> + 'a>>,
    rows: usize,
    cols: usize,
}

impl<'a, F: FiniteField> MatvecDriver<'a, F> {
    fn new(a: &'a FieldMatrix<F>) -> Self {
        Self::with_packing(a, true)
    }

    fn with_packing(a: &'a FieldMatrix<F>, packing: bool) -> Self {
        let (rows, cols) = a.shape();
        let packed = if packing && rows > 0 && cols > 0 {
            F::try_prepack_matvec(a.as_data_slice(), rows, cols)
        } else {
            None
        };
        Self {
            a,
            packed,
            rows,
            cols,
        }
    }

    fn matvec(&self, x: &FieldVec<F>) -> FieldVec<F> {
        if let Some(packed) = self.packed.as_ref() {
            assert_eq!(x.len(), self.cols);
            // `x` is non-empty: `packed` exists only for `cols > 0`.
            let zero = x.as_slice()[0].zero_like();
            let mut y = FieldVec::<F>::zeros_from(self.rows, &zero);
            packed.matvec(x.as_slice(), y.as_mut_slice());
            return y;
        }
        self.a.matvec_resolved(x)
    }

    /// `A · x`, with `Aᵀ · w` from the same sweep where the packed form
    /// fuses the two.
    fn matvec_and_transposed(
        &self,
        x: &FieldVec<F>,
        w: &FieldVec<F>,
    ) -> (FieldVec<F>, Option<FieldVec<F>>) {
        let Some(packed) = self.packed.as_ref() else {
            return (self.matvec(x), None);
        };
        let mut y = FieldVec::<F>::zeros_from(self.rows, &x.as_slice()[0].zero_like());
        if let Some(y_t) =
            packed.matvec_and_transposed(x.as_slice(), w.as_slice(), y.as_mut_slice())
        {
            return (y, Some(FieldVec::from(y_t)));
        }
        packed.matvec(x.as_slice(), y.as_mut_slice());
        (y, None)
    }
}

/// The terms `⟨v, A^k u⟩`, `k = 0, 1, …`, of a square matrix in order.
///
/// Where the driver's packed form fuses `A · x` with `Aᵀ · w`, sweep `i`
/// yields `⟨w_i, u_i⟩` and `⟨w_i, u_{i+1}⟩` with `u_i = A^i u` and
/// `w_i = (Aᵀ)^i v`: the same terms from half the passes over `A`.
/// Products run when a term is asked for, so a caller that stops early pays
/// none ahead. Once [`Self::declined`], the caller continues one-sided from
/// `u`, the last term's vector.
struct Projection<'d, 'a, F: FiniteField> {
    driver: &'d MatvecDriver<'a, F>,
    /// `u_i`, or `u_{i+1}` while an odd fused term is pending.
    u: FieldVec<F>,
    v: &'d FieldVec<F>,
    /// `w_i` once fused; `v` until then.
    w: Option<FieldVec<F>>,
    /// `w_{i+1}`, taken by the odd fused term.
    next_w: Option<FieldVec<F>>,
    /// Whether the driver fuses; decided by the first product.
    fused: Option<bool>,
    started: bool,
}

impl<'d, 'a, F: FiniteField> Projection<'d, 'a, F> {
    fn new(driver: &'d MatvecDriver<'a, F>, u: FieldVec<F>, v: &'d FieldVec<F>) -> Self {
        Self {
            driver,
            u,
            v,
            w: None,
            next_w: None,
            fused: None,
            started: false,
        }
    }

    #[inline]
    fn next_term(&mut self) -> F {
        if self.started {
            self.advance();
        }
        self.started = true;
        self.w.as_ref().unwrap_or(self.v).dot_resolved(&self.u)
    }

    fn declined(&self) -> bool {
        self.fused == Some(false)
    }

    #[inline]
    fn advance(&mut self) {
        debug_assert!(!self.declined(), "a declined projection runs one-sided");
        if let Some(w) = self.next_w.take() {
            self.w = Some(w);
            return;
        }
        let w = self.w.as_ref().unwrap_or(self.v);
        let (u, w_next) = self.driver.matvec_and_transposed(&self.u, w);
        self.u = u;
        assert!(
            w_next.is_some() || self.fused != Some(true),
            "a packed matvec declined its fused route after accepting it"
        );
        self.next_w = w_next;
        self.fused = Some(self.next_w.is_some());
    }
}

/// Las-Vegas attempts [`FieldMatrix::charpoly_keller_gehrig`] makes, each
/// with a fresh deterministic seed, before returning `None`.
pub const KG_MAX_RETRIES: usize = 8;

/// One cyclic block of a Krylov decomposition.
struct CyclicBlock<F: FiniteField> {
    /// Annihilator polynomial of the block's generator in
    /// `V / span(previous blocks)`.
    poly: FieldPoly<F>,
}

/// Builds a cyclic decomposition of `V = F^n` under the action of `a`.
///
/// Each block's generator is the first standard basis vector outside the
/// span of the earlier blocks, and its polynomial is the minimal
/// polynomial of that generator in the quotient by those blocks. The
/// degrees sum to `n` and the product of the polynomials is
/// `charpoly(A)`.
///
/// `O(n³)` field operations: each of the `n` Krylov steps costs one
/// `O(n²)` matvec and one `O(n²)` reduction against the running basis.
fn cyclic_decomposition<F: FiniteField>(choice: Routes, a: &FieldMatrix<F>) -> Vec<CyclicBlock<F>> {
    cyclic_decomposition_inner(choice, a, true, true)
}

#[cfg(test)]
fn cyclic_decomposition_scalar_chain_polys<F: FiniteField>(
    a: &FieldMatrix<F>,
) -> Vec<CyclicBlock<F>> {
    cyclic_decomposition_inner(Routes::AUTOMATIC, a, false, true)
}

/// `enable_packed_chain_polys` gates the chain-polynomial arithmetic and
/// `enable_packed_linear_algebra` the packed matvec and basis reducer.
fn cyclic_decomposition_inner<F: FiniteField>(
    choice: Routes,
    a: &FieldMatrix<F>,
    enable_packed_chain_polys: bool,
    enable_packed_linear_algebra: bool,
) -> Vec<CyclicBlock<F>> {
    let (n, _) = a.shape();
    debug_assert_eq!(a.cols(), n, "cyclic_decomposition: A must be square");
    if n == 0 {
        return Vec::new();
    }
    let zero: F = a.get(0, 0).zero_like();
    let one: F = zero.one_like();
    let driver = MatvecDriver::with_packing(a, enable_packed_linear_algebra);
    let mut packed_basis: Option<Box<dyn BasisReducer<F> + '_>> = if enable_packed_linear_algebra {
        F::try_make_basis_reducer(choice, n)
    } else {
        None
    };
    let _ = n;
    let chain_poly_packed_available = enable_packed_chain_polys && F::chain_poly_arith_available();

    // Running basis, one `FieldVec` per column. Column `j` has its pivot
    // at row `pivot_row_of_col[j]`; `col_at_pivot_row` is the inverse map.
    let mut basis: Vec<FieldVec<F>> = Vec::with_capacity(n);
    let mut col_at_pivot_row: Vec<Option<usize>> = vec![None; n];
    let mut pivot_row_of_col: Vec<usize> = Vec::with_capacity(n);

    let mut blocks: Vec<CyclicBlock<F>> = Vec::new();
    let mut next_seed: usize = 0;

    let do_reduce = |v: &FieldVec<F>,
                     basis: &[FieldVec<F>],
                     pivot_row_of_col: &[usize],
                     packed: &Option<Box<dyn BasisReducer<F> + '_>>|
     -> (FieldVec<F>, Vec<F>) {
        if let Some(pb) = packed.as_ref() {
            debug_assert_eq!(pb.len(), basis.len());
            let (res_vec, coeffs_vec) = pb.reduce(v.as_slice(), pivot_row_of_col);
            (FieldVec::from(res_vec), coeffs_vec)
        } else {
            reduce(choice, v, basis, pivot_row_of_col)
        }
    };

    while basis.len() < n {
        let (residual, seed_index) = loop {
            assert!(
                next_seed < n,
                "cyclic_decomposition: ran out of seed vectors before \
                 spanning V; this indicates an internal invariant violation"
            );
            let mut e = FieldVec::<F>::zeros_from(n, &zero);
            e.set(next_seed, one.clone());
            let (red_vec, _coeffs) = do_reduce(&e, &basis, &pivot_row_of_col, &packed_basis);
            let used = next_seed;
            next_seed += 1;
            if red_vec.iter().any(|c| !c.is_zero()) {
                break (red_vec, used);
            }
        };

        // `chain[k]` is the residual of `A^k · u` after reduction against
        // the earlier blocks and `chain[0..k]`, so it differs from
        // `A^k · u`. `chain_poly[k]` tracks the polynomial with
        //
        //     chain[k] ≡ chain_poly[k](A) · u   (mod earlier-block basis);
        //
        // a reduction step that subtracts `α_j · chain[j]` contributes
        // `−α_j · chain_poly[j]`.
        let _ = seed_index; // generator vector not retained: only the polynomial is needed downstream.
        let block_start = basis.len();
        let mut chain: Vec<FieldVec<F>> = Vec::new();
        let mut chain_polys: Vec<FieldPoly<F>> = Vec::new();
        let mut packed_cpa: Option<Box<dyn ChainPolyArith<F> + '_>> = if chain_poly_packed_available
        {
            F::try_make_chain_poly_arith(choice, n)
        } else {
            None
        };

        // chain[0] ≡ u modulo the earlier basis, so chain_poly[0] = 1.
        append_to_basis(
            residual.clone(),
            &mut basis,
            &mut col_at_pivot_row,
            &mut pivot_row_of_col,
        );
        if let Some(pb) = packed_basis.as_mut() {
            let pivot_row = *pivot_row_of_col
                .last()
                .expect("append_to_basis must record a pivot row");
            pb.push_col_with_pivot_row(residual.as_slice(), pivot_row);
        }
        chain.push(residual);
        if let Some(cpa) = packed_cpa.as_mut() {
            cpa.push_one();
        } else {
            chain_polys.push(FieldPoly::one_like(&zero));
        }

        loop {
            let next_in_v = driver.matvec(chain.last().unwrap());
            let (residual_next, coeffs) =
                do_reduce(&next_in_v, &basis, &pivot_row_of_col, &packed_basis);

            // With α_j = coeffs[block_start + j]:
            //   chain_poly[d] = x · chain_poly[d-1] − Σ_j α_j chain_poly[j]
            if let Some(cpa) = packed_cpa.as_mut() {
                let d = chain.len();
                let mut buf = cpa.alloc_buf(d);
                cpa.shift_x_last_into(&mut buf);
                for j in 0..d {
                    let alpha = &coeffs[block_start + j];
                    if !alpha.is_zero() {
                        cpa.sub_scaled_into(&mut buf, alpha, j);
                    }
                }

                if residual_next.iter().any(|c| !c.is_zero()) {
                    append_to_basis(
                        residual_next.clone(),
                        &mut basis,
                        &mut col_at_pivot_row,
                        &mut pivot_row_of_col,
                    );
                    if let Some(pb) = packed_basis.as_mut() {
                        let pivot_row = *pivot_row_of_col
                            .last()
                            .expect("append_to_basis must record a pivot row");
                        pb.push_col_with_pivot_row(residual_next.as_slice(), pivot_row);
                    }
                    chain.push(residual_next);
                    cpa.push_buf(&buf);
                } else {
                    // Dependent: finalise the block polynomial.
                    let next_poly = cpa.finish_buf(&buf, &zero);
                    let poly = next_poly.monic();
                    blocks.push(CyclicBlock { poly });
                    break;
                }
            } else {
                let mut next_poly = poly_shift_x(&chain_polys[chain.len() - 1]);
                for j in 0..chain.len() {
                    let alpha = coeffs[block_start + j].clone();
                    if !alpha.is_zero() {
                        let term = chain_polys[j].mul_scalar_resolved(&alpha);
                        next_poly = next_poly.add_resolved(&term, true);
                    }
                }

                if residual_next.iter().any(|c| !c.is_zero()) {
                    append_to_basis(
                        residual_next.clone(),
                        &mut basis,
                        &mut col_at_pivot_row,
                        &mut pivot_row_of_col,
                    );
                    if let Some(pb) = packed_basis.as_mut() {
                        let pivot_row = *pivot_row_of_col
                            .last()
                            .expect("append_to_basis must record a pivot row");
                        pb.push_col_with_pivot_row(residual_next.as_slice(), pivot_row);
                    }
                    chain.push(residual_next);
                    chain_polys.push(next_poly);
                } else {
                    // Dependent: next_poly is the minimal polynomial of `u`
                    // in the quotient `V / earlier basis`. By construction
                    // it is monic of degree exactly `chain.len()`.
                    let poly = next_poly.monic();
                    blocks.push(CyclicBlock { poly });
                    break;
                }
            }
        }
    }
    debug_assert_eq!(
        basis.len(),
        n,
        "cyclic_decomposition: chain vectors must span V"
    );
    debug_assert_eq!(
        blocks
            .iter()
            .map(|b| b.poly.degree().unwrap_or(0))
            .sum::<usize>(),
        n,
        "cyclic_decomposition: total degree must equal n"
    );
    blocks
}

/// Computes the minimal polynomial of a vector `v` modulo the basis
/// `basis` under the action of `a`. That is, the unique monic
/// polynomial `p ∈ F[x]` of smallest degree with `p(A) · v ∈ span(basis)`.
fn vector_minpoly_in_quotient<F: FiniteField>(
    choice: Routes,
    a: &FieldMatrix<F>,
    v: &FieldVec<F>,
    basis: &[FieldVec<F>],
    pivot_row_of_col: &[usize],
) -> FieldPoly<F> {
    let n = v.len();
    if n == 0 {
        let z = F::zero_hint().expect("vector_minpoly_in_quotient: empty input zero");
        return FieldPoly::one_like(&z);
    }
    let zero = v.get(0).zero_like();
    // Reduce v first; if zero in the quotient, minpoly = 1.
    let (residual0, _) = reduce(choice, v, basis, pivot_row_of_col);
    if residual0.iter().all(|c| c.is_zero()) {
        return FieldPoly::one_like(&zero);
    }

    // Local "running basis" extending the input basis by the chain.
    let mut local_basis: Vec<FieldVec<F>> = basis.to_vec();
    let mut local_pivot_row_of_col: Vec<usize> = pivot_row_of_col.to_vec();
    let mut local_col_at_pivot_row: Vec<Option<usize>> = vec![None; n];
    for (j, &r) in pivot_row_of_col.iter().enumerate() {
        local_col_at_pivot_row[r] = Some(j);
    }
    let block_start = local_basis.len();
    append_to_basis(
        residual0,
        &mut local_basis,
        &mut local_col_at_pivot_row,
        &mut local_pivot_row_of_col,
    );
    let mut chain_polys: Vec<FieldPoly<F>> = vec![FieldPoly::one_like(&zero)];

    loop {
        let next_in_v = a.matvec_resolved(&local_basis[local_basis.len() - 1]);
        let (residual_next, coeffs) =
            reduce(choice, &next_in_v, &local_basis, &local_pivot_row_of_col);

        let last = chain_polys.len() - 1;
        let mut next_poly = poly_shift_x(&chain_polys[last]);
        for j in 0..chain_polys.len() {
            let alpha = coeffs[block_start + j].clone();
            if !alpha.is_zero() {
                let term = chain_polys[j].mul_scalar_resolved(&alpha);
                next_poly = next_poly.add_resolved(&term, true);
            }
        }

        if residual_next.iter().any(|c| !c.is_zero()) {
            append_to_basis(
                residual_next,
                &mut local_basis,
                &mut local_col_at_pivot_row,
                &mut local_pivot_row_of_col,
            );
            chain_polys.push(next_poly);
        } else {
            return next_poly.monic();
        }
    }
}

/// Finds a vector `u` whose minpoly in the quotient `V / span(basis)`
/// equals the minpoly of `A` acting on that quotient. Returns
/// `(u, minpoly)`.
///
/// Scans the standard basis vectors outside `span(basis)`; the lcm of
/// their quotient minpolys is the target. When no single vector attains
/// it, candidates `(u, p)` and `(v, q)` are merged into
/// `α(A) · u + β(A) · v` with `α`, `β` derived from a [`coprime_split`]
/// of `(p, q)`, which works in any characteristic.
fn find_max_minpoly_generator<F: FiniteField>(
    choice: Routes,
    a: &FieldMatrix<F>,
    basis: &[FieldVec<F>],
    pivot_row_of_col: &[usize],
    zero: &F,
) -> (FieldVec<F>, FieldPoly<F>) {
    let n = a.rows();
    debug_assert!(basis.len() < n);
    let one = zero.one_like();

    let mut candidates: Vec<(FieldVec<F>, FieldPoly<F>)> = Vec::new();
    let mut lcm_so_far: Option<FieldPoly<F>> = None;
    for i in 0..n {
        let mut e = FieldVec::<F>::zeros_from(n, zero);
        e.set(i, one.clone());
        // Skip if in span(basis).
        let (residual, _) = reduce(choice, &e, basis, pivot_row_of_col);
        if residual.iter().all(|c| c.is_zero()) {
            continue;
        }
        let p = vector_minpoly_in_quotient(choice, a, &e, basis, pivot_row_of_col);
        if let Some(prev) = &lcm_so_far {
            lcm_so_far = Some(prev.lcm(&p));
        } else {
            lcm_so_far = Some(p.clone());
        }
        candidates.push((e, p));
    }
    let target_lcm = lcm_so_far.expect("at least one canonical vector outside span(basis)");

    // Fast path: a single candidate already achieves the LCM.
    if let Some((u, p)) = candidates.iter().find(|(_, p)| p == &target_lcm) {
        return (u.clone(), p.clone());
    }

    // Greedy merge. Sort descending by minpoly degree so the seed has
    // the longest reachable annihilator.
    candidates.sort_by_key(|c| std::cmp::Reverse(c.1.degree()));
    let (mut u, mut u_min) = candidates[0].clone();
    for (v, v_min) in candidates.iter().skip(1) {
        if u_min == target_lcm {
            return (u, u_min);
        }
        // Cheap shortcut: nothing to add when v's minpoly already
        // divides u's.
        if poly_divides(v_min, &u_min) {
            continue;
        }
        // The pair (u, v) targets `lcm(u_min, v_min)`. Compute a
        // coprime split (a | u_min, b | v_min, a·b = lcm, gcd(a,b)=1)
        // and form `(u_min/a)(A)·u + (v_min/b)(A)·v` — its minpoly is
        // exactly `a · b = lcm(u_min, v_min)`, in any field.
        let (a_div, b_div) = coprime_split(&u_min, v_min);
        let alpha = poly_div_exact(&u_min, &a_div);
        let beta = poly_div_exact(v_min, &b_div);
        let u_action = poly_action_on_vector(choice, &alpha, a, &u);
        let v_action = poly_action_on_vector(choice, &beta, a, v);
        let mut combined = u_action;
        combined.axpy_resolved(choice, &one, &v_action);
        let combined_min =
            vector_minpoly_in_quotient(choice, a, &combined, basis, pivot_row_of_col);
        let new_lcm = u_min.lcm(v_min);
        // The construction guarantees `combined_min == new_lcm`. Accept
        // unconditionally if so; otherwise fall back to plain `u + v`
        // and re-verify (defensive: covers degenerate fixed points the
        // coprime split might land on for unusual `(p, q)` pairs).
        if combined_min == new_lcm {
            u = combined;
            u_min = combined_min;
        } else {
            let mut fallback = u.clone();
            fallback.axpy_resolved(choice, &one, v);
            let fb_min = vector_minpoly_in_quotient(choice, a, &fallback, basis, pivot_row_of_col);
            // Accept whichever of (combined, fallback) has higher
            // degree, breaking ties towards the LCM exactly.
            if fb_min == new_lcm
                || (fb_min.degree().unwrap_or(0) > combined_min.degree().unwrap_or(0))
            {
                u = fallback;
                u_min = fb_min;
            } else {
                u = combined;
                u_min = combined_min;
            }
        }
    }
    (u, u_min)
}

/// Returns `p(A) · v` via Horner: `((c_d · A + c_{d-1}) · A + … + c_0) · v`,
/// in `O(deg(p) · n²)` field operations.
pub(crate) fn poly_action_on_vector<F: FiniteField>(
    choice: Routes,
    p: &FieldPoly<F>,
    a: &FieldMatrix<F>,
    v: &FieldVec<F>,
) -> FieldVec<F> {
    let driver = MatvecDriver::new(a);
    poly_action_on_vector_via_driver(choice, p, &driver, v)
}

fn poly_action_on_vector_via_driver<F: FiniteField>(
    choice: Routes,
    p: &FieldPoly<F>,
    driver: &MatvecDriver<'_, F>,
    v: &FieldVec<F>,
) -> FieldVec<F> {
    let n = v.len();
    let zero: F = if n > 0 {
        v.get(0).zero_like()
    } else {
        F::zero_hint()
            .expect("poly_action_on_vector_via_driver: cannot synthesise zero for empty vector")
    };
    if p.is_zero() {
        return FieldVec::<F>::zeros_from(n, &zero);
    }
    let deg = p.degree().expect("non-zero polynomial has a degree");
    let mut acc = FieldVec::<F>::zeros_from(n, &zero);
    let lead = p.coeff(deg);
    if !lead.is_zero() {
        acc.axpy_resolved(choice, &lead, v);
    }
    for k in (0..deg).rev() {
        acc = driver.matvec(&acc);
        let ck = p.coeff(k);
        if !ck.is_zero() {
            acc.axpy_resolved(choice, &ck, v);
        }
    }
    acc
}

/// Computes a split `(a, b)` of `(p, q)` with `a | p`, `b | q` and
/// `a · b = lcm(p, q)`, coprime when the iteration converges.
///
/// Starts from `a = p`, `b = q / gcd(p, q)` and, while
/// `g = gcd(a, b) ≠ 1`, moves the `g`-saturation of one side onto the
/// other, keeping `a | p` and `b | q`. When neither move preserves
/// divisibility it returns the current split;
/// `find_max_minpoly_generator` detects that by recomputing the minpoly.
fn coprime_split<F: FiniteField>(
    p: &FieldPoly<F>,
    q: &FieldPoly<F>,
) -> (FieldPoly<F>, FieldPoly<F>) {
    let g0 = p.gcd(q);
    if g0.is_zero() || is_constant_one(&g0) {
        return (p.clone(), q.clone());
    }
    let mut a = p.clone();
    let mut b = poly_div_exact(q, &g0);

    // Defensive cap; each iteration strips one g-saturation.
    let max_iters = p.len() + q.len() + 2;
    for _ in 0..max_iters {
        let g = a.gcd(&b);
        if is_constant_one(&g) {
            return (a, b);
        }
        let g_a = saturate_with(&a, &g);
        let g_b = saturate_with(&b, &g);
        // Prefer to move the more-saturated side onto `a` (which still
        // divides `p`). If a's saturation already dominates b's, divide
        // b by g_b — the gcd shrinks, a · b shrinks too. To preserve
        // a · b = lcm we then multiply a by g_b/gcd(g_a, g_b). But
        // a · g_b/... must still divide p; verify before committing.
        let (next_a, next_b) = if g_a.degree().unwrap_or(0) >= g_b.degree().unwrap_or(0) {
            let new_b = poly_div_exact(&b, &g_b);
            // Re-add the missing g-mass to a so that a · b = lcm(p, q).
            // Required factor: g_b / gcd(g_a, g_b).
            let inter = g_a.gcd(&g_b);
            let extra = poly_div_exact(&g_b, &inter);
            let new_a_candidate = (&a * &extra).monic();
            if poly_divides(&new_a_candidate, p) {
                (new_a_candidate, new_b)
            } else {
                // Symmetric move: strip g_a from a, multiply b by g_a/inter.
                let new_a = poly_div_exact(&a, &g_a);
                let extra_b = poly_div_exact(&g_a, &inter);
                let new_b_candidate = (&b * &extra_b).monic();
                if poly_divides(&new_b_candidate, q) {
                    (new_a, new_b_candidate)
                } else {
                    // No progress possible by either move; bail out
                    // with current best-effort.
                    return (a, b);
                }
            }
        } else {
            let new_a = poly_div_exact(&a, &g_a);
            let inter = g_a.gcd(&g_b);
            let extra = poly_div_exact(&g_a, &inter);
            let new_b_candidate = (&b * &extra).monic();
            if poly_divides(&new_b_candidate, q) {
                (new_a, new_b_candidate)
            } else {
                return (a, b);
            }
        };
        a = next_a;
        b = next_b;
    }
    (a, b)
}

/// Returns the `g`-saturation of `p`: the unique divisor `s | p` with
/// `s` having the same prime support as `g` and the same valuation in
/// `p` at every prime of `g`. Computed by repeated GCD: `s_0 = gcd(p, g)`,
/// `s_{k+1} = gcd(p, s_k²)` until stable.
fn saturate_with<F: FiniteField>(p: &FieldPoly<F>, g: &FieldPoly<F>) -> FieldPoly<F> {
    let mut s = p.gcd(g);
    let max_iters = p.len() + 2;
    for _ in 0..max_iters {
        let s_sq = &s * &s;
        let next = p.gcd(&s_sq);
        if next == s {
            return s;
        }
        s = next;
    }
    s
}

/// Returns the monic associate of `numer / denom`; `denom` must divide
/// `numer` (debug-asserted).
fn poly_div_exact<F: FiniteField>(numer: &FieldPoly<F>, denom: &FieldPoly<F>) -> FieldPoly<F> {
    let (q, r) = numer.div_rem(denom);
    debug_assert!(
        r.is_zero(),
        "poly_div_exact: caller-supplied denom must divide numer exactly"
    );
    q.monic()
}

fn is_constant_one<F: FiniteField>(p: &FieldPoly<F>) -> bool {
    p.degree() == Some(0) && p.coeff(0).is_one()
}

/// Returns `x · p(x)` (degree increased by one).
fn poly_shift_x<F: FiniteField>(p: &FieldPoly<F>) -> FieldPoly<F> {
    if p.is_zero() {
        return p.clone();
    }
    let mut coeffs: Vec<F> = Vec::with_capacity(p.len() + 1);
    let zero = p.iter().next().unwrap().zero_like();
    coeffs.push(zero);
    for c in p.iter() {
        coeffs.push(c.clone());
    }
    FieldPoly::new(coeffs)
}

/// Reduces a vector `v` against a running basis whose columns have
/// been row-reduced into pivot positions. Returns `(residual, coeffs)`
/// such that `v = Σ coeffs[j] · basis[j] + residual`, with `residual`
/// having zeros at every pivot row of `basis`.
///
/// The basis is not triangular: column `j` carries a single pivot row
/// `pivot_row_of_col[j]` that may be anywhere in `[0, n)`.
fn reduce<F: FiniteField>(
    choice: Routes,
    v: &FieldVec<F>,
    basis: &[FieldVec<F>],
    pivot_row_of_col: &[usize],
) -> (FieldVec<F>, Vec<F>) {
    reduce_with_pivot_inverses(choice, v.as_slice(), basis, pivot_row_of_col, None)
}

/// [`reduce`] with the inverses of the pivot values supplied, one per
/// column, when the caller caches them; `None` inverts each pivot it uses.
pub(crate) fn reduce_with_pivot_inverses<F: FiniteField>(
    choice: Routes,
    v: &[F],
    basis: &[FieldVec<F>],
    pivot_row_of_col: &[usize],
    pivot_inverses: Option<&[F]>,
) -> (FieldVec<F>, Vec<F>) {
    let n = v.len();
    let zero: F = if n > 0 {
        v[0].zero_like()
    } else if let Some(z) = F::zero_hint() {
        z
    } else {
        return (FieldVec::<F>::new(), Vec::new());
    };
    let mut residual = FieldVec::from(clone_slice(v, 0));
    let mut coeffs: Vec<F> = vec![zero.clone(); basis.len()];
    for (j, col) in basis.iter().enumerate() {
        let r = pivot_row_of_col[j];
        let v_at_r = residual.get(r).clone();
        if v_at_r.is_zero() {
            continue;
        }
        let factor = match pivot_inverses {
            Some(inverses) => v_at_r * &inverses[j],
            None => {
                v_at_r
                    * col
                        .get(r)
                        .inv()
                        .expect("reduce: pivot value must be non-zero by construction")
            }
        };
        let neg_factor = zero.clone() - factor.clone();
        // The designated pivot can follow another nonzero entry.
        let first = col.as_slice()[..r]
            .iter()
            .position(|x| !x.is_zero())
            .unwrap_or(r);
        FieldVec::axpy_slices_resolved(
            choice,
            &mut residual.as_mut_slice()[first..],
            &neg_factor,
            &col.as_slice()[first..],
        );
        coeffs[j] = factor;
    }
    (residual, coeffs)
}

/// Appends a fresh column to the running basis, using the first non-
/// zero row not yet covered by an existing pivot as the new pivot row.
fn append_to_basis<F: FiniteField>(
    column: FieldVec<F>,
    basis: &mut Vec<FieldVec<F>>,
    col_at_pivot_row: &mut [Option<usize>],
    pivot_row_of_col: &mut Vec<usize>,
) {
    record_basis_pivot(&column, col_at_pivot_row, pivot_row_of_col);
    basis.push(column);
}

fn record_basis_pivot<F: FiniteField>(
    column: &FieldVec<F>,
    col_at_pivot_row: &mut [Option<usize>],
    pivot_row_of_col: &mut Vec<usize>,
) -> usize {
    let n = column.len();
    let mut pivot_row: Option<usize> = None;
    for (r, slot) in col_at_pivot_row.iter().enumerate().take(n) {
        if !column.get(r).is_zero() && slot.is_none() {
            pivot_row = Some(r);
            break;
        }
    }
    let pr = pivot_row.expect(
        "append_to_basis: residual was reported non-zero but no fresh pivot \
         row exists; this is an invariant violation in the reduction loop",
    );
    col_at_pivot_row[pr] = Some(pivot_row_of_col.len());
    pivot_row_of_col.push(pr);
    pr
}

fn charpoly_dispatch<F: FiniteField>(choice: Routes, a: &FieldMatrix<F>) -> FieldPoly<F> {
    let (m, n) = a.shape();
    assert_eq!(
        m, n,
        "FieldMatrix::charpoly: input must be square (got {}×{})",
        m, n
    );

    if let Some(p) = wiedemann_full_degree_charpoly(choice, a) {
        return p;
    }
    a.charpoly_cubic_dispatch(choice)
}

/// Runs the Keller–Gehrig Las-Vegas worker up to [`KG_MAX_RETRIES`]
/// times with seeds derived from `base_seed`. Returns the first
/// successful charpoly that satisfies the Cayley–Hamilton check, or
/// `None` if every attempt failed.
fn keller_gehrig_charpoly<F: FiniteField>(
    choice: Routes,
    a: &FieldMatrix<F>,
    base_seed: u64,
    resolve_product: impl FnOnce() -> SchurProduct,
) -> Option<FieldPoly<F>> {
    let (m, n) = a.shape();
    assert_eq!(
        m, n,
        "FieldMatrix::charpoly_keller_gehrig: input must be square (got {m}×{n})",
    );

    if n == 0 {
        // Empty product; `None` when the field has no static zero.
        let zero = F::zero_hint()?;
        return Some(FieldPoly::one_like(&zero));
    }
    if n == 1 {
        // charpoly = x − A[0,0].
        let zero = a.get(0, 0).zero_like();
        let one = zero.one_like();
        let neg_a00 = zero - a.get(0, 0);
        return Some(FieldPoly::new(vec![neg_a00, one]));
    }

    let product = resolve_product();
    for retry in 0..KG_MAX_RETRIES {
        let seed = base_seed.wrapping_add(retry as u64);
        if let Some(p) = keller_gehrig_attempt(choice, a, seed, product) {
            return Some(p);
        }
    }
    None
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static KELLER_GEHRIG_ATTEMPTS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

/// One Keller–Gehrig attempt with the given seed.
///
/// Returns `None` when the seeded vector `v` is not cyclic for `A`, and
/// `Some(p)` only after verifying `p.eval_at_matrix(A) == 0`.
fn keller_gehrig_attempt<F: FiniteField>(
    choice: Routes,
    a: &FieldMatrix<F>,
    seed: u64,
    product: SchurProduct,
) -> Option<FieldPoly<F>> {
    #[cfg(test)]
    KELLER_GEHRIG_ATTEMPTS.with(|attempts| attempts.set(attempts.get() + 1));
    let n = a.rows();
    debug_assert!(n >= 2, "n ∈ {{0, 1}} should have been short-circuited");
    let zero: F = a.get(0, 0).zero_like();
    let one: F = zero.one_like();

    // Step 1: seeded `v`.
    let v = seeded_projection_vector(&mut { seed }, n, &zero);

    // Step 2: build K = [v | A·v | … | A^{n-1}·v] by repeated squaring.
    // Loop invariant: `cols` columns of `K` are populated and
    // `b == A^cols`.
    let mut k_mat = FieldMatrix::<F>::new(n, 1, zero.clone());
    for r in 0..n {
        k_mat.set(r, 0, v.get(r).clone());
    }
    let mut b = a.clone();
    let mut cols = 1usize;
    while cols < n {
        let new_cols = (2 * cols).min(n);
        let rhs_cols = new_cols - cols;
        let mut new_k = FieldMatrix::<F>::new(n, new_cols, zero.clone());
        for i in 0..n {
            for j in 0..cols {
                new_k.set(i, j, k_mat.get(i, j));
            }
        }
        // Build the right half = B · K[:, 0..rhs_cols].
        if rhs_cols > 0 {
            let k_prefix = k_mat.submat(.., 0..rhs_cols);
            let mut prod = FieldMatrix::<F>::new(n, rhs_cols, zero.clone());
            crate::field::matrix::gemm_into_view(choice, &b, &k_prefix, prod.submat_mut(.., ..));
            for i in 0..n {
                for j in 0..rhs_cols {
                    new_k.set(i, cols + j, prod.get(i, j));
                }
            }
        }
        k_mat = new_k;
        cols = new_cols;
        if cols < n {
            b = crate::field::matrix::gemm_nonempty_resolved(choice, &b, &b, None);
        }
    }
    debug_assert_eq!(k_mat.cols(), n);

    // Step 3: w = A^n · v = A · K[:, n−1].
    let last_col = {
        let mut col = FieldVec::<F>::zeros_from(n, &zero);
        for r in 0..n {
            col.set(r, k_mat.get(r, n - 1));
        }
        col
    };
    let w = a.matvec_resolved(&last_col);

    // Step 4: solve K · y = w. `None` ⇒ K is rank-deficient ⇒ `v` is
    // not cyclic.
    let y = k_mat.solve_with_product(choice, &w, product)?;

    // Step 5: charpoly = x^n − y_{n−1} x^{n−1} − … − y_0. The relation
    // `A · K[:, n−1] = K · y` rearranges to
    // `(A^n − Σ y_k A^k) · v = 0`, and on a cyclic vector this lifts
    // to the matrix identity itself.
    let mut coeffs: Vec<F> = Vec::with_capacity(n + 1);
    for i in 0..n {
        coeffs.push(zero.clone() - y.get(i).clone());
    }
    coeffs.push(one.clone());
    let cp = FieldPoly::new(coeffs);

    let pa = cp.eval_at_matrix_dispatch(choice, a);
    for i in 0..n {
        for j in 0..n {
            if !pa.get(i, j).is_zero() {
                return None;
            }
        }
    }
    // A candidate that is not monic of degree `n` is a failed attempt.
    if cp.degree() != Some(n) {
        return None;
    }
    if !cp.leading_coeff().map(|c| c.is_one()).unwrap_or(false) {
        return None;
    }
    Some(cp)
}

/// Las-Vegas attempts of the scalar Wiedemann path before
/// [`minpoly_dispatch`] falls back to [`cyclic_lcm_minpoly`].
const WIEDEMANN_MAX_RETRIES: usize = 8;

/// Default seed for the Wiedemann minpoly dispatch.
const WIEDEMANN_DEFAULT_SEED: u64 = 0x5769_6564_656D_616E; // ASCII "Wiedeman"

/// Berlekamp–Massey (`@/citation/Massey1969`) over an arbitrary
/// `FiniteField`.
///
/// Returns the monic annihilator `L(x) = x^d − c_1 x^{d-1} − … − c_d` of
/// the shortest linear recurrence satisfied by `s`:
///
/// ```text
/// s[k] = c_1 s[k-1] + c_2 s[k-2] + … + c_d s[k-d]   for k ≥ d
/// ```
///
/// `L` is the reversal of the connection polynomial
/// `C(x) = 1 − c_1 x − … − c_d x^d`.
///
/// # Panics
///
/// Panics on an empty sequence over a field without a static zero.
///
/// # Complexity
///
/// `O(len²)` field operations for a sequence of length `len`.
pub(crate) fn berlekamp_massey<F: FiniteField>(s: &[F]) -> FieldPoly<F> {
    let Some(first) = s.first() else {
        let zero = F::zero_hint().unwrap_or_else(|| {
            panic!(
                "berlekamp_massey: empty sequence over runtime-context field has no zero witness"
            )
        });
        return FieldPoly::one_like(&zero);
    };
    let mut bm = BerlekampMassey::new(first.zero_like());
    for term in s {
        bm.push(term.clone());
    }
    bm.annihilator()
}

/// Berlekamp–Massey state over the terms pushed so far, so a Krylov
/// sequence can stop as soon as its recurrence is certified.
struct BerlekampMassey<F: FiniteField> {
    zero: F,
    terms: Vec<F>,
    /// Connection polynomial `C(x) = 1 + c[1] x + …`, ascending.
    c: Vec<F>,
    /// `C` before the last length change, and the discrepancy there.
    b: Vec<F>,
    b_scalar: F,
    /// Linear complexity `L` of the terms so far.
    ell: usize,
    /// Shift of `b` against `c`.
    m: usize,
    /// Consecutive zero discrepancies ending at the last term.
    zero_run: usize,
    /// `s[n-1], …, s[n-L]`, the reversed window of the discrepancy.
    window: Vec<F>,
}

impl<F: FiniteField> BerlekampMassey<F> {
    fn new(zero: F) -> Self {
        let one = zero.one_like();
        Self {
            terms: Vec::new(),
            c: vec![one.clone()],
            b: vec![one.clone()],
            b_scalar: one,
            ell: 0,
            m: 1,
            zero_run: 0,
            window: Vec::new(),
            zero,
        }
    }

    fn push(&mut self, term: F) {
        let n = self.terms.len();
        self.terms.push(term);
        // d = s[n] + Σ_{j=1}^{L} c[j] s[n-j], one delayed reduction.
        let k = self.ell.min(self.c.len() - 1);
        let d = if k == 0 {
            self.terms[n].clone()
        } else {
            self.window.clear();
            self.window
                .extend(self.terms[n - k..n].iter().rev().cloned());
            crate::field::vec::dot_product_slices(&self.c[1..=k], &self.window, &self.zero)
                + &self.terms[n]
        };
        if d.is_zero() {
            self.m += 1;
            self.zero_run += 1;
            return;
        }
        self.zero_run = 0;
        // C ← C − (d / b) x^m B.
        let factor = d.clone()
            * self
                .b_scalar
                .inv()
                .expect("berlekamp_massey: b_scalar must be invertible");
        let lengthen = 2 * self.ell <= n;
        let previous = lengthen.then(|| clone_slice(&self.c, 0));
        let need = self.m + self.b.len();
        if self.c.len() < need {
            self.c.resize(need, self.zero.clone());
        }
        for (slot, bi) in self.c[self.m..].iter_mut().zip(&self.b) {
            *slot = slot.clone() - factor.clone() * bi;
        }
        if let Some(previous) = previous {
            self.b = previous;
            self.b_scalar = d;
            self.ell = n + 1 - self.ell;
            self.m = 1;
        } else {
            self.m += 1;
        }
    }

    fn early_offer(&self, n: usize, delta: usize, early: EarlyStop) -> bool {
        let ell = self.linear_complexity();
        (ell > 0 || early == EarlyStop::Abandon)
            && ell < n
            && self.zero_run >= delta
            && 2 * ell + delta <= self.len()
    }

    fn linear_complexity(&self) -> usize {
        self.ell
    }

    fn len(&self) -> usize {
        self.terms.len()
    }

    /// The monic annihilator `x^L C(1/x)` of the terms so far.
    fn annihilator(&self) -> FieldPoly<F> {
        let deg = self.ell;
        let annihilator: Vec<F> = (0..=deg)
            .map(|k| self.c.get(deg - k).unwrap_or(&self.zero).clone())
            .collect();
        FieldPoly::new(annihilator).monic()
    }
}

/// Confidence margin `b` of the early-stop window that [`minpoly_route`] reports.
///
/// A window `δ` of zero discrepancies the true
/// recurrence does not explain has heuristic probability `q^(-δ)`, and `δ`
/// is the smallest with `2^(h δ) ≥ 2^b · 2^⌊log₂ n⌋ · 2` for the
/// cardinality hint `h`. The margin of one bit bounds a premature offer by
/// about `1 / (2n)`. [`OfferWindow`] selects an explicit window.
pub const MINPOLY_EARLY_STOP_BITS: usize = 1;

/// The arm of [`FieldMatrix::minpoly`] at a given field and order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MinpolyArm {
    /// `2^h > n` for the cardinality hint `h`: scalar Wiedemann, with a
    /// second projection for candidates below degree `n`, then the
    /// multi-seed path.
    ScalarWiedemann,
    /// The field's extension-field Wiedemann hook when it has one, then
    /// multi-seed Wiedemann and the Krylov cyclic decomposition.
    MultiSeed,
}

/// The [`FieldMatrix::minpoly`] route at a given field and order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MinpolyRoute {
    /// The arm the dispatcher tries first.
    pub arm: MinpolyArm,
    /// Zero discrepancies in a row after which a Krylov sequence offers its
    /// Berlekamp–Massey polynomial for certification.
    pub early_stop_window: usize,
}

/// Reports the [`FieldMatrix::minpoly`] route over `F` at order `n`.
///
/// The early-stop window is the smallest `δ ≥ 1` with
/// `h δ ≥ ⌊log₂ n⌋ + 1 + b`, for the cardinality hint `h` (`h = 1` without
/// one) and [`MINPOLY_EARLY_STOP_BITS`] as `b`.
#[must_use]
pub fn minpoly_route<F: FiniteField>(n: usize) -> MinpolyRoute {
    let hint = F::cardinality_log2_hint();
    let gate = n >= 2 && hint.is_some_and(|log_q| log_q > 63 || (1u64 << log_q) > n as u64);
    let h = hint.unwrap_or(1).max(1) as usize;
    let order_bits = (usize::BITS - n.leading_zeros()) as usize;
    let bits = MINPOLY_EARLY_STOP_BITS;
    MinpolyRoute {
        arm: if gate {
            MinpolyArm::ScalarWiedemann
        } else {
            MinpolyArm::MultiSeed
        },
        early_stop_window: order_bits.saturating_add(bits).div_ceil(h).max(1),
    }
}

/// [`MinpolyRoute::early_stop_window`] under the choice of one call.
fn offer_window<F: FiniteField>(choice: Routes, n: usize) -> usize {
    match choice.krylov_offer {
        OfferWindow::Automatic => minpoly_route::<F>(n).early_stop_window,
        OfferWindow::After(zeros) => zeros.get(),
    }
}

/// Outcome of [`krylov_sequence`].
enum KrylovSequence<F: FiniteField> {
    /// An early Berlekamp–Massey polynomial that passed [`annihilates`]:
    /// the minimal polynomial of `A`.
    Certified(FieldPoly<F>),
    /// The Berlekamp–Massey polynomial of all `2n + 1` terms, a divisor of
    /// the minimal polynomial.
    Full(FieldPoly<F>),
    /// The sequence stopped at an early offer under [`EarlyStop::Abandon`].
    Abandoned,
}

/// What [`krylov_sequence`] does at its first early offer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EarlyStop {
    /// No offer: the sequence runs to full length.
    Off,
    /// Certify the offer with [`annihilates`] and stop when it passes.
    Certify,
    /// Stop without a polynomial: the caller wants only a generator of
    /// degree `n`, which an offer below `n` makes unlikely.
    Abandon,
}

/// Runs Berlekamp–Massey on `s_k = ⟨v, A^k · u⟩`, `k ≤ 2n`.
///
/// Unless `early` is [`EarlyStop::Off`], the first time the last
/// [`MinpolyRoute::early_stop_window`] discrepancies are zero, `2L + δ`
/// terms are in and `0 < L < n`, the current polynomial `q` is offered.
/// [`EarlyStop::Certify`] sends `q` to [`annihilates`]; when it passes, the
/// sequence stops. That stop is sound: the sequence's minimal generator `g`
/// divides `minpoly(A)` and has degree at least the prefix's linear
/// complexity `L = deg q`, while `q(A) = 0` makes `q` a multiple of
/// `minpoly(A)`; so `q = minpoly(A)`. A failed offer costs the certificate
/// and the sequence runs to full length. [`EarlyStop::Abandon`] returns
/// [`KrylovSequence::Abandoned`] at the offer, and also at `L = 0`, so a
/// zero projection stops after `δ` terms.
fn krylov_sequence<F: FiniteField>(
    choice: Routes,
    driver: &MatvecDriver<'_, F>,
    u: FieldVec<F>,
    v: &FieldVec<F>,
    early: EarlyStop,
    mut on_rejected_offer: impl FnMut(FieldPoly<F>),
) -> KrylovSequence<F> {
    let n = driver.rows;
    let seq_len = 2 * n + 1;
    let mut bm = BerlekampMassey::new(u.get(0).zero_like());
    let delta = offer_window::<F>(choice, n);
    let mut offered = early == EarlyStop::Off;
    let mut offer = |bm: &BerlekampMassey<F>| {
        if early == EarlyStop::Abandon {
            return Some(KrylovSequence::Abandoned);
        }
        let q = bm.annihilator();
        if annihilates(choice, &q, driver, true) {
            return Some(KrylovSequence::Certified(q));
        }
        on_rejected_offer(q);
        None
    };
    let mut terms = Projection::new(driver, u, v);
    let mut k = 0;
    while k < seq_len && !terms.declined() {
        bm.push(terms.next_term());
        k += 1;
        if !offered && bm.early_offer(n, delta, early) {
            offered = true;
            if let Some(stop) = offer(&bm) {
                return stop;
            }
        }
    }
    // The push-and-offer step is written out twice: as a closure it stays out of line.
    let (rest, mut cur) = (seq_len - k, terms.u);
    if rest > 0 {
        cur = driver.matvec(&cur);
        bm.push(v.dot_resolved(&cur));
        if !offered && bm.early_offer(n, delta, early) {
            offered = true;
            if let Some(stop) = offer(&bm) {
                return stop;
            }
        }
        for _ in 1..rest {
            cur = driver.matvec(&cur);
            bm.push(v.dot_resolved(&cur));
            if !offered && bm.early_offer(n, delta, early) {
                offered = true;
                if let Some(stop) = offer(&bm) {
                    return stop;
                }
            }
        }
    }
    KrylovSequence::Full(bm.annihilator())
}

/// The first `len` terms `⟨v, A^k u⟩`, fused where the driver fuses.
fn projection_terms<F: FiniteField>(
    driver: &MatvecDriver<'_, F>,
    u: FieldVec<F>,
    v: &FieldVec<F>,
    len: usize,
) -> Vec<F> {
    let mut seq = Vec::with_capacity(len);
    let mut terms = Projection::new(driver, u, v);
    while seq.len() < len && !terms.declined() {
        seq.push(terms.next_term());
    }
    // One-sided from the declined product on.
    let mut cur = terms.u;
    for _ in seq.len()..len {
        cur = driver.matvec(&cur);
        seq.push(v.dot_resolved(&cur));
    }
    seq
}

/// Draws a Wiedemann projection vector of length `n` from `state`: each
/// entry is zero or a small multiple of one, and the vector is non-zero.
pub(crate) fn seeded_projection_vector<F: FiniteField>(
    state: &mut u64,
    n: usize,
    zero: &F,
) -> FieldVec<F> {
    let one = zero.one_like();
    let mut v = FieldVec::<F>::zeros_from(n, zero);
    for i in 0..n {
        let count = (splitmix64(state) & 0x3F) as u32;
        if (splitmix64(state) & 1) == 1 {
            let mut acc = zero.clone();
            for bit in (0..u32::BITS - count.leading_zeros()).rev() {
                acc += acc.clone();
                if count & (1 << bit) != 0 {
                    acc += &one;
                }
            }
            v.set(i, acc);
        }
    }
    if v.iter().all(|c| c.is_zero()) {
        v.set(0, one);
    }
    v
}

/// A degree-`n` scalar generator divides the characteristic polynomial
/// and therefore equals it. A packed medium-prime matrix can first supply
/// that sequence through the companion of a block Krylov basis. Both
/// projections test for early abandonment while advancing the original matrix.
fn wiedemann_full_degree_charpoly<F: FiniteField>(
    choice: Routes,
    a: &FieldMatrix<F>,
) -> Option<FieldPoly<F>> {
    let n = a.rows();
    if n < 2 || minpoly_route::<F>(n).arm != MinpolyArm::ScalarWiedemann {
        return None;
    }
    let zero: F = a.get(0, 0).zero_like();
    if zero.extension_degree() != 1 {
        return None;
    }
    #[cfg(all(feature = "simd", not(verify_lean)))]
    {
        let k = block_krylov::width(n, choice.krylov_width.value().unwrap_or(0));
        if let Some(p) = block_krylov::full_degree(choice, a, k) {
            return Some(p);
        }
    }
    let mut state = WIEDEMANN_DEFAULT_SEED;
    let u = seeded_projection_vector(&mut state, n, &zero);
    let v = seeded_projection_vector(&mut state, n, &zero);
    match krylov_sequence(
        choice,
        &MatvecDriver::new(a),
        u,
        &v,
        EarlyStop::Abandon,
        |_| {},
    ) {
        // A generator of `⟨v, A^k u⟩` divides minpoly(A), which divides
        // charpoly(A); degree `n` makes all three equal.
        KrylovSequence::Full(p) if p.degree() == Some(n) => Some(p),
        _ => None,
    }
}

/// One scalar Wiedemann minpoly attempt with the given seed.
///
/// Runs Berlekamp–Massey on `s_k = ⟨v, A^k · u⟩`, `k = 0..=2n`, for
/// seeded `u`, `v`, through [`krylov_sequence`] with early termination
/// when `packed`. When `packed`, a full-length candidate of degree `n` is
/// accepted at once. Any other full-length candidate is accepted only if it
/// satisfies the recurrence on a second projection `⟨v', A^k · u'⟩` and
/// passes [`annihilates`]. Returns `None` on any failure.
///
/// Costs `O(n³)` field operations, plus the certificate when the
/// candidate has degree `d < n`.
fn wiedemann_minpoly_attempt<F: FiniteField>(
    choice: Routes,
    a: &FieldMatrix<F>,
    seed: u64,
    packed: bool,
) -> Option<FieldPoly<F>> {
    let n = a.rows();
    debug_assert!(
        n >= 2,
        "n ∈ {{0, 1}} should be short-circuited by the caller"
    );
    let zero: F = a.get(0, 0).zero_like();

    let mut state = seed;
    let u = seeded_projection_vector(&mut state, n, &zero);
    let v = seeded_projection_vector(&mut state, n, &zero);

    let driver = MatvecDriver::with_packing(a, packed);
    let early = if packed {
        EarlyStop::Certify
    } else {
        EarlyStop::Off
    };
    let candidate = match krylov_sequence(choice, &driver, u, &v, early, |_| {}) {
        KrylovSequence::Certified(q) => return Some(q),
        KrylovSequence::Full(p) => p,
        KrylovSequence::Abandoned => unreachable!("EarlyStop::Abandon is not requested"),
    };

    // The minpoly has degree ≤ n.
    if candidate.degree().map(|d| d > n).unwrap_or(true) {
        return None;
    }
    // A generator of degree n of this projection divides minpoly(A) of
    // degree ≤ n, so it is minpoly(A); no second projection is needed.
    if packed && candidate.degree() == Some(n) {
        return Some(candidate);
    }

    // Recurrence check on a second projection: the true minpoly satisfies
    // `sum_{j=0}^{d} m_j s'_{k+j} == 0` for every window `k`.
    let d = candidate.degree().unwrap_or(0);
    let u_prime = seeded_projection_vector(&mut state, n, &zero);
    let v_prime = seeded_projection_vector(&mut state, n, &zero);
    let seq_len_v = 2 * n + 1;
    let seq_v = projection_terms(&driver, u_prime, &v_prime, seq_len_v);
    for k in 0..seq_len_v.saturating_sub(d + 1) {
        let mut acc = zero.clone();
        for j in 0..=d {
            let mj = candidate.coeff(j);
            acc += mj * seq_v[k + j].clone();
        }
        if !acc.is_zero() {
            return None; // Candidate is a proper divisor — retry.
        }
    }

    // Berlekamp–Massey on at least 2n terms gives a divisor of minpoly(A),
    // so the verifier's degree-n shortcut is sound here.
    if !annihilates(choice, &candidate, &driver, packed) {
        return None;
    }

    Some(candidate)
}

/// Returns whether `p(A) = 0`, deterministically; see [`annihilates`].
///
/// `_seed` is unused.
pub(crate) fn poly_annihilates_a_lasvegas<F: FiniteField>(
    choice: Routes,
    p: &FieldPoly<F>,
    a: &FieldMatrix<F>,
    _seed: u64,
) -> bool {
    annihilates(choice, p, &MatvecDriver::new(a), true)
}

/// Returns whether `p(A) = 0` for the matrix behind `driver`,
/// deterministically.
///
/// `deg(p) == n` is accepted without evaluation, which is sound only for
/// `p` constructed as a divisor of `minpoly(A)`: then `p = charpoly(A)`.
/// With `generators` and a monic `p`, [`annihilates_on_generators`]
/// decides. Otherwise `p(A) · e_i` is evaluated for every standard basis
/// vector, `O(deg(p) · n³)` field operations in the worst case.
fn annihilates<F: FiniteField>(
    choice: Routes,
    p: &FieldPoly<F>,
    driver: &MatvecDriver<'_, F>,
    generators: bool,
) -> bool {
    let n = driver.rows;
    if n == 0 || p.degree() == Some(n) {
        return true;
    }
    if generators && p.leading_coeff().is_some_and(FiniteField::is_one) {
        return annihilates_on_generators(choice, p, driver).is_some();
    }
    let zero: F = driver.a.get(0, 0).zero_like();
    let one: F = zero.one_like();
    for i in 0..n {
        let mut e_i = FieldVec::<F>::zeros_from(n, &zero);
        e_i.set(i, one.clone());
        let pe = poly_action_on_vector_via_driver(choice, p, driver, &e_i);
        if pe.iter().any(|c| !c.is_zero()) {
            return false;
        }
    }
    true
}

/// Decides `p(A) = 0` for a monic `p` of degree `d` on a generating set of
/// `F^n` as an `F[A]`-module. Returns the number of generators tested when
/// `p(A) = 0`, `None` otherwise.
///
/// The certificate is exact: `p(A)` commutes with `A`, so `p(A) e_i = 0`
/// gives `p(A) A^k e_i = A^k p(A) e_i = 0`, and `p(A)` vanishing on
/// generators whose chains span `F^n` proves `p(A) = 0`.
///
/// Scans `e_0, e_1, …`. A vector outside the span `W` of the accepted
/// chains is tested by `p(A) e_i = 0` from its chain
/// `e_i, A e_i, …, A^d e_i`, through the packed matrix-vector product, and
/// the chain's first `d` vectors extend `W` up to the first one already in
/// it. Since `p` is monic, an accepted chain closes under `A`; the scan
/// ends when `W = F^n`.
///
/// # Complexity
///
/// `d` matrix-vector products per tested vector, at most `n · d` and `n`
/// for a matrix with `n / d` cyclic blocks of degree `d`; one reduction
/// against `W` per scanned and per added vector, through the field's basis
/// reducer when it has one.
fn annihilates_on_generators<F: FiniteField>(
    choice: Routes,
    p: &FieldPoly<F>,
    driver: &MatvecDriver<'_, F>,
) -> Option<usize> {
    let n = driver.rows;
    let d = p.degree().expect("a monic polynomial has a degree");
    let zero = p.coeff(d).zero_like();
    let one = zero.one_like();
    let mut reducer: Option<Box<dyn BasisReducer<F> + '_>> = F::try_make_basis_reducer(choice, n);
    let mut basis: Vec<FieldVec<F>> = Vec::with_capacity(n);
    let mut col_at_pivot_row: Vec<Option<usize>> = vec![None; n];
    let mut pivot_row_of_col: Vec<usize> = Vec::with_capacity(n);
    let mut generators = 0;
    let residual_of = |v: &FieldVec<F>,
                       basis: &[FieldVec<F>],
                       pivot_row_of_col: &[usize],
                       reducer: &Option<Box<dyn BasisReducer<F> + '_>>|
     -> FieldVec<F> {
        match reducer {
            Some(pb) => FieldVec::from(pb.reduce(v.as_slice(), pivot_row_of_col).0),
            None => reduce(choice, v, basis, pivot_row_of_col).0,
        }
    };
    for i in 0..n {
        if pivot_row_of_col.len() == n {
            break;
        }
        let mut e_i = FieldVec::<F>::zeros_from(n, &zero);
        e_i.set(i, one.clone());
        let first = residual_of(&e_i, &basis, &pivot_row_of_col, &reducer);
        if first.iter().all(FiniteField::is_zero) {
            continue;
        }
        generators += 1;
        let mut chain: Vec<FieldVec<F>> = Vec::with_capacity(d);
        let mut acc = FieldVec::<F>::zeros_from(n, &zero);
        let mut w = e_i;
        for k in 0..d {
            let ck = p.coeff(k);
            if !ck.is_zero() {
                acc.axpy_resolved(choice, &ck, &w);
            }
            let next = driver.matvec(&w);
            chain.push(w);
            w = next;
        }
        acc.axpy_resolved(choice, &one, &w);
        if acc.iter().any(|c| !c.is_zero()) {
            return None;
        }
        let mut residual = Some(first);
        for v in &chain {
            let r = residual
                .take()
                .unwrap_or_else(|| residual_of(v, &basis, &pivot_row_of_col, &reducer));
            if r.iter().all(FiniteField::is_zero) {
                break;
            }
            let pivot = record_basis_pivot(&r, &mut col_at_pivot_row, &mut pivot_row_of_col);
            // A field reducer keeps its own representation of the column.
            if let Some(pb) = reducer.as_mut() {
                pb.push_col_with_pivot_row(r.as_slice(), pivot);
            } else {
                basis.push(r);
            }
        }
    }
    Some(generators)
}

/// Multi-seed scalar Wiedemann minpoly path, valid in any finite field.
///
/// Accumulates the lcm of the Berlekamp–Massey outputs for
/// `s_k = ⟨v, A^k u_i⟩` over the seeds `u_i` (`e_0`, `e_{n-1}`,
/// `e_{n/2}`, then seeded vectors), with a fresh seeded `v` per seed; the
/// first seed's sequence terminates early when `packed`
/// ([`krylov_sequence`]). `O(seeds · n³)` field operations plus the
/// [`annihilates`] checks.
///
/// Returns `Some(p)` once the lcm passes that check, `None` if it never
/// does within `MAX_SEEDS` seeds.
fn multi_seed_wiedemann_minpoly<F: FiniteField>(
    choice: Routes,
    a: &FieldMatrix<F>,
    driver: &MatvecDriver<'_, F>,
    seed_base: u64,
    packed: bool,
) -> Option<FieldPoly<F>> {
    let n = a.rows();
    if n == 0 {
        let zero = F::zero_hint()?;
        return Some(FieldPoly::one_like(&zero));
    }
    if n == 1 {
        // 1×1 matrix [a]: minpoly = x − a.
        let zero = a.get(0, 0).zero_like();
        let one = zero.one_like();
        let neg_a = zero.clone() - a.get(0, 0);
        return Some(FieldPoly::new(vec![neg_a, one]));
    }

    let zero: F = a.get(0, 0).zero_like();
    let one: F = zero.one_like();

    let mut state = seed_base;
    let mut lcm_so_far = FieldPoly::one_like(&zero);

    // The canonical extremes cover upper- and lower-Jordan inputs.
    const MAX_SEEDS: usize = 16;
    for attempt in 0..MAX_SEEDS {
        let u = match attempt {
            0 => {
                let mut e = FieldVec::<F>::zeros_from(n, &zero);
                e.set(0, one.clone());
                e
            }
            1 => {
                let mut e = FieldVec::<F>::zeros_from(n, &zero);
                e.set(n - 1, one.clone());
                e
            }
            2 if n >= 2 => {
                let mut e = FieldVec::<F>::zeros_from(n, &zero);
                e.set(n / 2, one.clone());
                e
            }
            _ => seeded_projection_vector(&mut state, n, &zero),
        };
        let v = seeded_projection_vector(&mut state, n, &zero);

        // BM yields a divisor of the minimal polynomial of A acting on u.
        let early = if packed && attempt == 0 {
            EarlyStop::Certify
        } else {
            EarlyStop::Off
        };
        let p = match krylov_sequence(choice, driver, u, &v, early, |_| {}) {
            KrylovSequence::Certified(q) => return Some(q),
            KrylovSequence::Full(p) => p,
            KrylovSequence::Abandoned => unreachable!("EarlyStop::Abandon is not requested"),
        };
        if p.degree().map(|d| d > n).unwrap_or(true) {
            continue;
        }
        lcm_so_far = lcm_so_far.lcm(&p);

        // Early-exit: when lcm has degree n, it must equal minpoly (since
        // minpoly divides charpoly which has degree n). Verify and return.
        if lcm_so_far.degree() == Some(n) && annihilates(choice, &lcm_so_far, driver, packed) {
            return Some(lcm_so_far);
        }
        // Below degree `n` the check is a full basis sweep, so it runs
        // on every fourth seed only.
        if attempt >= 3 && attempt % 4 == 3 && annihilates(choice, &lcm_so_far, driver, packed) {
            return Some(lcm_so_far);
        }
    }
    if annihilates(choice, &lcm_so_far, driver, packed) {
        return Some(lcm_so_far);
    }
    None
}

/// Returns the minimal polynomial of `A`, trying in order: multi-seed
/// Wiedemann; the lcm of the [`cyclic_decomposition`] block polynomials
/// of `A`; the same for `Aᵀ`; multi-seed Wiedemann on a second seed
/// stream. Each candidate is accepted only by [`annihilates`]. `packed`
/// is passed to every arm.
///
/// # Panics
///
/// Panics if every arm fails, and on a `0×0` matrix over a field without
/// a static zero.
fn cyclic_lcm_minpoly<F: FiniteField>(
    choice: Routes,
    a: &FieldMatrix<F>,
    packed: bool,
) -> FieldPoly<F> {
    let n = a.rows();
    if n == 0 {
        let zero = F::zero_hint().expect(
            "cyclic_lcm_minpoly: cannot synthesise the constant-1 polynomial \
             for a 0×0 matrix over a runtime-context field; use F: ConstField",
        );
        return FieldPoly::one_like(&zero);
    }
    let zero: F = a.get(0, 0).zero_like();

    let driver = MatvecDriver::with_packing(a, packed);
    if let Some(p) =
        multi_seed_wiedemann_minpoly(choice, a, &driver, CYCLIC_LCM_VERIFY_SEED, packed)
    {
        return p;
    }

    let blocks_a = cyclic_decomposition_inner(choice, a, packed, packed);
    let mut p_a = FieldPoly::one_like(&zero);
    for blk in &blocks_a {
        p_a = p_a.lcm(&blk.poly);
    }
    if annihilates(choice, &p_a, &driver, packed) {
        return p_a;
    }

    // On Aᵀ an upper-triangular Jordan input becomes lower-triangular,
    // where `e_0` generates the full Krylov chain.
    let at = a.transpose_reusing(choice, None);
    let blocks_at = cyclic_decomposition_inner(choice, &at, packed, packed);
    let mut p_at = FieldPoly::one_like(&zero);
    for blk in &blocks_at {
        p_at = p_at.lcm(&blk.poly);
    }
    if annihilates(choice, &p_at, &driver, packed) {
        return p_at;
    }

    if let Some(p) = multi_seed_wiedemann_minpoly(
        choice,
        a,
        &driver,
        CYCLIC_LCM_VERIFY_SEED.wrapping_add(0xC1),
        packed,
    ) {
        return p;
    }
    panic!(
        "cyclic_lcm_minpoly: all production dispatch arms exhausted; \
         cyclic_decomposition + multi-seed Wiedemann both failed to \
         produce a verified annihilator for an n={n} matrix. This \
         indicates an internal invariant violation in the Wiedemann \
         convergence proof or in the verifier; report with the input \
         matrix to reproduce."
    );
}

/// Base seed of the [`cyclic_lcm_minpoly`] arms; call sites add distinct
/// offsets.
const CYCLIC_LCM_VERIFY_SEED: u64 = 0xCAFEF00DD15EA5E5;

/// Dispatch behind [`FieldMatrix::minpoly`]: scalar Wiedemann with
/// [`WIEDEMANN_MAX_RETRIES`] attempts when `2^h > n` for the cardinality
/// hint `h`; the field's extension-field Wiedemann hook when
/// `2^h ≤ n`; then [`cyclic_lcm_minpoly`]. `packed` selects the field's
/// packed hooks, early termination, the generator certificate and the
/// degree-`n` acceptance of [`wiedemann_minpoly_attempt`]; the generic
/// route turns all four off.
fn minpoly_dispatch<F: FiniteField>(
    choice: Routes,
    a: &FieldMatrix<F>,
    packed: bool,
) -> FieldPoly<F> {
    let n = a.rows();

    if n >= 2 {
        // `q ≥ 2^h > n` gives per-attempt success probability ≥ 1 − n/q > 0.
        match minpoly_route::<F>(n).arm {
            MinpolyArm::ScalarWiedemann => {
                for retry in 0..WIEDEMANN_MAX_RETRIES {
                    let seed = WIEDEMANN_DEFAULT_SEED.wrapping_add(retry as u64);
                    if let Some(m) = wiedemann_minpoly_attempt(choice, a, seed, packed) {
                        return m;
                    }
                }
            }
            MinpolyArm::MultiSeed => {
                if F::cardinality_log2_hint().is_some() {
                    if let Some(m) = F::try_extension_wiedemann_minpoly(choice, a) {
                        return m;
                    }
                }
            }
        }
    }

    cyclic_lcm_minpoly(choice, a, packed)
}

impl<F: FiniteField> FieldMatrix<F> {
    // A Krylov chain and its scratch all inherit the matrix policy.
    fn with_krylov_input<T>(&self, op: impl FnOnce(&Self) -> T) -> T {
        if let Some(w) = mixed_slices([self.as_data_slice()]) {
            op(&self.rebind_like(w))
        } else {
            op(self)
        }
    }

    /// Returns the characteristic polynomial `det(xI − A)` of `self`:
    /// monic of degree `n`, the constant `1` for the `0×0` matrix.
    ///
    /// Over a prime field under the scalar-Wiedemann gate of
    /// [`minpoly_route`], `2^h > n` for the field's
    /// [`FiniteField::cardinality_log2_hint`] `h`, first runs
    /// a Wiedemann projection. For medium primes on AVX2/FMA the default
    /// uses a block Krylov basis when the packed matrix exceeds L2. Its width
    /// balances matrix packing against companion projections, in whole
    /// binary64 register tiles when they fit the per-core cache budget.
    /// A spanning basis gives a matrix recurrence for the projected sequence.
    /// A scalar generator of degree `n` equals the characteristic polynomial.
    /// If the block projection declines, the scalar projection runs on the
    /// original matrix.
    ///
    /// If neither projection reaches full degree, runs
    /// [`charpoly_cubic`](Self::charpoly_cubic).
    ///
    /// # Panics
    ///
    /// Panics if `self` is not square. Panics on a `0×0` runtime-context
    /// matrix (no witness for the constant-1 polynomial).
    ///
    /// # Complexity
    ///
    /// The block route takes `ceil(n/k)` matrix-times-block products, one
    /// order-`n` solve with `k` right-hand sides, and `O(kn²)` operations
    /// on the companion model. It uses `O(n²)` space. A scalar projection
    /// costs `2n` matrix-vector products, about `2d` at an early stop at
    /// degree `d`. The cubic path costs `O(n³)` field operations. For
    /// known derogatory inputs [`charpoly_cubic`](Self::charpoly_cubic)
    /// bypasses both projections.
    pub fn charpoly(&self) -> FieldPoly<F> {
        self.charpoly_with_routes(Routes::AUTOMATIC)
    }

    pub(crate) fn charpoly_with_routes(&self, choice: Routes) -> FieldPoly<F> {
        #[cfg(not(verify_lean))]
        if let Some(FlatPresentation(plan)) =
            self.flat_elimination(choice, self.cols().saturating_add(1))
        {
            let a = self.map_entries(|v| plan.enter(v));
            return FieldPoly::new(plan.leave(charpoly_dispatch(choice, &a).into_coefficients()));
        }

        charpoly_dispatch(choice, self)
    }

    /// Deterministic cubic characteristic polynomial
    /// (`@/citation/DumasPernet2012`, theorem 13.1): the product of the
    /// per-block annihilator polynomials of a Krylov cyclic
    /// decomposition. Monic of degree `n`, the constant `1` for the `0×0`
    /// matrix.
    ///
    /// # Panics
    ///
    /// Panics if `self` is not square. Panics on a `0×0` runtime-context
    /// matrix (no witness for the constant-1 polynomial).
    ///
    /// # Complexity
    ///
    /// `O(n³)` field operations.
    pub fn charpoly_cubic(&self) -> FieldPoly<F> {
        self.charpoly_cubic_dispatch(Routes::AUTOMATIC)
    }

    pub(crate) fn charpoly_cubic_dispatch(&self, choice: Routes) -> FieldPoly<F> {
        let (m, n) = self.shape();
        assert_eq!(
            m, n,
            "FieldMatrix::charpoly_cubic: input must be square (got {}×{})",
            m, n
        );
        if n == 0 {
            let zero = F::zero_hint().expect(
                "FieldMatrix::charpoly_cubic: cannot synthesise the constant-1 \
                 polynomial for a 0×0 matrix over a runtime-context field; \
                 use F: ConstField",
            );
            return FieldPoly::one_like(&zero);
        }
        let blocks = self.with_krylov_input(|a| cyclic_decomposition(choice, a));
        let polys: Vec<FieldPoly<F>> = blocks.into_iter().map(|b| b.poly).collect();
        FieldPoly::product(&polys)
    }

    /// [`Self::charpoly_cubic`] with every field hook of the Krylov
    /// decomposition declined: the generic route that conformance suites
    /// compare the hooked routes against.
    ///
    /// # Panics
    ///
    /// As [`Self::charpoly_cubic`].
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    pub fn charpoly_cubic_generic_route(&self) -> FieldPoly<F> {
        self.charpoly_cubic_generic_route_dispatch(Routes::AUTOMATIC)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn charpoly_cubic_generic_route_dispatch(&self, choice: Routes) -> FieldPoly<F> {
        let (m, n) = self.shape();
        assert_eq!(
            m, n,
            "FieldMatrix::charpoly_cubic_generic_route: input must be square (got {m}×{n})",
        );
        if n == 0 {
            let zero = F::zero_hint()
                .expect("FieldMatrix::charpoly_cubic_generic_route: empty matrix needs ConstField");
            return FieldPoly::one_like(&zero);
        }
        let blocks =
            self.with_krylov_input(|a| cyclic_decomposition_inner(choice, a, false, false));
        let polys: Vec<FieldPoly<F>> = blocks.into_iter().map(|b| b.poly).collect();
        FieldPoly::product(&polys)
    }

    /// [`Self::charpoly_cubic`] with the packed chain-polynomial
    /// arithmetic disabled.
    #[cfg(test)]
    pub(crate) fn charpoly_cubic_scalar_chain_polys(&self) -> FieldPoly<F> {
        let (m, n) = self.shape();
        assert_eq!(
            m, n,
            "FieldMatrix::charpoly_cubic_scalar_chain_polys: input must be square (got {m}×{n})",
        );
        if n == 0 {
            let zero = F::zero_hint().expect(
                "FieldMatrix::charpoly_cubic_scalar_chain_polys: empty matrix needs ConstField",
            );
            return FieldPoly::one_like(&zero);
        }
        let blocks = self.with_krylov_input(cyclic_decomposition_scalar_chain_polys);
        let polys: Vec<FieldPoly<F>> = blocks.into_iter().map(|b| b.poly).collect();
        FieldPoly::product(&polys)
    }

    /// Las-Vegas characteristic polynomial by Keller–Gehrig repeated
    /// squaring (`@/citation/DumasPernet2012`, theorem 13.4).
    ///
    /// Each attempt draws a vector `v` from `seed`, builds the Krylov
    /// matrix `K = [v | A·v | … | A^{n-1}·v]` with `⌈log₂ n⌉` doublings
    /// `K ← [K | B · K]`, `B ← B²`, solves `K · y = A^n · v`, and accepts
    /// `x^n − y_{n − 1} x^{n − 1} − … − y_0` only if it evaluates to the
    /// zero matrix at `A`. Returns `None` when [`KG_MAX_RETRIES`]
    /// attempts all fail: `K` is singular whenever `v` is not cyclic for
    /// `A`.
    ///
    /// # Panics
    ///
    /// Panics if `self` is not square.
    ///
    /// # Complexity
    ///
    /// Each attempt doubles the Krylov basis, factors it with pivoted PLE and
    /// solves for a single right-hand side. Wide trailing updates peel
    /// Winograd levels under the rule of [`gemm_winograd`](super::winograd::gemm_winograd). The exact annihilation check applies
    /// [`FieldPoly::eval_at_matrix`] with `n` dense products.
    pub fn charpoly_keller_gehrig(&self, seed: u64) -> Option<FieldPoly<F>> {
        self.charpoly_keller_gehrig_dispatch(Routes::AUTOMATIC, seed)
    }

    pub(crate) fn charpoly_keller_gehrig_dispatch(
        &self,
        choice: Routes,
        seed: u64,
    ) -> Option<FieldPoly<F>> {
        self.with_krylov_input(|a| {
            keller_gehrig_charpoly(choice, a, seed, || {
                SchurProduct::Winograd(super::winograd::WinogradAdmission::Structural)
            })
        })
    }

    /// Returns the minimal polynomial of `self`: the monic generator of
    /// the ideal of polynomials `p ∈ F[x]` with `p(A) = 0`, the constant
    /// `1` for `n == 0`.
    ///
    /// With `h` the field's [`FiniteField::cardinality_log2_hint`], the
    /// arms are tried in order:
    ///
    /// 1. `2^h > n`: scalar Wiedemann. Berlekamp–Massey on
    ///    `s_k = ⟨v, A^k · u⟩` for seeded `u, v ∈ F^n`; a candidate below
    ///    degree `n` is checked against a second projection before
    ///    verification.
    /// 2. `2^h ≤ n`: the field's extension-field Wiedemann hook, when it
    ///    has one.
    /// 3. Multi-seed Wiedemann and the Krylov cyclic decomposition.
    ///
    /// The Krylov sequences of arms 1 and 3 run on the field's prepacked
    /// matrix-vector product when it has one. A sequence whose recurrence
    /// has length `L < n` and has predicted the last few terms offers its
    /// Berlekamp–Massey polynomial early, and stops when that polynomial
    /// annihilates `A`.
    ///
    /// Acceptance is deterministic: a full-length candidate divides the
    /// minimal polynomial, so degree `n` proves equality; a lower-degree or
    /// early candidate must annihilate `A`, checked on the Krylov chains of
    /// standard basis vectors until those chains span `F^n`.
    ///
    /// # Panics
    ///
    /// Panics if `self` is not square. Panics on a `0×0` runtime-context
    /// matrix (no witness for the constant-1 polynomial).
    ///
    /// # Complexity
    ///
    /// Arms 1 and 3: `O(n³)` field operations per attempt, `O(L · n²)` for
    /// a sequence that stops early at degree `L`, plus up to `O(d · n³)` for
    /// each verification of a candidate of degree `d < n`, `O(n³)` when `A`
    /// has `n / d` cyclic blocks of degree `d`.
    pub fn minpoly(&self) -> FieldPoly<F> {
        self.minpoly_with_routes(Routes::AUTOMATIC)
    }

    pub(crate) fn minpoly_with_routes(&self, choice: Routes) -> FieldPoly<F> {
        #[cfg(not(verify_lean))]
        if let Some(FlatPresentation(plan)) =
            self.flat_elimination(choice, self.cols().saturating_add(1))
        {
            let a = self.map_entries(|v| plan.enter(v));
            return FieldPoly::new(plan.leave(a.minpoly_native(choice).into_coefficients()));
        }

        self.minpoly_native(choice)
    }

    fn minpoly_native(&self, choice: Routes) -> FieldPoly<F> {
        let (m, n) = self.shape();
        assert_eq!(
            m, n,
            "FieldMatrix::minpoly: input must be square (got {}×{})",
            m, n
        );
        if n == 0 {
            let zero = F::zero_hint().expect(
                "FieldMatrix::minpoly: cannot synthesise the constant-1 \
                 polynomial for a 0×0 matrix over a runtime-context field; \
                 use F: ConstField",
            );
            return FieldPoly::one_like(&zero);
        }
        self.with_krylov_input(|a| minpoly_dispatch(choice, a, true))
    }

    /// [`minpoly`](Self::minpoly) without the field's packed hooks, early
    /// termination, the generator certificate or the acceptance of a
    /// degree-`n` candidate without a second projection: the reference the
    /// packed route is tested against.
    ///
    /// # Panics
    ///
    /// As [`minpoly`](Self::minpoly).
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    pub fn minpoly_generic_route(&self) -> FieldPoly<F> {
        self.minpoly_generic_route_dispatch(Routes::AUTOMATIC)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn minpoly_generic_route_dispatch(&self, choice: Routes) -> FieldPoly<F> {
        let (m, n) = self.shape();
        assert_eq!(
            m, n,
            "FieldMatrix::minpoly_generic_route: input must be square (got {m}×{n})",
        );
        if n == 0 {
            let zero = F::zero_hint()
                .expect("FieldMatrix::minpoly_generic_route: empty matrix needs ConstField");
            return FieldPoly::one_like(&zero);
        }
        self.with_krylov_input(|a| minpoly_dispatch(choice, a, false))
    }

    /// The early-terminating Krylov sequence of [`minpoly`](Self::minpoly)
    /// on `s_k = ⟨v, A^k u⟩`: the polynomial it offered early, if any, and
    /// whether the annihilation check certified that offer.
    ///
    /// # Panics
    ///
    /// Panics if `self` is not square or `u`, `v` do not match its order.
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    pub fn minpoly_krylov_offer(
        &self,
        u: &FieldVec<F>,
        v: &FieldVec<F>,
    ) -> (Option<FieldPoly<F>>, bool) {
        self.minpoly_krylov_offer_dispatch(Routes::AUTOMATIC, u, v)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn minpoly_krylov_offer_dispatch(
        &self,
        choice: Routes,
        u: &FieldVec<F>,
        v: &FieldVec<F>,
    ) -> (Option<FieldPoly<F>>, bool) {
        assert_eq!(
            self.rows(),
            self.cols(),
            "minpoly_krylov_offer: square input"
        );
        assert_eq!(u.len(), self.rows(), "minpoly_krylov_offer: u length");
        assert_eq!(v.len(), self.rows(), "minpoly_krylov_offer: v length");
        let rebound;
        let (a, u, v) =
            if let Some(w) = mixed_slices([self.as_data_slice(), u.as_slice(), v.as_slice()]) {
                rebound = (self.rebind_like(w), v.rebind_like(w));
                (&rebound.0, u.rebind_like(w), &rebound.1)
            } else {
                (self, u.clone(), v)
            };
        let mut rejected = None;
        let driver = MatvecDriver::new(a);
        match krylov_sequence(choice, &driver, u, v, EarlyStop::Certify, |q| {
            rejected = Some(q);
        }) {
            KrylovSequence::Certified(q) => (Some(q), true),
            KrylovSequence::Full(_) => (rejected, false),
            KrylovSequence::Abandoned => unreachable!("EarlyStop::Abandon is not requested"),
        }
    }

    /// The annihilation check of [`minpoly`](Self::minpoly) on a monic `p`
    /// of degree below the order: the number of generators whose chains
    /// certify `p(A) = 0`, or `None` when `p(A) ≠ 0`.
    ///
    /// # Panics
    ///
    /// Panics if `self` is not square or `p` is not monic of degree below
    /// the order.
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    pub fn minpoly_annihilation_check(&self, p: &FieldPoly<F>) -> Option<usize> {
        self.minpoly_annihilation_check_dispatch(Routes::AUTOMATIC, p)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn minpoly_annihilation_check_dispatch(
        &self,
        choice: Routes,
        p: &FieldPoly<F>,
    ) -> Option<usize> {
        let n = self.rows();
        assert_eq!(n, self.cols(), "minpoly_annihilation_check: square input");
        assert!(
            p.degree().is_some_and(|d| d < n) && p.leading_coeff().is_some_and(F::is_one),
            "minpoly_annihilation_check: p must be monic of degree below {n}"
        );
        let rebound;
        let (a, p) = if let Some(w) = mixed_witness(self.as_data_slice().iter().chain(p.iter())) {
            rebound = (self.rebind_like(w), p.rebind_like(w));
            (&rebound.0, &rebound.1)
        } else {
            (self, p)
        };
        let driver = MatvecDriver::new(a);
        annihilates_on_generators(choice, p, &driver)
    }

    /// Returns `(P, F)` such that `F = P⁻¹ · self · P` is the Frobenius
    /// normal form: a block-diagonal direct sum of companion matrices
    /// of the invariant factors `f_1, f_2, …, f_t`, with the
    /// divisibility chain `f_{i+1} | f_i` and `f_1 == minpoly(self)`.
    ///
    /// On `n == 0`, returns the pair of empty `0×0` matrices.
    ///
    /// Each `f_i` is the minimal polynomial of `A` on the quotient by the
    /// earlier Krylov chains, attained by a generator `g_i`; the columns
    /// of `P` are the chains `g_i, A·g_i, …, A^{deg f_i − 1}·g_i`.
    ///
    /// # Panics
    ///
    /// Panics if `self` is not square.
    ///
    /// # Complexity
    ///
    /// `O(n⁴)` field operations in matrix–vector products and basis
    /// reductions (up to `n` quotient minimal polynomials per invariant
    /// factor), plus polynomial gcd and lcm arithmetic.
    pub fn frobenius_form(&self) -> (FieldMatrix<F>, FieldMatrix<F>) {
        self.frobenius_form_dispatch(Routes::AUTOMATIC)
    }

    pub(crate) fn frobenius_form_dispatch(
        &self,
        choice: Routes,
    ) -> (FieldMatrix<F>, FieldMatrix<F>) {
        let (m, n) = self.shape();
        assert_eq!(
            m, n,
            "FieldMatrix::frobenius_form: input must be square (got {}×{})",
            m, n
        );
        if n == 0 {
            return (self.clone(), self.clone());
        }
        self.with_krylov_input(|a| a.frobenius_resolved(choice))
    }

    fn frobenius_resolved(&self, choice: Routes) -> (Self, Self) {
        let n = self.rows();
        let zero: F = self.get(0, 0).zero_like();

        // Peel off invariant factors: find `u` attaining the minpoly of
        // `A` on V / W (W = previous chains), then append its chain to W.
        // The successive minpolys satisfy `f_{i+1} | f_i` because
        // V / W_i is a quotient of V / W_{i-1}.

        let mut chains: Vec<(FieldPoly<F>, Vec<FieldVec<F>>)> = Vec::new();
        // W = union of all chain vectors so far (for quotient reductions).
        let mut basis: Vec<FieldVec<F>> = Vec::new();
        let mut col_at_pivot_row: Vec<Option<usize>> = vec![None; n];
        let mut pivot_row_of_col: Vec<usize> = Vec::new();

        while basis.len() < n {
            let (gen, gen_minpoly) =
                find_max_minpoly_generator(choice, self, &basis, &pivot_row_of_col, &zero);
            let d = gen_minpoly
                .degree()
                .expect("max minpoly must be non-zero on a non-empty quotient");
            let block_start = basis.len();
            let initial = {
                let (r, _c) = reduce(choice, &gen, &basis, &pivot_row_of_col);
                r
            };
            // The residual must be non-zero because gen ∉ span(W).
            debug_assert!(initial.iter().any(|c| !c.is_zero()));
            append_to_basis(
                initial.clone(),
                &mut basis,
                &mut col_at_pivot_row,
                &mut pivot_row_of_col,
            );
            let mut chain_residuals: Vec<FieldVec<F>> = vec![initial];
            for _ in 1..d {
                let next_in_v = self.matvec_resolved(chain_residuals.last().unwrap());
                let (r, _c) = reduce(choice, &next_in_v, &basis, &pivot_row_of_col);
                debug_assert!(
                    r.iter().any(|c| !c.is_zero()),
                    "chain residual unexpectedly hit zero before reaching the predicted minpoly degree"
                );
                append_to_basis(
                    r.clone(),
                    &mut basis,
                    &mut col_at_pivot_row,
                    &mut pivot_row_of_col,
                );
                chain_residuals.push(r);
            }
            // `P` takes the unreduced chain {gen, A·gen, …, A^{d-1}·gen}.
            let mut true_chain: Vec<FieldVec<F>> = Vec::with_capacity(d);
            true_chain.push(gen);
            for _ in 1..d {
                let next = self.matvec_resolved(true_chain.last().unwrap());
                true_chain.push(next);
            }
            chains.push((gen_minpoly, true_chain));
            let _ = block_start; // silence unused-variable warning when assertions are off.
        }

        let mut p_mat = FieldMatrix::<F>::new(n, n, zero.clone());
        let mut f_mat = FieldMatrix::<F>::new(n, n, zero.clone());
        let mut col_offset: usize = 0;
        for (poly, true_chain) in &chains {
            let d = poly.degree().expect("invariant factor must be non-zero");
            for (k, v) in true_chain.iter().enumerate() {
                for r in 0..n {
                    p_mat.set(r, col_offset + k, v.get(r).clone());
                }
            }
            // Companion: subdiagonal of ones plus the negated lower
            // coefficients in the last column.
            for i in 0..(d.saturating_sub(1)) {
                f_mat.set(col_offset + i + 1, col_offset + i, zero.one_like());
            }
            for i in 0..d {
                let neg = zero.clone() - poly.coeff(i);
                f_mat.set(col_offset + i, col_offset + d - 1, neg);
            }
            col_offset += d;
        }
        debug_assert_eq!(col_offset, n);
        (p_mat, f_mat)
    }
}

fn poly_divides<F: FiniteField>(divisor: &FieldPoly<F>, dividend: &FieldPoly<F>) -> bool {
    if divisor.is_zero() {
        return dividend.is_zero();
    }
    let (_, r) = dividend.div_rem(divisor);
    r.is_zero()
}

/// Returns the characteristic polynomial `det(xI − A)` of `a`; see
/// [`FieldMatrix::charpoly`] for panics and complexity.
pub fn charpoly<F: FiniteField>(a: &FieldMatrix<F>) -> FieldPoly<F> {
    a.charpoly()
}

/// Returns the minimal polynomial of `a`; see [`FieldMatrix::minpoly`]
/// for panics and complexity.
pub fn minpoly<F: FiniteField>(a: &FieldMatrix<F>) -> FieldPoly<F> {
    a.minpoly()
}

/// Returns the Frobenius normal form `(P, F)` of `a`; see
/// [`FieldMatrix::frobenius_form`] for panics and complexity.
pub fn frobenius_form<F: FiniteField>(a: &FieldMatrix<F>) -> (FieldMatrix<F>, FieldMatrix<F>) {
    a.frobenius_form()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::matrix::gemm;
    use crate::field::test_random_matrix::{random_fp, random_gf2m_wide_1};
    use crate::gf2m::{Gf2mWide, Gf2mWideConfig, Poly11b};
    use crate::gfp::Fp;
    use proptest::prelude::*;

    const MERSENNE_31: u64 = 2_147_483_647;

    use crate::field::resources::{
        take_table_observations,
        ResourcePolicy::{Prepare, Prohibit},
        TableKind,
    };
    use crate::gf2m::{Gf2mElement, Gf2mField};

    #[track_caller]
    fn check_policy<'a>(values: impl IntoIterator<Item = &'a Gf2mElement>, winner: &Gf2mElement) {
        assert_eq!(take_table_observations(), Default::default());
        for v in values {
            assert!(std::ptr::eq(v.field_id_cell(), winner.field_id_cell()));
        }
    }

    #[test]
    fn runtime_policy_covers_the_entire_krylov_basis() {
        for scalar in [false, true] {
            let f = Gf2mField::gf256()
                .with_resources(Prepare)
                .with_scalar_dispatch(scalar);
            let last = f.clone().with_resources(Prohibit).element(5);
            // Order 3 makes the Keller–Gehrig basis square its matrix.
            let entries = [2, 1, 0, 3, 5, 1, 1, 7, 5].map(|v| f.element(v));
            let mut a = FieldMatrix::from_row_major(3, 3, entries.to_vec().into());
            let expected = a.charpoly_cubic_generic_route();
            let form = a.frobenius_form();
            assert!(take_table_observations()[TableKind::BinaryLogs].local > 0);
            a.set(2, 2, last.clone());
            for p in [
                a.charpoly(),
                a.charpoly_cubic(),
                a.charpoly_cubic_generic_route(),
                a.charpoly_keller_gehrig(1).unwrap(),
                a.minpoly(),
                a.minpoly_generic_route(),
            ] {
                assert_eq!(p, expected);
                check_policy(p.iter(), &last);
            }
            let actual = a.frobenius_form();
            assert_eq!(actual, form);
            check_policy(
                actual
                    .0
                    .as_data_slice()
                    .iter()
                    .chain(actual.1.as_data_slice()),
                &last,
            );
        }
    }

    /// The last cell holds an entry of another field, under the policy of the
    /// matrix or under one that would decide for it.
    #[test]
    fn a_foreign_last_entry_panics_in_every_krylov_entry_point() {
        use std::panic::{catch_unwind, AssertUnwindSafe};
        type Matrix = FieldMatrix<Gf2mElement>;
        type Run = (&'static str, fn(&Matrix));
        const RUNS: [Run; 8] = [
            ("charpoly", |a| drop(a.charpoly())),
            ("charpoly_cubic", |a| drop(a.charpoly_cubic())),
            ("cubic generic", |a| drop(a.charpoly_cubic_generic_route())),
            ("keller_gehrig", |a| drop(a.charpoly_keller_gehrig(1))),
            ("minpoly", |a| drop(a.minpoly())),
            ("minpoly generic", |a| drop(a.minpoly_generic_route())),
            ("frobenius_form", |a| drop(a.frobenius_form())),
            ("matvec", |a| {
                let ones = vec![a.get(0, 0).one_like(); a.cols()];
                drop(a.matvec(&ones.into()));
            }),
        ];
        for (degree, modulus, other) in [
            (8, crate::gf2m::POLY_11D, crate::gf2m::POLY_11B),
            (16, crate::gf2m::POLY_DVB_T2_16, 0x1100b),
        ] {
            let own = Gf2mField::new(degree, modulus);
            for policy in [own.zero().resource_policy(), Prohibit] {
                let foreign = Gf2mField::new(degree, other).with_resources(policy);
                for n in [2, 3, 9, 17] {
                    let entry = |i: usize| own.element((i * i + 3 * i + 1) as u64 % 251);
                    let a = Matrix::from_row_major(n, n, (0..n * n).map(entry).collect());
                    let mut mixed = a.clone();
                    let last = a.get(n - 1, n - 1).value();
                    mixed.set(n - 1, n - 1, foreign.element(last));
                    for (name, run) in RUNS {
                        run(&a);
                        let at = format!("{name}, degree {degree}, order {n}, {policy:?}");
                        let panic = catch_unwind(AssertUnwindSafe(|| run(&mixed))).expect_err(&at);
                        let text = panic
                            .downcast_ref::<String>()
                            .map(String::as_str)
                            .or_else(|| panic.downcast_ref::<&str>().copied())
                            .unwrap();
                        assert!(text.contains("different fields"), "{at}: {text}");
                    }
                }
            }
        }
    }

    #[test]
    fn runtime_policy_covers_external_projection_and_certificate() {
        let f = Gf2mField::gf256().with_resources(Prepare);
        let last = f.clone().with_resources(Prohibit).one();
        let n = 64;
        let mut a = FieldMatrix::new(n, n, f.zero());
        for i in 0..n {
            a.set(i, i, f.element(5));
        }
        let mut u = FieldVec::from(vec![f.element(3); n]);
        u.set(0, f.zero());
        let mut v = FieldVec::from(vec![f.one(); n]);
        v.set(n - 1, last.clone());
        let p = FieldPoly::new(vec![f.element(5), last]);
        take_table_observations();
        let (offer, certified) = a.minpoly_krylov_offer(&u, &v);
        assert!(certified);
        let offer = offer.unwrap();
        assert_eq!(offer, p);
        check_policy(offer.iter(), p.leading_coeff().unwrap());
        assert_eq!(a.minpoly_annihilation_check(&p), Some(n));
        assert_eq!(take_table_observations(), Default::default());
    }

    #[test]
    fn runtime_policy_covers_basis_insertion_and_reduction() {
        let f = Gf2mField::gf256().with_resources(Prepare);
        let last = f.clone().with_resources(Prohibit).one();
        for cached in [false, true] {
            let mut basis = Gf2mElement::try_make_basis_reducer(Routes::AUTOMATIC, 3).unwrap();
            let first = [f.element(3), f.zero(), f.zero()];
            if cached {
                basis.push_col_with_pivot_row(&first, 0);
            } else {
                basis.push_col(&first);
            }
            take_table_observations();
            let (r, c) = basis.reduce(&[f.element(3), f.zero(), last.clone()], &[0]);
            assert_eq!(r, [f.zero(), f.zero(), f.one()]);
            assert_eq!(c, [f.one()]);
            check_policy(r.iter().chain(&c), &last);
            basis.push_col_with_pivot_row(&[f.zero(), f.element(3), last.clone()], 1);
            let (r, c) = basis.reduce(&[f.element(3), f.element(3), f.one()], &[0, 1]);
            assert_eq!(r, [f.zero(), f.zero(), f.zero()]);
            assert_eq!(c, [f.one(), f.one()]);
            check_policy(r.iter().chain(&c), &last);
        }
    }

    #[test]
    fn abandon_stops_a_zero_projection_early() {
        let a = random_fp::<MERSENNE_31>(64, 64, 3);
        let zero = Fp::<MERSENNE_31>::new(0);
        let u = seeded_projection_vector(&mut 1, 64, &zero);
        let v = FieldVec::<Fp<MERSENNE_31>>::zeros_from(64, &zero);
        let seq = krylov_sequence(
            Routes::AUTOMATIC,
            &MatvecDriver::new(&a),
            u,
            &v,
            EarlyStop::Abandon,
            |_| {},
        );
        assert!(matches!(seq, KrylovSequence::Abandoned));
    }

    type Gf2m8 = Gf2mWide<1, Poly11b>;
    type Gf2m16 = Gf2mWide<1, crate::gf2m::DvbT2Degree16>;

    fn random_gf2m8(rows: usize, cols: usize, seed: u64) -> FieldMatrix<Gf2m8> {
        random_gf2m_wide_1::<Poly11b>(rows, cols, seed)
    }
    fn random_gf2m16(rows: usize, cols: usize, seed: u64) -> FieldMatrix<Gf2m16> {
        random_gf2m_wide_1::<crate::gf2m::DvbT2Degree16>(rows, cols, seed)
    }

    /// Verifies `charpoly(A).eval_at_matrix(&A) == 0` and
    /// `minpoly(A) | charpoly(A)`.
    fn check_cayley_hamilton<F: FiniteField>(a: &FieldMatrix<F>) {
        let cp = a.charpoly();
        let pa = cp.eval_at_matrix(a);
        let n = a.rows();
        let zero = a.get(0, 0).zero_like();
        for i in 0..n {
            for j in 0..n {
                assert_eq!(pa.get(i, j), zero, "charpoly(A) at ({},{})", i, j);
            }
        }
        let mp = a.minpoly();
        let (_, r) = cp.div_rem(&mp);
        assert!(r.is_zero(), "minpoly should divide charpoly");
        let m_pa = mp.eval_at_matrix(a);
        for i in 0..n {
            for j in 0..n {
                assert_eq!(m_pa.get(i, j), zero, "minpoly(A) at ({},{})", i, j);
            }
        }
        let ref_mp = ref_minpoly_via_basis_lcm(a);
        assert_eq!(
            mp, ref_mp,
            "minpoly mismatch vs canonical-basis-LCM reference"
        );
    }

    /// Independent minpoly reference: the lcm of the annihilators of the
    /// Krylov chains of every standard basis vector.
    fn ref_minpoly_via_basis_lcm<F: FiniteField>(a: &FieldMatrix<F>) -> FieldPoly<F> {
        let n = a.rows();
        if n == 0 {
            let zero = F::zero_hint().expect("ref_minpoly: 0×0 needs zero_hint");
            return FieldPoly::one_like(&zero);
        }
        let zero = a.get(0, 0).zero_like();
        let one = zero.one_like();
        let mut acc = FieldPoly::one_like(&zero);
        for i in 0..n {
            let mut v = FieldVec::<F>::zeros_from(n, &zero);
            v.set(i, one.clone());
            let mut chain: Vec<FieldVec<F>> = Vec::new();
            let mut chain_polys: Vec<FieldPoly<F>> = Vec::new();
            let mut col_at_pivot_row: Vec<Option<usize>> = vec![None; n];
            let mut pivot_row_of_col: Vec<usize> = Vec::new();
            append_to_basis(
                v.clone(),
                &mut chain,
                &mut col_at_pivot_row,
                &mut pivot_row_of_col,
            );
            chain_polys.push(FieldPoly::one_like(&zero));
            let p = loop {
                let next_in_v = a.matvec(chain.last().unwrap());
                let (residual_next, coeffs) =
                    reduce(Routes::AUTOMATIC, &next_in_v, &chain, &pivot_row_of_col);
                let last = chain_polys.len() - 1;
                let mut next_poly = poly_shift_x(&chain_polys[last]);
                for j in 0..chain.len() {
                    let alpha = coeffs[j].clone();
                    if !alpha.is_zero() {
                        next_poly = &next_poly - &chain_polys[j].mul_scalar(&alpha);
                    }
                }
                if residual_next.iter().any(|c| !c.is_zero()) {
                    append_to_basis(
                        residual_next,
                        &mut chain,
                        &mut col_at_pivot_row,
                        &mut pivot_row_of_col,
                    );
                    chain_polys.push(next_poly);
                } else {
                    break next_poly.monic();
                }
            };
            acc = acc.lcm(&p);
        }
        acc
    }

    fn check_charpoly_basic<F: FiniteField>(a: &FieldMatrix<F>) {
        let cp = a.charpoly();
        let n = a.rows();
        assert_eq!(cp.degree(), Some(n), "charpoly degree = n");
        assert!(cp.leading_coeff().unwrap().is_one(), "charpoly is monic");
    }

    /// Verifies `F = P⁻¹ · A · P` and the divisibility chain `f_{i+1} | f_i`
    /// embedded in the block-diagonal structure of `F`.
    fn check_frobenius_form<F: FiniteField>(a: &FieldMatrix<F>) {
        let (p, fm) = a.frobenius_form();
        let pinv = p.inv().expect("Frobenius P must be invertible");
        let ap = gemm(a, &p);
        let pinv_ap = gemm(&pinv, &ap);
        assert_eq!(pinv_ap, fm, "P⁻¹ A P != F");

        // Each companion block's last column is (−f(0), …, −f(d − 1))
        // for its factor f.
        let n = a.rows();
        let mut polys: Vec<FieldPoly<F>> = Vec::new();
        let zero = a.get(0, 0).zero_like();
        let one = zero.one_like();
        let mut col = 0;
        while col < n {
            // Block size: extend d while F[col + d, col + d − 1] = 1.
            let mut d = 1;
            while col + d < n && fm.get(col + d, col + d - 1) == one {
                d += 1;
            }
            let mut coeffs: Vec<F> = (0..d)
                .map(|i| zero.clone() - fm.get(col + i, col + d - 1))
                .collect();
            coeffs.push(one.clone());
            polys.push(FieldPoly::new(coeffs));
            col += d;
        }
        assert_eq!(col, n, "Frobenius blocks must tile the diagonal");

        for i in 0..polys.len().saturating_sub(1) {
            let (_, r) = polys[i].div_rem(&polys[i + 1]);
            assert!(
                r.is_zero(),
                "Frobenius divisibility violated: f_{} ∤ f_{}",
                i + 1,
                i,
            );
        }

        if let Some(first) = polys.first() {
            assert_eq!(*first, a.minpoly(), "f_1 should equal minpoly(A)");
        }
        let prod = FieldPoly::product(&polys);
        assert_eq!(prod, a.charpoly(), "∏ f_i should equal charpoly(A)");
    }

    #[test]
    fn test_charpoly_n_eq_0() {
        let a = FieldMatrix::<Fp<7>>::zeros(0, 0);
        let cp = a.charpoly();
        assert_eq!(cp.degree(), Some(0));
        assert!(cp.leading_coeff().unwrap().is_one());
    }

    #[test]
    fn test_minpoly_n_eq_0() {
        let a = FieldMatrix::<Fp<7>>::zeros(0, 0);
        let mp = a.minpoly();
        assert_eq!(mp.degree(), Some(0));
        assert!(mp.leading_coeff().unwrap().is_one());
    }

    // minpoly(J_d(λ)) = (x − λ)^d and
    // minpoly(J_a(λ) ⊕ J_b(λ)) = (x − λ)^max(a,b).

    /// Build the d×d Jordan block J_d(λ) with eigenvalue λ on the
    /// diagonal and 1 on the super-diagonal.
    fn jordan_block<const P: u64>(d: usize, lambda: u64) -> FieldMatrix<Fp<P>> {
        let mut a = FieldMatrix::<Fp<P>>::zeros(d, d);
        let l = Fp::<P>::new(lambda);
        let one = Fp::<P>::new(1);
        for i in 0..d {
            a.set(i, i, l);
        }
        for i in 0..d.saturating_sub(1) {
            a.set(i, i + 1, one);
        }
        a
    }

    fn jordan_direct_sum<const P: u64>(a: usize, b: usize, lambda: u64) -> FieldMatrix<Fp<P>> {
        let n = a + b;
        let mut m = FieldMatrix::<Fp<P>>::zeros(n, n);
        let l = Fp::<P>::new(lambda);
        let one = Fp::<P>::new(1);
        for i in 0..n {
            m.set(i, i, l);
        }
        for i in 0..a.saturating_sub(1) {
            m.set(i, i + 1, one);
        }
        for i in 0..b.saturating_sub(1) {
            m.set(a + i, a + i + 1, one);
        }
        m
    }

    fn x_minus_lambda_pow<const P: u64>(d: usize, lambda: u64) -> FieldPoly<Fp<P>> {
        let zero = Fp::<P>::new(0);
        let one = Fp::<P>::new(1);
        let factor = FieldPoly::new(vec![zero - Fp::<P>::new(lambda), one]);
        let mut acc = FieldPoly::one_like(&zero);
        for _ in 0..d {
            acc = &acc * &factor;
        }
        acc
    }

    #[test]
    fn test_minpoly_jordan_block_fp7() {
        let a = jordan_block::<7>(3, 2);
        let mp = a.minpoly();
        let expected = x_minus_lambda_pow::<7>(3, 2);
        assert_eq!(mp, expected);
        check_cayley_hamilton(&a);
    }

    #[test]
    fn test_minpoly_large_diagonal_hidden_eigenvalue() {
        let mut a = FieldMatrix::<Fp<MERSENNE_31>>::identity(33);
        a.set(0, 0, Fp::<MERSENNE_31>::new(2));
        // The default seed's projections miss the distinct eigenvalue at
        // e_0; deterministic verification must still detect it.
        let expected =
            &x_minus_lambda_pow::<MERSENNE_31>(1, 1) * &x_minus_lambda_pow::<MERSENNE_31>(1, 2);
        assert_eq!(a.minpoly(), expected);
        check_cayley_hamilton(&a);
    }

    fn check_minpoly_two_eigenvalues<F: FiniteField>(zero: F) {
        let one = zero.one_like();
        let expected = FieldPoly::new(vec![zero.clone(), zero.clone() - one.clone(), one.clone()]);
        for n in [32, 33] {
            let mut a = FieldMatrix::new(n, n, zero.clone());
            a.set(0, 0, one.clone());
            assert_eq!(a.minpoly(), expected, "two eigenvalues at n={n}");
        }
    }

    #[test]
    fn test_minpoly_verification_conformance() {
        check_minpoly_two_eigenvalues(Fp::<MERSENNE_31>::new(0));
        check_minpoly_two_eigenvalues(Gf2m8::new([0]));
        check_minpoly_two_eigenvalues(Fp::<7>::new(0));
        check_minpoly_two_eigenvalues(Fp::<3>::new(0));

        let a = jordan_block::<MERSENNE_31>(33, 0);
        assert_eq!(a.minpoly(), x_minus_lambda_pow::<MERSENNE_31>(33, 0));
    }

    /// The generator certificate agrees with the basis sweep on the minimal
    /// polynomial, a proper divisor, a multiple and a coprime polynomial,
    /// with and without the field's packed matvec and basis reducer.
    fn check_generator_certificate<const P: u64>() {
        let x_minus = |c: u64| FieldPoly::new(vec![-Fp::<P>::new(c), Fp::new(1)]);
        let s = random_fp::<P>(8, 8, 5);
        let s_inv = s.inv().expect("seeded matrix is invertible");
        let similar = gemm(&gemm(&s, &jordan_direct_sum::<P>(5, 3, 2)), &s_inv);
        let mut blocks = FieldMatrix::<Fp<P>>::zeros(13, 13);
        for r in 0..8 {
            for c in 0..8 {
                blocks.set(r, c, similar.get(r, c));
            }
        }
        for i in 8..13 {
            blocks.set(i, i, Fp::new(1));
        }
        // minpoly = (x − 2)^5 (x − 1)
        let m = &x_minus_lambda_pow::<P>(5, 2) * &x_minus(1);
        for a in [blocks.clone(), blocks.transpose()] {
            assert_eq!(a.minpoly(), m);
            for packing in [true, false] {
                let driver = MatvecDriver::with_packing(&a, packing);
                let candidates = [
                    (m.clone(), true),
                    (x_minus_lambda_pow::<P>(5, 2), false),
                    (&x_minus_lambda_pow::<P>(4, 2) * &x_minus(1), false),
                    (&m * &x_minus(3), true),
                    (x_minus(4), false),
                    (FieldPoly::one_like(&Fp::new(0)), false),
                ];
                for (p, expected) in candidates {
                    assert_eq!(
                        annihilates(Routes::AUTOMATIC, &p, &driver, true),
                        expected,
                        "{p:?}"
                    );
                    assert_eq!(
                        annihilates(Routes::AUTOMATIC, &p, &driver, false),
                        expected,
                        "{p:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_generator_certificate_matches_basis_sweep() {
        check_generator_certificate::<7>();
        check_generator_certificate::<MERSENNE_31>();
        check_generator_certificate::<4_611_686_018_427_387_847>();
    }

    /// Streaming Berlekamp–Massey reports the prefix's linear complexity
    /// and annihilator after every term.
    #[test]
    fn test_streaming_berlekamp_massey_prefixes() {
        let s: Vec<Fp<7>> = random_fp::<7>(1, 40, 11).as_data_slice().to_vec();
        let mut bm = BerlekampMassey::new(Fp::<7>::new(0));
        for k in 0..s.len() {
            bm.push(s[k]);
            let batch = berlekamp_massey(&s[..=k]);
            assert_eq!(bm.annihilator(), batch, "prefix {k}");
            assert_eq!(
                bm.linear_complexity(),
                batch.degree().unwrap(),
                "prefix {k}"
            );
        }
        // A geometric sequence has complexity 1; its discrepancies vanish
        // from the third term on.
        let mut bm = BerlekampMassey::new(Fp::<7>::new(0));
        let mut t = Fp::<7>::new(1);
        for _ in 0..10 {
            bm.push(t);
            t = t * Fp::new(3);
        }
        assert_eq!(bm.linear_complexity(), 1);
        assert_eq!(bm.zero_run, 8);
    }

    #[test]
    fn test_minpoly_jordan_block_fp7_nilpotent() {
        let a = jordan_block::<7>(4, 0);
        let mp = a.minpoly();
        let expected = x_minus_lambda_pow::<7>(4, 0);
        assert_eq!(mp, expected);
        check_cayley_hamilton(&a);
    }

    #[test]
    fn test_minpoly_jordan_block_fp251() {
        let a = jordan_block::<251>(5, 13);
        let mp = a.minpoly();
        let expected = x_minus_lambda_pow::<251>(5, 13);
        assert_eq!(mp, expected);
        check_cayley_hamilton(&a);
    }

    #[test]
    fn test_minpoly_jordan_direct_sum_fp7() {
        let a = jordan_direct_sum::<7>(3, 2, 0);
        let mp = a.minpoly();
        let expected = x_minus_lambda_pow::<7>(3, 0);
        assert_eq!(mp, expected, "minpoly(J_3 ⊕ J_2) over Fp<7> should be x^3");
        check_cayley_hamilton(&a);
    }

    #[test]
    fn test_minpoly_jordan_direct_sum_fp251() {
        let a = jordan_direct_sum::<251>(4, 1, 7);
        let mp = a.minpoly();
        let expected = x_minus_lambda_pow::<251>(4, 7);
        assert_eq!(mp, expected);
        check_cayley_hamilton(&a);
    }

    #[test]
    fn test_minpoly_jordan_two_eigenvalues_fp7() {
        // Coprime blocks J_2(1) and J_3(0): the lcm equals the product.
        let mut a = FieldMatrix::<Fp<7>>::zeros(5, 5);
        // J_2(1) at (0,0)
        a.set(0, 0, Fp::<7>::new(1));
        a.set(0, 1, Fp::<7>::new(1));
        a.set(1, 1, Fp::<7>::new(1));
        // J_3(0) at (2,2)
        a.set(3, 4, Fp::<7>::new(1)); // super-diagonal at row 3
        a.set(2, 3, Fp::<7>::new(1)); // super-diagonal at row 2
        let mp = a.minpoly();
        let p1 = x_minus_lambda_pow::<7>(2, 1);
        let p2 = x_minus_lambda_pow::<7>(3, 0);
        let expected = &p1 * &p2;
        assert_eq!(mp, expected.monic());
        check_cayley_hamilton(&a);
    }

    #[test]
    fn cyclic_lcm_transpose_uses_scoped_tile() {
        use crate::field::matrix::observe_gemm;
        use crate::reference::Extent;

        // A = e₀ rᵀ kills the initial projections. Its diagonal blocks give
        // only x, while e₀ generates a chain of length two for Aᵀ.
        let n = 36;
        let mut probes = FieldMatrix::<Fp<3>>::zeros(n - 1, n);
        for (row, col) in [0, n - 1, n / 2].into_iter().enumerate() {
            probes.set(row, col, Fp::new(1));
        }
        let mut state = CYCLIC_LCM_VERIFY_SEED;
        for i in 3..n - 1 {
            let v = seeded_projection_vector(&mut state, n, &Fp::<3>::new(0));
            probes.row_mut(i).clone_from_slice(v.as_slice());
        }
        let mut a = FieldMatrix::<Fp<3>>::zeros(n, n);
        a.row_mut(0)
            .clone_from_slice(probes.nullspace()[0].as_slice());
        let routes =
            Routes::AUTOMATIC.with_transpose_tile(Extent::Exactly(3usize.try_into().unwrap()));
        let (p, seen) = observe_gemm(|| routes.on(&a).minpoly());
        assert_eq!(p, FieldPoly::monomial(Fp::new(1), 2));
        assert_eq!(seen.transpose_tile, Some(3));
    }

    fn cyclic_lcm_random_check<const P: u64>(n: usize, seeds: &[u64]) {
        for &seed in seeds {
            let a = random_fp::<P>(n, n, seed);
            let mp = a.minpoly();
            let ref_mp = ref_minpoly_via_basis_lcm(&a);
            assert_eq!(mp, ref_mp, "minpoly mismatch on Fp<{P}> n={n} seed={seed}",);
            let m_pa = mp.eval_at_matrix(&a);
            let zero = Fp::<P>::new(0);
            for i in 0..n {
                for j in 0..n {
                    assert_eq!(m_pa.get(i, j), zero);
                }
            }
            let cp = a.charpoly();
            let (_, r) = cp.div_rem(&mp);
            assert!(r.is_zero());
        }
    }

    #[test]
    fn test_minpoly_random_fp7_small() {
        for n in [2usize, 3, 4, 5, 6, 8, 10, 12, 16] {
            cyclic_lcm_random_check::<7>(n, &[1, 2, 3, 4, 5]);
        }
    }

    #[test]
    fn test_minpoly_random_fp251_small() {
        for n in [2usize, 3, 4, 5, 6, 8, 10, 12, 16] {
            cyclic_lcm_random_check::<251>(n, &[10, 20, 30, 40, 50]);
        }
    }

    #[test]
    fn test_minpoly_random_fp65521_small() {
        for n in [2usize, 4, 8, 12, 16] {
            cyclic_lcm_random_check::<65521>(n, &[100, 200, 300]);
        }
    }

    #[test]
    fn test_minpoly_random_fp_m31_small() {
        for n in [2usize, 4, 8, 12, 16] {
            cyclic_lcm_random_check::<MERSENNE_31>(n, &[1000, 2000, 3000]);
        }
    }

    #[test]
    fn test_frobenius_n_eq_0() {
        let a = FieldMatrix::<Fp<7>>::zeros(0, 0);
        let (p, f) = a.frobenius_form();
        assert_eq!(p.shape(), (0, 0));
        assert_eq!(f.shape(), (0, 0));
    }

    #[test]
    fn test_charpoly_n_eq_1() {
        let mut a = FieldMatrix::<Fp<7>>::zeros(1, 1);
        a.set(0, 0, Fp::<7>::new(3));
        let cp = a.charpoly();
        // x − 3 ≡ x + 4 (mod 7).
        assert_eq!(cp.degree(), Some(1));
        assert_eq!(cp.coeff(1), Fp::<7>::new(1));
        assert_eq!(cp.coeff(0), Fp::<7>::new(4));
        check_cayley_hamilton(&a);
    }

    #[test]
    fn test_charpoly_identity_n5() {
        let id = FieldMatrix::<Fp<7>>::identity(5);
        check_cayley_hamilton(&id);
        check_charpoly_basic(&id);
        // minpoly = x − 1.
        assert_eq!(id.minpoly().degree(), Some(1));
    }

    #[test]
    fn test_charpoly_zero_n5() {
        let a = FieldMatrix::<Fp<7>>::zeros(5, 5);
        check_cayley_hamilton(&a);
        check_charpoly_basic(&a);
        // minpoly = x.
        let mp = a.minpoly();
        assert_eq!(mp.degree(), Some(1));
        assert_eq!(mp.coeff(0), Fp::<7>::new(0));
        // charpoly = x^5.
        let cp = a.charpoly();
        for k in 0..5 {
            assert_eq!(cp.coeff(k), Fp::<7>::new(0));
        }
        assert_eq!(cp.coeff(5), Fp::<7>::new(1));
    }

    #[test]
    fn test_charpoly_diagonal() {
        let mut a = FieldMatrix::<Fp<7>>::zeros(4, 4);
        a.set(0, 0, Fp::<7>::new(2));
        a.set(1, 1, Fp::<7>::new(3));
        a.set(2, 2, Fp::<7>::new(5));
        a.set(3, 3, Fp::<7>::new(2));
        check_cayley_hamilton(&a);
        check_frobenius_form(&a);
        // charpoly = (x − 2)²(x − 3)(x − 5).
        let cp = a.charpoly();
        assert_eq!(cp.degree(), Some(4));
        assert_eq!(cp.eval(&Fp::<7>::new(2)), Fp::<7>::new(0));
        assert_eq!(cp.eval(&Fp::<7>::new(3)), Fp::<7>::new(0));
        assert_eq!(cp.eval(&Fp::<7>::new(5)), Fp::<7>::new(0));
    }

    #[test]
    fn test_charpoly_scalar_multiple_of_identity() {
        let mut a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(4, 4);
        for i in 0..4 {
            a.set(i, i, Fp::<MERSENNE_31>::new(3));
        }
        check_cayley_hamilton(&a);
        check_frobenius_form(&a);
        // minpoly = x − 3, charpoly = (x − 3)^4.
        let mp = a.minpoly();
        assert_eq!(mp.degree(), Some(1));
        assert_eq!(
            mp.eval(&Fp::<MERSENNE_31>::new(3)),
            Fp::<MERSENNE_31>::new(0)
        );
    }

    #[test]
    fn test_charpoly_companion_matrix() {
        // Companion of x^3 + 2x^2 + 3x + 5 over Fp<7>:
        //   [[0, 0, −5], [1, 0, −3], [0, 1, −2]] = [[0,0,2],[1,0,4],[0,1,5]] mod 7.
        let mut a = FieldMatrix::<Fp<7>>::zeros(3, 3);
        a.set(1, 0, Fp::<7>::new(1));
        a.set(2, 1, Fp::<7>::new(1));
        a.set(0, 2, Fp::<7>::new(2)); // −5 ≡ 2
        a.set(1, 2, Fp::<7>::new(4)); // −3 ≡ 4
        a.set(2, 2, Fp::<7>::new(5)); // −2 ≡ 5
        check_cayley_hamilton(&a);
        check_charpoly_basic(&a);
        let cp = a.charpoly();
        assert_eq!(cp.coeff(3), Fp::<7>::new(1));
        assert_eq!(cp.coeff(2), Fp::<7>::new(2));
        assert_eq!(cp.coeff(1), Fp::<7>::new(3));
        assert_eq!(cp.coeff(0), Fp::<7>::new(5));
        // For a companion matrix the minpoly equals the charpoly.
        assert_eq!(a.minpoly(), cp);
    }

    #[test]
    fn test_charpoly_singular_matrix() {
        let f1 = random_fp::<MERSENNE_31>(5, 1, 0xAAAA);
        let f2 = random_fp::<MERSENNE_31>(1, 5, 0xBBBB);
        let a = gemm(&f1, &f2);
        // A is rank ≤ 1 ⇒ at least 4 zero eigenvalues ⇒ charpoly has x^4
        // as a factor.
        check_cayley_hamilton(&a);
        let cp = a.charpoly();
        assert_eq!(
            cp.eval(&Fp::<MERSENNE_31>::new(0)),
            Fp::<MERSENNE_31>::new(0)
        );
    }

    #[test]
    fn test_charpoly_random_fp7() {
        for seed in 0..5u64 {
            let a = random_fp::<7>(4, 4, seed);
            check_cayley_hamilton(&a);
            check_charpoly_basic(&a);
        }
    }

    #[test]
    fn test_charpoly_random_fp65521() {
        for seed in 0..3u64 {
            let a = random_fp::<65521>(4, 4, seed);
            check_cayley_hamilton(&a);
            check_charpoly_basic(&a);
        }
    }

    #[test]
    fn test_charpoly_random_mersenne31() {
        for seed in 0..3u64 {
            let a = random_fp::<MERSENNE_31>(5, 5, seed);
            check_cayley_hamilton(&a);
            check_charpoly_basic(&a);
        }
    }

    #[test]
    fn test_charpoly_random_gf2m8() {
        for seed in 0..3u64 {
            let a = random_gf2m8(4, 4, seed);
            check_cayley_hamilton(&a);
            check_charpoly_basic(&a);
        }
    }

    #[test]
    fn test_charpoly_random_gf2m16() {
        for seed in 0..3u64 {
            let a = random_gf2m16(4, 4, seed);
            check_cayley_hamilton(&a);
            check_charpoly_basic(&a);
        }
    }

    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    /// Compares `charpoly` against the Lagrange interpolation of
    /// `det(xI − A)` at `n + 1` distinct points drawn by `sample`.
    fn check_interpolation_charpoly_generic<F, S>(a: &FieldMatrix<F>, seed: u64, mut sample: S)
    where
        F: FiniteField,
        S: FnMut(&mut StdRng, &F) -> F,
    {
        let n = a.rows();
        if n == 0 {
            return;
        }
        let zero = a.get(0, 0).zero_like();
        let mut rng = StdRng::seed_from_u64(seed);

        let mut pts: Vec<F> = Vec::with_capacity(n + 1);
        let mut attempts = 0usize;
        while pts.len() < n + 1 {
            let x = sample(&mut rng, &zero);
            if !pts.contains(&x) {
                pts.push(x);
            }
            attempts += 1;
            assert!(
                attempts < 10_000,
                "interpolation cross-check: failed to sample {} distinct points; \
                 field is probably smaller than n+1 (consider lowering n)",
                n + 1
            );
        }

        let mut vals: Vec<F> = Vec::with_capacity(n + 1);
        for x in &pts {
            let mut m = FieldMatrix::<F>::new(n, n, zero.clone());
            for i in 0..n {
                for j in 0..n {
                    let a_ij = a.get(i, j);
                    let cell = if i == j {
                        x.clone() - a_ij
                    } else {
                        zero.clone() - a_ij
                    };
                    m.set(i, j, cell);
                }
            }
            vals.push(m.det());
        }
        let pairs: Vec<(F, F)> = pts.iter().cloned().zip(vals.iter().cloned()).collect();
        let p = crate::field::interpolate_barycentric(&pairs)
            .expect("Lagrange interpolation must succeed at distinct points");
        assert_eq!(
            p,
            a.charpoly(),
            "interpolated det(xI − A) should equal charpoly(A)"
        );
    }

    fn sample_fp<const P: u64>(rng: &mut StdRng, _zero: &Fp<P>) -> Fp<P> {
        Fp::<P>::new(rng.gen::<u64>() % P)
    }

    fn sample_gf2m_wide_1<C: Gf2mWideConfig<1>>(
        rng: &mut StdRng,
        _zero: &Gf2mWide<1, C>,
    ) -> Gf2mWide<1, C> {
        let mask: u64 = if C::M >= 64 {
            u64::MAX
        } else {
            (1u64 << C::M) - 1
        };
        Gf2mWide::<1, C>::new([rng.gen::<u64>() & mask])
    }

    /// `n = 5`: the interpolation needs `n + 1` distinct points of GF(7).
    #[test]
    fn test_charpoly_via_interpolation_random_fp7() {
        for seed in 0..3u64 {
            let a = random_fp::<7>(5, 5, seed);
            check_interpolation_charpoly_generic(&a, seed.wrapping_add(0xA1), sample_fp::<7>);
        }
    }

    #[test]
    fn test_charpoly_via_interpolation_random_fp65521() {
        for seed in 0..3u64 {
            let a = random_fp::<65521>(4, 4, seed);
            check_interpolation_charpoly_generic(&a, seed.wrapping_add(0xA2), sample_fp::<65521>);
        }
    }

    #[test]
    fn test_charpoly_via_interpolation_random_mersenne31() {
        for seed in 0..3u64 {
            let a = random_fp::<MERSENNE_31>(4, 4, seed);
            check_interpolation_charpoly_generic(
                &a,
                seed.wrapping_add(0xA3),
                sample_fp::<MERSENNE_31>,
            );
        }
    }

    #[test]
    fn test_charpoly_via_interpolation_random_gf2m8() {
        for seed in 0..3u64 {
            let a = random_gf2m8(4, 4, seed);
            check_interpolation_charpoly_generic(
                &a,
                seed.wrapping_add(0xA4),
                sample_gf2m_wide_1::<Poly11b>,
            );
        }
    }

    #[test]
    fn test_charpoly_via_interpolation_random_gf2m16() {
        for seed in 0..3u64 {
            let a = random_gf2m16(4, 4, seed);
            check_interpolation_charpoly_generic(
                &a,
                seed.wrapping_add(0xA5),
                sample_gf2m_wide_1::<crate::gf2m::DvbT2Degree16>,
            );
        }
    }

    #[test]
    fn test_charpoly_via_interpolation_singular() {
        let f1 = random_fp::<MERSENNE_31>(4, 1, 0xC0FFEE);
        let f2 = random_fp::<MERSENNE_31>(1, 4, 0xC0FFEF);
        let a = gemm(&f1, &f2);
        check_interpolation_charpoly_generic(&a, 0xC0FFEE, sample_fp::<MERSENNE_31>);
    }

    #[test]
    fn test_frobenius_form_random_fp7() {
        for seed in 0..3u64 {
            let a = random_fp::<7>(4, 4, seed);
            check_frobenius_form(&a);
        }
    }

    #[test]
    fn test_frobenius_form_random_fp65521() {
        for seed in 0..3u64 {
            let a = random_fp::<65521>(4, 4, seed);
            check_frobenius_form(&a);
        }
    }

    #[test]
    fn test_frobenius_form_random_mersenne31() {
        for seed in 0..3u64 {
            let a = random_fp::<MERSENNE_31>(5, 5, seed);
            check_frobenius_form(&a);
        }
    }

    #[test]
    fn test_frobenius_form_random_gf2m8() {
        for seed in 0..3u64 {
            let a = random_gf2m8(4, 4, seed);
            check_frobenius_form(&a);
        }
    }

    #[test]
    fn test_frobenius_form_random_gf2m16() {
        for seed in 0..3u64 {
            let a = random_gf2m16(4, 4, seed);
            check_frobenius_form(&a);
        }
    }

    #[test]
    fn test_free_function_aliases_match_methods() {
        let a = random_fp::<MERSENNE_31>(4, 4, 0x42424242);
        assert_eq!(a.charpoly(), super::charpoly(&a));
        assert_eq!(a.minpoly(), super::minpoly(&a));
        let (p1, f1) = a.frobenius_form();
        let (p2, f2) = super::frobenius_form(&a);
        assert_eq!(p1, p2);
        assert_eq!(f1, f2);
    }

    #[test]
    fn test_kg_n_eq_0() {
        let a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(0, 0);
        let p = a
            .charpoly_keller_gehrig(0xC0FFEE)
            .expect("KG must succeed on n=0");
        assert_eq!(p.degree(), Some(0));
        assert!(p.leading_coeff().unwrap().is_one());
    }

    #[test]
    #[should_panic(expected = "charpoly_keller_gehrig: input must be square")]
    fn test_kg_rejects_non_square_empty_columns() {
        let a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(2, 0);
        a.charpoly_keller_gehrig(0xC0FFEE);
    }

    #[test]
    fn test_kg_n_eq_1() {
        let mut a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(1, 1);
        a.set(0, 0, Fp::<MERSENNE_31>::new(42));
        let p = a
            .charpoly_keller_gehrig(0xC0FFEE)
            .expect("KG must succeed on n=1");
        assert_eq!(p.degree(), Some(1));
        assert_eq!(p.coeff(1), Fp::<MERSENNE_31>::new(1));
        assert_eq!(p.coeff(0), Fp::<MERSENNE_31>::new(MERSENNE_31 - 42));
    }

    #[test]
    fn scoped_frobenius_reductions_take_byte_panels() {
        use crate::carrier_families::Gf961;
        use crate::field::matrix::observe_gemm;
        use crate::gfpn::ConstQuotient;
        use crate::reference::Extent;

        // The generator joins the x and x − 2 eigenspaces. All nontrivial
        // reductions start in the first two rows.
        let mut a = FieldMatrix::<ConstQuotient<2, Gf961>>::zeros(8, 8);
        a.set(0, 0, ConstQuotient::new([Fp::new(2), Fp::new(0)]));
        let expected = a.frobenius_form();
        for width in [1usize, 2] {
            let choice =
                Routes::AUTOMATIC.with_byte_panels(Extent::Exactly(width.try_into().unwrap()));
            let (pair, seen) = observe_gemm(|| choice.on(&a).frobenius_form());
            assert_eq!(pair, expected);
            assert_eq!(seen.byte_panel_cols, Some(width));
        }
    }

    #[test]
    fn scoped_generic_krylov_and_annihilation_take_byte_panels() {
        use crate::carrier_families::{diagonal, Gf961};
        use crate::field::matrix::observe_gemm;
        use crate::gfpn::ConstQuotient;
        use crate::reference::Extent;

        let two = ConstQuotient::<2, Gf961>::new([Fp::new(2), Fp::new(0)]);
        let a = diagonal(8, &two.zero_like(), |_| two);
        let p = a.minpoly();
        // Only the first pivot scales a residual, so the final observed
        // panel still spans the full vector in the generic decomposition.
        let mut first = a.clone();
        for i in 1..first.rows() {
            first.set(i, i, two.zero_like());
        }
        let expected = first.charpoly_cubic();
        for width in [1usize, 2] {
            let choice =
                Routes::AUTOMATIC.with_byte_panels(Extent::Exactly(width.try_into().unwrap()));
            let (cp, cubic) = observe_gemm(|| choice.on(&first).charpoly_cubic_generic_route());
            let (mp, generic) = observe_gemm(|| choice.on(&a).minpoly_generic_route());
            let (count, check) = observe_gemm(|| choice.on(&a).minpoly_annihilation_check(&p));
            assert_eq!(cp, expected);
            assert_eq!(mp, p);
            assert_eq!(count, Some(a.rows()));
            assert_eq!(
                [
                    cubic.byte_panel_cols,
                    generic.byte_panel_cols,
                    check.byte_panel_cols
                ],
                [Some(width); 3]
            );
        }
    }

    #[test]
    fn test_kg_scoped_products_and_solve() {
        use crate::field::matrix::observe_gemm;
        use crate::field::ple::{
            last_effective_ple_base_route, reset_last_effective_ple_base_route, PleBaseRoute,
        };
        use crate::reference::{Extent, PleShape};

        let exact = |n: usize| Extent::Exactly(n.try_into().unwrap());
        let routes = Routes::AUTOMATIC
            .with_transpose_tile(exact(3))
            .with_ple(PleShape::AUTOMATIC.with_scalar_base(exact(17)));
        // A noncyclic input stops before verification. At order two the only
        // product is the Krylov prefix, and at order three A is also squared.
        for n in [2, 3] {
            let a = FieldMatrix::<Fp<65521>>::identity(n);
            reset_last_effective_ple_base_route();
            let (p, seen) = observe_gemm(|| routes.on(&a).charpoly_keller_gehrig(1));
            assert_eq!(p, None);
            assert_eq!(seen.transpose_tile, Some(3));
            assert_eq!(
                last_effective_ple_base_route(),
                Some((17, PleBaseRoute::ScalarBase))
            );
        }
        // Only the owned square reaches the byte panels at this order.
        let a = FieldMatrix::<Fp<31>>::identity(3);
        let choice = routes.with_byte_panels(exact(1));
        let (p, seen) = observe_gemm(|| choice.on(&a).charpoly_keller_gehrig(1));
        assert_eq!(p, None);
        assert_eq!(seen.byte_panel_cols, Some(1));

        let a = random_fp::<65521>(8, 8, 0xABCD);
        let expected = a.charpoly_keller_gehrig(0x101);
        assert_eq!(expected, Some(a.charpoly_cubic()));
        for bytes in [3, 5] {
            let choice = routes.with_transpose_tile(exact(bytes));
            let (p, seen) = observe_gemm(|| choice.on(&a).charpoly_keller_gehrig(0x101));
            assert_eq!(p, expected);
            assert_eq!(seen.transpose_tile, Some(bytes));
        }
        assert_eq!(a.charpoly_keller_gehrig(0x101), expected);
    }

    #[test]
    fn test_kg_products_match_cubic_on_panel_and_generic_fields() {
        fn compare<const P: u64>() {
            for n in [2, 3, 4, 8, 16, 32] {
                for seed in 0..3u64 {
                    let a = random_fp::<P>(n, n, seed.wrapping_mul(0xABCD));
                    let cubic = a.charpoly_cubic();
                    for product in [
                        SchurProduct::Fused,
                        SchurProduct::Winograd(crate::field::winograd::WinogradAdmission::MinDim(
                            4,
                        )),
                    ] {
                        let kg =
                            keller_gehrig_charpoly(Routes::AUTOMATIC, &a, 0x100 + seed, || product);
                        assert_eq!(kg.as_ref(), Some(&cubic), "p={P} n={n} seed={seed}");
                    }
                }
            }
        }
        compare::<MERSENNE_31>();
        compare::<65521>();
    }

    #[test]
    fn test_kg_solve_uses_winograd_and_matches_cubic() {
        use crate::field::winograd::WINOGRAD_SPLITS;
        let a = random_fp::<MERSENNE_31>(17, 17, 0x4b47);
        let cubic = a.charpoly_cubic();
        WINOGRAD_SPLITS.set(0);
        assert_eq!(
            keller_gehrig_charpoly(Routes::AUTOMATIC, &a, 0x100, || { SchurProduct::Fused })
                .as_ref(),
            Some(&cubic)
        );
        assert_eq!(WINOGRAD_SPLITS.get(), 0);
        let kg = keller_gehrig_charpoly(Routes::AUTOMATIC, &a, 0x100, || {
            SchurProduct::Winograd(crate::field::winograd::WinogradAdmission::MinDim(4))
        });
        assert_eq!(kg, Some(cubic));
        assert!(
            WINOGRAD_SPLITS.get() > 0,
            "no Winograd split in the KG solve"
        );
    }

    #[test]
    fn test_kg_winograd_schur_matches_cubic_near_2_61() {
        // The Krylov solve at n = 80 has Schur updates with inner
        // dimension above 32, the field's `max_unreduced_additions() / 2`.
        const MERSENNE_61: u64 = (1 << 61) - 1;
        let a = random_fp::<MERSENNE_61>(80, 80, 0x4b61);
        let cubic = a.charpoly_cubic();
        let kg = keller_gehrig_charpoly(Routes::AUTOMATIC, &a, 0x161, || {
            SchurProduct::Winograd(crate::field::winograd::WinogradAdmission::MinDim(4))
        });
        assert_eq!(kg, Some(cubic));
    }

    #[test]
    fn test_kg_retries_a_singular_krylov_basis() {
        let mut a = FieldMatrix::new(2, 2, Fp::<MERSENNE_31>::new(0));
        a.set(0, 0, Fp::new(2));
        a.set(1, 1, Fp::new(3));
        // Seed zero falls back to e_0; seed one supplies two nonzero coordinates.
        for product in [
            SchurProduct::Fused,
            SchurProduct::Winograd(crate::field::winograd::WinogradAdmission::MinDim(2)),
        ] {
            assert!(keller_gehrig_attempt(Routes::AUTOMATIC, &a, 0, product).is_none());
            let expected = Some(a.charpoly_cubic());
            assert_eq!(
                keller_gehrig_attempt(Routes::AUTOMATIC, &a, 1, product),
                expected
            );
            assert_eq!(
                keller_gehrig_charpoly(Routes::AUTOMATIC, &a, 0, || product),
                expected
            );
        }
    }

    #[test]
    fn test_kg_singular_matrix() {
        let f1 = random_fp::<MERSENNE_31>(6, 1, 0x111);
        let f2 = random_fp::<MERSENNE_31>(1, 6, 0x222);
        let a = gemm(&f1, &f2);
        let cubic = a.charpoly_cubic();
        // A rank-1 matrix has characteristic polynomial x^6 - tr(A) x^5.
        let zero = Fp::<MERSENNE_31>::new(0);
        let expected = FieldPoly::new(vec![
            zero,
            zero,
            zero,
            zero,
            zero,
            Fp::<MERSENNE_31>::new(MERSENNE_31) - a.trace(),
            Fp::<MERSENNE_31>::new(1),
        ]);
        assert_eq!(cubic, expected);
        // The minimal polynomial has degree 2 < 6, so no vector is cyclic
        // and every Krylov matrix is singular: KG returns None. The projection
        // declines for the same reason, so `charpoly` runs the cubic route.
        assert!(a.charpoly_keller_gehrig(0x333).is_none());
        assert_eq!(a.charpoly(), expected);
        let pa = cubic.eval_at_matrix(&a);
        for i in 0..6 {
            for j in 0..6 {
                assert_eq!(pa.get(i, j), Fp::<MERSENNE_31>::new(0));
            }
        }
    }

    #[test]
    fn declined_projection_runs_the_cubic_route_without_keller_gehrig() {
        let a = FieldMatrix::<Fp<MERSENNE_31>>::identity(2);
        // (x − 1)² = x² − 2x + 1; the minimal polynomial x − 1 has degree one.
        let expected = FieldPoly::new([1, MERSENNE_31 - 2, 1].map(Fp::new).to_vec());
        assert!(wiedemann_full_degree_charpoly(Routes::AUTOMATIC, &a).is_none());

        KELLER_GEHRIG_ATTEMPTS.set(0);
        assert_eq!(a.charpoly(), expected);
        assert_eq!(KELLER_GEHRIG_ATTEMPTS.get(), 0);
        assert_eq!(a.charpoly_cubic(), expected);

        assert!(a.charpoly_keller_gehrig(0).is_none());
        assert_eq!(KELLER_GEHRIG_ATTEMPTS.get(), KG_MAX_RETRIES);
    }

    #[test]
    fn keller_gehrig_matches_charpoly_on_an_order_65_companion_matrix() {
        const N: usize = 65;
        // A companion matrix is nonderogatory and has its generator as charpoly.
        let mut coeffs = random_fp::<MERSENNE_31>(1, N, 0x65)
            .as_data_slice()
            .to_vec();
        let mut a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(N, N);
        for (i, c) in coeffs.iter().enumerate() {
            a.set(i, N - 1, -*c);
            if i > 0 {
                a.set(i, i - 1, Fp::new(1));
            }
        }
        coeffs.push(Fp::new(1));
        let expected = FieldPoly::new(coeffs);
        assert_eq!(a.charpoly(), expected);
        assert_eq!(
            a.charpoly_keller_gehrig(0x4B65_6C6C_6572_4768),
            Some(expected)
        );
    }

    #[test]
    fn test_dispatch_matches_cubic_m31() {
        let a = random_fp::<MERSENNE_31>(8, 8, 0x4444);
        assert_eq!(a.charpoly(), a.charpoly_cubic());
    }

    #[test]
    fn test_dispatch_matches_cubic_gf2m8() {
        let a = random_gf2m8(16, 16, 0x5555);
        assert_eq!(a.charpoly(), a.charpoly_cubic());
    }

    #[test]
    fn test_cardinality_log2_hint_values() {
        assert_eq!(<Fp<7> as FiniteField>::cardinality_log2_hint(), Some(2));
        assert_eq!(
            <Fp<65521> as FiniteField>::cardinality_log2_hint(),
            Some(15)
        );
        assert_eq!(
            <Fp<MERSENNE_31> as FiniteField>::cardinality_log2_hint(),
            Some(30)
        );
        assert_eq!(<Gf2m8 as FiniteField>::cardinality_log2_hint(), Some(8));
        assert_eq!(<Gf2m16 as FiniteField>::cardinality_log2_hint(), Some(16));
        use crate::gf2m::Gf2mElement;
        assert!(<Gf2mElement as FiniteField>::cardinality_log2_hint().is_none());
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(16))]

        #[test]
        fn proptest_cayley_hamilton_fp_m31(
            n in 1usize..=4,
            seed in any::<u64>(),
        ) {
            let a = random_fp::<MERSENNE_31>(n, n, seed);
            let cp = a.charpoly();
            let pa = cp.eval_at_matrix(&a);
            let zero = Fp::<MERSENNE_31>::new(0);
            for i in 0..n {
                for j in 0..n {
                    prop_assert_eq!(pa.get(i, j), zero);
                }
            }
            let mp = a.minpoly();
            let (_, r) = cp.div_rem(&mp);
            prop_assert!(r.is_zero());
        }

        #[test]
        fn proptest_cayley_hamilton_gf2m8(
            n in 1usize..=4,
            seed in any::<u64>(),
        ) {
            let a = random_gf2m8(n, n, seed);
            let cp = a.charpoly();
            let pa = cp.eval_at_matrix(&a);
            let zero = Gf2m8::new([0]);
            for i in 0..n {
                for j in 0..n {
                    prop_assert_eq!(pa.get(i, j), zero);
                }
            }
        }

        #[test]
        fn proptest_frobenius_conjugation_fp_m31(
            n in 1usize..=4,
            seed in any::<u64>(),
        ) {
            let a = random_fp::<MERSENNE_31>(n, n, seed);
            let (p, fm) = a.frobenius_form();
            let pinv = p.inv().expect("P must be invertible");
            let ap = gemm(&a, &p);
            let pinv_ap = gemm(&pinv, &ap);
            prop_assert_eq!(pinv_ap, fm);
        }

        #[test]
        fn proptest_kg_eq_cubic_fp_m31(
            n in 2usize..=12,
            seed in any::<u64>(),
        ) {
            let a = random_fp::<MERSENNE_31>(n, n, seed);
            let cubic = a.charpoly_cubic();
            let kg = a
                .charpoly_keller_gehrig(seed.wrapping_add(0xC0FFEE))
                .expect("KG must converge on Fp<MERSENNE_31>");
            prop_assert_eq!(cubic, kg);
        }

        /// A companion matrix is cyclic, so its minpoly equals its
        /// charpoly.
        #[test]
        fn proptest_companion_minpoly_eq_charpoly(
            n in 2usize..=5,
            seed in any::<u64>(),
        ) {
            let mut rng = crate::rng::Lcg::new(seed);
            let mut coeffs: Vec<Fp<MERSENNE_31>> = (0..n)
                .map(|_| {
                    Fp::<MERSENNE_31>::new(rng.next_u64() >> 33)
                })
                .collect();
            coeffs.push(Fp::<MERSENNE_31>::new(1));
            let p = FieldPoly::new(coeffs.clone());
            let mut a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(n, n);
            for i in 0..(n - 1) {
                a.set(i + 1, i, Fp::<MERSENNE_31>::new(1));
            }
            for i in 0..n {
                let neg = Fp::<MERSENNE_31>::new(0) - p.coeff(i);
                a.set(i, n - 1, neg);
            }
            let cp = a.charpoly();
            let mp = a.minpoly();
            prop_assert_eq!(&mp, &cp, "companion: minpoly should equal charpoly");
            prop_assert_eq!(&cp, &p, "companion: charpoly should equal generator poly");
        }

        #[test]
        fn proptest_wiedemann_minpoly_annihilates_fp_m31(
            n in 2usize..=8,
            seed in any::<u64>(),
        ) {
            let a = random_fp::<MERSENNE_31>(n, n, seed);
            let mp = a.minpoly();
            let pa = mp.eval_at_matrix(&a);
            let zero = Fp::<MERSENNE_31>::new(0);
            for i in 0..n {
                for j in 0..n {
                    prop_assert_eq!(pa.get(i, j), zero, "minpoly(A)[{},{}] != 0", i, j);
                }
            }
            let cp = a.charpoly();
            let (_, r) = cp.div_rem(&mp);
            prop_assert!(r.is_zero(), "minpoly does not divide charpoly");
            let ref_mp = ref_minpoly_via_basis_lcm(&a);
            prop_assert_eq!(&mp, &ref_mp, "Wiedemann minpoly != basis-LCM reference");
        }

        #[test]
        fn proptest_wiedemann_minpoly_annihilates_fp65521(
            n in 2usize..=6,
            seed in any::<u64>(),
        ) {
            let a = random_fp::<65521>(n, n, seed);
            let mp = a.minpoly();
            let pa = mp.eval_at_matrix(&a);
            let zero = Fp::<65521>::new(0);
            for i in 0..n {
                for j in 0..n {
                    prop_assert_eq!(pa.get(i, j), zero, "minpoly(A)[{},{}] != 0", i, j);
                }
            }
            let ref_mp = ref_minpoly_via_basis_lcm(&a);
            prop_assert_eq!(&mp, &ref_mp, "Wiedemann minpoly != basis-LCM reference for Fp<65521>");
        }

        #[test]
        fn proptest_packed_chain_polys_fp7_matches_scalar(
            n in 2usize..=32,
            seed in any::<u64>(),
        ) {
            let a = random_fp::<7>(n, n, seed);
            let packed_result = a.charpoly();
            let scalar_result = a.charpoly_cubic_scalar_chain_polys();
            prop_assert_eq!(
                packed_result,
                scalar_result,
                "packed chain-poly charpoly ≠ scalar charpoly for Fp<7> n={} seed={}",
                n,
                seed
            );
        }

        #[test]
        fn proptest_packed_chain_polys_fp251_matches_scalar(
            n in 2usize..=32,
            seed in any::<u64>(),
        ) {
            let a = random_fp::<251>(n, n, seed);
            let packed_result = a.charpoly();
            let scalar_result = a.charpoly_cubic_scalar_chain_polys();
            prop_assert_eq!(
                packed_result,
                scalar_result,
                "packed chain-poly charpoly ≠ scalar charpoly for Fp<251> n={} seed={}",
                n,
                seed
            );
        }
    }

    #[test]
    fn test_packed_chain_polys_fp251_charpoly_correctness() {
        for &n in &[2usize, 4, 8, 16, 32] {
            for seed in 0..5u64 {
                let a = random_fp::<251>(n, n, seed);
                let cp = a.charpoly();
                let pa = cp.eval_at_matrix(&a);
                let zero = crate::gfp::Fp::<251>::new(0);
                for i in 0..n {
                    for j in 0..n {
                        assert_eq!(
                            pa.get(i, j),
                            zero,
                            "Cayley–Hamilton failed for Fp<251> n={} seed={} at ({},{})",
                            n,
                            seed,
                            i,
                            j
                        );
                    }
                }
                let scalar = a.charpoly_cubic();
                assert_eq!(
                    cp, scalar,
                    "packed ≠ scalar charpoly for Fp<251> n={} seed={}",
                    n, seed
                );
            }
        }
    }

    #[test]
    fn test_packed_chain_polys_fp7_charpoly_correctness() {
        for &n in &[2usize, 4, 8, 16] {
            for seed in 0..5u64 {
                let a = random_fp::<7>(n, n, seed);
                let cp = a.charpoly();
                let scalar = a.charpoly_cubic();
                assert_eq!(
                    cp, scalar,
                    "packed ≠ scalar charpoly for Fp<7> n={} seed={}",
                    n, seed
                );
            }
        }
    }

    /// `B ⊕ B` for a random `B` of order `⌊n/2⌋`, plus a trailing `1` on the
    /// diagonal for odd `n`: derogatory for `n ≥ 2`.
    fn doubled_block<const P: u64>(n: usize, seed: u64) -> FieldMatrix<Fp<P>> {
        let h = n / 2;
        let b = random_fp::<P>(h, h, seed);
        let mut a = FieldMatrix::<Fp<P>>::zeros(n, n);
        for r in 0..h {
            for c in 0..h {
                a.set(r, c, b.get(r, c));
                a.set(h + r, h + c, b.get(r, c));
            }
        }
        if n % 2 == 1 {
            a.set(n - 1, n - 1, Fp::new(1));
        }
        a
    }

    /// Cyclic, derogatory, nilpotent, identity and scalar inputs of order
    /// `n`, each with whether it is cyclic for `n ≥ 2` and whether the charpoly
    /// shortcut must be taken (`None`: either way). The seeded projection of
    /// a Jordan block reaches degree `n` only when its corner coordinates
    /// are non-zero.
    #[allow(clippy::type_complexity)]
    fn wiedemann_shortcut_inputs<const P: u64>(
        n: usize,
    ) -> Vec<(&'static str, FieldMatrix<Fp<P>>, bool, Option<bool>)> {
        let cyclic = n >= 2;
        let mut scalar = FieldMatrix::<Fp<P>>::identity(n);
        for i in 0..n {
            scalar.set(i, i, Fp::new(5));
        }
        let mut inputs = vec![
            (
                "random",
                random_fp::<P>(n, n, 0x5EED ^ n as u64),
                cyclic,
                Some(cyclic),
            ),
            (
                "nilpotent Jordan block",
                jordan_block::<P>(n, 0),
                cyclic,
                None,
            ),
            (
                "identity",
                FieldMatrix::<Fp<P>>::identity(n),
                false,
                Some(false),
            ),
            ("scalar", scalar, false, Some(false)),
        ];
        if n >= 2 {
            let third = n / 3;
            inputs.push((
                "doubled block",
                doubled_block::<P>(n, 0xB10C ^ n as u64),
                false,
                Some(false),
            ));
            inputs.push((
                "nilpotent Jordan sum",
                jordan_direct_sum::<P>(n - third, third, 0),
                third == 0,
                None,
            ));
            inputs.push((
                "Jordan sum",
                jordan_direct_sum::<P>(n - third, third, 3),
                third == 0,
                None,
            ));
        }
        inputs
    }

    /// The full-degree Wiedemann shortcuts of `charpoly` and `minpoly` return
    /// what the routes without them return, and the charpoly shortcut is
    /// taken exactly on the cyclic inputs.
    fn check_wiedemann_shortcut<const P: u64>() {
        for n in [0usize, 1, 2, 63, 64, 65] {
            for (name, a, cyclic, shortcut) in wiedemann_shortcut_inputs::<P>(n) {
                let cp = a.charpoly();
                assert_eq!(
                    cp,
                    a.charpoly_cubic_generic_route(),
                    "charpoly {name} n={n}"
                );
                let taken = wiedemann_full_degree_charpoly(Routes::AUTOMATIC, &a);
                if let Some(p) = &taken {
                    assert_eq!(p, &cp, "shortcut {name} n={n}");
                }
                if let Some(expected) = shortcut {
                    assert_eq!(taken.is_some(), expected, "shortcut {name} n={n}");
                }
                let mp = a.minpoly();
                assert_eq!(mp, a.minpoly_generic_route(), "minpoly {name} n={n}");
                if n > 0 {
                    assert_eq!(mp, ref_minpoly_via_basis_lcm(&a), "minpoly {name} n={n}");
                }
                assert_eq!(mp.degree() == Some(n), cyclic || n <= 1, "{name} n={n}");
            }
        }
    }

    #[test]
    fn test_wiedemann_full_degree_shortcut_matches_existing_routes() {
        check_wiedemann_shortcut::<65521>();
        check_wiedemann_shortcut::<MERSENNE_31>();
        check_wiedemann_shortcut::<4_611_686_018_427_387_847>();
    }

    #[cfg(all(feature = "simd", not(verify_lean)))]
    #[test]
    fn block_krylov_transpose_uses_scoped_tile() {
        use crate::field::matrix::observe_gemm;
        use crate::reference::Extent;

        gf2_kernels_simd::contract::require_detected(
            "avx2+fma",
            crate::simd::maybe_fp_medium_f64(),
        );
        let n = 64;
        let a = random_fp::<65521>(n, n, 0x5EED ^ n as u64);
        let choice = Routes::AUTOMATIC
            .with_krylov_width(Extent::Exactly(2usize.try_into().unwrap()))
            .with_transpose_tile(Extent::Exactly(3usize.try_into().unwrap()));
        let (p, seen) = observe_gemm(|| choice.on(&a).charpoly());
        assert_eq!(p, a.charpoly_cubic());
        assert_eq!(seen.krylov_width, Some(2));
        assert_eq!(seen.transpose_tile, Some(3));
    }

    #[cfg(all(feature = "simd", not(verify_lean)))]
    #[test]
    fn block_krylov_full_degree_matches_cyclic_decomposition() {
        gf2_kernels_simd::contract::require_detected(
            "avx2+fma",
            crate::simd::maybe_fp_medium_f64(),
        );
        for n in [0, 1, 63, 64, 65] {
            for (name, a, cyclic, _) in wiedemann_shortcut_inputs::<65521>(n) {
                let expected = a.charpoly_cubic_generic_route();
                for width in [2, 4, 12] {
                    let result = block_krylov::full_degree(Routes::AUTOMATIC, &a, width);
                    if let Some(p) = result.as_ref() {
                        assert!(cyclic, "{name} n={n} k={width}");
                        assert_eq!(p, &expected, "{name} n={n} k={width}");
                    }
                    if name == "random" && n >= 2 {
                        assert!(result.is_some(), "{name} n={n} k={width}");
                    }
                }
            }
        }
    }

    /// The word primes of the fused packed sweep, one plane and two.
    #[test]
    fn test_wiedemann_full_degree_shortcut_matches_existing_routes_on_word_primes() {
        check_wiedemann_shortcut::<1_000_003>();
        check_wiedemann_shortcut::<4_294_967_291>();
    }

    /// The projected terms are `⟨v, A^k u⟩` whether the packed form fuses
    /// `A · x` with `Aᵀ · w` or not, and word primes take the fused route
    /// where the kernel bundle exists.
    fn check_projection_terms<const P: u64>() {
        for n in [1usize, 2, 63, 64, 65] {
            let a = random_fp::<P>(n, n, 0xF05E ^ n as u64);
            let mut state = WIEDEMANN_DEFAULT_SEED;
            let u = seeded_projection_vector(&mut state, n, &Fp::<P>::new(0));
            let v = seeded_projection_vector(&mut state, n, &Fp::<P>::new(0));
            let len = 2 * n + 1;
            let mut expected = Vec::with_capacity(len);
            let mut cur = u.clone();
            for _ in 0..len {
                expected.push(v.dot(&cur));
                cur = a.matvec(&cur);
            }
            for packing in [true, false] {
                let driver = MatvecDriver::with_packing(&a, packing);
                let got = projection_terms(&driver, u.clone(), &v, len);
                assert_eq!(got, expected, "P={P} n={n} packing={packing}");
                let mut terms = Projection::new(&driver, u.clone(), &v);
                terms.next_term();
                terms.next_term();
                let word = (1 << 16..1 << 32).contains(&P);
                let fused = packing && word && crate::simd::maybe_fp_medium_f64().is_some();
                assert_eq!(
                    terms.fused == Some(true),
                    fused,
                    "P={P} n={n} packing={packing}"
                );
            }
        }
    }

    #[test]
    fn test_projection_terms_match_with_and_without_the_fused_route() {
        check_projection_terms::<65521>();
        check_projection_terms::<1_000_003>();
        check_projection_terms::<MERSENNE_31>();
        check_projection_terms::<4_294_967_291>();
        check_projection_terms::<4_611_686_018_427_387_847>();
    }

    /// Counts the products a [`MatvecDriver`] asks of its packed form,
    /// fused or one-sided.
    struct CountingMatvec<'a, F: FiniteField> {
        a: &'a FieldMatrix<F>,
        at: FieldMatrix<F>,
        fused: bool,
        products: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl<F: FiniteField> PackedMatvec<F> for CountingMatvec<'_, F> {
        fn matvec(&self, x: &[F], out: &mut [F]) {
            self.products.set(self.products.get() + 1);
            let y = self.a.matvec(&FieldVec::from(x.to_vec()));
            out.clone_from_slice(y.as_slice());
        }

        fn matvec_and_transposed(&self, x: &[F], w: &[F], out: &mut [F]) -> Option<Vec<F>> {
            if !self.fused {
                return None;
            }
            self.products.set(self.products.get() + 1);
            out.clone_from_slice(self.a.matvec(&FieldVec::from(x.to_vec())).as_slice());
            Some(
                self.at
                    .matvec(&FieldVec::from(w.to_vec()))
                    .as_slice()
                    .to_vec(),
            )
        }
    }

    /// An early-stopped sequence pays only the products its terms need:
    /// `t - 1` one-sided or `⌈(t - 1)/2⌉` fused sweeps for `t` terms. With
    /// three distinct diagonal values, each eight times, the terms
    /// `8 (2^k + 3^k + 4^k)` have linear complexity 3, so the offer comes
    /// after `t = 2·3 + δ` terms.
    #[test]
    fn test_early_stopped_krylov_sequence_pays_no_product_ahead() {
        type F = Fp<1_000_003>;
        let n = 24;
        let mut a = FieldMatrix::<F>::zeros(n, n);
        for i in 0..n {
            a.set(i, i, F::new(2 + (i % 3) as u64));
        }
        let terms = 2 * 3 + minpoly_route::<F>(n).early_stop_window;
        for fused in [false, true] {
            let products = std::rc::Rc::new(std::cell::Cell::new(0));
            let driver = MatvecDriver {
                a: &a,
                packed: Some(Box::new(CountingMatvec {
                    a: &a,
                    at: a.transpose(),
                    fused,
                    products: products.clone(),
                })),
                rows: n,
                cols: n,
            };
            let ones = FieldVec::<F>::from(vec![F::new(1); n]);
            let seq = krylov_sequence(
                Routes::AUTOMATIC,
                &driver,
                ones.clone(),
                &ones,
                EarlyStop::Abandon,
                |_| {},
            );
            assert!(matches!(seq, KrylovSequence::Abandoned), "fused={fused}");
            let expected = if fused {
                (terms - 1).div_ceil(2)
            } else {
                terms - 1
            };
            assert_eq!(products.get(), expected, "fused={fused}");
        }
    }

    /// Below the scalar-Wiedemann gate `2^h > n` and over extension fields
    /// the charpoly shortcut declines.
    #[test]
    fn test_wiedemann_charpoly_shortcut_gates() {
        let a = random_fp::<7>(16, 16, 1);
        assert_eq!(minpoly_route::<Fp<7>>(16).arm, MinpolyArm::MultiSeed);
        assert!(wiedemann_full_degree_charpoly(Routes::AUTOMATIC, &a).is_none());
        assert_eq!(a.charpoly(), a.charpoly_cubic_generic_route());
        let b = random_gf2m16(16, 16, 2);
        assert_eq!(minpoly_route::<Gf2m16>(16).arm, MinpolyArm::ScalarWiedemann);
        assert!(wiedemann_full_degree_charpoly(Routes::AUTOMATIC, &b).is_none());
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn test_wiedemann_shortcut_worker_count_invariant() {
        let run = |threads: usize| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap()
                .install(|| {
                    [
                        random_fp::<MERSENNE_31>(65, 65, 0x77),
                        doubled_block::<MERSENNE_31>(65, 0x78),
                    ]
                    .iter()
                    .map(|a| (a.charpoly(), a.minpoly()))
                    .collect::<Vec<_>>()
                })
        };
        assert_eq!(run(1), run(4));
    }
}
