//! Cyclic-decomposition basis reduction over one-word binary fields. The
//! residual stays unreduced across every basis column; each pivot entry is
//! reduced when its factor is needed and every entry once at the end.

use crate::field::charpoly::reduce_with_pivot_inverses;
use crate::field::matrix::BasisReducer;
use crate::field::{FieldVec, FiniteField};
use crate::reference::Routes;
use gf2_kernels_simd::gf2m::WordDot;

/// The word view of a one-word binary carrier.
pub(crate) struct WordCarrier<F> {
    /// The sum kernel of the field of an element, if the field has one.
    pub(crate) dot: fn(&F) -> Option<WordDot>,
    pub(crate) word: fn(&F) -> u64,
    /// An element of the field of the first argument with the given word.
    pub(crate) element: fn(&F, u64) -> F,
}

pub(crate) struct WordBasis<F: FiniteField> {
    choice: Routes,
    carrier: WordCarrier<F>,
    columns: Vec<FieldVec<F>>,
    /// The first nonzero row of each column.
    first: Vec<usize>,
    pivot_inverses: Vec<Option<F>>,
}

impl<F: FiniteField> WordBasis<F> {
    pub(crate) fn new(choice: Routes, carrier: WordCarrier<F>) -> Self {
        Self {
            choice,
            carrier,
            columns: Vec::new(),
            first: Vec::new(),
            pivot_inverses: Vec::new(),
        }
    }

    fn push(&mut self, col: &[F], inverse: Option<F>) {
        self.first
            .push(col.iter().position(|x| !x.is_zero()).unwrap_or(col.len()));
        self.columns.push(FieldVec::from(col.to_vec()));
        self.pivot_inverses.push(inverse);
    }
}

impl<F: FiniteField> BasisReducer<F> for WordBasis<F> {
    fn push_col(&mut self, col: &[F]) {
        self.push(col, None);
    }

    fn push_col_with_pivot_row(&mut self, col: &[F], pivot_row: usize) {
        let inverse = col[pivot_row].inv();
        debug_assert!(inverse.is_some(), "pivot value must be non-zero");
        self.push(col, inverse);
    }

    fn reduce(&self, v: &[F], pivot_row_of_col: &[usize]) -> (Vec<F>, Vec<F>) {
        let WordCarrier { dot, word, element } = self.carrier;
        let Some((context, dot)) = v.first().and_then(|x| Some((x, dot(x)?))) else {
            let inverses: Option<Vec<F>> = self.pivot_inverses.iter().cloned().collect();
            let (residual, coeffs) = reduce_with_pivot_inverses(
                self.choice,
                v,
                &self.columns,
                pivot_row_of_col,
                inverses.as_deref(),
            );
            return (residual.into(), coeffs);
        };
        let mut sums: Vec<u128> = v.iter().map(|x| u128::from(word(x))).collect();
        let mut coeffs = vec![0u64; self.columns.len()];
        for (j, col) in self.columns.iter().enumerate() {
            let r = pivot_row_of_col[j];
            let at_pivot = dot.reduce(sums[r]);
            if at_pivot == 0 {
                continue;
            }
            let inverse = match &self.pivot_inverses[j] {
                Some(inverse) => word(inverse),
                None => word(
                    &col.get(r)
                        .inv()
                        .expect("reduce: pivot value must be non-zero by construction"),
                ),
            };
            let factor = dot.mul(at_pivot, inverse);
            let first = self.first[j];
            dot.axpy(&mut sums[first..], factor, &col.as_slice()[first..], word);
            coeffs[j] = factor;
        }
        (
            sums.into_iter()
                .map(|sum| element(context, dot.reduce(sum)))
                .collect(),
            coeffs.into_iter().map(|c| element(context, c)).collect(),
        )
    }

    fn len(&self) -> usize {
        self.columns.len()
    }
}
