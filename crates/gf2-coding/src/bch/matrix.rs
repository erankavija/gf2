//! Generator and parity-check matrix materialization for BCH codes.
//!
//! # Layout
//!
//! Both matrices of a [`BchCode`] are written in the default user layout,
//! [`MessageParityAscending`](crate::bch::encode::SystematicLayout::MessageParityAscending):
//! user coordinate $u$ carries the coefficient of $x^{(u + n - k) \bmod n}$,
//! so the first $k$ coordinates carry the message in ascending degree and the
//! remaining $n - k$ carry the parity in ascending degree. Row $i$ of the
//! generator matrix is the codeword the systematic encoder writes for message
//! basis vector $i$, so the generator is $G = [\,I_k \mid P\,]$. The
//! parity-check matrix is $H = [\,-P^{\mathsf T} \mid I_{n-k}\,]$: it has full
//! row rank $n - k$ and satisfies $G H^{\mathsf T} = 0$.
//!
//! A code declaring another layout is a
//! [`LayoutView`]: its matrices are these with the rows and columns permuted
//! by the correspondence $\sigma$ from the declared layout's coordinates to
//! the default layout's coordinates that carry the same internal coordinate.
//! Entry $(i, c)$ of the view's generator is entry $(\sigma(i), \sigma(c))$ of
//! the default one, and entry $(j, c)$ of its parity check is entry
//! $(\sigma(k + j) - k, \sigma(c))$, so the view keeps both block forms:
//! $\sigma$ maps the message coordinates onto themselves.
//!
//! Selected checks preserve this row order. For $d$ selected columns, the
//! general path sorts at most $d$ message indices and uses the output as
//! recurrence storage. It advances through the largest selected message
//! degree, including gaps. A descending suffix retaining all parity columns
//! uses the same fill as a full check of the reduced dimension.

use std::any::Any;
use std::sync::Mutex;

use gf2_core::field::extension::{FieldExtension, FieldIdentity};
use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::{FieldPoly, FiniteField};
use gf2_core::gfp::Fp;
use gf2_core::{packed_window, BitMatrix};

#[cfg(any(test, feature = "test-support"))]
use crate::bch::encode::SystematicKernel;
use crate::bch::encode::{LayoutView, SystematicLayout, SystematicPlan};
use crate::bch::spec::BchCode;
use crate::error::CodeError;
#[cfg(any(test, feature = "test-support"))]
use crate::traits::block::BlockEncoder;
use crate::traits::block::{
    copy_check_columns, validate_check_columns, BlockCode, GeneratorMatrixAccess,
    ParityCheckMatrixAccess, SymbolMatrix, SymbolSequence,
};
use crate::transform::CoordinateMap;

fn check_shape<F, M>(out: &M, expected_rows: usize, expected_cols: usize) -> Result<(), CodeError>
where
    F: FieldIdentity,
    M: SymbolMatrix<F>,
{
    let actual_rows = out.rows();
    let actual_cols = out.cols();
    if actual_rows != expected_rows || actual_cols != expected_cols {
        return Err(CodeError::ShapeMismatch {
            expected_rows,
            expected_cols,
            actual_rows,
            actual_cols,
        });
    }
    Ok(())
}

fn copy_matrix<F, M>(source: &M, out: &mut M) -> Result<(), CodeError>
where
    F: FieldIdentity,
    M: SymbolMatrix<F>,
{
    for row in 0..source.rows() {
        for col in 0..source.cols() {
            let value = source.get(row, col).ok_or(CodeError::IndexOutOfBounds {
                index: row,
                length: source.rows(),
            })?;
            out.set(row, col, value)?;
        }
    }
    Ok(())
}

/// The panic message for a coordinate the caller's shape check has already
/// placed in range.
const IN_RANGE: &str = "the caller has checked the output shape";

/// Materialization of the canonical matrices over one matrix representation.
///
/// The canonical accessors ([`GeneratorMatrixAccess`] and
/// [`ParityCheckMatrixAccess`] on [`BchCode`]) check the output shape and
/// report a mismatch as [`CodeError::ShapeMismatch`] before dispatching here,
/// so an implementation writes only in-range coordinates, overwrites every
/// coordinate of its output, and cannot fail. `dimension` is the code's $k$;
/// the redundancy $r = n - k$ and the length $n$ follow from the output's own
/// shape. [`fill_generator`](Self::fill_generator) writes
/// $G = [\,I_k \mid P\,]$ into a $k \times n$ output and
/// [`fill_parity_check`](Self::fill_parity_check) writes
/// $H = [\,-P^{\mathsf T} \mid I_{n-k}\,]$ into an $(n - k) \times n$
/// output, both in the default user layout this module documents.
///
/// # Panics
///
/// The methods are caller-trusted fast paths: they perform no shape check of
/// their own. Called directly on an output whose shape is not the one stated
/// on the method, a provided body panics (an underflowing redundancy, or a
/// coordinate outside the output), and an override may panic or write a
/// matrix that is not the canonical one. Reach them through the canonical
/// accessors, which check the shape first, unless the shape is already known.
///
/// Both methods carry provided bodies that run the parity-block recurrence one
/// coordinate at a time through [`SymbolMatrix::get`] and
/// [`SymbolMatrix::set`] with base-field arithmetic. They are correct over
/// every representation, so a representation opts into canonical-matrix
/// access with an empty implementation. Overriding is a performance choice:
/// [`BitMatrix`] overrides both with the packed word-level path that
/// single-coordinate accessors cannot express, and [`FieldMatrix`] with a
/// row-slice path.
///
/// # Examples
///
/// A row-major representation reaches both canonical matrices through an
/// empty implementation:
///
/// ```
/// use gf2_coding::bch::matrix::MatrixFill;
/// use gf2_coding::bch::spec::{BchCode, BchSpec, DesignedDistance};
/// use gf2_coding::error::CodeError;
/// use gf2_coding::traits::block::{BlockCode, GeneratorMatrixAccess, SymbolMatrix};
/// use gf2_core::field::extension::{BinaryPrimeExt, FieldIdentity};
/// use gf2_core::field::{FieldVec, FiniteField};
/// use gf2_core::gf2m::Gf2mField;
/// use gf2_core::gfp::Fp;
///
/// #[derive(Clone, Debug, PartialEq, Eq)]
/// struct RowMajor<F> {
///     cells: Vec<Vec<F>>,
///     cols: usize,
/// }
///
/// impl<F: FieldIdentity> SymbolMatrix<F> for RowMajor<F> {
///     fn zeroed(rows: usize, cols: usize, zero: &F) -> Self {
///         RowMajor { cells: vec![vec![zero.clone(); cols]; rows], cols }
///     }
///
///     fn rows(&self) -> usize {
///         self.cells.len()
///     }
///
///     fn cols(&self) -> usize {
///         self.cols
///     }
///
///     fn get(&self, row: usize, col: usize) -> Option<F> {
///         self.cells.get(row).and_then(|values| values.get(col)).cloned()
///     }
///
///     fn set(&mut self, row: usize, col: usize, value: F) -> Result<(), CodeError> {
///         let rows = self.cells.len();
///         let values = self.cells.get_mut(row).ok_or(CodeError::IndexOutOfBounds {
///             index: row,
///             length: rows,
///         })?;
///         let cols = values.len();
///         let cell = values.get_mut(col).ok_or(CodeError::IndexOutOfBounds {
///             index: col,
///             length: cols,
///         })?;
///         *cell = value;
///         Ok(())
///     }
/// }
///
/// // The whole opt-in.
/// impl<F: FieldIdentity> MatrixFill<F> for RowMajor<F> {}
///
/// let extension = BinaryPrimeExt::new(Gf2mField::new(4, 0b10011)).unwrap();
/// let code: BchCode<_, FieldVec<Fp<2>>, RowMajor<Fp<2>>> =
///     BchCode::construct(BchSpec::PrimitiveNarrowSense {
///         extension,
///         designed_distance: DesignedDistance::try_from(5).unwrap(),
///     })
///     .unwrap();
///
/// let generator = code.generator_matrix().unwrap();
/// assert_eq!((generator.rows(), generator.cols()), (code.k(), code.n()));
/// for row in 0..code.k() {
///     for col in 0..code.k() {
///         assert_eq!(generator.get(row, col).unwrap().is_one(), row == col);
///     }
/// }
/// ```
pub trait MatrixFill<F>: SymbolMatrix<F>
where
    F: FieldIdentity,
{
    /// Writes the systematic generator, or its parity check when `parity_check`
    /// is true, in the plan's layout. The output width minus the plan's
    /// redundancy gives the number of consecutive basis degrees starting at zero.
    /// The default fills in ascending order and permutes the result in place
    /// for descending order. Packed binary matrices emit their final rows directly.
    ///
    /// # Panics
    ///
    /// The output must have that many generator rows, or one check row per
    /// parity coordinate, and its width must be at least the redundancy.
    fn fill_in_layout(&mut self, plan: &SystematicPlan<'_, F>, parity_check: bool) {
        let k = self.cols() - plan.redundancy();
        if parity_check {
            self.fill_parity_check(plan.generator(), k, plan.symbol_zero());
        } else {
            self.fill_generator(plan.generator(), k, plan.symbol_zero());
        }
        if plan.layout() != SystematicLayout::default() {
            let sigma = plan.default_correspondence(k);
            if parity_check {
                permute_matrix(self, |row| sigma(k + row) - k, &sigma);
            } else {
                permute_matrix(self, &sigma, &sigma);
            }
        }
    }

    /// Writes $G = [\,I_k \mid P\,]$.
    ///
    /// The output must have exactly `dimension` rows and $n \ge$ `dimension`
    /// columns, where $n - {}$`dimension` is the degree of `generator`; see
    /// the trait's *Panics* section for a shape that is not.
    ///
    /// The provided body seeds the parity block of row zero with $g$,
    /// advances $P_{i,j} = P_{i-1,\,j-1} - P_{i-1,\,r-1}\,g_j$ inside the
    /// output, and writes the identity column last, so every row the
    /// recurrence reads carries its parity block alone.
    ///
    /// # Complexity
    ///
    /// $O(kn)$ cell writes and $O(kr)$ base-field multiply-adds; the
    /// [`BitMatrix`] override costs $O(k \lceil n/64 \rceil)$ word operations.
    fn fill_generator(&mut self, generator: &FieldPoly<F>, dimension: usize, zero: &F) {
        let length = self.cols();
        let redundancy = length - dimension;
        for row in 0..self.rows() {
            for col in 0..length {
                self.set(row, col, zero.clone()).expect(IN_RANGE);
            }
        }
        if dimension == 0 {
            return;
        }
        let one = zero.one_like();
        if redundancy == 0 {
            for row in 0..dimension {
                self.set(row, row, one.clone()).expect(IN_RANGE);
            }
            return;
        }

        for degree in 0..redundancy {
            self.set(0, dimension + degree, generator.coeff(degree))
                .expect(IN_RANGE);
        }
        for row in 1..dimension {
            let reduce = self.get(row - 1, length - 1).expect(IN_RANGE);
            for degree in (1..redundancy).rev() {
                let carried = self.get(row - 1, dimension + degree - 1).expect(IN_RANGE);
                let value = carried - reduce.clone() * generator.coeff(degree);
                self.set(row, dimension + degree, value).expect(IN_RANGE);
            }
            let value = -(reduce * generator.coeff(0));
            self.set(row, dimension, value).expect(IN_RANGE);
        }

        for row in 0..dimension {
            self.set(row, row, one.clone()).expect(IN_RANGE);
        }
    }

    /// Writes $H = [\,-P^{\mathsf T} \mid I_{n-k}\,]$.
    ///
    /// The output must have exactly $n - {}$`dimension` rows, the degree of
    /// `generator`, and $n$ columns; see the trait's *Panics* section for a
    /// shape that is not.
    ///
    /// The provided body reads the same recurrence on columns: column $i$ of
    /// the leading block is $-P_i$, so the output is the only state the walk
    /// needs.
    ///
    /// # Complexity
    ///
    /// $O(kr)$ coordinate writes over the $O(rn)$ output.
    fn fill_parity_check(&mut self, generator: &FieldPoly<F>, dimension: usize, zero: &F) {
        let redundancy = self.rows();
        let length = self.cols();
        let one = zero.one_like();
        for row in 0..redundancy {
            for col in 0..length {
                self.set(row, col, zero.clone()).expect(IN_RANGE);
            }
            self.set(row, dimension + row, one.clone()).expect(IN_RANGE);
        }
        if dimension == 0 || redundancy == 0 {
            return;
        }

        fill_check_basis(
            self,
            generator,
            (0..dimension).map(|i| (i, i)),
            std::convert::identity,
        )
        .expect(IN_RANGE);
    }
}

/// Each requested pair gives a message degree and its output column, in
/// increasing degree order. Across gaps the destination itself holds the
/// running remainder. Updating from high to low degree preserves the carry.
fn fill_check_basis<F: FieldIdentity, M: SymbolMatrix<F>>(
    out: &mut M,
    generator: &FieldPoly<F>,
    requested: impl IntoIterator<Item = (usize, usize)>,
    row: impl Fn(usize) -> usize,
) -> Result<(), CodeError> {
    let r = out.rows();
    let mut next = 0;
    let mut previous = 0;
    for (basis, target) in requested {
        while next <= basis {
            if next == 0 {
                for degree in 0..r {
                    out.set(row(degree), target, -generator.coeff(degree))?;
                }
            } else {
                let reduce = out.get(row(r - 1), previous).expect(IN_RANGE);
                for degree in (1..r).rev() {
                    let carried = out.get(row(degree - 1), previous).expect(IN_RANGE);
                    let value = carried - reduce.clone() * generator.coeff(degree);
                    out.set(row(degree), target, value)?;
                }
                out.set(row(0), target, -(reduce * generator.coeff(0)))?;
            }
            previous = target;
            next += 1;
        }
    }
    Ok(())
}

/// In both layouts the parity block is the identity in user coordinates.
/// Only the selected message columns need a degree ordering.
fn write_check_columns<X, S, M>(
    code: &BchCode<X, S, M>,
    columns: &CoordinateMap,
    out: &mut M,
    basis: impl Fn(usize) -> usize,
    row: impl Fn(usize) -> usize,
) -> Result<(), CodeError>
where
    X: FieldExtension,
    S: SymbolSequence<X::Base>,
    M: MatrixFill<X::Base>,
{
    if out.rows() == 0 || out.cols() == 0 {
        return Ok(());
    }
    let zero = code.symbol_zero_ref();
    let one = zero.one_like();
    let mut requested = Vec::new();
    for target in 0..columns.derived_len() {
        let source = columns.mother_position(target)?;
        if source < code.k() {
            requested.push((basis(source), target));
        } else {
            for j in 0..out.rows() {
                out.set(
                    j,
                    target,
                    if source - code.k() == j {
                        one.clone()
                    } else {
                        zero.clone()
                    },
                )?;
            }
        }
    }
    requested.sort_unstable();
    fill_check_basis(out, code.generator(), requested, row)
}

impl MatrixFill<Fp<2>> for BitMatrix {
    fn fill_in_layout(&mut self, plan: &SystematicPlan<'_, Fp<2>>, parity_check: bool) {
        let r = plan.redundancy();
        let n = self.cols();
        let k = n - r;
        if parity_check {
            if plan.layout() == SystematicLayout::MessageParityAscending || r == 0 {
                self.fill_parity_check(plan.generator(), k, plan.symbol_zero());
                return;
            }
            for row in 0..r {
                self.row_words_mut(row).fill(0);
            }
            let low = plan.preparation.packed_low();
            // The feedback stream starts at 1 for the lowest basis degree.
            // Subsequent bits obey the recurrence with taps g[r-1], ..., g[0].
            // Since g[0] = 1, this stream is also the degree-zero parity row.
            for col in (0..k).rev() {
                let mut bit = u32::from(col == k - 1);
                for start in (0..r).step_by(64) {
                    let len = (r - start).min(64);
                    let taps = packed_window(low, r - start - len).reverse_bits() >> (64 - len);
                    bit ^=
                        (packed_window(self.row_words(r - 1), col + 1 + start) & taps).count_ones();
                }
                self.set(r - 1, col, bit & 1 != 0);
            }
            // Each higher parity degree takes the previous degree one basis
            // step earlier, plus the feedback stream when its tap is set.
            for row in (0..r - 1).rev() {
                let degree = r - 1 - row;
                let mask = 0u64.wrapping_sub((low[degree / 64] >> (degree % 64)) & 1);
                for word in 0..k.div_ceil(64) {
                    let shifted = packed_window(self.row_words(row + 1), 64 * word + 1);
                    self.row_words_mut(row)[word] = shifted ^ (self.row_words(r - 1)[word] & mask);
                }
            }
            for row in 0..r {
                self.set(row, k + row, true);
            }
            return;
        }
        if plan.layout() == SystematicLayout::MessageParityAscending || r == 0 {
            self.fill_generator(plan.generator(), k, plan.symbol_zero());
            return;
        }
        if k == 0 {
            return;
        }
        let first = k / 64;
        let low = plan.preparation.packed_low();
        let seed = self.row_words_mut(k - 1);
        seed[..first].fill(0);
        // Reverse exactly r coefficients into the final parity columns.
        for (i, word) in seed.iter_mut().enumerate().skip(first) {
            let start = (64 * i).max(k);
            let end = (64 * i + 64).min(n);
            *word = (packed_window(low, n - end).reverse_bits() >> (64 - (end - start)))
                << (start % 64);
        }
        let stride = self.stride_words();
        let mask = u64::MAX << (k % 64);
        for row in (0..k - 1).rev() {
            let reduce = self.get(row + 1, k);
            self.row_words_mut(row)[..first].fill(0);
            let mut carry = 0;
            for i in (first..stride).rev() {
                let previous = self.row_words(row + 1)[i];
                let taps = self.row_words(k - 1)[i];
                self.row_words_mut(row)[i] =
                    (previous >> 1 | carry) ^ (if reduce { taps } else { 0 });
                carry = previous << 63;
            }
            self.row_words_mut(row)[first] &= mask;
        }
        for row in 0..k {
            self.set(row, row, true);
        }
    }

    fn fill_generator(&mut self, generator: &FieldPoly<Fp<2>>, dimension: usize, _zero: &Fp<2>) {
        let length = BitMatrix::cols(self);
        let redundancy = length - dimension;
        for row in 0..BitMatrix::rows(self) {
            self.row_words_mut(row).fill(0);
        }
        if dimension == 0 {
            return;
        }
        if redundancy == 0 {
            for row in 0..dimension {
                self.set(row, row, true);
            }
            return;
        }

        // Row zero carries $P_0 = g$. The identity column enters after the
        // recurrence, so every row the recurrence reads holds its parity
        // block alone and the step is a whole-row shift.
        for degree in 0..redundancy {
            if generator.coeff(degree).is_one() {
                self.set(0, dimension + degree, true);
            }
        }

        // The shift and the reduction touch only the words the parity block
        // reaches, and row zero holds $g$ at the same bit offset, so the
        // reduction is an exclusive-or of that row over the same words.
        let stride = self.stride_words();
        let first = dimension >> 6;
        let tail = length & 63;
        for row in 1..dimension {
            let reduce = self.get(row - 1, length - 1);
            let mut upper = self.row_words(row - 1)[stride - 1];
            for word in (first..stride).rev() {
                let lower = if word > first {
                    self.row_words(row - 1)[word - 1]
                } else {
                    0
                };
                self.row_words_mut(row)[word] = (upper << 1) | (lower >> 63);
                upper = lower;
            }
            if tail != 0 {
                self.row_words_mut(row)[stride - 1] &= (1u64 << tail) - 1;
            }
            if reduce {
                for word in first..stride {
                    let coefficients = self.row_words(0)[word];
                    self.row_words_mut(row)[word] ^= coefficients;
                }
            }
        }

        for row in 0..dimension {
            self.set(row, row, true);
        }
    }

    fn fill_parity_check(&mut self, generator: &FieldPoly<Fp<2>>, dimension: usize, _zero: &Fp<2>) {
        let redundancy = BitMatrix::rows(self);
        for row in 0..redundancy {
            self.row_words_mut(row).fill(0);
            self.set(row, dimension + row, true);
        }
        if dimension == 0 || redundancy == 0 {
            return;
        }

        // Column $i$ holds $-P_i$, so the recurrence advances one column at a
        // time and the output is the only state it needs.
        for degree in 0..redundancy {
            if generator.coeff(degree).is_one() {
                self.set(degree, 0, true);
            }
        }
        for column in 1..dimension {
            let reduce = self.get(redundancy - 1, column - 1);
            for degree in (1..redundancy).rev() {
                let value =
                    self.get(degree - 1, column - 1) ^ (reduce && generator.coeff(degree).is_one());
                self.set(degree, column, value);
            }
            self.set(0, column, reduce && generator.coeff(0).is_one());
        }
    }
}

impl<F> MatrixFill<F> for FieldMatrix<F>
where
    F: FieldIdentity,
{
    fn fill_generator(&mut self, generator: &FieldPoly<F>, dimension: usize, zero: &F) {
        let length = FieldMatrix::cols(self);
        let redundancy = length - dimension;
        for row in 0..FieldMatrix::rows(self) {
            self.row_mut(row).fill(zero.clone());
        }
        if dimension == 0 {
            return;
        }
        let one = zero.one_like();
        if redundancy == 0 {
            for row in 0..dimension {
                self.set(row, row, one.clone());
            }
            return;
        }

        for degree in 0..redundancy {
            let coefficient = generator.coeff(degree);
            self.set(0, dimension + degree, coefficient);
        }
        for row in 1..dimension {
            let reduce = self.get(row - 1, length - 1);
            for degree in (1..redundancy).rev() {
                let value = self.get(row - 1, dimension + degree - 1)
                    - reduce.clone() * generator.coeff(degree);
                self.set(row, dimension + degree, value);
            }
            let value = -(reduce * generator.coeff(0));
            self.set(row, dimension, value);
        }

        for row in 0..dimension {
            self.set(row, row, one.clone());
        }
    }

    fn fill_parity_check(&mut self, generator: &FieldPoly<F>, dimension: usize, zero: &F) {
        let redundancy = FieldMatrix::rows(self);
        let one = zero.one_like();
        for row in 0..redundancy {
            self.row_mut(row).fill(zero.clone());
            self.set(row, dimension + row, one.clone());
        }
        if dimension == 0 || redundancy == 0 {
            return;
        }

        // Column $i$ holds $-P_i$, so the recurrence advances one column at a
        // time and the output is the only state it needs.
        for degree in 0..redundancy {
            let value = -generator.coeff(degree);
            self.set(degree, 0, value);
        }
        for column in 1..dimension {
            let reduce = self.get(redundancy - 1, column - 1);
            for degree in (1..redundancy).rev() {
                let value =
                    self.get(degree - 1, column - 1) - reduce.clone() * generator.coeff(degree);
                self.set(degree, column, value);
            }
            let value = -(reduce * generator.coeff(0));
            self.set(0, column, value);
        }
    }
}

fn write_generator<X, S, M>(code: &BchCode<X, S, M>, out: &mut M) -> Result<(), CodeError>
where
    X: FieldExtension,
    S: SymbolSequence<X::Base>,
    M: MatrixFill<X::Base>,
{
    check_shape(out, code.k(), code.n())?;
    out.fill_generator(code.generator(), code.k(), &code.symbol_zero());
    Ok(())
}

fn write_parity_check<X, S, M>(code: &BchCode<X, S, M>, out: &mut M) -> Result<(), CodeError>
where
    X: FieldExtension,
    S: SymbolSequence<X::Base>,
    M: MatrixFill<X::Base>,
{
    check_shape(out, code.redundancy(), code.n())?;
    out.fill_parity_check(code.generator(), code.k(), &code.symbol_zero());
    Ok(())
}

/// Encodes each message basis vector in turn and hands its row index and
/// codeword to `write_row`.
///
/// The message and codeword buffers are allocated once and reused for every
/// row.
#[cfg(any(test, feature = "test-support"))]
fn for_each_generator_row<X, S, M>(
    code: &BchCode<X, S, M>,
    mut write_row: impl FnMut(usize, &S) -> Result<(), CodeError>,
) -> Result<(), CodeError>
where
    X: FieldExtension,
    S: SystematicKernel<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    let zero = code.symbol_zero();
    let one = zero.one_like();
    let mut message = S::zeroed(code.k(), &zero);
    let mut codeword = S::zeroed(code.n(), &zero);
    for row in 0..code.k() {
        message.set(row, one.clone())?;
        code.encode_into(&message, &mut codeword)?;
        message.set(row, zero.clone())?;
        write_row(row, &codeword)?;
    }
    Ok(())
}

/// Writes the generator matrix by encoding the $k$ message basis vectors.
///
/// This reads the contract literally rather than deriving it: it spends
/// $O(k^2 r)$ base-field operations where the materialization walks the
/// output once, and it consults the encoder where the materialization
/// consults only the generator polynomial. It is the oracle the module's
/// equality tests and the `bch_genmatrix` bench compare the materialization
/// against, reachable through [`crate::test_support`].
///
/// # Errors
///
/// Returns [`CodeError::ShapeMismatch`] when `out` is not $k \times n$, and
/// propagates the encoder's own errors.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn write_generator_by_encoding<X, S, M>(
    code: &BchCode<X, S, M>,
    out: &mut M,
) -> Result<(), CodeError>
where
    X: FieldExtension,
    S: SystematicKernel<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    let length = code.n();
    check_shape(out, code.k(), length)?;
    for_each_generator_row(code, |row, codeword| {
        for col in 0..length {
            let value = codeword
                .get(col)
                .expect("an encoded codeword has the code's length");
            out.set(row, col, value)?;
        }
        Ok(())
    })
}

/// Writes the parity-check matrix from the codewords of the message basis
/// vectors, the transpose of [`write_generator_by_encoding`]'s parity block.
///
/// # Errors
///
/// Returns [`CodeError::ShapeMismatch`] when `out` is not $(n-k) \times n$,
/// and propagates the encoder's own errors.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn write_parity_check_by_encoding<X, S, M>(
    code: &BchCode<X, S, M>,
    out: &mut M,
) -> Result<(), CodeError>
where
    X: FieldExtension,
    S: SystematicKernel<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    let dimension = code.k();
    let length = code.n();
    let redundancy = code.redundancy();
    check_shape(out, redundancy, length)?;

    let zero = code.symbol_zero();
    let one = zero.one_like();
    for row in 0..redundancy {
        for col in dimension..length {
            let value = if col - dimension == row {
                one.clone()
            } else {
                zero.clone()
            };
            out.set(row, col, value)?;
        }
    }

    for_each_generator_row(code, |col, codeword| {
        for row in 0..redundancy {
            let parity = codeword
                .get(dimension + row)
                .expect("a codeword carries the parity above its message coordinates");
            out.set(row, col, -parity)?;
        }
        Ok(())
    })
}

impl<X, S, M> GeneratorMatrixAccess for BchCode<X, S, M>
where
    X: FieldExtension,
    S: SymbolSequence<X::Base>,
    M: MatrixFill<X::Base>,
{
    type GeneratorMatrix = M;

    fn generator_matrix_into(&self, out: &mut Self::GeneratorMatrix) -> Result<(), CodeError> {
        write_generator(self, out)
    }

    /// Reports `true` without materializing anything.
    ///
    /// The materialization writes $G = [\,I_k \mid P\,]$ in the default user
    /// layout, so the message coordinates are the columns $0$ to $k - 1$ by
    /// construction.
    fn is_systematic(&self) -> Result<bool, CodeError> {
        Ok(true)
    }
}

impl<X, S, M> ParityCheckMatrixAccess for BchCode<X, S, M>
where
    X: FieldExtension,
    S: SymbolSequence<X::Base>,
    M: MatrixFill<X::Base>,
{
    type ParityCheckMatrix = M;

    fn parity_check_matrix_into(&self, out: &mut Self::ParityCheckMatrix) -> Result<(), CodeError> {
        write_parity_check(self, out)
    }

    fn parity_check_columns_into(
        &self,
        columns: &CoordinateMap,
        out: &mut M,
    ) -> Result<(), CodeError> {
        validate_check_columns(self, columns, out)?;
        write_check_columns(
            self,
            columns,
            out,
            std::convert::identity,
            std::convert::identity,
        )
    }
}

impl<X, S, M> GeneratorMatrixAccess for LayoutView<X, S, M>
where
    X: FieldExtension,
    S: SymbolSequence<X::Base>,
    M: MatrixFill<X::Base>,
{
    type GeneratorMatrix = M;

    /// Writes $G = [\,I_k \mid P\,]$ under the declared layout.
    ///
    /// # Errors
    ///
    /// Returns [`CodeError::ShapeMismatch`] when `out` is not $k \times n$.
    ///
    /// # Complexity
    ///
    /// The packed path writes $O(k \lceil n/64 \rceil)$ words.
    fn generator_matrix_into(&self, out: &mut Self::GeneratorMatrix) -> Result<(), CodeError> {
        check_shape(out, self.k(), self.n())?;
        out.fill_in_layout(&self.plan(), false);
        Ok(())
    }

    fn generator_matrix_suffix_into(&self, removed: usize, out: &mut M) -> Result<(), CodeError> {
        if self.layout() == SystematicLayout::MessageParityAscending {
            return self.code().generator_matrix_suffix_into(removed, out);
        }
        let k = self
            .k()
            .checked_sub(removed)
            .ok_or(CodeError::CoordinateCountMismatch {
                expected: self.k(),
                actual: removed,
            })?;
        check_shape(out, k, self.n() - removed)?;
        // Dropping the highest message degrees leaves precisely degrees 0..k.
        out.fill_in_layout(&self.plan(), false);
        Ok(())
    }

    /// Reports `true` without materializing anything.
    ///
    /// The layout correspondence maps the message coordinates onto
    /// themselves, so the identity block of the default layout stays in
    /// columns $0$ to $k - 1$.
    fn is_systematic(&self) -> Result<bool, CodeError> {
        Ok(true)
    }
}

impl<X, S, M> ParityCheckMatrixAccess for LayoutView<X, S, M>
where
    X: FieldExtension,
    S: SymbolSequence<X::Base>,
    M: MatrixFill<X::Base>,
{
    type ParityCheckMatrix = M;

    /// Writes $H = [\,-P^{\mathsf T} \mid I_{n-k}\,]$ under the declared
    /// layout, for the parity block $P$ of the view's generator.
    ///
    /// # Errors
    ///
    /// Returns [`CodeError::ShapeMismatch`] when `out` is not
    /// $(n - k) \times n$.
    ///
    /// # Complexity
    ///
    /// The descending packed recurrence takes $O(k \lceil r/64 \rceil + r \lceil n/64 \rceil)$
    /// word operations for $r=n-k$.
    fn parity_check_matrix_into(&self, out: &mut Self::ParityCheckMatrix) -> Result<(), CodeError> {
        check_shape(out, self.redundancy(), self.n())?;
        out.fill_in_layout(&self.plan(), true);
        Ok(())
    }

    fn parity_check_columns_into(
        &self,
        columns: &CoordinateMap,
        out: &mut M,
    ) -> Result<(), CodeError> {
        validate_check_columns(self, columns, out)?;
        let plan = self.plan();
        let removed = self.n() - columns.derived_len();
        // A descending suffix retains the lowest message degrees and all
        // parity columns, so the existing packed fill writes the final layout.
        if self.layout() == SystematicLayout::MessageParityDescending
            && removed <= self.k()
            && (0..columns.derived_len())
                .all(|i| columns.mother_position(i).ok() == Some(removed + i))
        {
            out.fill_in_layout(&plan, true);
            return Ok(());
        }
        write_check_columns(
            self.code(),
            columns,
            out,
            |source| plan.internal_at(source) - plan.redundancy(),
            |degree| plan.user_at(degree) - plan.dimension(),
        )
    }
}

/// Rewrites `matrix` in place so that entry $(i, c)$ becomes the former entry
/// $(\mathrm{row\_source}(i), \mathrm{col\_source}(c))$.
///
/// Both sources must be permutations of the row and column index ranges.
fn permute_matrix<F, M>(
    matrix: &mut M,
    row_source: impl Fn(usize) -> usize,
    col_source: impl Fn(usize) -> usize,
) where
    F: FieldIdentity,
    M: SymbolMatrix<F>,
{
    let rows = matrix.rows();
    let cols = matrix.cols();
    for col in 0..cols {
        gather_in_place(matrix, rows, &row_source, |row| (row, col));
    }
    for row in 0..rows {
        gather_in_place(matrix, cols, &col_source, |col| (row, col));
    }
}

/// Applies the gather $a_i \leftarrow a_{\mathrm{source}(i)}$ to the `len`
/// cells `cell` addresses, following each cycle of `source` from its least
/// member.
fn gather_in_place<F, M>(
    matrix: &mut M,
    len: usize,
    source: &impl Fn(usize) -> usize,
    cell: impl Fn(usize) -> (usize, usize),
) where
    F: FieldIdentity,
    M: SymbolMatrix<F>,
{
    for start in 0..len {
        if source(start) == start || !leads_its_cycle(start, source) {
            continue;
        }
        let (row, col) = cell(start);
        let held = matrix.get(row, col).expect(IN_RANGE);
        let mut at = start;
        loop {
            let next = source(at);
            let (row, col) = cell(at);
            if next == start {
                matrix.set(row, col, held).expect(IN_RANGE);
                break;
            }
            let (next_row, next_col) = cell(next);
            let value = matrix.get(next_row, next_col).expect(IN_RANGE);
            matrix.set(row, col, value).expect(IN_RANGE);
            at = next;
        }
    }
}

fn leads_its_cycle(start: usize, source: &impl Fn(usize) -> usize) -> bool {
    let mut at = source(start);
    while at != start {
        if at < start {
            return false;
        }
        at = source(at);
    }
    true
}

/// Explicit opt-in caching for a code's generator and parity-check matrices.
///
/// The wrapped code is never modified and does not gain a cache. Each
/// successful full matrix materialization is retained independently, and all
/// allocating accessors return a fresh clone. `clear` drops both retained
/// values so that the next access rebuilds them.
///
/// Selected check columns use an existing full check when available. On a
/// cold cache the wrapped code writes the selection without populating it.
/// The cache is synchronized so that the wrapper can be shared across
/// threads.
pub struct CachedMatrices<C> {
    code: C,
    generator: Mutex<Option<Box<dyn Any + Send + Sync>>>,
    parity_check: Mutex<Option<Box<dyn Any + Send + Sync>>>,
}

impl<C: std::fmt::Debug> std::fmt::Debug for CachedMatrices<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedMatrices")
            .field("code", &self.code)
            .finish_non_exhaustive()
    }
}

impl<C> CachedMatrices<C> {
    /// Wraps `code` with initially empty generator and parity-check caches.
    pub fn new(code: C) -> Self {
        Self {
            code,
            generator: Mutex::new(None),
            parity_check: Mutex::new(None),
        }
    }

    /// Returns the wrapped code.
    pub fn code(&self) -> &C {
        &self.code
    }

    /// Drops both cached matrices.
    pub fn clear(&self) {
        *self
            .generator
            .lock()
            .expect("generator cache lock poisoned") = None;
        *self
            .parity_check
            .lock()
            .expect("parity-check cache lock poisoned") = None;
    }
}

impl<C> BlockCode for CachedMatrices<C>
where
    C: BlockCode,
{
    type Symbol = C::Symbol;
    type Symbols = C::Symbols;

    fn symbol_zero(&self) -> Self::Symbol {
        self.code.symbol_zero()
    }

    fn k(&self) -> usize {
        self.code.k()
    }

    fn n(&self) -> usize {
        self.code.n()
    }
}

impl<C> GeneratorMatrixAccess for CachedMatrices<C>
where
    C: GeneratorMatrixAccess,
    C::GeneratorMatrix: Send + Sync + 'static,
{
    type GeneratorMatrix = C::GeneratorMatrix;

    fn generator_matrix_into(&self, out: &mut Self::GeneratorMatrix) -> Result<(), CodeError> {
        check_shape(out, self.k(), self.n())?;
        let mut cache = self
            .generator
            .lock()
            .expect("generator cache lock poisoned");
        if cache.is_none() {
            let matrix = self.code.generator_matrix()?;
            *cache = Some(Box::new(matrix));
        }
        let matrix = cache
            .as_ref()
            .and_then(|value| value.downcast_ref::<C::GeneratorMatrix>())
            .expect("generator cache contains the wrapped matrix representation");
        copy_matrix(matrix, out)
    }

    fn is_systematic(&self) -> Result<bool, CodeError> {
        self.code.is_systematic()
    }

    fn has_canonical_message_order(&self) -> Result<bool, CodeError> {
        self.code.has_canonical_message_order()
    }
}

impl<C> ParityCheckMatrixAccess for CachedMatrices<C>
where
    C: ParityCheckMatrixAccess,
    C::ParityCheckMatrix: Send + Sync + 'static,
{
    type ParityCheckMatrix = C::ParityCheckMatrix;

    fn parity_check_rows(&self) -> usize {
        self.code.parity_check_rows()
    }

    fn parity_check_columns_into(
        &self,
        columns: &CoordinateMap,
        out: &mut Self::ParityCheckMatrix,
    ) -> Result<(), CodeError> {
        validate_check_columns(self, columns, out)?;
        let cache = self
            .parity_check
            .lock()
            .expect("parity-check cache lock poisoned");
        if let Some(value) = cache.as_ref() {
            let matrix = value
                .downcast_ref::<C::ParityCheckMatrix>()
                .expect("parity-check cache contains the wrapped matrix representation");
            return copy_check_columns::<Self::Symbol, _>(matrix, columns, out);
        }
        drop(cache);
        self.code.parity_check_columns_into(columns, out)
    }

    fn parity_check_matrix_into(&self, out: &mut Self::ParityCheckMatrix) -> Result<(), CodeError> {
        check_shape(out, self.parity_check_rows(), self.n())?;
        let mut cache = self
            .parity_check
            .lock()
            .expect("parity-check cache lock poisoned");
        if cache.is_none() {
            let matrix = self.code.parity_check_matrix()?;
            *cache = Some(Box::new(matrix));
        }
        let matrix = cache
            .as_ref()
            .and_then(|value| value.downcast_ref::<C::ParityCheckMatrix>())
            .expect("parity-check cache contains the wrapped matrix representation");
        copy_matrix(matrix, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use crate::bch::encode::SystematicLayout;
    use crate::bch::spec::{
        BchLength, BchSpec, BinaryBchCode, DenseBchCode, DesignedDistance, RootExponent,
        RootSelection,
    };
    use gf2_core::field::extension::BinaryPrimeExt;
    use gf2_core::field::matrix::FieldMatrix;
    use gf2_core::field::modulus_select::select_modulus;
    use gf2_core::field::ConstField;
    use gf2_core::field::FieldPoly;
    use gf2_core::field::FieldVec;
    use gf2_core::gf2m::Gf2mField;
    use gf2_core::gfp::Fp;
    use gf2_core::gfpn::{QuotientElement, QuotientField};
    use gf2_core::{BitMatrix, BitVec};

    fn binary_extension() -> BinaryPrimeExt {
        BinaryPrimeExt::new(Gf2mField::new(4, 0b10011)).expect("a valid binary extension")
    }

    #[test]
    fn the_in_place_permutation_gathers_every_cycle() {
        // Row cycles (0 2 1)(3)(4); column cycles (0 3 1 5)(2 4)(6).
        let row_source = |row: usize| [2, 0, 1, 3, 4][row];
        let col_source = |col: usize| [3, 5, 4, 1, 2, 0, 6][col];
        let original = BitMatrix::random_seeded(5, 7, 0xAE03_BCD0);

        let mut permuted = original.clone();
        permute_matrix::<Fp<2>, _>(&mut permuted, row_source, col_source);

        for row in 0..5 {
            for col in 0..7 {
                assert_eq!(
                    permuted.get(row, col),
                    original.get(row_source(row), col_source(col)),
                    "entry ({row}, {col})"
                );
            }
        }
    }

    fn binary_code() -> BinaryBchCode {
        BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension: binary_extension(),
            designed_distance: DesignedDistance::try_from(5).expect("positive distance"),
        })
        .expect("a valid binary BCH code")
    }

    /// The $\delta = 1$ boundary: no roots, so $g = 1$, $k = n$ and the
    /// parity check is empty.
    fn binary_full_space() -> BinaryBchCode {
        BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension: binary_extension(),
            designed_distance: DesignedDistance::try_from(1).expect("positive distance"),
        })
        .expect("the full-space boundary code")
    }

    /// The $\delta = n + 1$ boundary: the defining set closes over every
    /// exponent, so $g = x^n - 1$, $k = 0$ and the generator is empty.
    fn binary_zero_dimensional() -> BinaryBchCode {
        BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension: binary_extension(),
            designed_distance: DesignedDistance::try_from(16).expect("positive distance"),
        })
        .expect("the zero-dimensional boundary code")
    }

    fn primitive_binary(degree: usize, modulus: u64, designed_distance: u64) -> BinaryBchCode {
        let extension = BinaryPrimeExt::new(Gf2mField::new(degree, modulus))
            .expect("a primitive polynomial of the requested degree");
        BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension,
            designed_distance: DesignedDistance::try_from(designed_distance)
                .expect("positive distance"),
        })
        .expect("a valid primitive narrow-sense code")
    }

    fn primitive_dense(
        degree: usize,
        modulus: u64,
        designed_distance: u64,
    ) -> DenseBchCode<BinaryPrimeExt> {
        let extension = BinaryPrimeExt::new(Gf2mField::new(degree, modulus))
            .expect("a primitive polynomial of the requested degree");
        DenseBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension,
            designed_distance: DesignedDistance::try_from(designed_distance)
                .expect("positive distance"),
        })
        .expect("a valid primitive narrow-sense code")
    }

    fn gf25() -> QuotientField<Fp<5>> {
        let modulus = FieldPoly::new(vec![Fp::<5>::new(1), Fp::new(1), Fp::new(1)]);
        QuotientField::new(Fp::<5>::zero(), modulus).expect("a valid GF(25)")
    }

    fn gf81_over_gf9() -> QuotientField<QuotientElement<Fp<3>>> {
        let gf9_modulus = select_modulus(&Fp::<3>::zero(), 2).expect("a GF(9) modulus");
        let gf9 = QuotientField::new(Fp::<3>::zero(), gf9_modulus).expect("GF(9)");
        let gf81_modulus = select_modulus(&gf9.ext_zero(), 2).expect("a GF(81) modulus");
        QuotientField::new(gf9.ext_zero(), gf81_modulus).expect("GF(81) over GF(9)")
    }

    fn gf5_code(designed_distance: u64) -> DenseBchCode<QuotientField<Fp<5>>> {
        DenseBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension: gf25(),
            designed_distance: DesignedDistance::try_from(designed_distance)
                .expect("positive distance"),
        })
        .expect("a valid GF(5) BCH code")
    }

    fn gf81_code(designed_distance: u64) -> DenseBchCode<QuotientField<QuotientElement<Fp<3>>>> {
        DenseBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension: gf81_over_gf9(),
            designed_distance: DesignedDistance::try_from(designed_distance)
                .expect("positive distance"),
        })
        .expect("a valid GF(9) BCH code")
    }

    fn binary_code_as_dense() -> DenseBchCode<BinaryPrimeExt> {
        DenseBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension: binary_extension(),
            designed_distance: DesignedDistance::try_from(5).expect("positive distance"),
        })
        .expect("a valid dense binary BCH code")
    }

    /// A row-major representation standing in for one an out-of-tree crate
    /// defines: it implements the storage contract and nothing else.
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct RowMajorMatrix<F> {
        cells: Vec<Vec<F>>,
        cols: usize,
    }

    impl<F> SymbolMatrix<F> for RowMajorMatrix<F>
    where
        F: FieldIdentity,
    {
        fn zeroed(rows: usize, cols: usize, zero: &F) -> Self {
            Self {
                cells: vec![vec![zero.clone(); cols]; rows],
                cols,
            }
        }

        fn rows(&self) -> usize {
            self.cells.len()
        }

        fn cols(&self) -> usize {
            self.cols
        }

        fn get(&self, row: usize, col: usize) -> Option<F> {
            self.cells
                .get(row)
                .and_then(|values| values.get(col))
                .cloned()
        }

        fn set(&mut self, row: usize, col: usize, value: F) -> Result<(), CodeError> {
            let rows = self.cells.len();
            let values = self.cells.get_mut(row).ok_or(CodeError::IndexOutOfBounds {
                index: row,
                length: rows,
            })?;
            let cols = values.len();
            let cell = values.get_mut(col).ok_or(CodeError::IndexOutOfBounds {
                index: col,
                length: cols,
            })?;
            *cell = value;
            Ok(())
        }
    }

    /// The whole opt-in: every canonical matrix this representation exposes
    /// comes from [`MatrixFill`]'s provided bodies.
    impl<F> MatrixFill<F> for RowMajorMatrix<F> where F: FieldIdentity {}

    type RowMajorBchCode<X> = BchCode<
        X,
        FieldVec<<X as FieldExtension>::Base>,
        RowMajorMatrix<<X as FieldExtension>::Base>,
    >;

    fn row_major_code<X>(extension: X, designed_distance: u64) -> RowMajorBchCode<X>
    where
        X: FieldExtension,
    {
        BchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension,
            designed_distance: DesignedDistance::try_from(designed_distance)
                .expect("positive distance"),
        })
        .expect("a valid BCH code in the opting-in representation")
    }

    fn assert_same_coordinates<F, A, B>(left: &A, right: &B)
    where
        F: FieldIdentity,
        A: SymbolMatrix<F>,
        B: SymbolMatrix<F>,
    {
        assert_eq!(
            (left.rows(), left.cols()),
            (right.rows(), right.cols()),
            "matrix shapes"
        );
        for row in 0..left.rows() {
            for col in 0..left.cols() {
                assert_eq!(
                    left.get(row, col),
                    right.get(row, col),
                    "coordinate ({row}, {col})"
                );
            }
        }
    }

    fn assert_agrees_with_field_generic<X>(opting_in: &RowMajorBchCode<X>, dense: &DenseBchCode<X>)
    where
        X: FieldExtension,
        FieldVec<X::Base>: SystematicKernel<X::Base>,
    {
        assert_eq!((opting_in.k(), opting_in.n()), (dense.k(), dense.n()));
        assert_same_coordinates(
            &opting_in.generator_matrix().expect("opting-in generator"),
            &dense.generator_matrix().expect("field-generic generator"),
        );
        assert_same_coordinates(
            &opting_in.parity_check_matrix().expect("opting-in parity"),
            &dense.parity_check_matrix().expect("field-generic parity"),
        );
    }

    fn assert_agrees_with_packed(
        opting_in: &RowMajorBchCode<BinaryPrimeExt>,
        packed: &BinaryBchCode,
    ) {
        assert_eq!((opting_in.k(), opting_in.n()), (packed.k(), packed.n()));
        assert_same_coordinates(
            &opting_in.generator_matrix().expect("opting-in generator"),
            &packed.generator_matrix().expect("packed generator"),
        );
        assert_same_coordinates(
            &opting_in.parity_check_matrix().expect("opting-in parity"),
            &packed.parity_check_matrix().expect("packed parity"),
        );
    }

    fn assert_rows_encode_basis_vectors<X, S, M>(code: &BchCode<X, S, M>, generator: &M)
    where
        X: FieldExtension,
        S: SystematicKernel<X::Base>,
        M: SymbolMatrix<X::Base>,
    {
        let zero = code.symbol_zero();
        let one = zero.one_like();
        for row in 0..code.k() {
            let mut message = S::zeroed(code.k(), &zero);
            message.set(row, one.clone()).expect("a row below k");
            let codeword = code.encode(&message).expect("a basis vector encodes");
            for col in 0..code.n() {
                assert_eq!(
                    generator.get(row, col),
                    codeword.get(col),
                    "generator row {row}, column {col}"
                );
            }
        }
    }

    fn assert_identity_prefix<X, S, M>(code: &BchCode<X, S, M>, generator: &M)
    where
        X: FieldExtension,
        S: SystematicKernel<X::Base>,
        M: SymbolMatrix<X::Base>,
    {
        for row in 0..code.k() {
            for col in 0..code.k() {
                let value = generator
                    .get(row, col)
                    .expect("the materialized generator has its declared shape");
                if row == col {
                    assert!(value.is_one(), "generator diagonal at {row}");
                } else {
                    assert!(value.is_zero(), "generator off-diagonal at ({row}, {col})");
                }
            }
        }
    }

    /// This is the polynomial-form membership oracle: it decides code
    /// membership without consulting the encoder the matrix is defined by.
    fn assert_rows_are_codewords<X, S, M>(code: &BchCode<X, S, M>, matrix: &M)
    where
        X: FieldExtension,
        S: SystematicKernel<X::Base>,
        M: SymbolMatrix<X::Base>,
    {
        let plan = code.systematic_plan(SystematicLayout::default());
        let zero = code.symbol_zero();
        for row in 0..matrix.rows() {
            let mut coefficients = vec![zero.clone(); code.n()];
            for user in 0..code.n() {
                let internal = plan
                    .internal_coordinate(user)
                    .expect("a user coordinate below n");
                coefficients[internal] = matrix.get(row, user).expect("valid matrix coordinate");
            }
            let row_polynomial = FieldPoly::new(coefficients);
            assert!(
                row_polynomial.div_rem(code.generator()).1.is_zero(),
                "row {row} is not a multiple of the generator"
            );
        }
    }

    fn assert_full_row_rank<F, M>(matrix: &M)
    where
        F: FieldIdentity,
        M: SymbolMatrix<F>,
    {
        let mut values: Vec<Vec<F>> = (0..matrix.rows())
            .map(|row| {
                (0..matrix.cols())
                    .map(|col| matrix.get(row, col).expect("valid matrix coordinate"))
                    .collect()
            })
            .collect();
        let mut rank = 0;
        for col in 0..matrix.cols() {
            let pivot = (rank..matrix.rows()).find(|&row| !values[row][col].is_zero());
            let Some(pivot) = pivot else { continue };
            values.swap(rank, pivot);
            let inverse = values[rank][col].inv().expect("nonzero pivot");
            for entry in &mut values[rank][col..] {
                *entry = entry.clone() * inverse.clone();
            }
            for row in 0..matrix.rows() {
                if row == rank || values[row][col].is_zero() {
                    continue;
                }
                let factor = values[row][col].clone();
                let pivot_row = values[rank][col..].to_vec();
                for (entry, pivot_entry) in values[row][col..].iter_mut().zip(pivot_row) {
                    *entry = entry.clone() - factor.clone() * pivot_entry;
                }
            }
            rank += 1;
            if rank == matrix.rows() {
                break;
            }
        }
        assert_eq!(rank, matrix.rows());
    }

    fn assert_orthogonal<F, G, H>(generator: &G, parity: &H, zero: &F)
    where
        F: FieldIdentity,
        G: SymbolMatrix<F>,
        H: SymbolMatrix<F>,
    {
        assert_eq!(generator.cols(), parity.cols());
        for generator_row in 0..generator.rows() {
            for parity_row in 0..parity.rows() {
                let mut dot = zero.zero_like();
                for col in 0..generator.cols() {
                    dot += generator
                        .get(generator_row, col)
                        .expect("valid generator coordinate")
                        * parity
                            .get(parity_row, col)
                            .expect("valid parity coordinate");
                }
                assert!(dot.is_zero(), "G row {generator_row} · H row {parity_row}");
            }
        }
    }

    fn assert_matches_oracle<X, S, M>(code: &BchCode<X, S, M>, generator: &M, parity: &M)
    where
        X: FieldExtension,
        S: SystematicKernel<X::Base>,
        M: SymbolMatrix<X::Base>,
    {
        let zero = code.symbol_zero();
        let mut oracle_generator = M::zeroed(code.k(), code.n(), &zero);
        write_generator_by_encoding(code, &mut oracle_generator).expect("oracle generator");
        assert_eq!(generator, &oracle_generator, "generator against the oracle");

        let mut oracle_parity = M::zeroed(code.redundancy(), code.n(), &zero);
        write_parity_check_by_encoding(code, &mut oracle_parity).expect("oracle parity check");
        assert_eq!(parity, &oracle_parity, "parity check against the oracle");
    }

    fn assert_check_columns<C: ParityCheckMatrixAccess>(code: &C, full: &C::ParityCheckMatrix) {
        let n = code.n();
        let r = code.parity_check_rows();
        let one = code.symbol_zero().one_like();
        for width in [0, 1, 63, 64, 65, n].into_iter().filter(|&w| w <= n) {
            let zigzag: Vec<_> = (0..width)
                .map(|i| if i % 2 == 0 { n - 1 - i / 2 } else { i / 2 })
                .collect();
            for columns in [
                CoordinateMap::from_permutation(n, zigzag).unwrap(),
                CoordinateMap::range(n, n - width, width).unwrap(),
            ] {
                let mut out = C::ParityCheckMatrix::zeroed(r, width, &code.symbol_zero());
                for row in 0..r {
                    for col in 0..width {
                        out.set(row, col, one.clone()).unwrap();
                    }
                }
                code.parity_check_columns_into(&columns, &mut out).unwrap();
                for col in 0..width {
                    let source = columns.mother_position(col).unwrap();
                    for row in 0..r {
                        assert_eq!(
                            out.get(row, col),
                            full.get(row, source),
                            "row {row}, column {source}"
                        );
                    }
                }
            }
        }
    }

    fn assert_matrix_contract<X, S, M>(code: &BchCode<X, S, M>)
    where
        X: FieldExtension,
        S: SystematicKernel<X::Base>,
        M: MatrixFill<X::Base> + Send + Sync,
        BchCode<X, S, M>: Clone,
    {
        let zero = code.symbol_zero();
        let generator = code.generator_matrix().expect("generator materialization");
        let parity = code.parity_check_matrix().expect("parity materialization");

        assert_eq!((generator.rows(), generator.cols()), (code.k(), code.n()));
        assert_eq!(
            (parity.rows(), parity.cols()),
            (code.redundancy(), code.n())
        );
        assert_eq!(code.parity_check_rows(), code.n() - code.k());

        assert_rows_encode_basis_vectors(code, &generator);
        assert_identity_prefix(code, &generator);
        assert!(code.is_systematic().expect("a systematic report"));
        assert_rows_are_codewords(code, &generator);
        assert_full_row_rank(&parity);
        assert_orthogonal(&generator, &parity, &zero);
        assert_matches_oracle(code, &generator, &parity);

        let mut generator_buffer = M::zeroed(code.k(), code.n(), &zero);
        code.generator_matrix_into(&mut generator_buffer)
            .expect("caller generator buffer");
        assert_eq!(generator_buffer, generator);

        let mut parity_buffer = M::zeroed(code.redundancy(), code.n(), &zero);
        code.parity_check_matrix_into(&mut parity_buffer)
            .expect("caller parity buffer");
        assert_eq!(parity_buffer, parity);
        assert_check_columns(code, &parity);

        let descending = LayoutView::new(code.clone(), SystematicLayout::MessageParityDescending);
        let plan = descending.plan();
        let sigma = plan.default_correspondence(code.k());
        let mut expected = parity.clone();
        permute_matrix(
            &mut expected,
            |row| sigma(code.k() + row) - code.k(),
            &sigma,
        );
        descending
            .parity_check_matrix_into(&mut parity_buffer)
            .unwrap();
        assert_eq!(parity_buffer, expected);
        assert_check_columns(&descending, &expected);
        let mut expected = generator.clone();
        permute_matrix(&mut expected, &sigma, &sigma);
        descending
            .generator_matrix_into(&mut generator_buffer)
            .unwrap();
        assert_eq!(generator_buffer, expected);

        let cached = CachedMatrices::new(code.clone());
        assert_eq!(
            cached.generator_matrix().expect("cached generator"),
            generator
        );
        assert_eq!(cached.parity_check_matrix().expect("cached parity"), parity);
        let mut cached_buffer = M::zeroed(code.k(), code.n(), &zero);
        cached
            .generator_matrix_into(&mut cached_buffer)
            .expect("cached generator caller buffer");
        assert_eq!(cached_buffer, generator);
        let mut cached_parity_buffer = M::zeroed(code.redundancy(), code.n(), &zero);
        cached
            .parity_check_matrix_into(&mut cached_parity_buffer)
            .expect("cached parity caller buffer");
        assert_eq!(cached_parity_buffer, parity);
    }

    #[test]
    fn packed_binary_matrices_follow_the_user_layout_contract() {
        assert_matrix_contract(&binary_code());
    }

    #[test]
    fn dense_binary_matrices_follow_the_user_layout_contract() {
        assert_matrix_contract(&binary_code_as_dense());
    }

    #[test]
    fn gf5_matrices_follow_the_user_layout_contract() {
        assert_matrix_contract(&gf5_code(5));
    }

    #[test]
    fn quotient_base_matrices_follow_the_user_layout_contract() {
        assert_matrix_contract(&gf81_code(4));
    }

    #[test]
    fn full_space_boundary_codes_materialize_an_identity_generator() {
        let packed = binary_full_space();
        assert_eq!((packed.k(), packed.n()), (15, 15));
        assert_eq!(packed.redundancy(), 0);
        assert_matrix_contract(&packed);

        let generator = packed.generator_matrix().expect("full-space generator");
        assert_eq!(generator, BitMatrix::identity(15));
        let parity = packed.parity_check_matrix().expect("full-space parity");
        assert_eq!((parity.rows(), parity.cols()), (0, 15));

        assert_matrix_contract(&gf5_code(1));
        assert_matrix_contract(&gf81_code(1));
    }

    #[test]
    fn zero_dimensional_boundary_codes_materialize_an_identity_parity_check() {
        let packed = binary_zero_dimensional();
        assert_eq!((packed.k(), packed.n()), (0, 15));
        assert_matrix_contract(&packed);

        let generator = packed
            .generator_matrix()
            .expect("zero-dimensional generator");
        assert_eq!((generator.rows(), generator.cols()), (0, 15));
        let parity = packed
            .parity_check_matrix()
            .expect("zero-dimensional parity");
        assert_eq!(parity, BitMatrix::identity(15));

        let dense = DenseBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension: binary_extension(),
            designed_distance: DesignedDistance::try_from(16).expect("positive distance"),
        })
        .expect("the dense zero-dimensional boundary code");
        assert_matrix_contract(&dense);
    }

    /// A binary cyclic length is odd, so $n = 64$ is unreachable and the
    /// column boundaries a packed row meets are $63$ and $65$.
    #[test]
    fn packed_word_boundary_lengths_follow_the_contract() {
        let length_63 = primitive_binary(6, 0b100_0011, 17);
        assert_eq!((length_63.k(), length_63.n()), (18, 63));
        assert_matrix_contract(&length_63);

        // Length 65 is a proper divisor of $|GF(2^{12})^{*}| = 4095$.
        let extension = BinaryPrimeExt::new(Gf2mField::new(12, 0b1_0000_0101_0011))
            .expect("a primitive polynomial of degree twelve");
        let length_65 = BinaryBchCode::construct(BchSpec::NonPrimitiveConsecutive {
            extension,
            length: BchLength::try_from(65).expect("a positive length"),
            root: RootSelection::Canonical,
            first_root: RootExponent::from(1),
            designed_distance: DesignedDistance::try_from(5).expect("positive distance"),
        })
        .expect("a valid non-primitive code of length 65");
        assert_eq!((length_65.k(), length_65.n()), (41, 65));
        assert_matrix_contract(&length_65);
    }

    #[test]
    fn packed_word_boundary_redundancies_follow_the_contract() {
        let redundancy_63 = primitive_binary(7, 0b1000_0011, 21);
        assert_eq!((redundancy_63.k(), redundancy_63.n()), (64, 127));
        assert_matrix_contract(&redundancy_63);

        let redundancy_64 = primitive_binary(8, 0b1_0001_1101, 17);
        assert_eq!((redundancy_64.k(), redundancy_64.n()), (191, 255));
        assert_matrix_contract(&redundancy_64);

        // Adjoining the zero exponent to eight full cyclotomic cosets of
        // GF(2^8) closes a defining set of 65 exponents.
        let extension = BinaryPrimeExt::new(Gf2mField::new(8, 0b1_0001_1101))
            .expect("a primitive polynomial of degree eight");
        let redundancy_65 = BinaryBchCode::construct(BchSpec::PrimitiveFirstRoot {
            extension,
            first_root: RootExponent::from(0),
            designed_distance: DesignedDistance::try_from(18).expect("positive distance"),
        })
        .expect("a valid primitive code with the zero exponent as first root");
        assert_eq!((redundancy_65.k(), redundancy_65.n()), (190, 255));
        assert_matrix_contract(&redundancy_65);
    }

    #[test]
    fn workload_rows_follow_the_contract_and_match_the_oracle() {
        const ROWS: &[(usize, u64, u64, usize, usize)] = &[
            (4, 0b1_0011, 7, 5, 15),
            (7, 0b1000_0011, 21, 64, 127),
            (8, 0b1_0001_1101, 9, 223, 255),
        ];
        for &(degree, modulus, distance, dimension, length) in ROWS {
            let packed = primitive_binary(degree, modulus, distance);
            assert_eq!((packed.k(), packed.n()), (dimension, length));
            assert_matrix_contract(&packed);

            let dense = primitive_dense(degree, modulus, distance);
            assert_eq!((dense.k(), dense.n()), (dimension, length));
            assert_matrix_contract(&dense);
        }
    }

    #[test]
    fn an_opting_in_representation_follows_the_contract_over_every_base_field() {
        let binary = row_major_code(binary_extension(), 5);
        assert_matrix_contract(&binary);
        assert_agrees_with_field_generic(&binary, &binary_code_as_dense());
        assert_agrees_with_packed(&binary, &binary_code());

        let gf5 = row_major_code(gf25(), 5);
        assert_matrix_contract(&gf5);
        assert_agrees_with_field_generic(&gf5, &gf5_code(5));

        let gf81 = row_major_code(gf81_over_gf9(), 4);
        assert_matrix_contract(&gf81);
        assert_agrees_with_field_generic(&gf81, &gf81_code(4));
    }

    #[test]
    fn an_opting_in_representation_follows_the_contract_at_both_boundaries() {
        let full_space = row_major_code(binary_extension(), 1);
        assert_eq!((full_space.k(), full_space.n()), (15, 15));
        assert_matrix_contract(&full_space);
        assert_agrees_with_packed(&full_space, &binary_full_space());

        let zero_dimensional = row_major_code(binary_extension(), 16);
        assert_eq!((zero_dimensional.k(), zero_dimensional.n()), (0, 15));
        assert_matrix_contract(&zero_dimensional);
        assert_agrees_with_packed(&zero_dimensional, &binary_zero_dimensional());

        let gf5_full_space = row_major_code(gf25(), 1);
        assert_matrix_contract(&gf5_full_space);
        assert_agrees_with_field_generic(&gf5_full_space, &gf5_code(1));

        let gf81_full_space = row_major_code(gf81_over_gf9(), 1);
        assert_matrix_contract(&gf81_full_space);
        assert_agrees_with_field_generic(&gf81_full_space, &gf81_code(1));
    }

    #[test]
    fn the_provided_bodies_and_the_field_generic_override_agree_on_the_workload_rows() {
        const ROWS: &[(usize, u64, u64, usize, usize)] = &[
            (4, 0b1_0011, 7, 5, 15),
            (7, 0b1000_0011, 21, 64, 127),
            (8, 0b1_0001_1101, 9, 223, 255),
        ];
        for &(degree, modulus, distance, dimension, length) in ROWS {
            let code = primitive_dense(degree, modulus, distance);
            assert_eq!((code.k(), code.n()), (dimension, length));
            let zero = code.symbol_zero();
            let redundancy = code.redundancy();

            let mut provided: RowMajorMatrix<Fp<2>> =
                SymbolMatrix::zeroed(dimension, length, &zero);
            provided.fill_generator(code.generator(), dimension, &zero);
            let mut overridden: FieldMatrix<Fp<2>> = SymbolMatrix::zeroed(dimension, length, &zero);
            overridden.fill_generator(code.generator(), dimension, &zero);
            assert_same_coordinates(&provided, &overridden);

            let mut provided: RowMajorMatrix<Fp<2>> =
                SymbolMatrix::zeroed(redundancy, length, &zero);
            provided.fill_parity_check(code.generator(), dimension, &zero);
            let mut overridden: FieldMatrix<Fp<2>> =
                SymbolMatrix::zeroed(redundancy, length, &zero);
            overridden.fill_parity_check(code.generator(), dimension, &zero);
            assert_same_coordinates(&provided, &overridden);
        }
    }

    /// The first 32 rows carry the seed row and the first reductions. The
    /// last 32 carry the rows whose identity coordinate shares a packed word
    /// with the start of the parity block, which for the DVB-T2 mother codes
    /// is the final $k \bmod 64$ block of rows. A contiguous run of 32 in the
    /// middle straddles a word boundary of the row index. Together the sample
    /// meets every packed transition the row walk has.
    fn sampled_rows(dimension: usize) -> Vec<usize> {
        assert!(dimension > 128, "the sample assumes three disjoint blocks");
        let middle = ((dimension / 2) & !63) + 48;
        (0..32)
            .chain(middle..middle + 32)
            .chain(dimension - 32..dimension)
            .collect()
    }

    fn assert_sampled_rows_are_systematic(
        code: &BinaryBchCode,
        generator: &BitMatrix,
        parity: &BitMatrix,
    ) {
        assert_eq!((generator.rows(), generator.cols()), (code.k(), code.n()));
        assert_eq!(
            (parity.rows(), parity.cols()),
            (code.redundancy(), code.n())
        );
        for row in sampled_rows(code.k()) {
            let mut message = BitVec::zeros(code.k());
            message.set(row, true);
            let codeword = code.encode(&message).expect("a basis vector encodes");
            let materialized = generator.row_as_bitvec(row);
            assert_eq!(materialized, codeword, "generator row {row}");
            let syndrome = parity.matvec(&materialized);
            assert_eq!(
                syndrome.count_ones(),
                0,
                "parity check does not annihilate generator row {row}"
            );
        }
    }

    #[test]
    fn t2s_mother_sampled_rows_are_systematic() {
        let code = primitive_binary(14, 0b100_0000_0010_1011, 25);
        assert_eq!((code.k(), code.n()), (16215, 16383));
        let generator = code.generator_matrix().expect("generator materialization");
        let parity = code.parity_check_matrix().expect("parity materialization");
        assert_sampled_rows_are_systematic(&code, &generator, &parity);
    }

    #[test]
    #[ignore = "slow: the DVB-T2 mother rows materialize up to a 512 MiB generator"]
    fn dvb_t2_mother_rows_match_the_oracle() {
        const ROWS: &[(usize, u64, usize, usize)] = &[
            (14, 0b100_0000_0010_1011, 16215, 16383),
            (16, 0b1_0000_0000_0010_1101, 65343, 65535),
        ];
        for &(degree, modulus, dimension, length) in ROWS {
            let code = primitive_binary(degree, modulus, 25);
            assert_eq!((code.k(), code.n()), (dimension, length));
            assert_matches_oracle(
                &code,
                &code.generator_matrix().expect("generator materialization"),
                &code.parity_check_matrix().expect("parity materialization"),
            );
        }
    }

    #[test]
    #[ignore = "slow: the T2S mother row materializes a 2.1 GB field-generic generator"]
    fn t2s_mother_row_matches_the_oracle_field_generic() {
        let code = primitive_dense(14, 0b100_0000_0010_1011, 25);
        assert_eq!((code.k(), code.n()), (16215, 16383));
        assert_matches_oracle(
            &code,
            &code.generator_matrix().expect("generator materialization"),
            &code.parity_check_matrix().expect("parity materialization"),
        );
    }

    #[test]
    fn packed_and_dense_binary_representations_agree() {
        let packed = binary_code();
        let dense = binary_code_as_dense();
        let packed_generator = packed.generator_matrix().expect("packed generator");
        let dense_generator = dense.generator_matrix().expect("dense generator");
        let packed_parity = packed.parity_check_matrix().expect("packed parity");
        let dense_parity = dense.parity_check_matrix().expect("dense parity");

        for row in 0..packed.n() {
            for col in 0..packed.n() {
                if row < packed_generator.rows() {
                    assert_eq!(
                        packed_generator.get(row, col),
                        dense_generator.get(row, col).is_one(),
                    );
                }
                if row < packed_parity.rows() {
                    assert_eq!(
                        packed_parity.get(row, col),
                        dense_parity.get(row, col).is_one(),
                    );
                }
            }
        }
    }

    #[test]
    fn caller_buffers_are_filled_and_shape_errors_are_typed() {
        let code = binary_code();
        let allocating_generator = code.generator_matrix().expect("allocating generator");
        let mut generator = BitMatrix::zeros(code.k(), code.n());
        code.generator_matrix_into(&mut generator)
            .expect("caller generator buffer");
        assert_eq!(generator, allocating_generator);

        let allocating_parity = code.parity_check_matrix().expect("allocating parity");
        let mut parity = BitMatrix::zeros(code.redundancy(), code.n());
        code.parity_check_matrix_into(&mut parity)
            .expect("caller parity buffer");
        assert_eq!(parity, allocating_parity);

        let mut wrong_generator = BitMatrix::zeros(code.k() + 1, code.n());
        assert_eq!(
            code.generator_matrix_into(&mut wrong_generator),
            Err(CodeError::ShapeMismatch {
                expected_rows: code.k(),
                expected_cols: code.n(),
                actual_rows: code.k() + 1,
                actual_cols: code.n(),
            })
        );
        let mut wrong_parity = BitMatrix::zeros(code.redundancy(), code.n() - 1);
        assert_eq!(
            code.parity_check_matrix_into(&mut wrong_parity),
            Err(CodeError::ShapeMismatch {
                expected_rows: code.redundancy(),
                expected_cols: code.n(),
                actual_rows: code.redundancy(),
                actual_cols: code.n() - 1,
            })
        );
    }

    #[test]
    fn caller_buffers_are_overwritten_from_any_prior_contents() {
        let code = binary_code();
        let generator = code.generator_matrix().expect("allocating generator");
        let parity = code.parity_check_matrix().expect("allocating parity");

        let mut dirty_generator = BitMatrix::ones(code.k(), code.n());
        code.generator_matrix_into(&mut dirty_generator)
            .expect("caller generator buffer");
        assert_eq!(dirty_generator, generator);

        let mut dirty_parity = BitMatrix::ones(code.redundancy(), code.n());
        code.parity_check_matrix_into(&mut dirty_parity)
            .expect("caller parity buffer");
        assert_eq!(dirty_parity, parity);
    }

    #[derive(Clone)]
    struct CountingCode<C> {
        code: C,
        generator_calls: Arc<AtomicUsize>,
        parity_calls: Arc<AtomicUsize>,
    }

    impl<C> BlockCode for CountingCode<C>
    where
        C: BlockCode,
    {
        type Symbol = C::Symbol;
        type Symbols = C::Symbols;

        fn symbol_zero(&self) -> Self::Symbol {
            self.code.symbol_zero()
        }

        fn k(&self) -> usize {
            self.code.k()
        }

        fn n(&self) -> usize {
            self.code.n()
        }
    }

    impl<C> GeneratorMatrixAccess for CountingCode<C>
    where
        C: GeneratorMatrixAccess,
    {
        type GeneratorMatrix = C::GeneratorMatrix;

        fn generator_matrix_into(&self, out: &mut Self::GeneratorMatrix) -> Result<(), CodeError> {
            self.generator_calls.fetch_add(1, Ordering::SeqCst);
            self.code.generator_matrix_into(out)
        }

        fn is_systematic(&self) -> Result<bool, CodeError> {
            self.code.is_systematic()
        }

        fn has_canonical_message_order(&self) -> Result<bool, CodeError> {
            self.code.has_canonical_message_order()
        }
    }

    impl<C> ParityCheckMatrixAccess for CountingCode<C>
    where
        C: ParityCheckMatrixAccess,
    {
        type ParityCheckMatrix = C::ParityCheckMatrix;

        fn parity_check_columns_into(
            &self,
            columns: &CoordinateMap,
            out: &mut Self::ParityCheckMatrix,
        ) -> Result<(), CodeError> {
            self.code.parity_check_columns_into(columns, out)
        }

        fn parity_check_matrix_into(
            &self,
            out: &mut Self::ParityCheckMatrix,
        ) -> Result<(), CodeError> {
            self.parity_calls.fetch_add(1, Ordering::SeqCst);
            self.code.parity_check_matrix_into(out)
        }
    }

    #[test]
    fn selected_columns_leave_a_cold_full_check_unmaterialized() {
        let calls = Arc::new(AtomicUsize::new(0));
        let code = gf5_code(5);
        let full = code.parity_check_matrix().unwrap();
        let cached = CachedMatrices::new(CountingCode {
            code,
            generator_calls: Arc::new(AtomicUsize::new(0)),
            parity_calls: calls.clone(),
        });
        assert_check_columns(&cached, &full);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(cached.parity_check_matrix().unwrap(), full);
        assert_check_columns(&cached, &full);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn explicit_cache_caches_each_flow_and_uncached_access_recomputes() {
        let generator_calls = Arc::new(AtomicUsize::new(0));
        let parity_calls = Arc::new(AtomicUsize::new(0));
        let counted = CountingCode {
            code: binary_code(),
            generator_calls: generator_calls.clone(),
            parity_calls: parity_calls.clone(),
        };
        let cached = CachedMatrices::new(counted.clone());

        let first_generator = cached.generator_matrix().expect("first cached generator");
        drop(first_generator);
        let second_generator = cached.generator_matrix().expect("cached generator hit");
        assert_eq!(
            second_generator,
            cached.generator_matrix().expect("another hit")
        );
        assert_eq!(generator_calls.load(Ordering::SeqCst), 1);

        let mut generator_buffer = BitMatrix::zeros(cached.k(), cached.n());
        cached
            .generator_matrix_into(&mut generator_buffer)
            .expect("cached generator caller buffer");
        assert_eq!(generator_buffer, second_generator);
        assert_eq!(generator_calls.load(Ordering::SeqCst), 1);

        let first_parity = cached.parity_check_matrix().expect("first cached parity");
        drop(first_parity);
        let second_parity = cached.parity_check_matrix().expect("cached parity hit");
        assert_eq!(parity_calls.load(Ordering::SeqCst), 1);
        let mut parity_buffer = BitMatrix::zeros(cached.redundancy(), cached.n());
        cached
            .parity_check_matrix_into(&mut parity_buffer)
            .expect("cached parity caller buffer");
        assert_eq!(parity_buffer, second_parity);
        assert_eq!(parity_calls.load(Ordering::SeqCst), 1);

        let uncached = counted;
        let _ = uncached.generator_matrix().expect("uncached generator");
        let _ = uncached
            .generator_matrix()
            .expect("uncached generator again");
        let _ = uncached.parity_check_matrix().expect("uncached parity");
        let _ = uncached
            .parity_check_matrix()
            .expect("uncached parity again");
        assert_eq!(generator_calls.load(Ordering::SeqCst), 3);
        assert_eq!(parity_calls.load(Ordering::SeqCst), 3);

        let rebuilt = CachedMatrices::new(CountingCode {
            code: binary_code(),
            generator_calls: generator_calls.clone(),
            parity_calls: parity_calls.clone(),
        });
        drop(
            rebuilt
                .generator_matrix()
                .expect("rebuild after cache drop"),
        );
        assert_eq!(generator_calls.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn explicit_cache_caches_field_generic_matrix_flows() {
        let generator_calls = Arc::new(AtomicUsize::new(0));
        let parity_calls = Arc::new(AtomicUsize::new(0));
        let counted = CountingCode {
            code: gf5_code(5),
            generator_calls: generator_calls.clone(),
            parity_calls: parity_calls.clone(),
        };
        let cached = CachedMatrices::new(counted);

        let generator = cached.generator_matrix().expect("field generator");
        let mut generator_buffer = FieldMatrix::zeros(cached.k(), cached.n());
        cached
            .generator_matrix_into(&mut generator_buffer)
            .expect("field generator caller buffer");
        assert_eq!(generator_buffer, generator);
        assert_eq!(generator_calls.load(Ordering::SeqCst), 1);

        let parity = cached.parity_check_matrix().expect("field parity");
        let mut parity_buffer = FieldMatrix::zeros(cached.redundancy(), cached.n());
        cached
            .parity_check_matrix_into(&mut parity_buffer)
            .expect("field parity caller buffer");
        assert_eq!(parity_buffer, parity);
        assert_eq!(parity_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn explicit_cache_clear_rebuilds_without_affecting_the_code() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = CountingCode {
            code: binary_code(),
            generator_calls: calls.clone(),
            parity_calls: Arc::new(AtomicUsize::new(0)),
        };
        let cached = CachedMatrices::new(counted);
        let _ = cached.generator_matrix().expect("initial materialization");
        cached.clear();
        let _ = cached
            .generator_matrix()
            .expect("materialization after clear");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
