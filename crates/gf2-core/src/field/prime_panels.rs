//! Compact PLE in binary64 column strips shared by PLE, echelon forms and
//! triangular solves over primes whose products stay exact in binary64.
//!
//! The recursion takes its arms from the word route's selectors: a column
//! window splits at a strip boundary where [`ple_window`] would halve it, goes
//! to the u16 panel kernel where [`ple_window`] would, and is otherwise
//! factored by [`ple_window`] as a word matrix. Without a panel lane the word
//! route only halves windows and eliminates them column by column, which the
//! strips do directly. A triangle at or below
//! [`leaf_max_dim`] rows is solved directly.
use super::matrix::{FieldMatrix, ObservationPolicy, RecordObservations, SchurProduct};
use super::ple::{ple_window, PleWidths};
use super::triangular::{leaf_max_dim, panel_rows, triangular_route_resolved, TriangularRoute};
use super::{FieldVec, FiniteField, PlePanelLane, PresentationCoordinates};
use crate::reference::Routes;
use crate::tuning;
use gf2_kernels_simd::fp_medium_f64::ExactTile;
use std::ops::Range;

const MR: usize = ExactTile::FourByTwelve.shape().0;
const NR: usize = ExactTile::FourByTwelve.shape().1;
type Strip = Vec<[f64; NR]>;
type Update = fn(&[[f64; MR]], &[[f64; NR]], &mut [[f64; NR]]);

// The multipliers of a triangle: step t reads resident column `cols[t]`,
// or column t without `cols`.
#[derive(Clone, Copy)]
struct Coeff<'a> {
    strips: &'a [Strip],
    cols: Option<&'a [usize]>,
}

impl Coeff<'_> {
    fn col(self, t: usize) -> usize {
        self.cols.map_or(t, |cols| cols[t])
    }

    fn get(self, i: usize, t: usize) -> f64 {
        let c = self.col(t);
        self.strips[c / NR][i][c % NR]
    }

    // The first column of the nonempty steps when their columns are adjacent;
    // columns increase with the step.
    fn run(self, steps: Range<usize>) -> Option<usize> {
        let c = self.col(steps.start);
        (self.col(steps.end - 1) - c == steps.len() - 1).then_some(c)
    }
}

fn residue(value: f64, prime: u64) -> u64 {
    (value as i64).rem_euclid(prime as i64) as u64
}

fn strips(rows: usize, cols: usize) -> Vec<Strip> {
    (0..cols.div_ceil(NR))
        .map(|_| vec![[0.; NR]; rows])
        .collect()
}

// RHS rows in src are finalized. They are disjoint from the delayed dst rows.
// With `zero_prefix`, strip s holds zeros above row s · NR, so a strip whose
// source rows all lie there receives nothing.
fn subtract(
    update: Update,
    coeff: Coeff<'_>,
    rhs: &mut [Strip],
    dst: Range<usize>,
    src: Range<usize>,
    panel_rows: usize,
    zero_prefix: bool,
) {
    if dst.is_empty() || src.is_empty() || rhs.is_empty() {
        return;
    }
    let kc = (tuning::host_caches().l1d / (size_of::<f64>() * (MR + NR)))
        .max(1)
        .min(crate::gfp::simd_ops::f64_k_chunk_cap())
        .min(src.len());
    #[cfg(any(test, feature = "test-support"))]
    crate::gfp::simd_ops::record_prime_depth(kc, Some(kc));
    // Hold a triangular panel of multipliers while each solved strip
    // feeds every register tile in that panel.
    let panel_rows = panel_rows.min(dst.len());
    let mut packed = vec![[0.; MR]; kc * panel_rows.div_ceil(MR)];
    for t in src.clone().step_by(kc) {
        let d = kc.min(src.end - t);
        let live_strips = if zero_prefix {
            rhs.len().min((t + d).div_ceil(NR))
        } else {
            rhs.len()
        };
        let run = coeff.run(t..t + d);
        for start in dst.clone().step_by(panel_rows) {
            let end = dst.end.min(start + panel_rows);
            let block = &mut packed[..(end - start).div_ceil(MR) * d];
            for (i, left) in (start..end).step_by(MR).zip(block.chunks_exact_mut(d)) {
                let live = MR.min(end - i);
                match run {
                    // Adjacent columns are copied strip block by strip block.
                    Some(c) if live == MR => {
                        let mut steps = left.iter_mut();
                        for (s, strip) in coeff.strips[c / NR..(c + d).div_ceil(NR)]
                            .iter()
                            .enumerate()
                        {
                            let rows = &strip[i..i + MR];
                            let lanes = if s == 0 { c % NR } else { 0 }..NR;
                            for (lane, step) in lanes.zip(&mut steps) {
                                *step = std::array::from_fn(|r| -rows[r][lane]);
                            }
                        }
                    }
                    _ => {
                        for (l, step) in left.iter_mut().enumerate() {
                            for (r, a) in step[..live].iter_mut().enumerate() {
                                *a = -coeff.get(i + r, t + l);
                            }
                        }
                    }
                }
            }
            for strip in &mut rhs[..live_strips] {
                let (solved, target) = if start < t {
                    let (top, bot) = strip.split_at_mut(t);
                    (&bot[..d], &mut top[start..end])
                } else {
                    let (top, bot) = strip.split_at_mut(start);
                    (&top[t..t + d], &mut bot[..end - start])
                };
                for (left, rows) in block.chunks_exact(d).zip(target.chunks_mut(MR)) {
                    update(left, solved, rows);
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Triangle {
    UnitLower,
    Upper,
}

#[derive(Clone, Copy)]
struct Solver<'a> {
    update: Update,
    p: u64,
    // The inverse of the pivot of each solved row.
    pivot_inv: &'a [u64],
    base_case_max_dim: usize,
    panel_rows: usize,
    // The RHS strip s is zero above row s · NR, as in the identity.
    zero_prefix: bool,
}

impl Solver<'_> {
    /// Solves the triangle on `rows` in place of `rhs` and publishes its
    /// top-level triangular route.
    fn solve(self, coeff: Coeff<'_>, rhs: &mut [Strip], rows: Range<usize>, tri: Triangle) {
        let route = triangular_route_resolved(self.base_case_max_dim, rows.len());
        solve_rows(self, coeff, rhs, rows, tri);
        RecordObservations::triangular_route(self.base_case_max_dim, route);
    }
}

fn solve_rows(
    solver: Solver<'_>,
    coeff: Coeff<'_>,
    rhs: &mut [Strip],
    rows: Range<usize>,
    tri: Triangle,
) {
    let Solver {
        update,
        p,
        pivot_inv,
        ..
    } = solver;
    if rhs.is_empty() {
        return;
    }
    if triangular_route_resolved(solver.base_case_max_dim, rows.len()) == TriangularRoute::BaseCase
    {
        for step in 0..rows.len() {
            let (i, known) = match tri {
                Triangle::UnitLower => (rows.start + step, rows.start..rows.start + step),
                Triangle::Upper => (rows.end - 1 - step, rows.end - step..rows.end),
            };
            let scale = match tri {
                Triangle::UnitLower => 1,
                Triangle::Upper => pivot_inv[i],
            };
            let live_strips = if solver.zero_prefix {
                rhs.len().min(i / NR + 1)
            } else {
                rhs.len()
            };
            for strip in &mut rhs[..live_strips] {
                let mut row = strip[i];
                for t in known.clone() {
                    let a = coeff.get(i, t);
                    for (v, b) in row.iter_mut().zip(strip[t]) {
                        *v -= a * b;
                    }
                }
                for v in &mut row {
                    *v = (residue(*v, p) * scale % p) as f64;
                }
                strip[i] = row;
            }
        }
        return;
    }
    let mid = rows.start + rows.len() / 2;
    let (top, bot) = (rows.start..mid, mid..rows.end);
    let (first, second) = match tri {
        Triangle::UnitLower => (top, bot),
        Triangle::Upper => (bot, top),
    };
    solve_rows(solver, coeff, rhs, first.clone(), tri);
    subtract(
        update,
        coeff,
        rhs,
        second.clone(),
        first,
        solver.panel_rows,
        solver.zero_prefix,
    );
    solve_rows(solver, coeff, rhs, second, tri);
}

pub(super) struct Factor<F, C> {
    codec: C,
    zero: F,
    data: Vec<Strip>,
    cols: usize,
    perm: Vec<usize>,
    pivots: Vec<usize>,
    pivot_inv: Vec<u64>,
    p: u64,
    // The u16 inverse table of a carrier with a u16 panel lane.
    panel_inv: Option<&'static [u16]>,
    widths: PleWidths,
    choice: Routes,
    update: Update,
}

// A delayed cell receives at most one product per earlier pivot. Each
// solved row is reduced before becoming a multiplicand in the next update.
fn exact_order(p: u64, order: usize) -> bool {
    let hi = u128::from(p.saturating_sub(1));
    (order as u128)
        .checked_mul(hi * hi)
        .is_some_and(|products| hi + products < 1 << f64::MANTISSA_DIGITS)
}

pub(super) fn factor<F: FiniteField>(
    choice: Routes,
    input: &FieldMatrix<F>,
) -> Option<Factor<F, impl PresentationCoordinates<F> + '_>> {
    let (m, n) = input.shape();
    let order = m.min(n);
    let profile = tuning::active();
    if order == 0 || order < profile.prime_route().resident_min_order() {
        return None;
    }
    let witness = &input.row(0)[0];
    let codec = witness.presentation_coordinates()?;
    let p = codec.characteristic();
    if codec.layout() != super::CoordinateLayout::Prime || !exact_order(p, order) {
        return None;
    }
    let lane = F::simd_ple_panel_lane(choice.gf256_product, Some(witness));
    // A byte prime keeps word elimination unless the call disables its
    // byte panel lane.
    if p <= u64::from(u8::MAX)
        && (lane != Some(PlePanelLane::Byte)
            || choice.ple.byte_lane != crate::reference::BytePanelLane::Disabled)
    {
        return None;
    }
    let update = Update::try_from(ExactTile::FourByTwelve).ok()?;
    let mut data = strips(m, n);
    let mut digit = [0];
    // Each input row is read once, in order.
    for i in 0..m {
        for (strip, src) in data.iter_mut().zip(input.row(i).chunks(NR)) {
            for (dst, x) in strip[i].iter_mut().zip(src) {
                codec.encode(x, &mut digit)?;
                *dst = digit[0] as f64;
            }
        }
    }
    let mut factors = Factor {
        codec,
        zero: witness.zero_like(),
        data,
        cols: n,
        perm: (0..m).collect(),
        pivots: Vec::new(),
        pivot_inv: Vec::new(),
        p,
        panel_inv: super::resources::Resolution::of(witness.resource_policy())
            .admit(lane == Some(PlePanelLane::U16))
            .map(|permit| permit.medium_prime_inverses(p)),
        widths: PleWidths::resolve(choice, SchurProduct::Fused, || lane),
        choice,
        update,
    };
    factors.factor(0..n)?;
    factors.widths.observe::<RecordObservations>(n);
    #[cfg(test)]
    super::matrix::record_gemm_observation(|o| o.resident_factor = true);
    Some(factors)
}

impl<F: FiniteField, C: PresentationCoordinates<F>> Factor<F, C> {
    fn solver(&self) -> Solver<'_> {
        Solver {
            update: self.update,
            p: self.p,
            pivot_inv: &self.pivot_inv,
            base_case_max_dim: leaf_max_dim(self.choice),
            panel_rows: panel_rows(self.choice),
            zero_prefix: false,
        }
    }

    /// Factors the columns `cols`, whose start is a strip boundary.
    fn factor(&mut self, cols: Range<usize>) -> Option<()> {
        let m = self.perm.len();
        let rank = self.pivots.len();
        if cols.is_empty() || rank == m {
            return Some(());
        }
        let strips = cols.start / NR..cols.end.div_ceil(NR);
        if strips.len() < 2 || !self.widths.splits(cols.len()) {
            return self.factor_leaf(cols, rank);
        }
        let mid = strips.start + strips.len() / 2;
        self.factor(cols.start..mid * NR)?;
        let next = self.pivots.len();
        // The unit-lower solve reads no pivot inverse.
        let solver = Solver {
            update: self.update,
            p: self.p,
            pivot_inv: &[],
            base_case_max_dim: leaf_max_dim(self.choice),
            panel_rows: panel_rows(self.choice),
            zero_prefix: false,
        };
        let (left, right) = self.data[..strips.end].split_at_mut(mid);
        let coeff = Coeff {
            strips: left,
            cols: Some(&self.pivots),
        };
        solver.solve(coeff, right, rank..next, Triangle::UnitLower);
        subtract(
            self.update,
            coeff,
            right,
            next..m,
            rank..next,
            panel_rows(self.choice),
            false,
        );
        self.factor(mid * NR..cols.end)
    }

    /// Factors the rows from `rank` on over `cols` and inverts the new pivots.
    fn factor_leaf(&mut self, cols: Range<usize>, rank: usize) -> Option<()> {
        match self.panel_inv {
            Some(inv) => self.factor_u16_leaf(cols, rank, inv)?,
            None => self.factor_columns(cols, rank)?,
        }
        for i in self.pivot_inv.len()..self.pivots.len() {
            let inv = self.invert(self.get(i, self.pivots[i]))?;
            self.pivot_inv.push(inv);
        }
        Some(())
    }

    /// Eliminates `cols` column by column from row `rank` on, the strip form
    /// of the word route's direct base case: the first nonzero entry pivots,
    /// its swap covers all strips and the rows below keep their multipliers.
    fn factor_columns(&mut self, cols: Range<usize>, mut rank: usize) -> Option<()> {
        let (m, p) = (self.perm.len(), self.p);
        let mut multipliers = Vec::with_capacity(m);
        for c in cols.clone() {
            if rank == m {
                break;
            }
            let (s, k) = (c / NR, c % NR);
            for row in &mut self.data[s][rank..] {
                row[k] = residue(row[k], p) as f64;
            }
            let Some(pivot) = (rank..m).find(|&i| self.data[s][i][k] != 0.) else {
                continue;
            };
            self.perm.swap(rank, pivot);
            for strip in &mut self.data {
                strip.swap(rank, pivot);
            }
            for j in c + 1..cols.end {
                let v = &mut self.data[j / NR][rank][j % NR];
                *v = residue(*v, p) as f64;
            }
            let inv = self.invert(self.data[s][rank][k])?;
            self.pivot_inv.push(inv);
            multipliers.clear();
            for row in &mut self.data[s][rank + 1..] {
                row[k] = (row[k] as u64 * inv % p) as f64;
                multipliers.push(row[k]);
            }
            let window = &mut self.data[s..cols.end.div_ceil(NR)];
            for (t, strip) in (s..).zip(window) {
                let lo = if t == s { k + 1 } else { 0 };
                let hi = NR.min(cols.end - t * NR);
                let (top, below) = strip[rank..].split_first_mut()?;
                for (row, &l) in below.iter_mut().zip(&multipliers) {
                    for (v, &b) in row[lo..hi].iter_mut().zip(&top[lo..hi]) {
                        *v -= l * b;
                    }
                }
            }
            self.pivots.push(c);
            rank += 1;
        }
        Some(())
    }

    /// Factors the rows from `rank` on over `cols` as one u16 window: by the
    /// panel kernel where the word route would select it, otherwise by the
    /// word driver.
    fn factor_u16_leaf(&mut self, cols: Range<usize>, rank: usize, inv: &[u16]) -> Option<()> {
        let p = self.p;
        let height = self.perm.len() - rank;
        let width = cols.len();
        let window = cols.start / NR..cols.end.div_ceil(NR);
        let mut leaf = vec![0u16; height * width];
        for (c, strip) in self.data[window.clone()].iter().enumerate() {
            for (row, src) in leaf.chunks_exact_mut(width).zip(&strip[rank..]) {
                for (x, &v) in row[c * NR..].iter_mut().zip(src) {
                    *x = residue(v, p) as u16;
                }
            }
        }
        let mut perm = Vec::new();
        let mut pivots = Vec::new();
        let kernel = self
            .widths
            .panel_base(width)
            .then(crate::simd::maybe_fp_medium_ple)
            .flatten();
        if let Some(kernel) = kernel {
            perm.extend(0..height);
            (kernel.ple_panel_base_fn)(
                &mut leaf,
                height,
                width,
                p as u16,
                inv,
                &mut perm,
                &mut pivots,
            );
            RecordObservations::ple_panel_cols(width);
        } else {
            let mut word = FieldMatrix::new(height, width, self.zero.clone());
            for (x, &v) in word.as_data_mut_slice().iter_mut().zip(&leaf) {
                *x = self.decode(f64::from(v));
            }
            ple_window(self.choice, &mut word, &mut perm, &mut pivots, self.widths);
            for (v, x) in leaf.iter_mut().zip(word.as_data_slice()) {
                *v = self.codec.encode_u16_unchecked(x)?;
            }
        }
        // Recover each cycle once and propagate it through all live strips.
        for i in 0..height {
            let mut j = i;
            while perm[j] != j {
                let next = perm[j];
                perm[j] = j;
                if next == i {
                    break;
                }
                self.perm.swap(rank + j, rank + next);
                for strip in &mut self.data {
                    strip.swap(rank + j, rank + next);
                }
                j = next;
            }
        }
        // The leaf holds the window in its final row order.
        for (c, strip) in self.data[window].iter_mut().enumerate() {
            for (row, dst) in leaf.chunks_exact(width).zip(&mut strip[rank..]) {
                for (&x, v) in row[c * NR..].iter().zip(dst) {
                    *v = f64::from(x);
                }
            }
        }
        self.pivots
            .extend(pivots.into_iter().map(|j| cols.start + j));
        Some(())
    }

    /// The canonical coordinate of the inverse of the nonzero residue `x`.
    fn invert(&self, x: f64) -> Option<u64> {
        let mut digit = [0];
        self.codec.encode(&self.decode(x).inv()?, &mut digit)?;
        Some(digit[0])
    }

    fn decode(&self, x: f64) -> F {
        let mut value = self.zero.clone();
        self.codec
            .decode_residues(&mut value, |_| residue(x, self.p));
        value
    }

    fn coeff<'a>(&'a self, cols: Option<&'a [usize]>) -> Coeff<'a> {
        Coeff {
            strips: &self.data,
            cols,
        }
    }

    fn get(&self, i: usize, j: usize) -> f64 {
        self.data[j / NR][i][j % NR]
    }

    /// The compact PLE matrix with its row permutation and pivot columns.
    pub(super) fn into_compact(self) -> (FieldMatrix<F>, Vec<usize>, Vec<usize>) {
        let mut out = FieldMatrix::new(self.perm.len(), self.cols, self.zero.clone());
        for (i, row) in out
            .as_data_mut_slice()
            .chunks_exact_mut(self.cols)
            .enumerate()
        {
            for (j, x) in row.iter_mut().enumerate() {
                *x = self.decode(self.get(i, j));
            }
        }
        (out, self.perm, self.pivots)
    }

    /// The echelon form of [`FieldMatrix::echelon_form`] and the rank.
    pub(super) fn echelon(&self) -> (FieldMatrix<F>, usize) {
        let mut out = FieldMatrix::new(self.perm.len(), self.cols, self.zero.clone());
        for (i, &pivot) in self.pivots.iter().enumerate() {
            for (j, x) in out.row_mut(i).iter_mut().enumerate().skip(pivot) {
                *x = self.decode(self.get(i, j));
            }
        }
        (out, self.pivots.len())
    }

    pub(super) fn rref(&self) -> (FieldMatrix<F>, usize) {
        let rank = self.pivots.len();
        let mut out = FieldMatrix::new(self.perm.len(), self.cols, self.zero.clone());
        let mut piv = self.pivots.iter().copied().peekable();
        let free: Vec<_> = (0..self.cols)
            .filter(|j| piv.next_if_eq(j).is_none())
            .collect();
        let mut rhs = strips(rank, free.len());
        for (i, &p) in self.pivots.iter().enumerate() {
            out.set(i, p, self.zero.one_like());
            for (j, &col) in free.iter().enumerate() {
                rhs[j / NR][i][j % NR] = self.get(i, col);
            }
        }
        if rank > 0 && !free.is_empty() {
            self.solver().solve(
                self.coeff(Some(&self.pivots)),
                &mut rhs,
                0..rank,
                Triangle::Upper,
            );
        }
        for (j, &col) in free.iter().enumerate() {
            for (i, row) in rhs[j / NR].iter().enumerate() {
                out.set(i, col, self.decode(row[j % NR]));
            }
        }
        (out, rank)
    }

    pub(super) fn solve(&self, b: &FieldVec<F>) -> Option<FieldVec<F>> {
        let n = self.cols;
        if self.pivots.len() != n {
            return None;
        }
        let mut rhs = strips(n, 1);
        let mut digit = [0];
        for (row, &i) in rhs[0].iter_mut().zip(&self.perm) {
            self.codec.encode(&b[i], &mut digit)?;
            row[0] = digit[0] as f64;
        }
        let coeff = self.coeff(None);
        self.solver()
            .solve(coeff, &mut rhs, 0..n, Triangle::UnitLower);
        self.solver().solve(coeff, &mut rhs, 0..n, Triangle::Upper);
        Some(rhs[0].iter().map(|row| self.decode(row[0])).collect())
    }

    pub(super) fn inverse(&self) -> Option<FieldMatrix<F>> {
        let n = self.cols;
        if self.pivots.len() != n {
            return None;
        }
        let mut rhs = strips(n, n);
        for i in 0..n {
            rhs[i / NR][i][i % NR] = 1.;
        }
        let coeff = self.coeff(None);
        // Every column of L^-1 has the identity's zero prefix.
        let lower = Solver {
            zero_prefix: true,
            ..self.solver()
        };
        lower.solve(coeff, &mut rhs, 0..n, Triangle::UnitLower);
        self.solver().solve(coeff, &mut rhs, 0..n, Triangle::Upper);
        let mut out = FieldMatrix::new(n, n, self.zero.clone());
        for (i, row) in out.as_data_mut_slice().chunks_exact_mut(n).enumerate() {
            for (j, &col) in self.perm.iter().enumerate() {
                row[col] = self.decode(rhs[j / NR][i][j % NR]);
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{bench_seed::fp_matrix_from_seed, gfp::Fp};

    #[test]
    fn exact_order_bounds_the_seed_and_every_product() {
        for p in [7, 251, 257, 32749, 65521, 1000003, 4161881] {
            let exceeds = |k: usize| {
                let hi = u128::from(p - 1);
                hi + k as u128 * hi * hi >= 1u128 << 53
            };
            // Some 32-bit hosts cannot represent the first inexact order.
            if let Ok(limit) = usize::try_from(((1u128 << 53) - 1) / u128::from(p - 1).pow(2)) {
                for k in limit - 1..=limit + 1 {
                    assert_eq!(exact_order(p, k), !exceeds(k));
                }
            }
        }
        assert!(exact_order(1000003, 9007) && !exact_order(1000003, 9008));
        for p in [4294967291, u64::MAX] {
            assert!(!exact_order(p, 1));
        }
    }

    #[test]
    fn admission_follows_the_exactness_bound() {
        let n = tuning::CoreTuning::CONSERVATIVE
            .prime_route()
            .resident_min_order();
        let a = fp_matrix_from_seed::<1000003>(n, n, 5);
        let Some(f) = factor(Routes::AUTOMATIC, &a) else {
            assert!(Update::try_from(ExactTile::FourByTwelve).is_err());
            return;
        };
        assert_eq!(f.pivots.len(), n);
        // Exact to order 520.
        assert!(n <= 520);
        assert!(factor(
            Routes::AUTOMATIC,
            &fp_matrix_from_seed::<4161881>(520, 520, 5)
        )
        .is_some());
        assert!(factor(
            Routes::AUTOMATIC,
            &fp_matrix_from_seed::<4161881>(521, 521, 5)
        )
        .is_none());
        assert!(factor(
            Routes::AUTOMATIC,
            &fp_matrix_from_seed::<4294967291>(n, n, 5)
        )
        .is_none());
    }

    fn compact_factors_match_word_ple<const P: u64>(zero: impl Fn(usize, usize) -> bool) {
        let n = tuning::CoreTuning::CONSERVATIVE
            .prime_route()
            .resident_min_order();
        assert!(factor(Routes::AUTOMATIC, &FieldMatrix::<Fp<P>>::identity(n - 1)).is_none());
        let mut a = fp_matrix_from_seed::<P>(n, n + 3, 42);
        for i in 0..n {
            for j in 0..a.cols() {
                if zero(i, j) {
                    a.set(i, j, Fp::new(0));
                }
            }
        }
        let Some(f) = factor(Routes::AUTOMATIC, &a) else {
            assert!(Update::try_from(ExactTile::FourByTwelve).is_err());
            return;
        };
        let (p, l, e) = a.clone().ple_quiet_for_test().into_factors();
        let r = e.rows();
        assert_eq!(f.perm, p.inverse().indices());
        assert_eq!(f.pivots.len(), r);
        for (i, &pivot) in f.pivots.iter().enumerate() {
            assert_eq!(e.row(i).iter().position(|x| !x.is_zero()), Some(pivot));
            for j in pivot..a.cols() {
                assert_eq!(f.get(i, j), e.get(i, j).value() as f64);
            }
            for row in i + 1..n {
                assert_eq!(f.get(row, pivot), l.get(row, i).value() as f64);
            }
        }
    }

    #[test]
    fn resident_compact_factors_match_word_ple() {
        let gaps = |i: usize, j: usize| i.is_multiple_of(11) || j.is_multiple_of(3);
        compact_factors_match_word_ple::<65521>(gaps);
        compact_factors_match_word_ple::<1000003>(gaps);
    }

    #[test]
    fn resident_factors_with_offset_pivot_runs_match_word_ple() {
        // Full rank with column 5 skipped: later pivot runs start mid-strip.
        let skip = |_: usize, j: usize| j == 5;
        compact_factors_match_word_ple::<65521>(skip);
        compact_factors_match_word_ple::<1000003>(skip);
    }
}
