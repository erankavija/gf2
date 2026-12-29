//! GF(2) matrix multiplication dispatch: `BitMatrix` products use M4RM. The
//! Strassen-family implementation is compiled only for tests and the
//! `test-support` feature.

use crate::matrix::BitMatrix;
use crate::reference::Choices;

/// With `parallel`, select row strips for the current Rayon pool under the
/// choices of this call. Otherwise multiply on the calling thread.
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
