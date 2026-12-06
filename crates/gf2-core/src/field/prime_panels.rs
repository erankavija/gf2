//! Compact PLE in binary64 column strips shared by RREF and triangular solves.
use super::{matrix::FieldMatrix, FieldVec, FiniteField, PlePanelLane, PresentationCoordinates};
use crate::tuning;
use gf2_kernels_simd::{fp_medium_f64::ExactTile, fp_medium_ple::MediumPrimePlePanelBaseFn};
use std::ops::Range;

const MR: usize = ExactTile::FourByTwelve.shape().0;
const NR: usize = ExactTile::FourByTwelve.shape().1;
type Strip = Vec<[f64; NR]>;
type Update = fn(&[[f64; MR]], &[[f64; NR]], &mut [[f64; NR]]);

fn residue(value: f64, prime: u64) -> u64 {
    (value as i64).rem_euclid(prime as i64) as u64
}

fn strips(rows: usize, cols: usize) -> Vec<Strip> {
    (0..cols.div_ceil(NR))
        .map(|_| vec![[0.; NR]; rows])
        .collect()
}

// RHS rows in src are finalized. They are disjoint from the delayed dst rows.
fn subtract(
    update: Update,
    coeff: &impl Fn(usize, usize) -> f64,
    rhs: &mut [Strip],
    dst: Range<usize>,
    src: Range<usize>,
) {
    if dst.is_empty() || src.is_empty() || rhs.is_empty() {
        return;
    }
    let kc = (tuning::host_caches().l1d / (size_of::<f64>() * (MR + NR)))
        .max(1)
        .min(tuning::active().prime_route().f64_k_chunk_cap())
        .min(src.len());
    let mut left = vec![[0.; MR]; kc];
    for t in src.clone().step_by(kc) {
        let d = kc.min(src.end - t);

        for i in dst.clone().step_by(MR) {
            let live = MR.min(dst.end - i);
            for (l, step) in left[..d].iter_mut().enumerate() {
                for (r, a) in step[..live].iter_mut().enumerate() {
                    *a = -coeff(i + r, t + l);
                }
            }
            for strip in &mut *rhs {
                if i < t {
                    let (top, bot) = strip.split_at_mut(t);
                    update(&left[..d], &bot[..d], &mut top[i..i + live]);
                } else {
                    let (top, bot) = strip.split_at_mut(i);
                    update(&left[..d], &top[t..t + d], &mut bot[..live]);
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

fn solve_rows(
    update: Update,
    coeff: &impl Fn(usize, usize) -> f64,
    rhs: &mut [Strip],
    rows: Range<usize>,
    tri: Triangle,
    inv: &[u16],
) {
    if rhs.is_empty() {
        return;
    }
    if rows.len() <= NR {
        for step in 0..rows.len() {
            let (i, known) = match tri {
                Triangle::UnitLower => (rows.start + step, rows.start..rows.start + step),
                Triangle::Upper => (rows.end - 1 - step, rows.end - step..rows.end),
            };
            let scale = match tri {
                Triangle::UnitLower => 1,
                Triangle::Upper => u64::from(inv[coeff(i, i) as usize]),
            };
            for strip in &mut *rhs {
                let mut row = strip[i];
                for t in known.clone() {
                    let a = coeff(i, t);
                    for (v, b) in row.iter_mut().zip(strip[t]) {
                        *v -= a * b;
                    }
                }
                for v in &mut row {
                    *v = (residue(*v, inv.len() as u64) * scale % inv.len() as u64) as f64;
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
    solve_rows(update, coeff, rhs, first.clone(), tri, inv);
    subtract(update, coeff, rhs, second.clone(), first);
    solve_rows(update, coeff, rhs, second, tri, inv);
}

pub(super) struct Factor<F, C> {
    codec: C,
    zero: F,
    data: Vec<Strip>,
    cols: usize,
    perm: Vec<usize>,
    pivots: Vec<usize>,
    inv: &'static [u16],
    leaf: MediumPrimePlePanelBaseFn,
    leaf_strips: usize,
    update: Update,
}

// A delayed cell receives at most one product per earlier pivot. Each
// solved row is reduced before becoming a multiplicand in the next update.
fn exact_order(p: u64, order: usize) -> bool {
    p > u64::from(u8::MAX)
        && p <= u64::from(u16::MAX)
        && order as u64 <= ((1u64 << f64::MANTISSA_DIGITS) - 1 - (p - 1)) / (p - 1).pow(2)
}

pub(super) fn factor<F: FiniteField>(
    input: &FieldMatrix<F>,
) -> Option<Factor<F, impl PresentationCoordinates<F> + '_>> {
    let (m, n) = input.shape();
    let order = m.min(n);
    let profile = tuning::active();
    if order == 0 || order < profile.prime_route().f64_min_cols() {
        return None;
    }
    let witness = &input.row(0)[0];
    if F::simd_ple_panel_lane(Some(witness)) != Some(PlePanelLane::U16) {
        return None;
    }
    let codec = witness.presentation_coordinates()?;
    let p = codec.characteristic();
    let leaf_strips = profile.ple().panel_u16_lane_max_cols() / NR;
    if leaf_strips == 0
        || codec.layout() != super::CoordinateLayout::Prime
        || !exact_order(p, order)
    {
        return None;
    }
    let update = Update::try_from(ExactTile::FourByTwelve).ok()?;
    let leaf = crate::simd::maybe_fp_medium_ple()?.ple_panel_base_fn;
    let mut data = strips(m, n);
    for (s, strip) in data.iter_mut().enumerate() {
        for (i, row) in strip.iter_mut().enumerate() {
            for (dst, x) in row.iter_mut().zip(&input.row(i)[s * NR..]) {
                *dst = f64::from(codec.encode_u16_unchecked(x)?);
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
        inv: crate::gfp::simd_ops::build_medium_prime_inv_table(p),
        leaf,
        leaf_strips,
        update,
    };
    factors.factor(0..factors.data.len());
    Some(factors)
}

impl<F: FiniteField, C: PresentationCoordinates<F>> Factor<F, C> {
    fn factor(&mut self, panels: Range<usize>) {
        let m = self.perm.len();
        let rank = self.pivots.len();
        if panels.is_empty() || rank == m {
            return;
        }
        if panels.len() <= self.leaf_strips {
            self.factor_leaf(panels, rank);
            return;
        }
        let mid = panels.start + panels.len() / 2;
        self.factor(panels.start..mid);
        let next = self.pivots.len();
        let (left, right) = self.data[..panels.end].split_at_mut(mid);
        let coeff = |i: usize, t: usize| {
            let c = self.pivots[t];
            left[c / NR][i][c % NR]
        };
        solve_rows(
            self.update,
            &coeff,
            right,
            rank..next,
            Triangle::UnitLower,
            self.inv,
        );
        subtract(self.update, &coeff, right, next..m, rank..next);
        self.factor(mid..panels.end);
    }

    fn factor_leaf(&mut self, panels: Range<usize>, rank: usize) {
        let col = panels.start * NR;
        let width = (panels.end * NR).min(self.cols) - col;
        let height = self.perm.len() - rank;
        let mut leaf = vec![0u16; height * width];
        for (c, strip) in self.data[panels.clone()].iter().enumerate() {
            for (row, src) in leaf.chunks_mut(width).zip(&strip[rank..]) {
                for (x, &v) in row[c * NR..].iter_mut().zip(src) {
                    *x = residue(v, self.inv.len() as u64) as u16;
                }
            }
        }
        let mut perm: Vec<_> = (0..height).collect();
        let mut pivots = Vec::new();
        (self.leaf)(
            &mut leaf,
            height,
            width,
            self.inv.len() as u16,
            self.inv,
            &mut perm,
            &mut pivots,
        );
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
        for (s, strip) in self.data[panels].iter_mut().enumerate() {
            for (row, dst) in leaf.chunks(width).zip(&mut strip[rank..]) {
                for (&x, v) in row[s * NR..].iter().zip(dst) {
                    *v = f64::from(x);
                }
            }
        }
        self.pivots.extend(pivots.into_iter().map(|j| col + j));
    }

    fn decode(&self, x: f64) -> F {
        let mut value = self.zero.clone();
        self.codec.decode_residues(&mut value, |_| x as u64);
        value
    }

    fn get(&self, i: usize, j: usize) -> f64 {
        self.data[j / NR][i][j % NR]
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
        solve_rows(
            self.update,
            &|i, t| self.get(i, self.pivots[t]),
            &mut rhs,
            0..rank,
            Triangle::Upper,
            self.inv,
        );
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
        for (row, &i) in rhs[0].iter_mut().zip(&self.perm) {
            row[0] = f64::from(self.codec.encode_u16_unchecked(&b[i])?);
        }
        let coeff = |i, t| self.get(i, t);
        solve_rows(
            self.update,
            &coeff,
            &mut rhs,
            0..n,
            Triangle::UnitLower,
            self.inv,
        );
        solve_rows(
            self.update,
            &coeff,
            &mut rhs,
            0..n,
            Triangle::Upper,
            self.inv,
        );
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
        let coeff = |i, t| self.get(i, t);
        // Every column of L^-1 has zero prefix. Round the active triangle
        // down to strip groups so dense interiors share the usual TRSM.
        for (j, chunk) in rhs.chunks_mut(self.leaf_strips).enumerate() {
            solve_rows(
                self.update,
                &coeff,
                chunk,
                j * self.leaf_strips * NR..n,
                Triangle::UnitLower,
                self.inv,
            );
        }
        solve_rows(
            self.update,
            &coeff,
            &mut rhs,
            0..n,
            Triangle::Upper,
            self.inv,
        );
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
        for p in [257, 32749, 65521] {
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
        for p in [0, 251, 65537, u64::MAX] {
            assert!(!exact_order(p, 1));
        }
    }

    #[test]
    fn resident_compact_factors_match_word_ple() {
        let n = tuning::CoreTuning::CONSERVATIVE
            .prime_route()
            .f64_min_cols();
        assert!(factor(&FieldMatrix::<Fp<65521>>::identity(n - 1)).is_none());
        let mut a = fp_matrix_from_seed::<65521>(n, n + 3, 42);
        for i in 0..n {
            for j in 0..a.cols() {
                if i % 11 == 0 || j % 3 == 0 {
                    a.set(i, j, Fp::new(0));
                }
            }
        }
        let Some(f) = factor(&a) else {
            assert!(Update::try_from(ExactTile::FourByTwelve).is_err());
            return;
        };
        let (p, l, e) = a.clone().ple().into_factors();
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
}
