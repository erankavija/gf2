//! GF(2) matrix multiplication dispatch: `BitMatrix` products use M4RM. The
//! Strassen-family implementation is compiled only for tests and the
//! `test-support` feature.

use crate::matrix::BitMatrix;
use crate::reference::Choices;

/// The product behind `BitMatrix` multiplication: with `parallel`, the
/// automatic row-strip selection on the current Rayon pool, otherwise the
/// serial route.
pub(crate) fn multiply(choice: impl Choices, a: &BitMatrix, b: &BitMatrix) -> BitMatrix {
    #[cfg(feature = "parallel")]
    {
        crate::alg::m4rm::multiply_automatic(choice, a, b)
    }
    #[cfg(not(feature = "parallel"))]
    {
        crate::alg::m4rm::multiply_serial(choice, a, b)
    }
}
