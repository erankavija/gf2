//! The [`ops`] module exposes word-slice operations and in-place byte XOR.
//! Word kernels use the [`Backend`] trait with scalar and runtime-selected
//! SIMD implementations.

pub mod backend;
pub mod ops;
pub mod scalar;

#[cfg(feature = "simd")]
pub mod simd;

#[cfg(test)]
pub(crate) mod test_utils;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub mod x86;

#[cfg(target_arch = "aarch64")]
pub mod aarch64;

pub use backend::{select_backend_for_size, Backend, SelectedBackend};
pub use scalar::ScalarBackend;
