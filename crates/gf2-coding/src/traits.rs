//! Error-correcting code traits. [`block`] defines static capabilities generic
//! over the symbol field and storage. [`ErasedBlockCode`] and its companion
//! handles expose fully constructed codes at runtime. Decoder and streaming
//! traits share [`DecoderResult`].

use crate::error::CodeError;
pub use crate::error::RepresentationId;
use crate::llr::Llr;
use gf2_core::field::extension::FieldId;
use gf2_core::BitVec;
use std::any::{Any, TypeId};
use std::fmt;
use std::sync::Arc;

pub mod block {
    //! The canonical static block-code interfaces.
    //! A code declares its symbol field through [`BlockCode::Symbol`] and its
    //! storage through [`BlockCode::Symbols`]; the capability traits
    //! [`BlockEncoder`], [`BatchEncoder`], [`GeneratorMatrixAccess`], and
    //! [`ParityCheckMatrixAccess`] refine it. A code over `GF(2)` selects
    //! `Fp<2>` with [`BitVec`] and [`BitMatrix`] and is then recognized by the
    //! marker traits [`BinaryBlockCode`], [`BinaryGeneratorMatrixAccess`], and
    //! [`BinaryParityCheckMatrixAccess`].
    //!
    //! # Examples
    //!
    //! One generic encoder serves every code; the call site fixes the field
    //! and the representation.
    //!
    //! ```
    //! use gf2_coding::traits::block::{
    //!     BlockCode, BlockEncoder, GeneratorMatrixAccess, SymbolSequence,
    //! };
    //! use gf2_coding::LinearBlockCode;
    //! use gf2_core::field::FiniteField;
    //!
    //! fn encode_basis_word<C: BlockEncoder>(code: &C, index: usize) -> C::Symbols {
    //!     let zero = code.symbol_zero();
    //!     let one = zero.one_like();
    //!     let mut message = C::Symbols::zeroed(code.k(), &zero);
    //!     message.set(index, one).expect("index below k");
    //!     code.encode(&message).expect("a k-symbol message encodes")
    //! }
    //!
    //! let code = LinearBlockCode::hamming(3);
    //! let codeword = encode_basis_word(&code, 0);
    //!
    //! // Row i of the generator is the encoding of message basis vector i.
    //! let generator = code.generator_matrix().expect("the code stores a generator");
    //! for col in 0..BlockCode::n(&code) {
    //!     assert_eq!(codeword.get(col), generator.get(0, col));
    //! }
    //! ```

    use crate::error::CodeError;
    use crate::transform::CoordinateMap;
    use gf2_core::field::extension::{FieldId, FieldIdentity};
    use gf2_core::field::matrix::FieldMatrix;
    use gf2_core::field::{FieldVec, FiniteField};
    use gf2_core::gfp::Fp;
    use gf2_core::{BitMatrix, BitVec};

    /// Storage contract for a sequence of symbols from `F`.
    ///
    /// Implementations preserve the field identity represented by `zero` and
    /// expose symbols in their canonical order. A packed binary sequence uses
    /// little-endian bit indexing and zero tail padding.
    pub trait SymbolSequence<F>: Clone + core::fmt::Debug + Eq + 'static
    where
        F: FieldIdentity,
    {
        /// Creates a zero-filled sequence of `len` symbols.
        fn zeroed(len: usize, zero: &F) -> Self;

        /// Number of symbols; tail padding of a packed sequence is not counted.
        fn len(&self) -> usize;

        /// Agrees with `len() == 0` in every implementation.
        fn is_empty(&self) -> bool {
            self.len() == 0
        }

        /// Returns a copy of the symbol at `index`, or `None` when out of range.
        fn get(&self, index: usize) -> Option<F>;

        /// Returns the field identity of the symbol at `index`, or `None`
        /// when out of range.
        ///
        /// The default reads a copy through [`get`](Self::get); a sequence
        /// that stores elements overrides it to borrow, which keeps identity
        /// checks free of element copies.
        fn field_id_at(&self, index: usize) -> Option<FieldId> {
            self.get(index).map(|symbol| symbol.field_id())
        }

        /// Stores a symbol at `index`.
        ///
        /// Validates only the index; field identity of the stored symbol is
        /// a [`BlockCode`] conformance law.
        ///
        /// # Errors
        ///
        /// Returns [`CodeError::IndexOutOfBounds`] when `index` is not in the
        /// sequence.
        fn set(&mut self, index: usize, value: F) -> Result<(), CodeError>;

        /// Overwrites positions `offset..offset + len` with positions
        /// `source_offset..source_offset + len` of `source`.
        ///
        /// The default copies one symbol at a time; a packed representation
        /// copies whole words.
        ///
        /// # Errors
        ///
        /// Returns [`CodeError::IndexOutOfBounds`] when either range leaves
        /// its sequence; nothing is written then.
        fn copy_range(
            &mut self,
            offset: usize,
            source: &Self,
            source_offset: usize,
            len: usize,
        ) -> Result<(), CodeError> {
            check_range(offset, len, self.len())?;
            check_range(source_offset, len, source.len())?;
            for i in 0..len {
                let symbol = source
                    .get(source_offset + i)
                    .expect("the source range was checked");
                self.set(offset + i, symbol)?;
            }
            Ok(())
        }
    }

    /// Checks that `start..start + len` lies in a sequence of `length`
    /// symbols.
    fn check_range(start: usize, len: usize, length: usize) -> Result<(), CodeError> {
        match start.checked_add(len) {
            Some(end) if end <= length => Ok(()),
            _ => Err(CodeError::IndexOutOfBounds {
                index: start.saturating_add(len).saturating_sub(1).max(start),
                length,
            }),
        }
    }

    /// Storage contract for a rectangular matrix of symbols from `F`.
    ///
    /// Implementations expose canonical row-major coordinates. A packed
    /// binary matrix uses little-endian bit indexing and zero tail padding.
    pub trait SymbolMatrix<F>: Clone + core::fmt::Debug + Eq + 'static
    where
        F: FieldIdentity,
    {
        /// Creates a zero-filled matrix with the requested shape.
        fn zeroed(rows: usize, cols: usize, zero: &F) -> Self;

        /// Row count; [`get`](Self::get) accepts rows `0..rows()`.
        fn rows(&self) -> usize;

        /// Column count; [`get`](Self::get) accepts columns `0..cols()`.
        fn cols(&self) -> usize;

        /// Returns a copy of a cell, or `None` when its coordinates are out of range.
        fn get(&self, row: usize, col: usize) -> Option<F>;

        /// Stores a symbol at `(row, col)`.
        ///
        /// Validates only the coordinates; field identity of the stored
        /// symbol is a [`BlockCode`] conformance law.
        ///
        /// # Errors
        ///
        /// Returns [`CodeError::IndexOutOfBounds`] when either coordinate is
        /// outside the matrix shape.
        fn set(&mut self, row: usize, col: usize, value: F) -> Result<(), CodeError>;

        /// Copies a contiguous range between rows, preserving other cells.
        /// The default moves `len` symbols. Packed binary rows take
        /// $O(1 + \lceil \mathrm{len}/64 \rceil)$ word operations.
        ///
        /// # Errors
        ///
        /// An invalid row or column range returns [`CodeError::IndexOutOfBounds`]
        /// before any cells are written.
        fn copy_row_range(
            &mut self,
            row: usize,
            offset: usize,
            source: &Self,
            source_row: usize,
            source_offset: usize,
            len: usize,
        ) -> Result<(), CodeError> {
            check_range(row, 1, self.rows())?;
            check_range(source_row, 1, source.rows())?;
            check_range(offset, len, self.cols())?;
            check_range(source_offset, len, source.cols())?;
            for i in 0..len {
                let value = source
                    .get(source_row, source_offset + i)
                    .expect("validated source range");
                self.set(row, offset + i, value)?;
            }
            Ok(())
        }
    }

    impl<F> SymbolSequence<F> for FieldVec<F>
    where
        F: FieldIdentity,
    {
        fn zeroed(len: usize, zero: &F) -> Self {
            Self::zeros_from(len, zero)
        }

        fn len(&self) -> usize {
            FieldVec::len(self)
        }

        fn get(&self, index: usize) -> Option<F> {
            self.as_slice().get(index).cloned()
        }

        fn field_id_at(&self, index: usize) -> Option<FieldId> {
            self.as_slice().get(index).map(FieldIdentity::field_id)
        }

        fn set(&mut self, index: usize, value: F) -> Result<(), CodeError> {
            if index >= self.len() {
                return Err(CodeError::IndexOutOfBounds {
                    index,
                    length: self.len(),
                });
            }
            FieldVec::set(self, index, value);
            Ok(())
        }
    }

    impl<F> SymbolMatrix<F> for FieldMatrix<F>
    where
        F: FieldIdentity,
    {
        fn zeroed(rows: usize, cols: usize, zero: &F) -> Self {
            Self::new(rows, cols, zero.clone())
        }

        fn rows(&self) -> usize {
            FieldMatrix::rows(self)
        }

        fn cols(&self) -> usize {
            FieldMatrix::cols(self)
        }

        fn get(&self, row: usize, col: usize) -> Option<F> {
            if row >= self.rows() || col >= self.cols() {
                None
            } else {
                Some(FieldMatrix::get(self, row, col))
            }
        }

        fn set(&mut self, row: usize, col: usize, value: F) -> Result<(), CodeError> {
            if row >= self.rows() {
                return Err(CodeError::IndexOutOfBounds {
                    index: row,
                    length: self.rows(),
                });
            }
            if col >= self.cols() {
                return Err(CodeError::IndexOutOfBounds {
                    index: col,
                    length: self.cols(),
                });
            }
            FieldMatrix::set(self, row, col, value);
            Ok(())
        }

        fn copy_row_range(
            &mut self,
            row: usize,
            offset: usize,
            source: &Self,
            source_row: usize,
            source_offset: usize,
            len: usize,
        ) -> Result<(), CodeError> {
            check_range(row, 1, self.rows())?;
            check_range(source_row, 1, source.rows())?;
            check_range(offset, len, self.cols())?;
            check_range(source_offset, len, source.cols())?;
            self.row_mut(row)[offset..offset + len]
                .clone_from_slice(&source.row(source_row)[source_offset..source_offset + len]);
            Ok(())
        }
    }

    impl SymbolSequence<Fp<2>> for BitVec {
        fn zeroed(len: usize, _zero: &Fp<2>) -> Self {
            Self::zeros(len)
        }

        fn len(&self) -> usize {
            BitVec::len(self)
        }

        fn get(&self, index: usize) -> Option<Fp<2>> {
            (index < self.len()).then(|| Fp::<2>::new(self.get(index) as u64))
        }

        fn set(&mut self, index: usize, value: Fp<2>) -> Result<(), CodeError> {
            if index >= self.len() {
                return Err(CodeError::IndexOutOfBounds {
                    index,
                    length: self.len(),
                });
            }
            BitVec::set(self, index, value.is_one());
            Ok(())
        }

        fn copy_range(
            &mut self,
            offset: usize,
            source: &Self,
            source_offset: usize,
            len: usize,
        ) -> Result<(), CodeError> {
            check_range(offset, len, BitVec::len(self))?;
            check_range(source_offset, len, BitVec::len(source))?;
            self.copy_bits(offset, source, source_offset, len);
            Ok(())
        }
    }

    impl SymbolMatrix<Fp<2>> for BitMatrix {
        fn zeroed(rows: usize, cols: usize, _zero: &Fp<2>) -> Self {
            Self::zeros(rows, cols)
        }

        fn rows(&self) -> usize {
            BitMatrix::rows(self)
        }

        fn cols(&self) -> usize {
            BitMatrix::cols(self)
        }

        fn get(&self, row: usize, col: usize) -> Option<Fp<2>> {
            (row < self.rows() && col < self.cols())
                .then(|| Fp::<2>::new(self.get(row, col) as u64))
        }

        fn set(&mut self, row: usize, col: usize, value: Fp<2>) -> Result<(), CodeError> {
            if row >= self.rows() {
                return Err(CodeError::IndexOutOfBounds {
                    index: row,
                    length: self.rows(),
                });
            }
            if col >= self.cols() {
                return Err(CodeError::IndexOutOfBounds {
                    index: col,
                    length: self.cols(),
                });
            }
            BitMatrix::set(self, row, col, value.is_one());
            Ok(())
        }

        fn copy_row_range(
            &mut self,
            row: usize,
            offset: usize,
            source: &Self,
            source_row: usize,
            source_offset: usize,
            len: usize,
        ) -> Result<(), CodeError> {
            check_range(row, 1, self.rows())?;
            check_range(source_row, 1, source.rows())?;
            check_range(offset, len, self.cols())?;
            check_range(source_offset, len, source.cols())?;
            gf2_core::copy_packed_bits(
                self.row_words_mut(row),
                offset,
                source.row_words(source_row),
                source_offset,
                len,
            );
            Ok(())
        }
    }

    /// Common code dimensions and symbol-field contract.
    pub trait BlockCode {
        /// The field element type used by the code.
        type Symbol: FieldIdentity;
        /// The sequence representation used for messages and codewords.
        type Symbols: SymbolSequence<Self::Symbol>;

        /// Returns a zero witness for the code-symbol field.
        fn symbol_zero(&self) -> Self::Symbol;

        /// Returns the message dimension `k`.
        fn k(&self) -> usize;

        /// Returns the codeword length `n`.
        fn n(&self) -> usize;

        /// Returns the redundancy `n - k`.
        ///
        /// # Panics
        ///
        /// Panics if an implementor violates the `k <= n` block-code law.
        fn redundancy(&self) -> usize {
            let (n, k) = (self.n(), self.k());
            assert!(k <= n, "block-code law k <= n violated: k = {k}, n = {n}");
            n - k
        }

        /// Returns the mathematical identity of the symbol field.
        fn symbol_field_id(&self) -> FieldId {
            self.symbol_zero().field_id()
        }
    }

    pub(crate) fn validate_length(expected: usize, actual: usize) -> Result<(), CodeError> {
        if actual != expected {
            return Err(CodeError::BufferLengthMismatch { expected, actual });
        }
        Ok(())
    }

    pub(crate) fn validate_matrix_shape<F: FieldIdentity, M: SymbolMatrix<F>>(
        out: &M,
        expected_rows: usize,
        expected_cols: usize,
    ) -> Result<(), CodeError> {
        let (actual_rows, actual_cols) = (out.rows(), out.cols());
        if (actual_rows, actual_cols) != (expected_rows, expected_cols) {
            return Err(CodeError::ShapeMismatch {
                expected_rows,
                expected_cols,
                actual_rows,
                actual_cols,
            });
        }
        Ok(())
    }

    pub(crate) fn copy_binary_matrix(
        source: &BitMatrix,
        out: &mut BitMatrix,
    ) -> Result<(), CodeError> {
        validate_matrix_shape(out, source.rows(), source.cols())?;
        for row in 0..source.rows() {
            out.row_words_mut(row)
                .copy_from_slice(source.row_words(row));
        }
        Ok(())
    }

    /// Encodes canonical symbol sequences for a block code.
    pub trait BlockEncoder: BlockCode {
        /// Encodes into an already sized `n()`-symbol buffer.
        ///
        /// Implementations validate `message.len() == k()`,
        /// `codeword.len() == n()`, and any layout-specific precondition
        /// before writing any output symbol.
        ///
        /// # Errors
        ///
        /// Returns a [`CodeError`] when the message or output buffer has the
        /// wrong length or a code-specific precondition is not met.
        fn encode_into(
            &self,
            message: &Self::Symbols,
            codeword: &mut Self::Symbols,
        ) -> Result<(), CodeError>;

        /// Encodes a message into a newly allocated symbol sequence.
        ///
        /// # Errors
        ///
        /// Propagates the [`CodeError`] returned by [`Self::encode_into`].
        fn encode(&self, message: &Self::Symbols) -> Result<Self::Symbols, CodeError> {
            let mut codeword = Self::Symbols::zeroed(self.n(), &self.symbol_zero());
            self.encode_into(message, &mut codeword)?;
            Ok(codeword)
        }
    }

    /// Batch encoding in the declared symbol field and coordinate layout.
    ///
    /// Results preserve input order and equal scalar encoding. Implementors
    /// validate all shapes, runtime fields and workspace compatibility before
    /// writes, including on empty reused calls. Execution errors may leave any
    /// subset of outputs written; scratch remains reusable. Mixed field
    /// presentations within one sequence are caller error with unspecified results.
    ///
    /// Implementors state preparation, compatibility, encode complexity and
    /// allocation costs. The defaults allocate owning outputs and workspaces;
    /// output reuse alone promises no allocation bound. Empty owning calls
    /// return without staging allocation.
    ///
    /// # Errors
    ///
    /// Propagates preparation and encoding errors. Shape and field rejection
    /// leaves outputs untouched. Parallel reuse requires at least one workspace,
    /// even for an empty batch, and reports the earliest partition's execution
    /// error after all partitions finish.
    ///
    /// # Panics
    ///
    /// Valid calls do not panic apart from documented backend behavior and
    /// Rust allocator failure.
    pub trait BatchEncoder: BlockCode {
        /// Prepared scratch, reusable for compatible codes and changed inputs.
        type EncodeWorkspace;
        /// Preparation, validation and execution failure.
        type EncodeError: std::error::Error + From<CodeError>;

        /// Prepares scratch for repeated caller-buffer encoding.
        ///
        /// # Errors
        ///
        /// Reports code-specific preparation or unrepresentable storage errors.
        /// Preparation and storage complexity are implementation-specific.
        fn encode_workspace(&self) -> Result<Self::EncodeWorkspace, Self::EncodeError>;

        /// Prepares independent scratch for each worker.
        ///
        /// # Errors
        ///
        /// Propagates workspace construction errors. Costs `workers` workspace
        /// constructions and one vector allocation unless overridden.
        fn encode_workspaces(
            &self,
            workers: std::num::NonZeroUsize,
        ) -> Result<Vec<Self::EncodeWorkspace>, Self::EncodeError> {
            (0..workers.get())
                .map(|_| self.encode_workspace())
                .collect()
        }

        /// Preferred bounded staging tile, one unless an implementation groups frames.
        /// This query does not prepare scratch or encode messages.
        fn encode_batch_granularity(&self) -> std::num::NonZeroUsize {
            std::num::NonZeroUsize::MIN
        }

        /// Encodes in input order, constructing outputs and preparing a workspace per call.
        /// For repeated encoding or short codes, prepare scratch with [`Self::encode_workspace`]
        /// and reuse outputs with [`Self::encode_batch_into`].
        ///
        /// # Errors
        ///
        /// Propagates preparation and `_into` errors. Costs output construction,
        /// workspace preparation, validation and the encodes.
        fn encode_batch(
            &self,
            messages: &[Self::Symbols],
        ) -> Result<Vec<Self::Symbols>, Self::EncodeError> {
            if messages.is_empty() {
                return Ok(Vec::new());
            }
            let mut outputs = batch_outputs(self, messages.len());
            let mut workspace = self.encode_workspace()?;
            self.encode_batch_into(messages, &mut workspace, &mut outputs)?;
            Ok(outputs)
        }

        /// Encodes into sized caller outputs using prepared scratch.
        ///
        /// # Errors
        ///
        /// Validates every argument before writes, including scratch on an empty
        /// call. Execution errors permit partial output and leave scratch reusable.
        /// Costs validation plus encodes; implementations document tighter bounds.
        fn encode_batch_into(
            &self,
            messages: &[Self::Symbols],
            workspace: &mut Self::EncodeWorkspace,
            codewords: &mut [Self::Symbols],
        ) -> Result<(), Self::EncodeError>;

        /// Encodes one message into the caller's `codeword` using prepared scratch.
        ///
        /// This is [`Self::encode_batch_into`] on a batch of one and inherits
        /// its validation, errors and allocation contract: over an
        /// allocation-free batch path it is an allocation-free single encode.
        ///
        /// # Errors
        ///
        /// Those of [`Self::encode_batch_into`].
        fn encode_with(
            &self,
            message: &Self::Symbols,
            workspace: &mut Self::EncodeWorkspace,
            codeword: &mut Self::Symbols,
        ) -> Result<(), Self::EncodeError> {
            self.encode_batch_into(
                std::slice::from_ref(message),
                workspace,
                std::slice::from_mut(codeword),
            )
        }

        /// Allocates outputs and worker scratch, then encodes contiguous partitions.
        ///
        /// # Errors
        ///
        /// Propagates preparation and parallel `_into` errors. Costs output and
        /// worker construction, batch and worker validation, dispatch and encodes.
        fn encode_batch_parallel(
            &self,
            messages: &[Self::Symbols],
            workers: std::num::NonZeroUsize,
        ) -> Result<Vec<Self::Symbols>, Self::EncodeError>
        where
            Self: Sync,
            Self::Symbol: Send + Sync,
            Self::Symbols: Send + Sync,
            Self::EncodeWorkspace: Send,
            Self::EncodeError: Send,
        {
            if messages.is_empty() {
                return Ok(Vec::new());
            }
            let mut outputs = batch_outputs(self, messages.len());
            let mut workspaces = self.encode_workspaces(workers)?;
            self.encode_batch_parallel_into(messages, &mut workspaces, &mut outputs)?;
            Ok(outputs)
        }

        /// Encodes contiguous partitions into caller outputs using worker scratch.
        ///
        /// Under `parallel`, partitions run in the pool; otherwise they run on
        /// the calling thread. All workspaces are validated before dispatch,
        /// including excess workers and empty batches. Error transport allocates
        /// nothing and selects the lowest input partition start.
        ///
        /// # Errors
        ///
        /// Returns [`CodeError::BufferLengthMismatch`] for empty scratch or bad
        /// dimensions, field mismatches, and implementation-specific workspace or
        /// execution errors. Costs batch and worker validation, dispatch and encodes.
        fn encode_batch_parallel_into(
            &self,
            messages: &[Self::Symbols],
            workspaces: &mut [Self::EncodeWorkspace],
            codewords: &mut [Self::Symbols],
        ) -> Result<(), Self::EncodeError>
        where
            Self: Sync,
            Self::Symbol: Send + Sync,
            Self::Symbols: Send + Sync,
            Self::EncodeWorkspace: Send,
            Self::EncodeError: Send,
        {
            if workspaces.is_empty() {
                return Err(CodeError::BufferLengthMismatch {
                    expected: 1,
                    actual: 0,
                }
                .into());
            }
            validate_batch(self, messages, codewords)?;
            for workspace in workspaces.iter_mut() {
                self.encode_batch_into(&[], workspace, &mut [])?;
            }
            let failure = std::sync::Mutex::new(None::<(usize, Self::EncodeError)>);
            gf2_core::compute::for_each_partition(
                batch_partition_dispatch(),
                codewords,
                workspaces,
                |workspace, range, outputs| {
                    let start = range.start;
                    if let Err(error) = self.encode_batch_into(&messages[range], workspace, outputs)
                    {
                        let mut first = failure.lock().expect("batch error mutex is not poisoned");
                        if first.as_ref().is_none_or(|(index, _)| start < *index) {
                            *first = Some((start, error));
                        }
                    }
                },
            );
            match failure
                .into_inner()
                .expect("batch error mutex is not poisoned")
            {
                Some((_, error)) => Err(error),
                None => Ok(()),
            }
        }
    }

    pub(crate) fn batch_partition_dispatch() -> gf2_core::compute::PartitionDispatch {
        if cfg!(feature = "parallel") {
            gf2_core::compute::PartitionDispatch::Pool
        } else {
            gf2_core::compute::PartitionDispatch::CallingThread
        }
    }

    pub(crate) fn batch_outputs<C: BlockCode + ?Sized>(code: &C, count: usize) -> Vec<C::Symbols> {
        (0..count)
            .map(|_| C::Symbols::zeroed(code.n(), &code.symbol_zero()))
            .collect()
    }

    pub(crate) fn validate_batch<C: BlockCode + ?Sized>(
        code: &C,
        messages: &[C::Symbols],
        outputs: &[C::Symbols],
    ) -> Result<(), CodeError> {
        validate_batch_shape(code.k(), code.n(), &code.symbol_zero(), messages, outputs)
    }

    pub(crate) fn validate_batch_shape<F: FieldIdentity, S: SymbolSequence<F>>(
        k: usize,
        n: usize,
        zero: &F,
        messages: &[S],
        outputs: &[S],
    ) -> Result<(), CodeError> {
        if messages.len() != outputs.len() {
            return Err(CodeError::BufferLengthMismatch {
                expected: messages.len(),
                actual: outputs.len(),
            });
        }
        let runtime_field = (!F::has_field_id_hint()).then(|| zero.field_id());
        for (message, output) in messages.iter().zip(outputs) {
            for (expected, actual) in [(k, message.len()), (n, output.len())] {
                if expected != actual {
                    return Err(CodeError::BufferLengthMismatch { expected, actual });
                }
            }
            if let Some(expected) = &runtime_field {
                validate_runtime_symbol_field(expected, message)?;
                validate_runtime_symbol_field(expected, output)?;
            }
        }
        Ok(())
    }

    /// Typed fields need no scan; a runtime sequence carries its first symbol's
    /// field identity. Mixing presentations within one sequence is caller error.
    pub(crate) fn validate_symbol_field<F: FieldIdentity, S: SymbolSequence<F>>(
        zero: &F,
        symbols: &S,
    ) -> Result<(), CodeError> {
        if F::has_field_id_hint() {
            return Ok(());
        }
        validate_runtime_symbol_field(&zero.field_id(), symbols)
    }

    fn validate_runtime_symbol_field<F: FieldIdentity, S: SymbolSequence<F>>(
        expected: &FieldId,
        symbols: &S,
    ) -> Result<(), CodeError> {
        if let Some(found) = symbols.field_id_at(0) {
            if *expected != found {
                return Err(CodeError::FieldMismatch {
                    expected: expected.clone(),
                    found,
                });
            }
        }
        Ok(())
    }

    /// Provides a canonical generator matrix.
    pub trait GeneratorMatrixAccess: BlockCode {
        /// The matrix representation used for the generator.
        type GeneratorMatrix: SymbolMatrix<Self::Symbol>;

        /// Writes the `k() x n()` generator matrix into `out`.
        ///
        /// # Errors
        ///
        /// Returns a [`CodeError`] when `out` has the wrong shape or the
        /// generator is unavailable.
        fn generator_matrix_into(&self, out: &mut Self::GeneratorMatrix) -> Result<(), CodeError>;

        /// Materializes the generator matrix.
        ///
        /// The default allocates a fresh matrix on every call.
        ///
        /// # Errors
        ///
        /// Propagates the [`CodeError`] returned by
        /// [`Self::generator_matrix_into`].
        fn generator_matrix(&self) -> Result<Self::GeneratorMatrix, CodeError> {
            let mut out = Self::GeneratorMatrix::zeroed(self.k(), self.n(), &self.symbol_zero());
            self.generator_matrix_into(&mut out)?;
            Ok(out)
        }

        /// Writes the bottom-right submatrix after dropping `removed` leading
        /// rows and columns. For a canonical systematic encoder this is the
        /// generator of its shortening on those message coordinates.
        ///
        /// # Errors
        ///
        /// Returns a count or shape error for invalid dimensions and propagates
        /// materialization errors. The default materializes the mother once.
        fn generator_matrix_suffix_into(
            &self,
            removed: usize,
            out: &mut Self::GeneratorMatrix,
        ) -> Result<(), CodeError> {
            let k = self
                .k()
                .checked_sub(removed)
                .ok_or(CodeError::CoordinateCountMismatch {
                    expected: self.k(),
                    actual: removed,
                })?;
            validate_matrix_shape(out, k, self.n() - removed)?;
            let source = self.generator_matrix()?;
            for row in 0..k {
                out.copy_row_range(row, 0, &source, row + removed, removed, out.cols())?;
            }
            Ok(())
        }

        /// Reports whether the generator is the identity on the code's
        /// message coordinates in the exposed user layout.
        ///
        /// A code in canonical systematic form has those coordinates at
        /// columns `0..k()`. A code that records another message-coordinate
        /// order answers for that order, which is the equivalent cheap fact
        /// for its own layout, and
        /// [`Self::has_canonical_message_order`] separates the two cases.
        ///
        /// # Errors
        ///
        /// Returns a [`CodeError`] when the implementation cannot determine
        /// the property.
        fn is_systematic(&self) -> Result<bool, CodeError>;

        /// Reports whether the code carries message symbol `i` at codeword
        /// coordinate `i`, the canonical message-coordinate order.
        ///
        /// Together with [`Self::is_systematic`] this states that the
        /// generator's first `k()` columns are the identity. The answer
        /// concerns the layout alone, so a code that is not systematic still
        /// answers for the order it records. The default reports the
        /// canonical order.
        ///
        /// # Errors
        ///
        /// Returns a [`CodeError`] when the implementation cannot determine
        /// the order.
        fn has_canonical_message_order(&self) -> Result<bool, CodeError> {
            Ok(true)
        }
    }

    /// Provides a canonical full-rank parity-check matrix.
    pub trait ParityCheckMatrixAccess: BlockCode {
        /// The matrix representation used for the parity check.
        type ParityCheckMatrix: SymbolMatrix<Self::Symbol>;

        /// Returns the number of parity-check rows, by default
        /// [`BlockCode::redundancy`].
        ///
        /// # Panics
        ///
        /// The default panics as [`BlockCode::redundancy`] does.
        fn parity_check_rows(&self) -> usize {
            self.redundancy()
        }

        /// Writes column `i` of `out` from check column `columns.mother_position(i)`.
        ///
        /// The row basis and order match [`Self::parity_check_matrix`], even
        /// when the selected columns have lower rank. Implementations must
        /// support arbitrary subsets and permutations, including an empty
        /// selection, without materializing the full matrix as an intermediate.
        ///
        /// # Errors
        ///
        /// Returns [`CodeError::CoordinateCountMismatch`] for a map whose mother
        /// length differs from [`BlockCode::n`], [`CodeError::ShapeMismatch`] for
        /// an output other than `parity_check_rows() × columns.derived_len()`,
        /// and [`CodeError::CoordinateOutOfRange`] for fresh coordinates.
        /// Valid selections propagate the code's matrix-access errors.
        ///
        /// # Panics
        ///
        /// Panics as [`Self::parity_check_rows`] does.
        fn parity_check_columns_into(
            &self,
            columns: &CoordinateMap,
            out: &mut Self::ParityCheckMatrix,
        ) -> Result<(), CodeError>;

        /// Writes the parity-check matrix into `out`.
        ///
        /// # Errors
        ///
        /// Returns a [`CodeError`] when the matrix is unavailable or `out`
        /// has the wrong shape.
        fn parity_check_matrix_into(
            &self,
            out: &mut Self::ParityCheckMatrix,
        ) -> Result<(), CodeError> {
            self.parity_check_columns_into(&CoordinateMap::identity(self.n()), out)
        }

        /// Materializes the parity-check matrix.
        ///
        /// The default allocates a fresh matrix on every call.
        ///
        /// # Errors
        ///
        /// Propagates the [`CodeError`] returned by
        /// [`Self::parity_check_matrix_into`].
        ///
        /// # Panics
        ///
        /// Panics as [`Self::parity_check_rows`] does.
        fn parity_check_matrix(&self) -> Result<Self::ParityCheckMatrix, CodeError> {
            let mut out = Self::ParityCheckMatrix::zeroed(
                self.parity_check_rows(),
                self.n(),
                &self.symbol_zero(),
            );
            self.parity_check_matrix_into(&mut out)?;
            Ok(out)
        }
    }

    pub(crate) fn validate_check_columns<C: ParityCheckMatrixAccess + ?Sized>(
        code: &C,
        columns: &CoordinateMap,
        out: &C::ParityCheckMatrix,
    ) -> Result<(), CodeError> {
        if columns.mother_len() != code.n() {
            return Err(CodeError::CoordinateCountMismatch {
                expected: code.n(),
                actual: columns.mother_len(),
            });
        }
        validate_matrix_shape(out, code.parity_check_rows(), columns.derived_len())?;
        for i in 0..columns.derived_len() {
            columns.mother_position(i)?;
        }
        Ok(())
    }

    /// Projects a stored matrix after [`validate_check_columns`].
    pub(crate) fn copy_check_columns<F: FieldIdentity, M: SymbolMatrix<F>>(
        source: &M,
        columns: &CoordinateMap,
        out: &mut M,
    ) -> Result<(), CodeError> {
        for col in 0..columns.derived_len() {
            let from = columns.mother_position(col)?;
            for row in 0..out.rows() {
                let value = source
                    .get(row, from)
                    .expect("stored check has the declared shape");
                out.set(row, col, value)?;
            }
        }
        Ok(())
    }

    /// Identifies a code whose canonical symbol representation is packed binary.
    pub trait BinaryBlockCode: BlockCode<Symbol = Fp<2>, Symbols = BitVec> {}

    impl<T> BinaryBlockCode for T where T: BlockCode<Symbol = Fp<2>, Symbols = BitVec> {}

    /// Identifies a binary code with a packed canonical generator matrix.
    pub trait BinaryGeneratorMatrixAccess:
        BinaryBlockCode + GeneratorMatrixAccess<GeneratorMatrix = BitMatrix>
    {
    }

    impl<T> BinaryGeneratorMatrixAccess for T where
        T: BinaryBlockCode + GeneratorMatrixAccess<GeneratorMatrix = BitMatrix>
    {
    }

    /// Identifies a binary code with a packed canonical parity-check matrix.
    pub trait BinaryParityCheckMatrixAccess:
        BinaryBlockCode + ParityCheckMatrixAccess<ParityCheckMatrix = BitMatrix>
    {
    }

    impl<T> BinaryParityCheckMatrixAccess for T where
        T: BinaryBlockCode + ParityCheckMatrixAccess<ParityCheckMatrix = BitMatrix>
    {
    }

    /// Shared behavioral checks for canonical representations and code capabilities.
    ///
    /// Each function is one law of the traits in this module; crate unit
    /// tests and `tests/bch_conformance.rs` apply the same functions to every
    /// implementor.
    #[cfg(any(test, feature = "test-support"))]
    pub mod conformance {
        use super::*;
        use crate::error::RepresentationId;

        /// Asserts that the owning batch encode of each message alone equals
        /// the caller-buffer encode of it and the first output of a 16-message
        /// owning batch led by it. [`batch_encoder_contract`] runs it.
        ///
        /// # Panics
        ///
        /// Panics when `messages` is empty, an encode fails, or two paths differ.
        pub fn single_frame_batch_contract<C>(code: &C, messages: &[C::Symbols])
        where
            C: BatchEncoder,
            C::EncodeError: std::fmt::Debug,
        {
            const WIDE: usize = 16;
            assert!(!messages.is_empty());
            let mut workspace = code.encode_workspace().unwrap();
            for (index, message) in messages.iter().enumerate() {
                let single = code.encode_batch(std::slice::from_ref(message)).unwrap();
                let mut expected = vec![C::Symbols::zeroed(code.n(), &code.symbol_zero())];
                code.encode_batch_into(
                    std::slice::from_ref(message),
                    &mut workspace,
                    &mut expected,
                )
                .unwrap();
                assert_eq!(
                    single, expected,
                    "message {index}: owning versus caller buffer"
                );
                let wide: Vec<C::Symbols> = std::iter::once(message)
                    .chain(messages.iter().cycle().skip(index + 1))
                    .take(WIDE)
                    .cloned()
                    .collect();
                let wide = code.encode_batch(&wide).unwrap();
                assert_eq!(
                    wide[0], single[0],
                    "message {index}: single versus wide batch"
                );
            }
        }

        /// Checks owning, reused, parallel and single-message workspace results
        /// against `oracle` at batch lengths 0, 1, 63, 64 and 65, including
        /// changed inputs and atomic shape, field and workspace rejection.
        /// `message` supplies a distinct valid input per index.
        /// `incompatible_workspace` must be rejected even on empty calls.
        /// Runtime-field carriers supply `foreign_zero` from a different field
        /// presentation; statically typed fields pass `None`.
        ///
        /// # Panics
        ///
        /// Panics when encoding fails or departs from the batch contract.
        ///
        /// # Complexity
        ///
        /// A bounded number of batches per length and worker count, plus scalar
        /// oracle calls and output construction.
        pub fn batch_encoder_contract<C>(
            code: &C,
            message: impl Fn(usize) -> C::Symbols,
            oracle: impl Fn(&C::Symbols) -> C::Symbols,
            mut incompatible_workspace: C::EncodeWorkspace,
            foreign_zero: Option<C::Symbol>,
        ) where
            C: BatchEncoder + Sync,
            C::Symbol: Send + Sync,
            C::Symbols: Send + Sync,
            C::EncodeWorkspace: Send,
            C::EncodeError: Send,
        {
            use std::num::NonZeroUsize;
            assert!(C::Symbol::has_field_id_hint() || foreign_zero.is_some());
            let mut workspace = code.encode_workspace().unwrap();
            let mut pools: Vec<_> = [1, 3, 66]
                .into_iter()
                .map(|workers| {
                    code.encode_workspaces(NonZeroUsize::new(workers).unwrap())
                        .unwrap()
                })
                .collect();
            assert!(code
                .encode_batch_into(&[], &mut incompatible_workspace, &mut [])
                .is_err());
            let valid = vec![message(0), message(1)];
            single_frame_batch_contract(code, &valid);
            let mut outputs: Vec<_> = valid.iter().map(&oracle).collect();
            let unchanged = outputs.clone();
            assert!(code
                .encode_batch_into(&valid, &mut incompatible_workspace, &mut outputs)
                .is_err());
            assert_eq!(outputs, unchanged);
            assert!(code
                .encode_with(&valid[0], &mut incompatible_workspace, &mut outputs[0])
                .is_err());
            assert_eq!(outputs, unchanged);
            let mut invalid_workers = code
                .encode_workspaces(NonZeroUsize::new(2).unwrap())
                .unwrap();
            invalid_workers.push(incompatible_workspace);
            assert!(code
                .encode_batch_parallel_into(&[], &mut invalid_workers, &mut [])
                .is_err());
            // The incompatible workspace is an excess worker for this batch.
            assert!(code
                .encode_batch_parallel_into(&valid, &mut invalid_workers, &mut outputs)
                .is_err());
            assert_eq!(outputs, unchanged);
            if let Some(foreign_zero) = foreign_zero {
                assert_ne!(foreign_zero.field_id(), code.symbol_zero().field_id());
                let mut foreign_messages = valid.clone();
                foreign_messages[1] = C::Symbols::zeroed(code.k(), &foreign_zero);
                for parallel in [false, true] {
                    let result = if parallel {
                        code.encode_batch_parallel_into(
                            &foreign_messages,
                            &mut pools[1],
                            &mut outputs,
                        )
                    } else {
                        code.encode_batch_into(&foreign_messages, &mut workspace, &mut outputs)
                    };
                    assert!(result.is_err());
                    assert_eq!(outputs, unchanged);
                }
                outputs[1] = C::Symbols::zeroed(code.n(), &foreign_zero);
                let unchanged = outputs.clone();
                for parallel in [false, true] {
                    let result = if parallel {
                        code.encode_batch_parallel_into(&valid, &mut pools[1], &mut outputs)
                    } else {
                        code.encode_batch_into(&valid, &mut workspace, &mut outputs)
                    };
                    assert!(result.is_err());
                    assert_eq!(outputs, unchanged);
                }
            }
            for len in [0, 1, 63, 64, 65] {
                let mut messages: Vec<_> = (0..len).map(&message).collect();
                for _ in 0..2 {
                    let expected: Vec<_> = messages.iter().map(&oracle).collect();
                    assert_eq!(code.encode_batch(&messages).unwrap(), expected);
                    let mut outputs = vec![C::Symbols::zeroed(code.n(), &code.symbol_zero()); len];
                    code.encode_batch_into(&messages, &mut workspace, &mut outputs)
                        .unwrap();
                    assert_eq!(outputs, expected);
                    assert_eq!(
                        code.encode_batch_parallel(&messages, NonZeroUsize::new(3).unwrap())
                            .unwrap(),
                        expected
                    );
                    for scratch in &mut pools {
                        code.encode_batch_parallel_into(&messages, scratch, &mut outputs)
                            .unwrap();
                        assert_eq!(outputs, expected);
                    }
                    for (message, expected) in messages.iter().zip(&expected) {
                        let mut codeword = C::Symbols::zeroed(code.n(), &code.symbol_zero());
                        code.encode_with(message, &mut workspace, &mut codeword)
                            .unwrap();
                        assert_eq!(&codeword, expected);
                    }
                    assert!(code
                        .encode_batch_parallel_into(&messages, &mut [], &mut outputs)
                        .is_err());
                    messages.reverse();
                }
            }
            let messages = vec![
                message(0),
                C::Symbols::zeroed(code.k() + 1, &code.symbol_zero()),
            ];
            let mut outputs = vec![oracle(&messages[0]); 2];
            let unchanged = outputs.clone();
            assert!(code
                .encode_batch_into(&messages, &mut workspace, &mut outputs)
                .is_err());
            assert_eq!(outputs, unchanged);
            let valid = vec![message(1), message(2)];
            assert!(code
                .encode_batch_into(&valid, &mut workspace, &mut outputs[..1])
                .is_err());
            assert_eq!(outputs, unchanged);
            outputs[1] = C::Symbols::zeroed(code.n() + 1, &code.symbol_zero());
            let unchanged = outputs.clone();
            assert!(code
                .encode_batch_into(&valid, &mut workspace, &mut outputs)
                .is_err());
            assert_eq!(outputs, unchanged);
            outputs[1] = C::Symbols::zeroed(code.n(), &code.symbol_zero());
            code.encode_batch_into(&valid, &mut workspace, &mut outputs)
                .unwrap();
            assert_eq!(outputs, valid.iter().map(oracle).collect::<Vec<_>>());
        }

        /// Asserts the [`SymbolSequence`] storage contract for `S` at the
        /// word-boundary lengths 0, 1, 63, 64, and 65.
        ///
        /// # Panics
        ///
        /// Panics when a length, an accessor, or an out-of-range rejection
        /// departs from the contract.
        pub fn symbol_sequence_contract<F, S>(zero: &F, one: &F)
        where
            F: FieldIdentity,
            S: SymbolSequence<F>,
        {
            for &len in &[0usize, 1, 63, 64, 65] {
                let mut sequence = S::zeroed(len, zero);
                assert_eq!(sequence.len(), len);
                assert_eq!(sequence.is_empty(), len == 0);
                for index in 0..len {
                    assert_eq!(sequence.get(index), Some(zero.clone()));
                }
                assert_eq!(sequence.get(len), None);
                assert_eq!(
                    sequence.set(len, one.clone()),
                    Err(CodeError::IndexOutOfBounds {
                        index: len,
                        length: len
                    })
                );
                if len != 0 {
                    let mut indices = vec![0, len / 2, len - 1];
                    indices.dedup();
                    for index in indices {
                        sequence.set(index, one.clone()).unwrap();
                        for position in 0..len {
                            assert_eq!(
                                sequence.get(position),
                                Some(if position == index {
                                    one.clone()
                                } else {
                                    zero.clone()
                                })
                            );
                        }
                        sequence.set(index, zero.clone()).unwrap();
                    }
                }
            }
        }

        /// Asserts the [`SymbolMatrix`] storage contract for `M` at shapes
        /// whose column counts cross the 64-bit word boundary.
        ///
        /// # Panics
        ///
        /// Panics when a shape, an accessor, or an out-of-range rejection
        /// departs from the contract.
        pub fn symbol_matrix_contract<F, M>(zero: &F, one: &F)
        where
            F: FieldIdentity,
            M: SymbolMatrix<F>,
        {
            for &(rows, cols) in &[(0usize, 0usize), (1, 1), (2, 63), (3, 64), (4, 65)] {
                let mut matrix = M::zeroed(rows, cols, zero);
                assert_eq!(matrix.rows(), rows);
                assert_eq!(matrix.cols(), cols);
                for row in 0..rows {
                    for col in 0..cols {
                        assert_eq!(matrix.get(row, col), Some(zero.clone()));
                    }
                }
                assert_eq!(matrix.get(rows, 0), None);
                assert_eq!(matrix.get(0, cols), None);
                assert_eq!(
                    matrix.set(rows, 0, one.clone()),
                    Err(CodeError::IndexOutOfBounds {
                        index: rows,
                        length: rows
                    })
                );
                assert_eq!(
                    matrix.set(0, cols, one.clone()),
                    Err(CodeError::IndexOutOfBounds {
                        index: cols,
                        length: cols
                    })
                );
                let original = matrix.clone();
                assert!(matrix.copy_row_range(rows, 0, &original, 0, 0, 0).is_err());
                if rows != 0 {
                    assert!(matrix.copy_row_range(0, 0, &original, rows, 0, 0).is_err());
                    assert!(matrix.copy_row_range(0, cols, &original, 0, 0, 1).is_err());
                    assert!(matrix.copy_row_range(0, 0, &original, 0, cols, 1).is_err());
                    assert_eq!(matrix, original);
                    let mut source = matrix.clone();
                    for i in (0..cols).step_by(3) {
                        source.set(rows - 1, i, one.clone()).unwrap();
                    }
                    for offset in [0, 1, 63, 64, 65].into_iter().filter(|&i| i <= cols) {
                        for start in [0, 1, 63, 64, 65].into_iter().filter(|&i| i <= cols) {
                            let len = cols - offset.max(start);
                            let mut copied = source.clone();
                            copied
                                .copy_row_range(0, offset, &source, rows - 1, start, len)
                                .unwrap();
                            for i in 0..cols {
                                let expected = if (offset..offset + len).contains(&i) {
                                    source.get(rows - 1, start + i - offset)
                                } else {
                                    source.get(0, i)
                                };
                                assert_eq!(copied.get(0, i), expected);
                            }
                        }
                    }
                }
                if rows != 0 && cols != 0 {
                    let row_targets = [0, rows / 2, rows - 1];
                    let col_targets = [0, cols / 2, cols - 1];
                    for &row in &row_targets {
                        for &col in &col_targets {
                            matrix.set(row, col, one.clone()).unwrap();
                            for current_row in 0..rows {
                                for current_col in 0..cols {
                                    assert_eq!(
                                        matrix.get(current_row, current_col),
                                        Some(if (current_row, current_col) == (row, col) {
                                            one.clone()
                                        } else {
                                            zero.clone()
                                        })
                                    );
                                }
                            }
                            matrix.set(row, col, zero.clone()).unwrap();
                        }
                    }
                }
            }
        }

        /// Asserts that `code` reports consistent dimensions, that
        /// [`BlockEncoder::encode`] and [`BlockEncoder::encode_into`] write
        /// the same codeword, and that both reject a wrong-length buffer.
        ///
        /// # Panics
        ///
        /// Panics when either path departs from the encoder contract.
        pub fn block_encoder_contract<C>(code: &C, message: &C::Symbols)
        where
            C: BlockEncoder,
        {
            assert!(code.k() <= code.n());
            assert_eq!(code.redundancy(), code.n() - code.k());
            let expected = code.encode(message).unwrap();
            let mut actual = C::Symbols::zeroed(code.n(), &code.symbol_zero());
            code.encode_into(message, &mut actual).unwrap();
            assert_eq!(actual, expected);

            let wrong_message = C::Symbols::zeroed(code.k() + 1, &code.symbol_zero());
            assert!(code.encode(&wrong_message).is_err());
            assert!(code.encode_into(&wrong_message, &mut actual).is_err());
            assert_eq!(actual, expected);

            let mut wrong_output = C::Symbols::zeroed(code.n() + 1, &code.symbol_zero());
            let original = wrong_output.clone();
            assert!(code.encode_into(message, &mut wrong_output).is_err());
            assert_eq!(wrong_output, original);
        }

        /// Asserts that the allocating and caller-buffer generator accessors
        /// agree and that the result has the declared $k \times n$ shape.
        ///
        /// # Panics
        ///
        /// Panics when the two accessors disagree or the shape is wrong.
        pub fn generator_matrix_contract<C>(code: &C)
        where
            C: GeneratorMatrixAccess,
        {
            let expected = code.generator_matrix().unwrap();
            assert_eq!(expected.rows(), code.k());
            assert_eq!(expected.cols(), code.n());
            let mut actual = C::GeneratorMatrix::zeroed(code.k(), code.n(), &code.symbol_zero());
            code.generator_matrix_into(&mut actual).unwrap();
            assert_eq!(actual, expected);
        }

        /// Asserts that generator row $i$ is the codeword of message basis
        /// vector $i$, which is the matrix contract's defining statement.
        ///
        /// # Panics
        ///
        /// Panics when a row differs from the encoding of its basis vector.
        pub fn generator_rows_encode_basis<C>(code: &C, one: &C::Symbol)
        where
            C: BlockEncoder + GeneratorMatrixAccess,
        {
            let generator = code.generator_matrix().unwrap();
            for row in 0..code.k() {
                let mut basis = C::Symbols::zeroed(code.k(), &code.symbol_zero());
                basis.set(row, one.clone()).unwrap();
                let encoded = code.encode(&basis).unwrap();
                for col in 0..code.n() {
                    assert_eq!(encoded.get(col), generator.get(row, col));
                }
            }
        }

        /// Checks whole and selected parity-check writes, row order,
        /// invalid selections and unavailable checks.
        ///
        /// # Panics
        ///
        /// Panics on any violation of the parity-check access contract.
        pub fn parity_check_matrix_contract<C>(code: &C)
        where
            C: ParityCheckMatrixAccess,
        {
            let allocated = code.parity_check_matrix();
            let mut caller = C::ParityCheckMatrix::zeroed(
                code.parity_check_rows(),
                code.n(),
                &code.symbol_zero(),
            );
            let written = code.parity_check_matrix_into(&mut caller);
            let rows = code.parity_check_rows();
            let zero = code.symbol_zero();
            let positions = (0..code.n()).rev().step_by(2).take(4).collect::<Vec<_>>();
            let columns = CoordinateMap::from_permutation(code.n(), &positions).unwrap();
            let mut selected = C::ParityCheckMatrix::zeroed(rows, positions.len(), &zero);
            for row in 0..rows {
                for col in 0..positions.len() {
                    selected.set(row, col, zero.one_like()).unwrap();
                }
            }
            let projected = code.parity_check_columns_into(&columns, &mut selected);
            match (allocated, written, projected) {
                (
                    Err(CodeError::CapabilityUnavailable { capability: left }),
                    Err(CodeError::CapabilityUnavailable { capability: right }),
                    Err(CodeError::CapabilityUnavailable { capability: subset }),
                ) => {
                    assert_eq!(left, right);
                    assert_eq!(left, subset);
                }
                (Ok(expected), Ok(()), Ok(())) => {
                    assert_eq!(expected.rows(), rows);
                    assert_eq!(expected.cols(), code.n());
                    assert_eq!(caller, expected);
                    for row in 0..rows {
                        for (col, &source) in positions.iter().enumerate() {
                            assert_eq!(selected.get(row, col), expected.get(row, source));
                        }
                    }
                    code.parity_check_columns_into(
                        &CoordinateMap::range(code.n(), 0, 0).unwrap(),
                        &mut C::ParityCheckMatrix::zeroed(rows, 0, &zero),
                    )
                    .unwrap();
                    for (height, width) in
                        [(rows + 1, positions.len()), (rows, positions.len() + 1)]
                    {
                        let mut wrong = C::ParityCheckMatrix::zeroed(height, width, &zero);
                        assert!(matches!(
                            code.parity_check_columns_into(&columns, &mut wrong),
                            Err(CodeError::ShapeMismatch { .. })
                        ));
                    }
                    let mut single = C::ParityCheckMatrix::zeroed(rows, 1, &zero);
                    let wrong = CoordinateMap::range(code.n() + 1, 0, 1).unwrap();
                    assert!(matches!(
                        code.parity_check_columns_into(&wrong, &mut single),
                        Err(CodeError::CoordinateCountMismatch { .. })
                    ));
                    let fresh = CoordinateMap::from_optional_positions(code.n(), [None]).unwrap();
                    assert!(matches!(
                        code.parity_check_columns_into(&fresh, &mut single),
                        Err(CodeError::CoordinateOutOfRange { .. })
                    ));
                }
                _ => panic!("parity-check access disagrees"),
            }
        }

        /// Asserts `G · Hᵀ = 0` for a code exposing both matrices.
        ///
        /// A code without a parity-check capability satisfies the law
        /// vacuously and the check returns.
        ///
        /// # Panics
        ///
        /// Panics when a product is nonzero or the generator does not
        /// materialize.
        pub fn generator_parity_orthogonality<C>(code: &C)
        where
            C: GeneratorMatrixAccess + ParityCheckMatrixAccess,
        {
            let Ok(parity) = code.parity_check_matrix() else {
                return;
            };
            let generator = code.generator_matrix().unwrap();
            for row in 0..generator.rows() {
                for check in 0..parity.rows() {
                    let mut sum = code.symbol_zero();
                    for col in 0..code.n() {
                        let left = generator.get(row, col).expect("generator cell");
                        let right = parity.get(check, col).expect("parity cell");
                        sum += left * right;
                    }
                    assert!(
                        sum.is_zero(),
                        "G · Hᵀ must vanish at row {row}, check {check}"
                    );
                }
            }
        }

        /// Returns the process-local identity of `C`'s symbol representation.
        pub fn symbol_representation_of<C: BlockCode>() -> RepresentationId {
            RepresentationId::of::<C::Symbols>()
        }

        #[derive(Clone, Debug)]
        /// The length-`repetitions` repetition code over `F`, a minimal
        /// implementor of the canonical traits for conformance coverage over
        /// a non-BCH code.
        pub struct RepetitionCode<F: FieldIdentity> {
            repetitions: usize,
            zero: F,
        }

        impl<F: FieldIdentity> RepetitionCode<F> {
            /// Creates the repetition code of length `repetitions`.
            ///
            /// # Panics
            ///
            /// Panics unless `repetitions` is positive.
            pub fn new(repetitions: usize, zero: F) -> Self {
                assert!(repetitions > 0);
                Self { repetitions, zero }
            }
        }

        impl<F: FieldIdentity> BlockCode for RepetitionCode<F> {
            type Symbol = F;
            type Symbols = FieldVec<F>;

            fn symbol_zero(&self) -> Self::Symbol {
                self.zero.clone()
            }

            fn k(&self) -> usize {
                1
            }

            fn n(&self) -> usize {
                self.repetitions
            }
        }

        impl<F: FieldIdentity> BlockEncoder for RepetitionCode<F> {
            fn encode_into(
                &self,
                message: &Self::Symbols,
                codeword: &mut Self::Symbols,
            ) -> Result<(), CodeError> {
                if message.len() != self.k() {
                    return Err(CodeError::BufferLengthMismatch {
                        expected: self.k(),
                        actual: message.len(),
                    });
                }
                if codeword.len() != self.n() {
                    return Err(CodeError::BufferLengthMismatch {
                        expected: self.n(),
                        actual: codeword.len(),
                    });
                }
                let value = <FieldVec<F> as SymbolSequence<F>>::get(message, 0)
                    .expect("validated message length");
                for index in 0..self.n() {
                    <FieldVec<F> as SymbolSequence<F>>::set(codeword, index, value.clone())?;
                }
                Ok(())
            }
        }

        impl<F: FieldIdentity> GeneratorMatrixAccess for RepetitionCode<F> {
            type GeneratorMatrix = FieldMatrix<F>;

            fn generator_matrix_into(
                &self,
                out: &mut Self::GeneratorMatrix,
            ) -> Result<(), CodeError> {
                if out.rows() != self.k() || out.cols() != self.n() {
                    return Err(CodeError::ShapeMismatch {
                        expected_rows: self.k(),
                        expected_cols: self.n(),
                        actual_rows: out.rows(),
                        actual_cols: out.cols(),
                    });
                }
                let one = self.zero.one_like();
                for col in 0..self.n() {
                    <FieldMatrix<F> as SymbolMatrix<F>>::set(out, 0, col, one.clone())?;
                }
                Ok(())
            }

            fn is_systematic(&self) -> Result<bool, CodeError> {
                Ok(self.n() == 1)
            }
        }

        impl<F: FieldIdentity> ParityCheckMatrixAccess for RepetitionCode<F> {
            type ParityCheckMatrix = FieldMatrix<F>;

            fn parity_check_columns_into(
                &self,
                columns: &CoordinateMap,
                out: &mut Self::ParityCheckMatrix,
            ) -> Result<(), CodeError> {
                validate_check_columns(self, columns, out)?;
                let one = self.zero.one_like();
                for col in 0..out.cols() {
                    let source = columns.mother_position(col)?;
                    for row in 0..out.rows() {
                        let value = if source == 0 {
                            one.clone()
                        } else if source == row + 1 {
                            -one.clone()
                        } else {
                            self.zero.clone()
                        };
                        out.set(row, col, value);
                    }
                }
                Ok(())
            }
        }
    }
}

/// The object-safe metadata vtable shared by the four erased capabilities.
trait ErasedCodeVtable: Send + Sync {
    fn field_id(&self) -> &FieldId;
    fn symbol_representation(&self) -> RepresentationId;
    fn k(&self) -> usize;
    fn n(&self) -> usize;
    fn code_type_id(&self) -> TypeId;
    fn code_as_any(&self) -> &dyn Any;
}

/// A static code kept behind one or more capability-specific erased vtables.
struct ErasedStaticCode<C> {
    code: C,
    field_id: FieldId,
}

impl<C> ErasedCodeVtable for ErasedStaticCode<C>
where
    C: block::BlockCode + Send + Sync + 'static,
{
    fn field_id(&self) -> &FieldId {
        &self.field_id
    }

    fn symbol_representation(&self) -> RepresentationId {
        RepresentationId::of::<C::Symbols>()
    }

    fn k(&self) -> usize {
        block::BlockCode::k(&self.code)
    }

    fn n(&self) -> usize {
        block::BlockCode::n(&self.code)
    }

    fn code_type_id(&self) -> TypeId {
        TypeId::of::<C>()
    }

    fn code_as_any(&self) -> &dyn Any {
        &self.code
    }
}

/// A type-erased sequence of symbols.
///
/// The field and representation identities are retained beside the payload.
/// [`ErasedSymbols::downcast_ref`] and [`ErasedSymbols::downcast`] recover the
/// value with the static code that owns it; they check the field before the
/// representation and never coerce a value between fields or representations.
#[derive(Clone)]
pub struct ErasedSymbols {
    field_id: FieldId,
    representation: RepresentationId,
    len: usize,
    value: Arc<dyn Any + Send + Sync>,
}

impl fmt::Debug for ErasedSymbols {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ErasedSymbols")
            .field("field_id", &self.field_id)
            .field("representation", &self.representation)
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

impl ErasedSymbols {
    /// Erases a symbol sequence owned by `code`.
    ///
    /// The static code supplies the field identity, which an empty sequence
    /// cannot.
    pub fn new<C>(code: &C, value: C::Symbols) -> Self
    where
        C: block::BlockCode + ?Sized,
        C::Symbol: Send + Sync + 'static,
        C::Symbols: Send + Sync + 'static,
    {
        Self {
            field_id: code.symbol_field_id(),
            representation: RepresentationId::of::<C::Symbols>(),
            len: block::SymbolSequence::len(&value),
            value: Arc::new(value),
        }
    }

    /// Alias for [`ErasedSymbols::new`] that makes the static ownership
    /// boundary explicit at a call site.
    pub fn from_code<C>(code: &C, value: C::Symbols) -> Self
    where
        C: block::BlockCode + ?Sized,
        C::Symbol: Send + Sync + 'static,
        C::Symbols: Send + Sync + 'static,
    {
        Self::new(code, value)
    }

    /// Returns the mathematical field identity carried by this value.
    pub fn field_id(&self) -> &FieldId {
        &self.field_id
    }

    /// Returns the process-local identity of the symbol representation.
    pub fn representation(&self) -> RepresentationId {
        self.representation
    }

    /// Recovers the sequence after checking it against its static code.
    ///
    /// # Errors
    ///
    /// Returns [`CodeError::FieldMismatch`] or
    /// [`CodeError::RepresentationMismatch`] when `code` does not own this
    /// erased value.
    pub fn downcast_ref<C>(&self, code: &C) -> Result<&C::Symbols, CodeError>
    where
        C: block::BlockCode + ?Sized,
        C::Symbol: Send + Sync + 'static,
        C::Symbols: Send + Sync + 'static,
    {
        let expected_field = code.symbol_field_id();
        let expected_representation = RepresentationId::of::<C::Symbols>();
        validate_erased_value(
            &expected_field,
            expected_representation,
            &self.field_id,
            self.representation,
        )?;

        if self.value.as_ref().type_id() != TypeId::of::<C::Symbols>() {
            return Err(CodeError::RepresentationMismatch {
                expected: expected_representation,
                found: self.representation,
            });
        }
        match self.value.downcast_ref::<C::Symbols>() {
            Some(value) => Ok(value),
            None => Err(CodeError::RepresentationMismatch {
                expected: expected_representation,
                found: self.representation,
            }),
        }
    }

    /// Recovers an owned reference-counted sequence after checked validation.
    ///
    /// The returned [`Arc`] shares the erased payload. This method consumes
    /// the handle, but cloned handles remain independent owners of the same
    /// payload.
    ///
    /// # Errors
    ///
    /// Returns [`CodeError::FieldMismatch`] or
    /// [`CodeError::RepresentationMismatch`] when `code` does not own this
    /// erased value.
    pub fn downcast<C>(self, code: &C) -> Result<Arc<C::Symbols>, CodeError>
    where
        C: block::BlockCode + ?Sized,
        C::Symbol: Send + Sync + 'static,
        C::Symbols: Send + Sync + 'static,
    {
        let expected_field = code.symbol_field_id();
        let expected_representation = RepresentationId::of::<C::Symbols>();
        validate_erased_value(
            &expected_field,
            expected_representation,
            &self.field_id,
            self.representation,
        )?;

        if self.value.as_ref().type_id() != TypeId::of::<C::Symbols>() {
            return Err(CodeError::RepresentationMismatch {
                expected: expected_representation,
                found: self.representation,
            });
        }
        match self.value.downcast::<C::Symbols>() {
            Ok(value) => Ok(value),
            Err(_) => Err(CodeError::RepresentationMismatch {
                expected: expected_representation,
                found: self.representation,
            }),
        }
    }
}

/// A type-erased matrix value.
///
/// Holds a matrix already materialized by a static code. Its downcasts
/// validate the field and the process-local representation identity.
#[derive(Clone)]
pub struct ErasedMatrix {
    field_id: FieldId,
    representation: RepresentationId,
    rows: usize,
    cols: usize,
    value: Arc<dyn Any + Send + Sync>,
}

impl fmt::Debug for ErasedMatrix {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ErasedMatrix")
            .field("field_id", &self.field_id)
            .field("representation", &self.representation)
            .field("rows", &self.rows)
            .field("cols", &self.cols)
            .finish_non_exhaustive()
    }
}

impl ErasedMatrix {
    /// Erases a matrix whose symbols belong to `code`.
    pub fn new<C, M>(code: &C, value: M) -> Self
    where
        C: block::BlockCode + ?Sized,
        C::Symbol: Send + Sync + 'static,
        M: block::SymbolMatrix<C::Symbol> + Send + Sync + 'static,
    {
        Self {
            field_id: code.symbol_field_id(),
            representation: RepresentationId::of::<M>(),
            rows: value.rows(),
            cols: value.cols(),
            value: Arc::new(value),
        }
    }

    /// Alias for [`ErasedMatrix::new`] that makes the static ownership
    /// boundary explicit at a call site.
    pub fn from_code<C, M>(code: &C, value: M) -> Self
    where
        C: block::BlockCode + ?Sized,
        C::Symbol: Send + Sync + 'static,
        M: block::SymbolMatrix<C::Symbol> + Send + Sync + 'static,
    {
        Self::new(code, value)
    }

    /// Returns the mathematical field identity carried by this matrix.
    pub fn field_id(&self) -> &FieldId {
        &self.field_id
    }

    /// Returns the process-local identity of the matrix representation.
    pub fn representation(&self) -> RepresentationId {
        self.representation
    }

    /// Recovers a matrix after checking it against a static code and type.
    ///
    /// # Errors
    ///
    /// Returns [`CodeError::FieldMismatch`] or
    /// [`CodeError::RepresentationMismatch`] when the supplied field or
    /// matrix representation differs.
    pub fn downcast_ref<C, M>(&self, code: &C) -> Result<&M, CodeError>
    where
        C: block::BlockCode + ?Sized,
        C::Symbol: Send + Sync + 'static,
        M: block::SymbolMatrix<C::Symbol> + Send + Sync + 'static,
    {
        let expected_field = code.symbol_field_id();
        let expected_representation = RepresentationId::of::<M>();
        validate_erased_value(
            &expected_field,
            expected_representation,
            &self.field_id,
            self.representation,
        )?;

        if self.value.as_ref().type_id() != TypeId::of::<M>() {
            return Err(CodeError::RepresentationMismatch {
                expected: expected_representation,
                found: self.representation,
            });
        }
        match self.value.downcast_ref::<M>() {
            Some(value) => Ok(value),
            None => Err(CodeError::RepresentationMismatch {
                expected: expected_representation,
                found: self.representation,
            }),
        }
    }

    /// Recovers an owned reference-counted matrix after checked validation.
    ///
    /// # Errors
    ///
    /// Returns [`CodeError::FieldMismatch`] or
    /// [`CodeError::RepresentationMismatch`] when the supplied field or
    /// matrix representation differs.
    pub fn downcast<C, M>(self, code: &C) -> Result<Arc<M>, CodeError>
    where
        C: block::BlockCode + ?Sized,
        C::Symbol: Send + Sync + 'static,
        M: block::SymbolMatrix<C::Symbol> + Send + Sync + 'static,
    {
        let expected_field = code.symbol_field_id();
        let expected_representation = RepresentationId::of::<M>();
        validate_erased_value(
            &expected_field,
            expected_representation,
            &self.field_id,
            self.representation,
        )?;

        if self.value.as_ref().type_id() != TypeId::of::<M>() {
            return Err(CodeError::RepresentationMismatch {
                expected: expected_representation,
                found: self.representation,
            });
        }
        match self.value.downcast::<M>() {
            Ok(value) => Ok(value),
            Err(_) => Err(CodeError::RepresentationMismatch {
                expected: expected_representation,
                found: self.representation,
            }),
        }
    }
}

/// Validates the two runtime identities before an `Any` downcast.
fn validate_erased_value(
    expected_field: &FieldId,
    expected_representation: RepresentationId,
    found_field: &FieldId,
    found_representation: RepresentationId,
) -> Result<(), CodeError> {
    if expected_field != found_field {
        return Err(CodeError::FieldMismatch {
            expected: expected_field.clone(),
            found: found_field.clone(),
        });
    }
    if expected_representation != found_representation {
        return Err(CodeError::RepresentationMismatch {
            expected: expected_representation,
            found: found_representation,
        });
    }
    Ok(())
}

/// A type-erased view of a static [`block::BlockCode`].
///
/// Carries metadata only; [`ErasedBlockEncoder`] adds the encoding
/// capability.
#[derive(Clone)]
pub struct ErasedBlockCode {
    inner: Arc<dyn ErasedCodeVtable>,
}

impl fmt::Debug for ErasedBlockCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ErasedBlockCode")
            .field("field_id", self.field_id())
            .field("representation", &self.symbol_representation())
            .field("k", &self.k())
            .field("n", &self.n())
            .finish_non_exhaustive()
    }
}

impl ErasedBlockCode {
    /// Wraps a fully constructed static block code.
    pub fn new<C>(code: C) -> Self
    where
        C: block::BlockCode + Send + Sync + 'static,
        C::Symbol: Send + Sync + 'static,
        C::Symbols: Send + Sync + 'static,
    {
        let field_id = code.symbol_field_id();
        Self {
            inner: Arc::new(ErasedStaticCode { code, field_id }),
        }
    }

    fn from_vtable(inner: Arc<dyn ErasedCodeVtable>) -> Self {
        Self { inner }
    }

    /// Returns the mathematical identity of the code-symbol field.
    pub fn field_id(&self) -> &FieldId {
        self.inner.field_id()
    }

    /// Returns the process-local identity of the symbol sequence type.
    pub fn symbol_representation(&self) -> RepresentationId {
        self.inner.symbol_representation()
    }

    /// Returns the message dimension `k`.
    pub fn k(&self) -> usize {
        self.inner.k()
    }

    /// Returns the codeword length `n`.
    pub fn n(&self) -> usize {
        self.inner.n()
    }

    /// Recovers the concrete static code, or `None` when `C` is not its type.
    pub fn downcast_ref<C: 'static>(&self) -> Option<&C> {
        if self.inner.code_type_id() != TypeId::of::<C>() {
            return None;
        }
        self.inner.code_as_any().downcast_ref::<C>()
    }
}

/// The object-safe encoding capability vtable.
trait ErasedEncoderVtable: ErasedCodeVtable {
    fn encode_erased(&self, message: &ErasedSymbols) -> Result<ErasedSymbols, CodeError>;
}

impl<C> ErasedEncoderVtable for ErasedStaticCode<C>
where
    C: block::BlockEncoder + Send + Sync + 'static,
    C::Symbol: Send + Sync + 'static,
    C::Symbols: Send + Sync + 'static,
{
    fn encode_erased(&self, message: &ErasedSymbols) -> Result<ErasedSymbols, CodeError> {
        let message = message.downcast_ref(&self.code)?;
        let codeword = block::BlockEncoder::encode(&self.code, message)?;
        Ok(ErasedSymbols::new(&self.code, codeword))
    }
}

/// A type-erased view of a static [`block::BlockEncoder`].
#[derive(Clone)]
pub struct ErasedBlockEncoder {
    code: ErasedBlockCode,
    inner: Arc<dyn ErasedEncoderVtable>,
}

impl fmt::Debug for ErasedBlockEncoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ErasedBlockEncoder")
            .field("code", &self.code)
            .finish_non_exhaustive()
    }
}

impl ErasedBlockEncoder {
    /// Wraps a fully constructed static encoder.
    pub fn new<C>(encoder: C) -> Self
    where
        C: block::BlockEncoder + Send + Sync + 'static,
        C::Symbol: Send + Sync + 'static,
        C::Symbols: Send + Sync + 'static,
    {
        let field_id = encoder.symbol_field_id();
        let inner = Arc::new(ErasedStaticCode {
            code: encoder,
            field_id,
        });
        let code = ErasedBlockCode::from_vtable(inner.clone());
        let inner: Arc<dyn ErasedEncoderVtable> = inner;
        Self { code, inner }
    }

    /// Returns the metadata view for this encoder.
    pub fn code(&self) -> &ErasedBlockCode {
        &self.code
    }

    /// Encodes a checked erased message.
    ///
    /// # Errors
    ///
    /// Returns field or representation mismatch errors before invoking the
    /// static encoder, and propagates its ordinary [`CodeError`] results.
    pub fn encode(&self, message: &ErasedSymbols) -> Result<ErasedSymbols, CodeError> {
        self.inner.encode_erased(message)
    }
}

/// The object-safe generator-matrix capability vtable.
trait ErasedGeneratorVtable: ErasedCodeVtable {
    fn matrix_representation(&self) -> RepresentationId;
    fn generator_matrix_erased(&self) -> Result<ErasedMatrix, CodeError>;
}

impl<C> ErasedGeneratorVtable for ErasedStaticCode<C>
where
    C: block::GeneratorMatrixAccess + Send + Sync + 'static,
    C::Symbol: Send + Sync + 'static,
    C::Symbols: Send + Sync + 'static,
    C::GeneratorMatrix: Send + Sync + 'static,
{
    fn matrix_representation(&self) -> RepresentationId {
        RepresentationId::of::<C::GeneratorMatrix>()
    }

    fn generator_matrix_erased(&self) -> Result<ErasedMatrix, CodeError> {
        let matrix = block::GeneratorMatrixAccess::generator_matrix(&self.code)?;
        Ok(ErasedMatrix::new(&self.code, matrix))
    }
}

/// A type-erased view of a static [`block::GeneratorMatrixAccess`].
#[derive(Clone)]
pub struct ErasedGeneratorMatrixAccess {
    code: ErasedBlockCode,
    inner: Arc<dyn ErasedGeneratorVtable>,
}

impl fmt::Debug for ErasedGeneratorMatrixAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ErasedGeneratorMatrixAccess")
            .field("code", &self.code)
            .finish_non_exhaustive()
    }
}

impl ErasedGeneratorMatrixAccess {
    /// Wraps a fully constructed static generator-matrix provider.
    pub fn new<C>(code: C) -> Self
    where
        C: block::GeneratorMatrixAccess + Send + Sync + 'static,
        C::Symbol: Send + Sync + 'static,
        C::Symbols: Send + Sync + 'static,
        C::GeneratorMatrix: Send + Sync + 'static,
    {
        let field_id = code.symbol_field_id();
        let inner = Arc::new(ErasedStaticCode { code, field_id });
        let metadata = ErasedBlockCode::from_vtable(inner.clone());
        let inner: Arc<dyn ErasedGeneratorVtable> = inner;
        Self {
            code: metadata,
            inner,
        }
    }

    /// Returns the metadata view for this generator provider.
    pub fn code(&self) -> &ErasedBlockCode {
        &self.code
    }

    /// Returns the process-local identity of the generator matrix type.
    pub fn matrix_representation(&self) -> RepresentationId {
        self.inner.matrix_representation()
    }

    /// Materializes and erases the canonical generator matrix.
    pub fn generator_matrix(&self) -> Result<ErasedMatrix, CodeError> {
        self.inner.generator_matrix_erased()
    }
}

/// The object-safe parity-check-matrix capability vtable.
trait ErasedParityVtable: ErasedCodeVtable {
    fn matrix_representation(&self) -> RepresentationId;
    fn parity_check_matrix_erased(&self) -> Result<ErasedMatrix, CodeError>;
}

impl<C> ErasedParityVtable for ErasedStaticCode<C>
where
    C: block::ParityCheckMatrixAccess + Send + Sync + 'static,
    C::Symbol: Send + Sync + 'static,
    C::Symbols: Send + Sync + 'static,
    C::ParityCheckMatrix: Send + Sync + 'static,
{
    fn matrix_representation(&self) -> RepresentationId {
        RepresentationId::of::<C::ParityCheckMatrix>()
    }

    fn parity_check_matrix_erased(&self) -> Result<ErasedMatrix, CodeError> {
        let matrix = block::ParityCheckMatrixAccess::parity_check_matrix(&self.code)?;
        Ok(ErasedMatrix::new(&self.code, matrix))
    }
}

/// A type-erased view of a static [`block::ParityCheckMatrixAccess`].
#[derive(Clone)]
pub struct ErasedParityCheckMatrixAccess {
    code: ErasedBlockCode,
    inner: Arc<dyn ErasedParityVtable>,
}

impl fmt::Debug for ErasedParityCheckMatrixAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ErasedParityCheckMatrixAccess")
            .field("code", &self.code)
            .finish_non_exhaustive()
    }
}

impl ErasedParityCheckMatrixAccess {
    /// Wraps a fully constructed static parity-check-matrix provider.
    pub fn new<C>(code: C) -> Self
    where
        C: block::ParityCheckMatrixAccess + Send + Sync + 'static,
        C::Symbol: Send + Sync + 'static,
        C::Symbols: Send + Sync + 'static,
        C::ParityCheckMatrix: Send + Sync + 'static,
    {
        let field_id = code.symbol_field_id();
        let inner = Arc::new(ErasedStaticCode { code, field_id });
        let metadata = ErasedBlockCode::from_vtable(inner.clone());
        let inner: Arc<dyn ErasedParityVtable> = inner;
        Self {
            code: metadata,
            inner,
        }
    }

    /// Returns the metadata view for this parity-check provider.
    pub fn code(&self) -> &ErasedBlockCode {
        &self.code
    }

    /// Returns the process-local identity of the parity-check matrix type.
    pub fn matrix_representation(&self) -> RepresentationId {
        self.inner.matrix_representation()
    }

    /// Materializes and erases the canonical parity-check matrix.
    pub fn parity_check_matrix(&self) -> Result<ErasedMatrix, CodeError> {
        self.inner.parity_check_matrix_erased()
    }
}

/// Result of a soft-decision decoding operation.
#[derive(Clone, PartialEq)]
pub struct DecoderResult {
    /// Estimated message or codeword bits, according to the decoder's output contract.
    pub decoded_bits: BitVec,

    /// Number of iterations performed (for iterative decoders)
    pub iterations: usize,

    /// Whether the decoder converged to a valid codeword
    pub converged: bool,

    /// Whether the syndrome check passed (for linear codes)
    pub syndrome_check_passed: bool,

    /// Number of parity-check queries performed during decoding, when the
    /// decoder counts them.
    pub queries: Option<usize>,
}

impl std::fmt::Debug for DecoderResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecoderResult")
            .field("decoded_bits_len", &self.decoded_bits.len())
            .field("iterations", &self.iterations)
            .field("converged", &self.converged)
            .field("syndrome_check_passed", &self.syndrome_check_passed)
            .field("queries", &self.queries)
            .finish()
    }
}

impl DecoderResult {
    /// Creates a decoder result with no query count.
    pub fn new(
        decoded_bits: BitVec,
        iterations: usize,
        converged: bool,
        syndrome_check_passed: bool,
    ) -> Self {
        Self {
            decoded_bits,
            iterations,
            converged,
            syndrome_check_passed,
            queries: None,
        }
    }

    /// Creates a result for a successful single-shot decode (non-iterative).
    pub fn success(decoded_bits: BitVec) -> Self {
        Self {
            decoded_bits,
            iterations: 1,
            converged: true,
            syndrome_check_passed: true,
            queries: None,
        }
    }

    /// Creates a result for a failed decode.
    pub fn failure(decoded_bits: BitVec, iterations: usize) -> Self {
        Self {
            decoded_bits,
            iterations,
            converged: false,
            syndrome_check_passed: false,
            queries: None,
        }
    }

    /// Returns the decode metadata without the decoded bits.
    pub fn outcome(&self) -> DecodeOutcome {
        DecodeOutcome {
            iterations: self.iterations,
            converged: self.converged,
            syndrome_check_passed: self.syndrome_check_passed,
            queries: self.queries,
        }
    }
}

/// Outcome of a decode that writes its decoded bits into caller-provided
/// storage.
///
/// The fields carry the meanings of the same-named fields of
/// [`DecoderResult`], which owns its decoded bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DecodeOutcome {
    /// Number of iterations performed.
    pub iterations: usize,
    /// Whether the decoder converged to a valid codeword.
    pub converged: bool,
    /// Whether the syndrome check passed.
    pub syndrome_check_passed: bool,
    /// Number of parity-check queries performed, when the decoder counts
    /// them.
    pub queries: Option<usize>,
}

/// Hard-decision decoder for block codes.
pub trait HardDecisionDecoder {
    /// Decodes a received codeword and returns the estimated message bits.
    ///
    /// # Panics
    ///
    /// Panics if the received vector has incorrect length
    fn decode(&self, received: &BitVec) -> BitVec;
}

/// Soft-decision decoder for block codes.
///
/// A positive LLR means the bit is more likely 0, a negative one more likely
/// 1; the magnitude is the confidence.
/// Both entry points apply the decoding algorithm with its documented
/// configuration and work limit. They return the same estimate, including
/// when decoding fails.
pub trait SoftDecoder {
    /// Returns the number of message bits (dimension).
    fn k(&self) -> usize;

    /// Returns the number of codeword bits (length).
    fn n(&self) -> usize;

    /// Decodes the LLRs of one codeword into a word of
    /// [`soft_decoded_len`](Self::soft_decoded_len) bits.
    ///
    /// # Panics
    ///
    /// Panics if `llrs.len() != n()`
    fn decode_soft(&self, llrs: &[Llr]) -> BitVec;

    /// Returns the number of bits [`decode_soft`](Self::decode_soft) and
    /// [`decode_soft_with_result`](Self::decode_soft_with_result) return: the
    /// `k()` message bits, unless the implementer returns another word.
    fn soft_decoded_len(&self) -> usize {
        self.k()
    }

    /// Returns the same bits as [`Self::decode_soft`], with metadata for the
    /// decode that produced them. Iterative decoders report the iterations
    /// performed. Search decoders document their work-count convention.
    /// `converged` reports whether decoding found a valid codeword, and
    /// `syndrome_check_passed` reports its parity-check outcome, before any
    /// message extraction. Convergence does not guarantee the transmitted word.
    ///
    /// The default uses [`DecoderResult::success`] for a successful single-shot
    /// decode with one iteration and a passed syndrome check. Implementers
    /// that can fail or count work differently must override it.
    ///
    /// # Panics
    ///
    /// Panics as [`Self::decode_soft`] does.
    fn decode_soft_with_result(&self, llrs: &[Llr]) -> DecoderResult {
        let decoded = self.decode_soft(llrs);
        DecoderResult::success(decoded)
    }

    /// Projects the word from [`decode_soft`](Self::decode_soft) into the
    /// encoder's `k()` message bits, in their original order. The default
    /// returns a message-output decoder's word directly. A decoder returning
    /// codewords supplies the projection for its code, including at rate one.
    fn soft_decoded_message(&self, decoded: BitVec) -> BitVec {
        decoded
    }
}

/// Iterative soft-decision decoder for LDPC and turbo codes.
pub trait IterativeSoftDecoder: SoftDecoder {
    /// Decodes the channel LLRs, iterating until convergence or
    /// `max_iterations`.
    fn decode_iterative(&mut self, llrs: &[Llr], max_iterations: usize) -> DecoderResult;

    /// Returns the number of bits
    /// [`decode_iterative`](Self::decode_iterative) returns: the `k()`
    /// message bits, unless the implementer returns another word.
    fn iterative_decoded_len(&self) -> usize {
        self.k()
    }

    /// Projects the word from [`decode_iterative`](Self::decode_iterative)
    /// into the encoder's `k()` message bits, in their original order. The
    /// default is the identity for message output. The iterative and immutable
    /// decoding methods can have different output domains.
    fn iterative_decoded_message(&self, decoded: BitVec) -> BitVec {
        decoded
    }

    /// Returns the number of iterations used in the last decode.
    fn last_iteration_count(&self) -> usize;

    /// Resets internal decoder state, so that none leaks between codewords.
    fn reset(&mut self);
}

/// Soft-decision block decoder that decodes several whole frames per call.
///
/// A frame is the [`frame_len`](Self::frame_len) LLRs of one block, under the
/// sign convention of [`SoftDecoder`]. Decoding takes the decoder mutably
/// because an implementer may own a workspace. Hard-decision decoding
/// ([`HardDecisionDecoder`]), streaming decoding ([`StreamingDecoder`]) and
/// batch encoding have their own entry points.
///
/// # Implementers
///
/// Every [`SoftDecoder`] is a batch decoder of granularity one that decodes
/// each frame with [`SoftDecoder::decode_soft_with_result`], into words of
/// [`SoftDecoder::soft_decoded_len`] bits, with the same decoding algorithm,
/// work limit and outcome as a single-frame call. [`IterativeBatchDecoder`]
/// uses a caller-selected iteration cap, into words of
/// [`IterativeSoftDecoder::iterative_decoded_len`] bits.
///
/// # Allocation
///
/// The trait requires no steady-state allocation of an implementer: decoded
/// words and outcomes are caller-provided and the workspace belongs to the
/// implementer. The [`SoftDecoder`] path and [`IterativeBatchDecoder`]
/// allocate only what the single-frame decode they call allocates.
///
/// # Trait objects
///
/// The trait is dyn compatible. A `Box<dyn BatchSoftDecoder>` decodes through
/// method calls on the box and satisfies a `D: BatchSoftDecoder + ?Sized`
/// bound as `&mut *boxed`.
pub trait BatchSoftDecoder {
    /// Returns the number of LLRs in one frame.
    fn frame_len(&self) -> usize;

    /// Returns the number of bits in each word
    /// [`decode_batch`](Self::decode_batch) writes; the implementer chooses
    /// whether that is a message or a codeword.
    fn decoded_len(&self) -> usize;

    /// Returns the number of frames the implementer decodes together. A batch
    /// of any length is valid; one whose length is a multiple of the
    /// granularity leaves no group incomplete.
    fn batch_granularity(&self) -> usize;

    /// Decodes `frames[i]` into `decoded[i]`, replacing its contents with
    /// [`decoded_len`](Self::decoded_len) bits, and writes its outcome to
    /// `outcomes[i]`.
    ///
    /// # Panics
    ///
    /// Panics if a frame's length differs from
    /// [`frame_len`](Self::frame_len), or if `decoded` or `outcomes` differs
    /// in length from `frames`.
    fn decode_batch(
        &mut self,
        frames: &[&[Llr]],
        decoded: &mut [BitVec],
        outcomes: &mut [DecodeOutcome],
    );

    /// Decodes with the configured concurrency of the caller. Standalone
    /// decoders use one worker in [`decode_batch`](Self::decode_batch);
    /// executors that launch parallel tasks supply their execution width.
    /// The default forwards to `decode_batch` because it has no worker-dependent route.
    ///
    /// # Panics
    ///
    /// Panics as [`decode_batch`](Self::decode_batch) does.
    fn decode_batch_with_workers(
        &mut self,
        frames: &[&[Llr]],
        decoded: &mut [BitVec],
        outcomes: &mut [DecodeOutcome],
        _workers: std::num::NonZeroUsize,
    ) {
        self.decode_batch(frames, decoded, outcomes);
    }
}

/// Decodes each frame with `decode_frame`, in input order.
fn decode_batch_per_frame(
    frame_len: usize,
    frames: &[&[Llr]],
    decoded: &mut [BitVec],
    outcomes: &mut [DecodeOutcome],
    mut decode_frame: impl FnMut(&[Llr]) -> DecoderResult,
) {
    assert_eq!(
        decoded.len(),
        frames.len(),
        "a batch needs one decoded word per frame"
    );
    assert_eq!(
        outcomes.len(),
        frames.len(),
        "a batch needs one outcome per frame"
    );
    for (index, &llrs) in frames.iter().enumerate() {
        assert_eq!(
            llrs.len(),
            frame_len,
            "frame {index} has {} LLRs, the decoder takes {frame_len}",
            llrs.len()
        );
        let result = decode_frame(llrs);
        outcomes[index] = result.outcome();
        decoded[index] = result.decoded_bits;
    }
}

impl<D: SoftDecoder + ?Sized> BatchSoftDecoder for D {
    fn frame_len(&self) -> usize {
        self.n()
    }

    fn decoded_len(&self) -> usize {
        self.soft_decoded_len()
    }

    fn batch_granularity(&self) -> usize {
        1
    }

    fn decode_batch(
        &mut self,
        frames: &[&[Llr]],
        decoded: &mut [BitVec],
        outcomes: &mut [DecodeOutcome],
    ) {
        decode_batch_per_frame(self.n(), frames, decoded, outcomes, |llrs| {
            self.decode_soft_with_result(llrs)
        });
    }
}

/// Batch decoder of granularity one over an [`IterativeSoftDecoder`]: each
/// frame is decoded by [`IterativeSoftDecoder::decode_iterative`] under one
/// iteration cap, into a word of
/// [`IterativeSoftDecoder::iterative_decoded_len`] bits.
#[derive(Debug, Clone)]
pub struct IterativeBatchDecoder<D> {
    decoder: D,
    max_iterations: usize,
}

impl<D: IterativeSoftDecoder> IterativeBatchDecoder<D> {
    /// Wraps `decoder` with the iteration cap of every frame; a cap of zero
    /// behaves as `decoder`'s [`decode_iterative`](IterativeSoftDecoder::decode_iterative) defines.
    pub fn new(decoder: D, max_iterations: usize) -> Self {
        Self {
            decoder,
            max_iterations,
        }
    }

    /// Returns the iteration cap of every frame.
    pub fn max_iterations(&self) -> usize {
        self.max_iterations
    }

    /// Returns the wrapped decoder.
    pub fn into_inner(self) -> D {
        self.decoder
    }
}

impl<D: IterativeSoftDecoder> BatchSoftDecoder for IterativeBatchDecoder<D> {
    fn frame_len(&self) -> usize {
        self.decoder.n()
    }

    fn decoded_len(&self) -> usize {
        self.decoder.iterative_decoded_len()
    }

    fn batch_granularity(&self) -> usize {
        1
    }

    fn decode_batch(
        &mut self,
        frames: &[&[Llr]],
        decoded: &mut [BitVec],
        outcomes: &mut [DecodeOutcome],
    ) {
        let max_iterations = self.max_iterations;
        decode_batch_per_frame(self.decoder.n(), frames, decoded, outcomes, |llrs| {
            self.decoder.decode_iterative(llrs, max_iterations)
        });
    }
}

/// Shared behavioral checks for the decoder traits of this module; an
/// implementer's tests call them.
#[cfg(any(test, feature = "test-support"))]
pub mod conformance {
    use super::*;

    /// Convergence kinds [`batch_soft_decoder_contract`] requires among the
    /// reference outcomes of its frame set.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ConvergenceMix {
        /// No requirement, for a decoder whose outcomes cannot vary this way.
        Any,
        /// Two converging frames with different iteration counts and one
        /// non-converging frame.
        EarlyLateAndNonConverging,
    }

    /// Asserts the [`BatchSoftDecoder`] contract of `decoder` against its
    /// single-frame reference.
    ///
    /// `reference` maps one frame to its decoded word and outcome. It is a
    /// closure, so a batch decoder that is no single-frame decoder itself
    /// names its reference freely: `|llrs| single.decode_iterative(llrs, cap)`
    /// for a decoder with an iteration cap, `|llrs|
    /// single.decode_soft_with_result(llrs)` for a [`SoftDecoder`].
    ///
    /// With $g$ the granularity and $F$ the frame count, the frame set is
    /// decoded in batches of 0, 1, $g - 1$, $g$, $g + 1$, $2g - 1$, $2g$,
    /// $2g + 1$ and $F$ frames: below, at and above the granularity, with
    /// incomplete final groups of one and of $g - 1$ frames, alone and after
    /// complete groups. For $g = 1$ the sizes are 0, 1, 2, 3 and $F$: the size
    /// below the granularity is the empty batch and no group is incomplete.
    ///
    /// Each size splits the whole frame set into consecutive batches, in input
    /// order, reversed and with the odd positions before the even ones, all
    /// through the one `decoder`, so every frame meets several positions,
    /// neighbours and predecessors and state carried between frames or calls
    /// changes a result. Every decoded word and outcome, written over stale
    /// caller values, must equal the reference's for the frame at that
    /// position.
    ///
    /// # Panics
    ///
    /// Panics when a batch result departs from the reference or from the
    /// decoder's reported shape, and when the frame set cannot show a
    /// departure: fewer than $2g + 1$ frames, two frames with equal reference
    /// results, or reference outcomes without the kinds `mix` names.
    ///
    /// # Complexity
    ///
    /// At most $24F$ frame decodes plus $F$ reference decodes.
    pub fn batch_soft_decoder_contract<D, F>(
        decoder: &mut D,
        mut reference: impl FnMut(&[Llr]) -> DecoderResult,
        frames: &[F],
        mix: ConvergenceMix,
    ) where
        D: BatchSoftDecoder + ?Sized,
        F: AsRef<[Llr]>,
    {
        let granularity = decoder.batch_granularity();
        assert!(granularity >= 1, "a batch granularity is at least one");
        assert!(
            frames.len() > 2 * granularity,
            "{} frames cannot fill two groups of {granularity} and start a third",
            frames.len()
        );

        let expected: Vec<DecoderResult> = frames
            .iter()
            .map(|frame| reference(frame.as_ref()))
            .collect();
        for (f, result) in expected.iter().enumerate() {
            assert_eq!(frames[f].as_ref().len(), decoder.frame_len(), "frame {f}");
            assert_eq!(
                result.decoded_bits.len(),
                decoder.decoded_len(),
                "reference word of frame {f}"
            );
            if let Some(twin) = expected[..f].iter().position(|earlier| earlier == result) {
                panic!(
                    "frames {twin} and {f} have equal reference results, which hides their order"
                );
            }
        }
        if mix == ConvergenceMix::EarlyLateAndNonConverging {
            let converged = || {
                expected
                    .iter()
                    .filter(|r| r.converged)
                    .map(|r| r.iterations)
            };
            assert!(
                converged().min() < converged().max(),
                "the frame set needs an early and a late converging frame"
            );
            assert!(
                expected.iter().any(|result| !result.converged),
                "the frame set needs a non-converging frame"
            );
        }

        let count = frames.len();
        let mut sizes = vec![
            0,
            1,
            granularity - 1,
            granularity,
            granularity + 1,
            2 * granularity - 1,
            2 * granularity,
            2 * granularity + 1,
            count,
        ];
        sizes.sort_unstable();
        sizes.dedup();

        let orders: [(&str, Vec<usize>); 3] = [
            ("input", (0..count).collect()),
            ("reversed", (0..count).rev().collect()),
            (
                "odd-then-even",
                (1..count).step_by(2).chain((0..count).step_by(2)).collect(),
            ),
        ];
        let stale_word = BitVec::ones(decoder.decoded_len() + 1);
        let stale_outcome = DecodeOutcome {
            iterations: usize::MAX,
            converged: true,
            syndrome_check_passed: true,
            queries: Some(usize::MAX),
        };

        for (order_name, order) in &orders {
            for &size in &sizes {
                let batches: Vec<&[usize]> = if size == 0 {
                    vec![&[]]
                } else {
                    order.chunks(size).collect()
                };
                for batch in batches {
                    let views: Vec<&[Llr]> = batch.iter().map(|&f| frames[f].as_ref()).collect();
                    let mut decoded = vec![stale_word.clone(); batch.len()];
                    let mut outcomes = vec![stale_outcome; batch.len()];
                    decoder.decode_batch(&views, &mut decoded, &mut outcomes);
                    for (position, &f) in batch.iter().enumerate() {
                        assert_eq!(
                            (&decoded[position], outcomes[position]),
                            (&expected[f].decoded_bits, expected[f].outcome()),
                            "frame {f} at position {position} of a batch of {} \
                             (batch size {size}, {order_name} order)",
                            batch.len()
                        );
                    }
                }
            }
        }
    }
}

/// Streaming encoder for convolutional codes; state persists across calls.
///
/// Bits travel in [`BitVec`] under the canonical bit indexing of the block
/// traits, and outputs are caller-provided buffers of exactly the required
/// length, so a reused buffer makes a call allocation-free.
pub trait StreamingEncoder {
    /// Number of output bits [`encode_into`](Self::encode_into) writes for
    /// `input_len` input bits.
    fn encoded_len(&self, input_len: usize) -> usize;

    /// Encodes `input` in stream order, continuing from the current state,
    /// into `output`.
    ///
    /// # Errors
    ///
    /// Returns [`CodeError::BufferLengthMismatch`] when `output.len()` is not
    /// [`encoded_len(input.len())`](Self::encoded_len), before any state
    /// change or write.
    fn encode_into(&mut self, input: &BitVec, output: &mut BitVec) -> Result<(), CodeError>;

    /// Resets the encoder state to initial conditions.
    fn reset(&mut self);
}

/// Streaming decoder for convolutional codes; state persists across calls.
///
/// Uses the buffer convention of [`StreamingEncoder`].
pub trait StreamingDecoder {
    /// Number of bits [`decode_into`](Self::decode_into) writes when it
    /// accepts `symbols_len` more received symbols; zero while more symbols
    /// are needed.
    fn decoded_len(&self, symbols_len: usize) -> usize;

    /// Accepts `symbols` after those received since the last reset and writes
    /// the decoded bits into `decoded`.
    ///
    /// # Errors
    ///
    /// Returns [`CodeError::BufferLengthMismatch`] when `symbols` or `decoded`
    /// has a length the decoder cannot accept, before any state change or
    /// write.
    fn decode_into(&mut self, symbols: &BitVec, decoded: &mut BitVec) -> Result<(), CodeError>;

    /// Resets the decoder state to initial conditions.
    fn reset(&mut self);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_range_matches_symbol_copies_at_the_word_boundaries() {
        use block::SymbolSequence;
        use gf2_core::field::FieldVec;
        use gf2_core::gfp::Fp;
        let zero = Fp::<2>::new(0);
        let boundaries = [0usize, 1, 63, 64, 65, 129];
        for &offset in &boundaries {
            for &source_offset in &boundaries {
                for &len in &boundaries {
                    let seed = (offset * 10_000 + source_offset * 100 + len) as u64;
                    let source = BitVec::random_seeded(source_offset + len + 1, seed);
                    let target = BitVec::random_seeded(offset + len + 1, seed + 1);
                    let mut expected = target.clone();
                    for i in 0..len {
                        expected.set(offset + i, source.get(source_offset + i));
                    }
                    let mut packed = target.clone();
                    SymbolSequence::<Fp<2>>::copy_range(
                        &mut packed,
                        offset,
                        &source,
                        source_offset,
                        len,
                    )
                    .expect("in range");
                    assert_eq!(packed, expected, "{offset} {source_offset} {len}");

                    let symbols = |bits: &BitVec| {
                        let mut out =
                            <FieldVec<Fp<2>> as SymbolSequence<Fp<2>>>::zeroed(bits.len(), &zero);
                        for i in 0..bits.len() {
                            SymbolSequence::set(&mut out, i, Fp::<2>::new(u64::from(bits.get(i))))
                                .expect("in range");
                        }
                        out
                    };
                    let mut generic = symbols(&target);
                    generic
                        .copy_range(offset, &symbols(&source), source_offset, len)
                        .expect("in range");
                    assert_eq!(
                        generic,
                        symbols(&expected),
                        "{offset} {source_offset} {len}"
                    );
                }
            }
        }
        let mut short = BitVec::zeros(64);
        assert!(
            SymbolSequence::<Fp<2>>::copy_range(&mut short, 1, &BitVec::zeros(64), 0, 64).is_err()
        );
        assert!(
            SymbolSequence::<Fp<2>>::copy_range(&mut short, 0, &BitVec::zeros(64), 1, 64).is_err()
        );
    }

    #[test]
    fn test_decoder_result_new() {
        let bits = BitVec::from_bytes_le(&[0b1011]);
        let result = DecoderResult::new(bits.clone(), 10, true, true);

        assert_eq!(result.decoded_bits, bits);
        assert_eq!(result.iterations, 10);
        assert!(result.converged);
        assert!(result.syndrome_check_passed);
    }

    #[test]
    fn test_decoder_result_success() {
        let bits = BitVec::from_bytes_le(&[0b1011]);
        let result = DecoderResult::success(bits.clone());

        assert_eq!(result.decoded_bits, bits);
        assert_eq!(result.iterations, 1);
        assert!(result.converged);
        assert!(result.syndrome_check_passed);
    }

    #[test]
    fn test_decoder_result_failure() {
        let bits = BitVec::from_bytes_le(&[0b1011]);
        let result = DecoderResult::failure(bits.clone(), 50);

        assert_eq!(result.decoded_bits, bits);
        assert_eq!(result.iterations, 50);
        assert!(!result.converged);
        assert!(!result.syndrome_check_passed);
    }

    #[test]
    fn test_decoder_result_clone() {
        let bits = BitVec::from_bytes_le(&[0b1011]);
        let result1 = DecoderResult::new(bits.clone(), 5, true, false);
        let result2 = result1.clone();

        assert_eq!(result1, result2);
    }

    struct MockSoftDecoder {
        k: usize,
        n: usize,
    }

    impl SoftDecoder for MockSoftDecoder {
        fn k(&self) -> usize {
            self.k
        }

        fn n(&self) -> usize {
            self.n
        }

        fn decode_soft(&self, llrs: &[Llr]) -> BitVec {
            assert_eq!(llrs.len(), self.n);
            let mut result = BitVec::new();
            for &llr in llrs.iter().take(self.k) {
                result.push_bit(llr.hard_decision());
            }
            result
        }
    }

    struct MockIterativeDecoder {
        k: usize,
        n: usize,
        last_iterations: usize,
    }

    impl SoftDecoder for MockIterativeDecoder {
        fn k(&self) -> usize {
            self.k
        }

        fn n(&self) -> usize {
            self.n
        }

        fn decode_soft(&self, llrs: &[Llr]) -> BitVec {
            assert_eq!(llrs.len(), self.n);
            let mut result = BitVec::new();
            for &llr in llrs.iter().take(self.k) {
                result.push_bit(llr.hard_decision());
            }
            result
        }
    }

    impl IterativeSoftDecoder for MockIterativeDecoder {
        fn decode_iterative(&mut self, llrs: &[Llr], max_iterations: usize) -> DecoderResult {
            assert_eq!(llrs.len(), self.n);

            // Simulate convergence after 5 iterations
            let iterations = max_iterations.min(5);
            self.last_iterations = iterations;

            let decoded = self.decode_soft(llrs);
            let converged = iterations < max_iterations;

            DecoderResult::new(decoded, iterations, converged, converged)
        }

        fn last_iteration_count(&self) -> usize {
            self.last_iterations
        }

        fn reset(&mut self) {
            self.last_iterations = 0;
        }
    }

    #[test]
    fn test_soft_decoder_trait() {
        let decoder = MockSoftDecoder { k: 4, n: 7 };

        assert_eq!(decoder.k(), 4);
        assert_eq!(decoder.n(), 7);

        let llrs = vec![
            Llr::new(3.0),
            Llr::new(-2.0),
            Llr::new(1.0),
            Llr::new(-0.5),
            Llr::new(2.0),
            Llr::new(1.5),
            Llr::new(-1.0),
        ];

        let decoded = decoder.decode_soft(&llrs);
        assert_eq!(decoded.len(), 4);

        assert!(!decoded.get(0));
        assert!(decoded.get(1));
        assert!(!decoded.get(2));
        assert!(decoded.get(3));
    }

    #[test]
    fn test_soft_decoder_with_result() {
        let decoder = MockSoftDecoder { k: 4, n: 7 };

        let llrs = vec![
            Llr::new(3.0),
            Llr::new(-2.0),
            Llr::new(1.0),
            Llr::new(-0.5),
            Llr::new(2.0),
            Llr::new(1.5),
            Llr::new(-1.0),
        ];

        let result = decoder.decode_soft_with_result(&llrs);

        assert_eq!(result.decoded_bits.len(), 4);
        assert_eq!(result.iterations, 1);
        assert!(result.converged);
        assert!(result.syndrome_check_passed);
    }

    #[test]
    fn test_iterative_decoder_converges() {
        let mut decoder = MockIterativeDecoder {
            k: 4,
            n: 7,
            last_iterations: 0,
        };

        let llrs = vec![Llr::new(1.0); 7];

        let result = decoder.decode_iterative(&llrs, 50);

        assert_eq!(result.iterations, 5);
        assert!(result.converged);
        assert_eq!(decoder.last_iteration_count(), 5);
    }

    #[test]
    fn test_iterative_decoder_max_iterations() {
        let mut decoder = MockIterativeDecoder {
            k: 4,
            n: 7,
            last_iterations: 0,
        };

        let llrs = vec![Llr::new(1.0); 7];

        let result = decoder.decode_iterative(&llrs, 3);

        assert_eq!(result.iterations, 3);
        assert!(!result.converged);
        assert_eq!(decoder.last_iteration_count(), 3);
    }

    #[test]
    fn test_iterative_decoder_reset() {
        let mut decoder = MockIterativeDecoder {
            k: 4,
            n: 7,
            last_iterations: 0,
        };

        let llrs = vec![Llr::new(1.0); 7];
        decoder.decode_iterative(&llrs, 10);
        assert_eq!(decoder.last_iteration_count(), 5);

        decoder.reset();
        assert_eq!(decoder.last_iteration_count(), 0);
    }

    #[test]
    #[should_panic(expected = "left == right")]
    fn test_soft_decoder_wrong_length_panics() {
        let decoder = MockSoftDecoder { k: 4, n: 7 };
        let llrs = vec![Llr::new(1.0); 5];
        decoder.decode_soft(&llrs);
    }
}

#[cfg(test)]
mod block_conformance_tests {
    use super::block;
    use super::block::conformance::{self, RepetitionCode};
    use super::block::BlockCode;
    use crate::linear::LinearBlockCode;
    use gf2_core::field::matrix::FieldMatrix;
    use gf2_core::field::FieldVec;
    use gf2_core::gfp::Fp;
    use gf2_core::{BitMatrix, BitVec};

    #[test]
    fn packed_bitvec_satisfies_symbol_sequence_contract() {
        conformance::symbol_sequence_contract::<Fp<2>, BitVec>(&Fp::<2>::new(0), &Fp::<2>::new(1));
    }

    #[test]
    fn packed_bitmatrix_satisfies_symbol_matrix_contract() {
        conformance::symbol_matrix_contract::<Fp<2>, BitMatrix>(&Fp::<2>::new(0), &Fp::<2>::new(1));
    }

    #[test]
    fn field_vec_satisfies_symbol_sequence_contract() {
        conformance::symbol_sequence_contract::<Fp<2>, FieldVec<Fp<2>>>(
            &Fp::<2>::new(0),
            &Fp::<2>::new(1),
        );
        conformance::symbol_sequence_contract::<Fp<7>, FieldVec<Fp<7>>>(
            &Fp::<7>::new(0),
            &Fp::<7>::new(1),
        );
    }

    #[test]
    fn field_matrix_satisfies_symbol_matrix_contract() {
        conformance::symbol_matrix_contract::<Fp<2>, FieldMatrix<Fp<2>>>(
            &Fp::<2>::new(0),
            &Fp::<2>::new(1),
        );
        conformance::symbol_matrix_contract::<Fp<7>, FieldMatrix<Fp<7>>>(
            &Fp::<7>::new(0),
            &Fp::<7>::new(1),
        );
    }

    #[test]
    fn repetition_code_satisfies_block_code_contracts() {
        fn check<F: gf2_core::field::extension::FieldIdentity>(zero: F) {
            let code = RepetitionCode::new(3, zero);
            let one = code.symbol_zero().one_like();
            let message = FieldVec::from(vec![one.clone()]);
            conformance::block_encoder_contract(&code, &message);
            conformance::generator_matrix_contract(&code);
            conformance::generator_rows_encode_basis(&code, &one);
            conformance::parity_check_matrix_contract(&code);
            conformance::generator_parity_orthogonality(&code);
        }

        check(Fp::<2>::new(0));
        check(Fp::<7>::new(0));
    }

    #[test]
    fn static_dispatch_selects_representation_by_monomorphization() {
        let packed = conformance::symbol_representation_of::<LinearBlockCode>();
        let field = conformance::symbol_representation_of::<RepetitionCode<Fp<2>>>();
        assert_eq!(packed, crate::error::RepresentationId::of::<BitVec>());
        assert_eq!(
            field,
            crate::error::RepresentationId::of::<FieldVec<Fp<2>>>()
        );
    }

    /// The canonical capabilities reach a caller through static bounds, with
    /// the representation fixed by monomorphization rather than by a vtable.
    #[allow(dead_code)]
    fn _assert_canonical_capabilities_are_statically_bound<C>(code: &C)
    where
        C: block::BinaryBlockCode
            + block::BlockEncoder
            + block::BinaryGeneratorMatrixAccess
            + block::BinaryParityCheckMatrixAccess,
    {
        let _ = (BlockCode::k(code), BlockCode::n(code));
    }

    #[allow(dead_code)]
    fn _linear_block_code_satisfies_the_static_bounds(code: &LinearBlockCode) {
        _assert_canonical_capabilities_are_statically_bound(code);
    }

    #[test]
    #[should_panic(expected = "k <= n")]
    fn redundancy_panics_when_k_exceeds_n() {
        struct Broken;
        impl BlockCode for Broken {
            type Symbol = Fp<2>;
            type Symbols = BitVec;
            fn symbol_zero(&self) -> Self::Symbol {
                Fp::<2>::new(0)
            }
            fn k(&self) -> usize {
                5
            }
            fn n(&self) -> usize {
                3
            }
        }
        Broken.redundancy();
    }
}

#[cfg(test)]
mod erased_handle_tests {
    use super::block::conformance::RepetitionCode;
    use super::block::{self, BlockCode};
    use super::*;
    use crate::linear::LinearBlockCode;
    use gf2_core::field::matrix::FieldMatrix;
    use gf2_core::field::{FieldVec, FiniteField};
    use gf2_core::gfp::Fp;
    use gf2_core::{BitMatrix, BitVec};

    #[test]
    fn erased_binary_encoder_agrees_and_preserves_metadata() {
        let code = LinearBlockCode::hamming(3);
        let mut message = BitVec::zeros(code.k());
        for index in [0, 2, 3] {
            message.set(index, true);
        }
        let expected = block::BlockEncoder::encode(&code, &message).unwrap();
        let erased_code = ErasedBlockCode::new(code.clone());
        let encoder = ErasedBlockEncoder::new(code.clone());
        let encoded = encoder
            .encode(&ErasedSymbols::new(&code, message.clone()))
            .unwrap();

        assert_eq!(encoded.downcast_ref(&code).unwrap(), &expected);
        assert_eq!(erased_code.field_id(), &code.symbol_field_id());
        assert_eq!(
            erased_code.symbol_representation(),
            RepresentationId::of::<BitVec>()
        );
        assert_eq!(erased_code.k(), code.k());
        assert_eq!(erased_code.n(), code.n());
        assert_eq!(encoder.code().field_id(), erased_code.field_id());
        assert_eq!(encoder.code().k(), code.k());
        assert_eq!(encoder.code().n(), code.n());
        assert!(erased_code.downcast_ref::<LinearBlockCode>().is_some());
        assert!(erased_code
            .downcast_ref::<RepetitionCode<Fp<7>>>()
            .is_none());
    }

    #[test]
    fn erased_generic_encoder_agrees_for_field_vec() {
        let code = RepetitionCode::new(4, Fp::<7>::new(0));
        let message = FieldVec::from(vec![code.symbol_zero().one_like()]);
        let expected = block::BlockEncoder::encode(&code, &message).unwrap();
        let encoded = ErasedBlockEncoder::new(code.clone())
            .encode(&ErasedSymbols::new(&code, message.clone()))
            .unwrap();

        assert_eq!(encoded.downcast_ref(&code).unwrap(), &expected);
        assert_eq!(encoded.field_id(), &code.symbol_field_id());
        assert_eq!(
            encoded.representation(),
            RepresentationId::of::<FieldVec<Fp<7>>>()
        );
    }

    #[test]
    fn erased_matrix_capabilities_agree_and_preserve_representation() {
        let code = LinearBlockCode::hamming(3);
        let generator = block::GeneratorMatrixAccess::generator_matrix(&code).unwrap();
        let generator_handle = ErasedGeneratorMatrixAccess::new(code.clone());
        let generator_erased = generator_handle.generator_matrix().unwrap();
        assert_eq!(
            generator_erased
                .downcast_ref::<_, BitMatrix>(&code)
                .unwrap(),
            &generator
        );
        assert_eq!(
            generator_handle.matrix_representation(),
            RepresentationId::of::<BitMatrix>()
        );
        assert_eq!(generator_erased.field_id(), &code.symbol_field_id());
        assert_eq!(
            generator_erased.representation(),
            generator_handle.matrix_representation()
        );

        let parity = block::ParityCheckMatrixAccess::parity_check_matrix(&code).unwrap();
        let parity_handle = ErasedParityCheckMatrixAccess::new(code.clone());
        let parity_erased = parity_handle.parity_check_matrix().unwrap();
        assert_eq!(
            parity_erased.downcast_ref::<_, BitMatrix>(&code).unwrap(),
            &parity
        );
        assert_eq!(
            parity_handle.matrix_representation(),
            RepresentationId::of::<BitMatrix>()
        );
    }

    #[test]
    fn erased_value_downcasts_validate_field_and_representation() {
        let binary = LinearBlockCode::hamming(3);
        let wrong_field_code = RepetitionCode::new(1, Fp::<7>::new(0));
        let wrong_field = ErasedSymbols::new(
            &wrong_field_code,
            FieldVec::from(vec![wrong_field_code.symbol_zero()]),
        );
        let error = ErasedBlockEncoder::new(binary.clone())
            .encode(&wrong_field)
            .unwrap_err();
        assert_eq!(
            error,
            CodeError::FieldMismatch {
                expected: binary.symbol_field_id(),
                found: wrong_field_code.symbol_field_id(),
            }
        );

        let same_field_code = RepetitionCode::new(1, Fp::<2>::new(0));
        let wrong_representation = ErasedSymbols::new(
            &same_field_code,
            FieldVec::from(vec![same_field_code.symbol_zero()]),
        );
        let error = ErasedBlockEncoder::new(binary.clone())
            .encode(&wrong_representation)
            .unwrap_err();
        assert_eq!(
            error,
            CodeError::RepresentationMismatch {
                expected: RepresentationId::of::<BitVec>(),
                found: RepresentationId::of::<FieldVec<Fp<2>>>(),
            }
        );

        let wrong_matrix = ErasedMatrix::new(
            &binary,
            FieldMatrix::new(binary.k(), binary.n(), Fp::<2>::new(0)),
        );
        let error = wrong_matrix
            .downcast_ref::<_, BitMatrix>(&binary)
            .unwrap_err();
        assert_eq!(
            error,
            CodeError::RepresentationMismatch {
                expected: RepresentationId::of::<BitMatrix>(),
                found: RepresentationId::of::<FieldMatrix<Fp<2>>>(),
            }
        );
    }

    #[test]
    fn erased_value_owned_downcast_returns_shared_payload() {
        let code = LinearBlockCode::hamming(2);
        let message = BitVec::zeros(code.k());
        let erased = ErasedSymbols::new(&code, message.clone());
        let recovered = erased.downcast(&code).unwrap();
        assert_eq!(&*recovered, &message);
    }
}

#[cfg(test)]
mod batch_decoder_tests {
    use super::conformance::{batch_soft_decoder_contract, ConvergenceMix};
    use super::*;

    const K: usize = 3;
    const N: usize = 5;

    /// Decodes the hard decisions of the first `K` LLRs. The iteration count
    /// is one more than the number of negative LLRs, so frames differ in
    /// their outcomes; the single-shot path reports it as the query count.
    struct MockDecoder;

    fn hard_bits(llrs: &[Llr]) -> BitVec {
        let mut bits = BitVec::new();
        for llr in &llrs[..K] {
            bits.push_bit(llr.hard_decision());
        }
        bits
    }

    fn needed_iterations(llrs: &[Llr]) -> usize {
        1 + llrs.iter().filter(|llr| llr.hard_decision()).count()
    }

    impl SoftDecoder for MockDecoder {
        fn k(&self) -> usize {
            K
        }

        fn n(&self) -> usize {
            N
        }

        fn decode_soft(&self, llrs: &[Llr]) -> BitVec {
            hard_bits(llrs)
        }

        fn decode_soft_with_result(&self, llrs: &[Llr]) -> DecoderResult {
            DecoderResult {
                queries: Some(needed_iterations(llrs)),
                ..DecoderResult::success(hard_bits(llrs))
            }
        }
    }

    impl IterativeSoftDecoder for MockDecoder {
        fn decode_iterative(&mut self, llrs: &[Llr], max_iterations: usize) -> DecoderResult {
            let needed = needed_iterations(llrs);
            let converged = needed <= max_iterations;
            DecoderResult::new(
                hard_bits(llrs),
                needed.min(max_iterations),
                converged,
                converged,
            )
        }

        fn last_iteration_count(&self) -> usize {
            0
        }

        fn reset(&mut self) {}
    }

    /// Frame `f` has its first `f` LLRs negative, so no two frames agree in
    /// decoded word or iteration count.
    fn frames(count: usize) -> Vec<Vec<Llr>> {
        (0..count)
            .map(|f| {
                (0..N)
                    .map(|i| Llr::new(if i < f { -1.0 } else { 1.0 }))
                    .collect()
            })
            .collect()
    }

    fn decode<D: BatchSoftDecoder + ?Sized>(
        decoder: &mut D,
        frames: &[Vec<Llr>],
    ) -> (Vec<BitVec>, Vec<DecodeOutcome>) {
        let mut decoded = vec![BitVec::new(); frames.len()];
        let mut outcomes = vec![DecodeOutcome::default(); frames.len()];
        decoder.decode_batch(&views(frames), &mut decoded, &mut outcomes);
        (decoded, outcomes)
    }

    fn views(frames: &[Vec<Llr>]) -> Vec<&[Llr]> {
        frames.iter().map(Vec::as_slice).collect()
    }

    fn _is_dyn_compatible(_: &mut dyn BatchSoftDecoder) {}

    #[test]
    fn soft_decoder_reports_its_shape_with_granularity_one() {
        assert_eq!(BatchSoftDecoder::frame_len(&MockDecoder), N);
        assert_eq!(BatchSoftDecoder::decoded_len(&MockDecoder), K);
        assert_eq!(BatchSoftDecoder::batch_granularity(&MockDecoder), 1);
    }

    #[test]
    fn iterative_adapter_reports_its_shape_with_granularity_one() {
        let adapter = IterativeBatchDecoder::new(MockDecoder, 7);
        assert_eq!(adapter.frame_len(), N);
        assert_eq!(adapter.decoded_len(), K);
        assert_eq!(adapter.batch_granularity(), 1);
        assert_eq!(adapter.max_iterations(), 7);
    }

    const CAP: usize = 4;

    fn soft_reference(llrs: &[Llr]) -> DecoderResult {
        MockDecoder.decode_soft_with_result(llrs)
    }

    fn capped_reference(llrs: &[Llr]) -> DecoderResult {
        MockDecoder.decode_iterative(llrs, CAP)
    }

    /// The first `count` sign patterns of `N` LLRs whose results under
    /// `reference` differ pairwise.
    fn frames_with_distinct_results(
        count: usize,
        reference: fn(&[Llr]) -> DecoderResult,
    ) -> Vec<Vec<Llr>> {
        let mut results = Vec::new();
        let frames: Vec<Vec<Llr>> = (0..1usize << N)
            .map(|signs| {
                (0..N)
                    .map(|i| Llr::new(if signs >> i & 1 == 1 { -1.0 } else { 1.0 }))
                    .collect::<Vec<Llr>>()
            })
            .filter(|frame| {
                let result = reference(frame);
                let is_new = !results.contains(&result);
                results.push(result);
                is_new
            })
            .take(count)
            .collect();
        assert_eq!(frames.len(), count);
        frames
    }

    #[test]
    fn soft_decoder_path_satisfies_the_batch_contract() {
        let frames = frames_with_distinct_results(8, soft_reference);
        batch_soft_decoder_contract(
            &mut MockDecoder,
            soft_reference,
            &frames,
            ConvergenceMix::Any,
        );
    }

    #[test]
    fn iterative_adapter_satisfies_the_batch_contract() {
        let frames = frames_with_distinct_results(16, capped_reference);
        batch_soft_decoder_contract(
            &mut IterativeBatchDecoder::new(MockDecoder, CAP),
            capped_reference,
            &frames,
            ConvergenceMix::EarlyLateAndNonConverging,
        );
    }

    const GROUP: usize = 8;

    #[derive(Clone, Copy, PartialEq)]
    enum Defect {
        ReversesCompleteGroups,
        SkipsIncompleteGroup,
        CarriesStateBetweenCalls,
    }

    /// Batch decoder of granularity [`GROUP`] over [`capped_reference`].
    struct GroupedDecoder {
        defect: Option<Defect>,
        calls: usize,
    }

    impl GroupedDecoder {
        fn new(defect: Option<Defect>) -> Self {
            Self { defect, calls: 0 }
        }
    }

    impl BatchSoftDecoder for GroupedDecoder {
        fn frame_len(&self) -> usize {
            N
        }

        fn decoded_len(&self) -> usize {
            K
        }

        fn batch_granularity(&self) -> usize {
            GROUP
        }

        fn decode_batch(
            &mut self,
            frames: &[&[Llr]],
            decoded: &mut [BitVec],
            outcomes: &mut [DecodeOutcome],
        ) {
            let complete = frames.len() - frames.len() % GROUP;
            let decodable = match self.defect {
                Some(Defect::SkipsIncompleteGroup) => complete,
                _ => frames.len(),
            };
            decode_batch_per_frame(
                N,
                &frames[..decodable],
                &mut decoded[..decodable],
                &mut outcomes[..decodable],
                capped_reference,
            );
            match self.defect {
                Some(Defect::ReversesCompleteGroups) => {
                    for start in (0..complete).step_by(GROUP) {
                        decoded[start..start + GROUP].reverse();
                        outcomes[start..start + GROUP].reverse();
                    }
                }
                Some(Defect::CarriesStateBetweenCalls) => {
                    for outcome in outcomes.iter_mut() {
                        outcome.iterations += self.calls;
                    }
                }
                _ => {}
            }
            self.calls += 1;
        }
    }

    fn run_grouped_contract(defect: Option<Defect>) {
        let frames = frames_with_distinct_results(2 * GROUP + 1, capped_reference);
        batch_soft_decoder_contract(
            &mut GroupedDecoder::new(defect),
            capped_reference,
            &frames,
            ConvergenceMix::EarlyLateAndNonConverging,
        );
    }

    #[test]
    fn grouped_decoder_satisfies_the_batch_contract() {
        run_grouped_contract(None);
    }

    #[test]
    #[should_panic(expected = "batch size 8, input order")]
    fn contract_rejects_a_decoder_that_reorders_a_group() {
        run_grouped_contract(Some(Defect::ReversesCompleteGroups));
    }

    #[test]
    #[should_panic(expected = "batch size 1, input order")]
    fn contract_rejects_a_decoder_that_skips_an_incomplete_group() {
        run_grouped_contract(Some(Defect::SkipsIncompleteGroup));
    }

    #[test]
    #[should_panic(expected = "batch size 1, input order")]
    fn contract_rejects_a_decoder_that_carries_state_between_calls() {
        run_grouped_contract(Some(Defect::CarriesStateBetweenCalls));
    }

    #[test]
    #[should_panic(expected = "cannot fill two groups of 8")]
    fn contract_rejects_a_frame_set_shorter_than_two_groups_and_a_frame() {
        let frames = frames_with_distinct_results(2 * GROUP, capped_reference);
        batch_soft_decoder_contract(
            &mut GroupedDecoder::new(None),
            capped_reference,
            &frames,
            ConvergenceMix::Any,
        );
    }

    #[test]
    #[should_panic(expected = "frames 0 and 3 have equal reference results")]
    fn contract_rejects_frames_with_equal_reference_results() {
        let mut frames = frames_with_distinct_results(4, soft_reference);
        frames[3] = frames[0].clone();
        batch_soft_decoder_contract(
            &mut MockDecoder,
            soft_reference,
            &frames,
            ConvergenceMix::Any,
        );
    }

    #[test]
    #[should_panic(expected = "needs an early and a late converging frame")]
    fn contract_rejects_a_frame_set_without_the_required_convergence_mix() {
        let frames = frames_with_distinct_results(8, soft_reference);
        batch_soft_decoder_contract(
            &mut MockDecoder,
            soft_reference,
            &frames,
            ConvergenceMix::EarlyLateAndNonConverging,
        );
    }

    #[test]
    fn decoder_result_outcome_carries_every_metadata_field() {
        let result = DecoderResult {
            queries: Some(9),
            ..DecoderResult::new(BitVec::new(), 4, true, false)
        };
        let outcome = result.outcome();

        assert_eq!(outcome.iterations, result.iterations);
        assert_eq!(outcome.converged, result.converged);
        assert_eq!(outcome.syndrome_check_passed, result.syndrome_check_passed);
        assert_eq!(outcome.queries, result.queries);
    }

    #[test]
    #[should_panic(expected = "frame 1 has 4 LLRs")]
    fn soft_decoder_batch_panics_on_wrong_frame_length() {
        let mut frames = frames(2);
        frames[1].pop();
        decode(&mut MockDecoder, &frames);
    }

    #[test]
    #[should_panic(expected = "frame 1 has 4 LLRs")]
    fn iterative_adapter_batch_panics_on_wrong_frame_length() {
        let mut frames = frames(2);
        frames[1].pop();
        decode(&mut IterativeBatchDecoder::new(MockDecoder, 3), &frames);
    }

    #[test]
    #[should_panic(expected = "one decoded word per frame")]
    fn batch_panics_on_mismatched_decoded_slice() {
        let frames = frames(2);
        let mut decoded = vec![BitVec::new(); 1];
        let mut outcomes = vec![DecodeOutcome::default(); 2];
        MockDecoder.decode_batch(&views(&frames), &mut decoded, &mut outcomes);
    }

    #[test]
    #[should_panic(expected = "one outcome per frame")]
    fn batch_panics_on_mismatched_outcome_slice() {
        let frames = frames(2);
        let mut decoded = vec![BitVec::new(); 2];
        let mut outcomes = vec![DecodeOutcome::default(); 3];
        IterativeBatchDecoder::new(MockDecoder, 3).decode_batch(
            &views(&frames),
            &mut decoded,
            &mut outcomes,
        );
    }

    #[test]
    fn trait_objects_decode_as_their_concrete_decoders() {
        let frames = frames(N);
        let cap = 3;
        let soft = decode(&mut MockDecoder, &frames);
        let iterative = decode(&mut IterativeBatchDecoder::new(MockDecoder, cap), &frames);

        let by_reference: &mut dyn BatchSoftDecoder = &mut MockDecoder;
        assert_eq!(decode(by_reference, &frames), soft);

        let mut boxed: Box<dyn BatchSoftDecoder> =
            Box::new(IterativeBatchDecoder::new(MockDecoder, cap));
        assert_eq!(boxed.frame_len(), N);
        assert_eq!(decode(&mut *boxed, &frames), iterative);

        let mut decoded = vec![BitVec::new(); frames.len()];
        let mut outcomes = vec![DecodeOutcome::default(); frames.len()];
        boxed.decode_batch(&views(&frames), &mut decoded, &mut outcomes);
        assert_eq!((decoded, outcomes), iterative);
    }
}
