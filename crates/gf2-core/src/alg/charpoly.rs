//! Packed Krylov chains for the two polynomial invariants of a binary matrix.

use std::ops::Range;

use crate::alg::matmul::multiply;
use crate::alg::rref::TableSchedule;
use crate::field::ple::Ple;
use crate::reference::{Choices, Ordinary};
use crate::{copy_packed_bits, BitMatrix, BitPoly};

impl BitMatrix {
    /// Returns the characteristic polynomial over GF(2), or one at order zero.
    ///
    /// Keller–Gehrig doubling builds a packed basis of Krylov chains. The
    /// diagonal companion blocks contribute one factor each. There is no
    /// size crossover. Products and transposes respect the installed
    /// [`crate::tuning::M4rmSelectors`] and [`crate::tuning::BitMatrixSelectors`].
    /// With the `parallel` feature, large products use the current Rayon pool.
    ///
    /// For order `n`, the basis and terminal relations cost
    /// `O(n² ⌈n/64⌉ log(n + 1))` word operations and `O(n ⌈n/64⌉)` words.
    /// Multiplying the factors takes at most `n` packed polynomial products
    /// of degree at most `n`.
    ///
    /// # Panics
    ///
    /// Panics if the matrix is not square.
    pub fn charpoly(&self) -> BitPoly {
        self.charpoly_dispatch(Ordinary)
    }

    pub(crate) fn charpoly_dispatch(&self, choice: impl Choices) -> BitPoly {
        let basis = Krylov::new(choice, self);
        (0..basis.chains.len()).fold(BitPoly::one(), |p, i| p * basis.term(i, i))
    }

    /// Returns the monic minimal polynomial over GF(2), or one at order zero.
    ///
    /// Uses the packed basis and tuning of [`Self::charpoly`]. With `k` chains,
    /// reducing the generators adds at most `O(k²)` polynomial gcds and
    /// divisions and `O(k³)` products and sums, all on polynomials of degree
    /// `O(n)`. Space remains `O(n ⌈n/64⌉)` words.
    ///
    /// Recover the shortest recurrence for a binary feedback register.
    ///
    /// ```
    /// use gf2_core::{BitMatrix, BitPoly};
    ///
    /// let mut step = BitMatrix::zeros(3, 3);
    /// step.set(0, 1, true);
    /// step.set(1, 2, true);
    /// step.set(2, 0, true);
    /// step.set(2, 1, true);
    /// assert_eq!(step.minpoly(), BitPoly::from_exponents(&[3, 1, 0]));
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the matrix is not square.
    pub fn minpoly(&self) -> BitPoly {
        self.minpoly_dispatch(Ordinary)
    }

    pub(crate) fn minpoly_dispatch(&self, choice: impl Choices) -> BitPoly {
        let basis = Krylov::new(choice, self);
        let k = basis.chains.len();
        let diagonal: Vec<_> = (0..k).map(|i| basis.term(i, i)).collect();
        let mut order = BitPoly::one();
        // Later generators can reach earlier chains, so try them first.
        for i in (0..k).rev() {
            // Reduce order · g_i using d_j · g_j = Σ_{h<j} r_jh · g_h.
            let mut coefficients = vec![BitPoly::zero(); i];
            coefficients.push(order.clone());
            while let Some(c) = coefficients.pop() {
                if c.is_zero() {
                    continue;
                }
                let j = coefficients.len();
                let d = &diagonal[j];
                let gcd = d.gcd(&c);
                // Modulo earlier chains, g_j has order exactly d. Every
                // common annihilator must therefore include this multiplier.
                if gcd != *d {
                    let multiplier = d.div_rem(&gcd).0;
                    order = order * &multiplier;
                    if order.degree() == Some(self.rows()) {
                        return order;
                    }
                    for lower in &mut coefficients {
                        if !lower.is_zero() {
                            *lower = &*lower * &multiplier;
                        }
                    }
                }
                // The scaled coefficient is (c / gcd) · d. Substitution
                // keeps each degree below deg(order) + its chain length.
                let quotient = c.div_rem(&gcd).0;
                for (h, lower) in coefficients.iter_mut().enumerate() {
                    let coupling = basis.term(j, h);
                    if !coupling.is_zero() {
                        *lower = &quotient * coupling + &*lower;
                    }
                }
            }
        }
        order
    }
}

struct Krylov {
    chains: Vec<Range<usize>>,
    // Row i gives the coordinates of the first power past chain i.
    relations: BitMatrix,
}

impl Krylov {
    fn new(choice: impl Choices, a: &BitMatrix) -> Self {
        let n = a.rows();
        assert_eq!(n, a.cols(), "matrix must be square");
        let mut basis = BitMatrix::identity(n);
        let mut chains: Vec<_> = (0..n).map(|i| i..i + 1).collect();
        let mut power = a.clone();
        let mut width = 1;
        while width < n && chains.iter().any(|chain| chain.len() == width) {
            let advanced;
            let image = if width == 1 {
                a
            } else {
                power = multiply(choice, &power, &power);
                advanced = multiply(choice, &basis, &power);
                &advanced
            };
            basis = double_chains(choice, &basis, image, &mut chains, width);
            width *= 2;
        }

        // Every chain is now closed modulo earlier chains (also at length
        // n by Cayley–Hamilton), so the retained independent rows span.
        debug_assert_eq!(basis.rows(), n);
        let mut ends = BitMatrix::zeros(chains.len(), n);
        for (i, chain) in chains.iter().enumerate() {
            ends.row_words_mut(i)
                .copy_from_slice(basis.row_words(chain.end - 1));
        }
        let relations = ple(choice, basis.transpose())
            .solve_batch_dispatch(choice, &multiply(choice, &ends, a).transpose())
            .expect("independent Krylov basis")
            .transpose();
        Self { chains, relations }
    }

    // The diagonal term includes the monic leading coefficient.
    fn term(&self, row: usize, block: usize) -> BitPoly {
        let chain = self.chains[block].clone();
        if row != block && self.relations.row_count_ones_range(row, chain.clone()) == 0 {
            return BitPoly::zero();
        }
        let len = chain.len();
        let mut words = vec![0; (len + usize::from(row == block)).div_ceil(64)];
        copy_packed_bits(
            &mut words,
            0,
            self.relations.row_words(row),
            chain.start,
            len,
        );
        if row == block {
            words[len / 64] |= 1 << (len % 64);
        }
        BitPoly::from_words(words)
    }
}

fn ple(choice: impl Choices, a: BitMatrix) -> Ple<BitMatrix> {
    let schedule = TableSchedule::for_trailing_rows(a.rows(), a.cols());
    Ple::<BitMatrix>::factor(choice, a, schedule)
}

fn double_chains(
    choice: impl Choices,
    basis: &BitMatrix,
    image: &BitMatrix,
    chains: &mut Vec<Range<usize>>,
    width: usize,
) -> BitMatrix {
    let mut candidates = BitMatrix::zeros(2 * basis.rows(), basis.cols());
    let mut next = 0;
    for chain in chains.iter_mut() {
        let start = next;
        let len = chain.len();
        for source in std::iter::once(basis).chain((len == width).then_some(image)) {
            candidates
                .row_words_block_mut(next, len)
                .copy_from_slice(source.row_words_block(chain.start, len));
            next += len;
        }
        *chain = start..next;
    }
    candidates.truncate_rows(next);
    let mut pivot = vec![false; next];
    for i in ple(choice, candidates.transpose()).pivots {
        pivot[i] = true;
    }

    // A missing pivot expresses this power in its own prefix and earlier
    // generators' orbits. Multiplication by A keeps all subsequent powers
    // there, even when some earlier generators are themselves eliminated.
    // Dropping later pivots may temporarily reduce rank but preserves the
    // span of the orbits and keeps each chain a consecutive prefix.
    let stride = candidates.stride_words();
    let data = candidates.row_words_block_mut(0, next);
    next = 0;
    chains.retain_mut(|chain| {
        let len = pivot[chain.clone()].iter().take_while(|&&p| p).count();
        let start = chain.start * stride;
        data.copy_within(start..start + len * stride, next * stride);
        *chain = next..next + len;
        next += len;
        len != 0
    });
    candidates.truncate_rows(next);
    candidates
}
