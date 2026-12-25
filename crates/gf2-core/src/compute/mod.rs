//! Algorithm-level compute backends over GF(2) matrices: [`ComputeBackend`],
//! implemented by [`CpuBackend`] on the word primitives of [`crate::kernels`],
//! the index-ordered parallel batch dispatch [`for_each_partition`], and the
//! accelerator identity [`DeviceId`].

pub mod backend;
mod caches;
pub mod cpu;
mod device;
#[cfg(feature = "parallel")]
pub mod field;
pub mod partition;
mod row_strips;

/// Value of `soa_batch.parallel_chunk_len()` in
/// [`crate::tuning::CoreTuning::CONSERVATIVE`]: extension elements per rayon
/// task.
///
/// The value is an owner-named exception to the structural-default rule: no
/// reading establishes a better chunk length, and a per-core L2 derivation
/// would halve it for cubic elements without evidence. Callers override it
/// through `soa_batch.parallel_chunk_len`.
///
/// Declared outside `field`, which the `parallel` feature gates, so that the
/// conservative table names it in every configuration.
pub const SOA_PARALLEL_CHUNK_LEN: usize = 16 * 1024;

#[cfg(test)]
mod batch_tests;

pub use backend::ComputeBackend;
pub use caches::HostCaches;
pub(crate) use caches::L2Geometry;
pub use cpu::CpuBackend;
pub use device::DeviceId;
pub use partition::{for_each_partition, partition_offset, PartitionDispatch};
#[cfg(feature = "parallel")]
pub(crate) use row_strips::Caller;
pub(crate) use row_strips::RowStrips;
