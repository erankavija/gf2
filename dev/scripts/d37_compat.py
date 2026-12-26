"""API bridge for the private checkouts of @/issue/73dbe96e.

Remove this module and its call after the regression run of @/issue/47c1538f.
Only the two baselines below need these additions. Their libraries provide
the operations, and the harness (including the timed loops) stays unchanged.
"""

BASELINES = {
    "6b1486aa95f1005880ae0d8b551aec98a9e5a3a5",
    "eeb14fc95b053ac86f0a72d4a39bca4d4ab44f0b",
}

SPARSE = "crates/gf2-core/src/field/sparse_matrix.rs"
DENSE = {
    # The harness supplies the preset alongside the seeded inputs.
    "crates/gf2-core/src/gf2m/mod.rs": """
#[cfg(feature = "bench-seed")]
pub use presets::DvbT2Degree16;
""",
    "crates/gf2-core/src/field/vec.rs": """
impl<F: FiniteField> FieldVec<F> {
    #[inline(always)]
    pub fn dot(&self, rhs: &Self) -> F {
        self.dot_product(rhs)
    }
}
impl FieldVec<crate::gf2m::Gf2mElement> {
    #[inline(always)]
    pub fn simd_dot(&self, rhs: &Self) -> crate::gf2m::Gf2mElement {
        self.simd_dot_product(rhs)
    }
}
""",
    "crates/gf2-core/src/tuning/mod.rs": """
impl GemmSelectors {
    pub fn new(volume: usize) -> Self {
        Self::try_new(volume, CoreSelectors::CONSERVATIVE.gemm.winograd_min_dim()).unwrap()
    }
}
""",
    # The Criterion groups of linear_codes also compile for the syndrome
    # witness. Construction of their Hamming decoders was infallible.
    "crates/gf2-coding/src/linear.rs": """
impl SyndromeTableDecoder {
    pub fn unwrap(self) -> Self { self }
}
""",
}


def adapt(checkout, revision, dense):
    """Return the paths edited in the disposable arm for staging and restoration."""
    if revision not in BASELINES:
        return ()
    additions = {SPARSE: """
pub use SparseFieldMatrix as SpFieldMatrix;
impl<F: FiniteField> SpFieldMatrix<F> {
    pub fn from_coo<I: IntoIterator<Item = (usize, usize, F)>>(
        rows: usize, cols: usize, entries: I,
    ) -> Self {
        Self::from_triplets(rows, cols, entries)
    }
}
"""}
    if dense:
        additions.update(DENSE)
    for name, source in additions.items():
        with (checkout / name).open("a") as out:
            out.write(source)
    return tuple(additions)
