//! Matrix algorithms over GF(2).

pub mod gauss;
pub mod m4rm;
pub(crate) mod matmul;
pub(crate) mod ple;
pub mod rref;
#[cfg(any(test, feature = "test-support"))]
pub(crate) mod strassen;
