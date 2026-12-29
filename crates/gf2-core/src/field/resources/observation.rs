use std::cell::Cell;
use std::ops::{Add, Index};

/// Optional tables observed at their access boundaries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableKind {
    /// Logarithms and powers owned by a runtime binary field.
    BinaryLogs,
    /// Shared product and inverse record.
    ByteRegistry,
    /// Worker-local reference to a shared record.
    ByteBinding,
    /// Quartic panel or substitution tables.
    QuarticSplit,
    /// Element decoding table in a triangular solve's workspace.
    ByteDecode,
    /// Shared conversion and inverse tables of a prime up to 251.
    SmallPrime,
    /// Shared inverse table of a prime between 251 and 2^16.
    #[cfg(any(feature = "simd", feature = "parallel"))]
    MediumInverse,
    /// Packed powers of an extension presentation. A local request reads the
    /// reference an elimination workspace holds.
    PackedPowers,
    /// Logarithms of a sparse matrix's entries.
    MatrixLogs,
    /// Split polynomials of a sparse matrix's entries.
    Convolution,
    /// Split polynomials of a tower matrix in flat coordinates.
    TowerConvolution,
    /// Right-hand sides a sparse convolution begins packing.
    ConvolutionRhs,
    /// Decoded generator powers of one sparse product.
    DecodedPowers,
    /// Operand logarithms of a dense packed update.
    UpdateLogs,
}

/// Observations for one kind of optional table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TableCounts {
    /// Requests to the shared registry, including misses.
    pub published: usize,
    /// Requests to a local binding or workspace.
    pub local: usize,
    /// Probes of an unpublished registry slot.
    pub slow: usize,
    /// Constructions.
    pub build: usize,
    /// Lock acquisitions, including the initialization of a shared cell.
    pub lock: usize,
    /// Increments of a table's shared reference count.
    pub clones: usize,
}

const KINDS: usize = TableKind::UpdateLogs as usize + 1;

/// Per-kind observations, summed across participating tasks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TableObservations([TableCounts; KINDS]);

impl Index<TableKind> for TableObservations {
    type Output = TableCounts;

    fn index(&self, kind: TableKind) -> &Self::Output {
        &self.0[kind as usize]
    }
}

impl Add for TableObservations {
    type Output = Self;

    fn add(mut self, rhs: Self) -> Self {
        for (total, counts) in self.0.iter_mut().zip(rhs.0) {
            total.published += counts.published;
            total.local += counts.local;
            total.slow += counts.slow;
            total.build += counts.build;
            total.lock += counts.lock;
            total.clones += counts.clones;
        }
        self
    }
}

thread_local! {
    pub(crate) static TABLE_OBSERVATIONS: Cell<TableObservations> = Cell::default();
}

impl TableKind {
    pub(crate) fn record(self, update: impl FnOnce(&mut TableCounts)) {
        let mut counts = TABLE_OBSERVATIONS.get();
        update(&mut counts.0[self as usize]);
        TABLE_OBSERVATIONS.set(counts);
    }

    /// Counts a lock on the way to this table. It stands before the step that
    /// may wait. Pass `true` for a mutex and `cell.get().is_none()` for
    /// [`OnceLock::get_or_init`](std::sync::OnceLock::get_or_init), which can
    /// wait only while the cell is unset. A cell that another thread
    /// publishes in between is still counted. The counter sees only the sites
    /// that report here.
    pub(crate) fn record_lock(self, acquired: bool) {
        self.record(|counts| counts.lock += usize::from(acquired));
    }
}

/// Drains the calling thread's optional-table observations.
pub fn take_table_observations() -> TableObservations {
    TABLE_OBSERVATIONS.take()
}
