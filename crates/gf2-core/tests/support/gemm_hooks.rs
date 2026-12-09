use gf2_core::field::{matrix::FieldMatrix, FiniteField};

pub fn check<F: FiniteField>(
    cases: impl IntoIterator<Item = (FieldMatrix<F>, FieldMatrix<F>, FieldMatrix<F>)>,
    sentinel: &F,
) {
    let mut part = Default::default();
    for (a, b, expected) in cases {
        let (m, k) = a.shape();
        let n = b.cols();
        let b_t = b.transpose().into_row_major();
        let a = a.into_row_major();
        let b = b.into_row_major();
        let expected = expected.into_row_major();
        let mut out = vec![sentinel.clone(); m * n];
        for classical in [true, false] {
            let [without, with] = [None, Some(&mut part)].map(|loan| {
                out.fill(sentinel.clone());
                let accepted = if classical {
                    F::try_simd_gemm_classical(
                        a.as_slice(),
                        b_t.as_slice(),
                        m,
                        k,
                        n,
                        &mut out,
                        loan,
                    )
                } else {
                    F::try_simd_gemm_row_major(a.as_slice(), b.as_slice(), m, k, n, &mut out, loan)
                };
                if accepted {
                    assert_eq!(out, expected.as_slice(), "{m}×{k}×{n}");
                } else {
                    assert!(out.iter().all(|cell| cell == sentinel), "{m}×{k}×{n}");
                }
                accepted
            });
            assert_eq!(without, with, "{m}×{k}×{n}");
        }
    }
}
