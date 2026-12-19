//! Signed Kronecker products with one polynomial fold per touched column.

use super::{convolution::Fold, FiniteField, RowSums, SparseFieldMatrix};
use crate::field::{packed_powers::with_coordinates, CoordinateLayout, PresentationCoordinates};
use crate::tuning::SparseMatmulRoute;

struct Plan {
    prime: u64,
    bias: i128,
    fold: Fold<i32>,
    capacity: usize,
}

fn centre(x: u64, p: u64) -> i32 {
    if x > p / 2 {
        x as i32 - p as i32
    } else {
        x as i32
    }
}

impl Plan {
    fn new(p: u64, coefficients: &[u64]) -> Option<Self> {
        let n = coefficients.len();
        if p < 3 || p.is_multiple_of(2) || !(2..=u64::BITS as usize).contains(&n) {
            return None;
        }
        let bits = u64::BITS as usize / n;
        let half = 1u32 << (bits - 1);
        let square = (p / 2).checked_pow(2)?;
        if square.checked_mul(n as u64)? >= u64::from(half) {
            return None;
        }
        let stride = 2 * n - 1;
        // Every signed convolution digit plus half a radix is independent.
        let bias = (0..stride).fold(0i128, |v, _| (v << bits) + i128::from(half));
        let fold = Fold::from_modulus(coefficients, |c| centre(c, p));
        let modulus: &[i32] = match &fold {
            Fold::Linear(linear) => linear,
            Fold::General(general) => general,
        };
        // Propagate absolute bounds through the same descending substitutions
        // as take(). Include the high digits and every intermediate product.
        let mut bounds: Vec<_> = (0..stride)
            .map(|i| (n - i.abs_diff(n - 1)) as u64 * square)
            .collect();
        for i in (0..n - 1).rev() {
            for (j, &m) in modulus.iter().enumerate() {
                bounds[i + j] += bounds[i + n] * u64::from(m.unsigned_abs());
                if bounds[i + j] > i32::MAX as u64 {
                    return None;
                }
            }
        }
        let capacity = (i32::MAX as u64 / bounds.into_iter().max()?) as usize;
        Some(Self {
            prime: p,
            bias,
            fold,
            capacity,
        })
    }

    fn pack<F>(&self, codec: &impl PresentationCoordinates<F>, values: &[F]) -> Option<Vec<i64>> {
        let n = codec.degree();
        let bits = u64::BITS as usize / n;
        let mut digits = vec![0; n];
        values
            .iter()
            .map(|v| {
                codec.encode(v, &mut digits)?;
                Some(digits.iter().rev().fold(0i64, |word, &x| {
                    (word << bits) + i64::from(centre(x, self.prime))
                }))
            })
            .collect()
    }
}

struct PackedSums<'a, F, C> {
    plan: &'a Plan,
    witness: &'a F,
    codec: C,
    a: &'a [i64],
    b: &'a [i64],
    sums: Vec<i32>,
}

impl<F: FiniteField, C: PresentationCoordinates<F>> RowSums<F> for PackedSums<'_, F, C> {
    type Left = i64;

    #[inline]
    fn left(&self, a: usize) -> i64 {
        self.a[a]
    }

    #[inline]
    fn add(&mut self, &left: &i64, b: usize, column: usize) {
        let plan = self.plan;
        let mut product = i128::from(left) * i128::from(self.b[b]) + plan.bias;
        // Constants of the degree, which a compiled quotient folds.
        let n = self.codec.degree();
        let bits = u64::BITS as usize / n;
        let half = 1u32 << (bits - 1);
        let mask = u32::MAX >> (32 - bits);
        let stride = 2 * n - 1;
        for digit in &mut self.sums[column * stride..(column + 1) * stride] {
            *digit += (product as u32 & mask).wrapping_sub(half) as i32;
            product >>= bits;
        }
    }

    #[inline]
    fn take(&mut self, column: usize) -> F {
        let n = self.codec.degree();
        let stride = 2 * n - 1;
        let sums = &mut self.sums[column * stride..(column + 1) * stride];
        match &self.plan.fold {
            Fold::Linear([constant, linear]) => {
                for i in 0..n - 1 {
                    sums[i] -= constant * sums[i + n];
                    sums[i + 1] -= linear * sums[i + n];
                }
            }
            Fold::General(modulus) => {
                let modulus = &modulus[..n];
                for i in (0..n - 1).rev() {
                    let high = sums[i + n];
                    for j in 0..n {
                        sums[i + j] -= modulus[j] * high;
                    }
                }
            }
        }
        // Lift negative sums by a multiple of p so every decoder input fits u32.
        let p = self.codec.characteristic() as u32;
        let lift = u32::MAX / p * p;
        let mut value = self.witness.clone();
        self.codec.decode_residues(&mut value, |i| {
            let x = sums[i];
            u64::from((x as u32).wrapping_add(if x < 0 { lift } else { 0 }))
        });
        sums.fill(0);
        value
    }
}

impl<F: FiniteField> SparseFieldMatrix<F> {
    fn overlap_fits(&self, other: &Self, capacity: usize) -> bool {
        // Canonical RHS rows contribute at most once to each column.
        let mut counts = Vec::new();
        let mut touched = Vec::new();
        for row in self.row_ptr.windows(2) {
            if row[1] - row[0] <= capacity {
                continue;
            }
            counts.resize(other.cols, 0usize);
            for &k in &self.col_idx[row[0]..row[1]] {
                for &c in &other.col_idx[other.row_ptr[k]..other.row_ptr[k + 1]] {
                    if counts[c] == 0 {
                        touched.push(c);
                    }
                    counts[c] += 1;
                    if counts[c] > capacity {
                        return false;
                    }
                }
            }
            for c in touched.drain(..) {
                counts[c] = 0;
            }
        }
        true
    }

    pub(super) fn packed_matmul(&self, other: &Self) -> Option<Self> {
        let tuning = crate::tuning::active();
        let selectors = tuning.extension_field();
        if selectors.sparse_matmul_route() != SparseMatmulRoute::Auto
            || !selectors.sparse_convolution()
        {
            return None;
        }
        let witness = self.values.first()?;
        other.values.first()?;
        let codec = witness.presentation_coordinates()?;
        // Return None so these presentations reach the table route before generic arithmetic.
        if codec.characteristic() == 2
            || codec.degree() < 2
            || !matches!(
                codec.layout(),
                CoordinateLayout::FixedPrimeQuotient | CoordinateLayout::Extension
            )
        {
            return None;
        }
        let id = codec.field_id();
        if id.base()?.degree() != 1 {
            return None;
        }
        // A characteristic past the digit bound has no power or decoded table.
        let Some(plan) = Plan::new(
            codec.characteristic(),
            &id.modulus()?.coefficients()[..codec.degree()],
        ) else {
            return Some(self.matmul_generic(other));
        };
        let fits = self.overlap_fits(other, plan.capacity);
        if let Some(result) = self.packed_power_matmul(other) {
            return Some(result);
        }
        if !fits {
            return None;
        }
        let (a, b) = with_coordinates!(codec.resolve(), |codec| (
            plan.pack(&codec, &self.values)?,
            plan.pack(&codec, &other.values)?
        ));
        let product = |rows| {
            let codec = witness
                .presentation_coordinates()
                .expect("same presentation");
            let sums = vec![0; (2 * codec.degree() - 1) * other.cols];
            with_coordinates!(codec.resolve(), |codec| self.matmul_rows(
                other,
                rows,
                PackedSums {
                    witness,
                    plan: &plan,
                    codec,
                    a: &a,
                    b: &b,
                    sums,
                }
            ))
        };
        let finish = |out| {
            #[cfg(test)]
            super::MATMUL_PACKED.set(Some(super::PackedMatmulRoute::Convolution));
            Some(out)
        };
        #[cfg(feature = "parallel")]
        {
            use rayon::prelude::*;
            // Amortise one full scatter buffer per partition.
            let pairs = self.nnz().saturating_mul(other.nnz()) / other.rows;
            let workers = rayon::current_num_threads()
                .min(self.rows)
                .min(pairs / other.cols);
            if workers > 1 {
                let chunk = self.rows.div_ceil(workers);
                let mut parts = crate::field::matrix::map_pool_tasks(
                    (0..self.rows).into_par_iter().step_by(chunk),
                    |start| product(start..(start + chunk).min(self.rows)),
                )
                .into_iter();
                let mut out = parts.next().unwrap();
                let remaining = parts.as_slice().iter().map(Self::nnz).sum();
                out.values.reserve_exact(remaining);
                out.col_idx.reserve_exact(remaining);
                for mut part in parts {
                    let offset = out.nnz();
                    out.rows += part.rows;
                    out.row_ptr
                        .extend(part.row_ptr[1..].iter().map(|p| p + offset));
                    out.col_idx.append(&mut part.col_idx);
                    out.values.append(&mut part.values);
                }
                return finish(out);
            }
        }
        finish(product(0..self.rows))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfp::Fp;

    #[test]
    fn digit_and_fold_capacity() {
        let gaussian = [1, 0];
        assert!(Plan::new(65539, &gaussian).is_none());
        assert_eq!(Plan::new(65519, &gaussian).unwrap().capacity, 1);
        assert!(Plan::new(65521, &[17, 0]).is_none());
        assert_eq!(Plan::new(32719, &gaussian).unwrap().capacity, 4);
        assert!(Plan::new(571, &[1, 0, 0]).is_some());
        assert!(Plan::new(571, &[285, 0, 285]).is_none());
        assert!(Plan::new(2, &gaussian).is_none());
        assert!(Plan::new(u64::MAX, &gaussian).is_none());
    }

    #[test]
    fn a_long_row_can_have_light_overlap() {
        let one = Fp::<7>::new(1);
        let a = SparseFieldMatrix::from_triplets(1, 5, (0..5).map(|k| (0, k, one)));
        let b =
            SparseFieldMatrix::from_triplets(5, 2, (0..5).map(|k| (k, usize::from(k == 4), one)));
        assert!(a.overlap_fits(&b, 4));
        assert!(!a.overlap_fits(&b, 3));
    }
}
