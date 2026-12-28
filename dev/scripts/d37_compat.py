"""API bridge for the private checkouts of @/issue/73dbe96e.

Remove this module and its call after the regression run of @/issue/47c1538f.
The additions for the two baselines below and the constructor for revisions
without `SpFieldMatrix::from_csr` use operations of the revision's own library.
A revision without `prepare_resources` gets an empty one: its first product
builds the field's tables.
The harness (including the timed loops) stays unchanged.
"""

BASELINES = {
    "6b1486aa95f1005880ae0d8b551aec98a9e5a3a5",
    "eeb14fc95b053ac86f0a72d4a39bca4d4ab44f0b",
}

SPARSE = "crates/gf2-core/src/field/sparse_matrix.rs"
ELEMENT = "crates/gf2-core/src/field/traits.rs"
IDENTITY = "crates/gf2-core/src/field/extension.rs"
IDENTITY_TRAIT = "pub trait FieldIdentity: FiniteField<Characteristic = u64> {\n"
FROM_CSR = """
impl<F: FiniteField> SpFieldMatrix<F> {
    /// Builds through [`Self::from_coo`].
    pub fn from_csr(
        rows: usize, cols: usize, row_ptr: Vec<usize>, col_idx: Vec<usize>, values: Vec<F>,
    ) -> Self {
        let row = row_ptr.windows(2).enumerate().flat_map(|(r, b)| (b[0]..b[1]).map(move |_| r));
        Self::from_coo(rows, cols, row.zip(col_idx).zip(values).map(|((r, c), v)| (r, c, v)))
    }
}
"""
DENSE = {
    # The harness supplies the preset alongside the seeded inputs.
    "crates/gf2-core/src/gf2m/mod.rs": """
#[cfg(feature = "bench-seed")]
mod dvb_t2;
#[cfg(feature = "bench-seed")]
pub use dvb_t2::DvbT2Degree16;
""",
    "crates/gf2-core/src/field/vec.rs": """
impl<F: FiniteField> FieldVec<F> {
    /// See [`Self::dot_product`].
    #[inline(always)]
    pub fn dot(&self, rhs: &Self) -> F {
        self.dot_product(rhs)
    }
}
impl FieldVec<crate::gf2m::Gf2mElement> {
    /// See [`Self::simd_dot_product`].
    #[inline(always)]
    pub fn simd_dot(&self, rhs: &Self) -> crate::gf2m::Gf2mElement {
        self.simd_dot_product(rhs)
    }
}
""",
    "crates/gf2-core/src/tuning/mod.rs": """
impl GemmSelectors {
    /// Set only the AXPY threshold, preserving the default Winograd order.
    pub fn new(volume: usize) -> Self {
        Self::try_new(volume, CoreSelectors::CONSERVATIVE.gemm.winograd_min_dim()).unwrap()
    }
}
""",
    # The Criterion groups of linear_codes also compile for the syndrome
    # witness. Construction of their Hamming decoders was infallible.
    "crates/gf2-coding/src/linear.rs": """
impl SyndromeTableDecoder {
    /// The baseline constructor returns the decoder directly.
    pub fn unwrap(self) -> Self { self }
}
""",
}


def adapt(checkout, revision, dense):
    """Return the paths edited in the disposable arm for staging and restoration."""
    additions = {}
    if revision in BASELINES:
        additions[SPARSE] = """
pub use SparseFieldMatrix as SpFieldMatrix;
impl<F: FiniteField> SpFieldMatrix<F> {
    /// See [`Self::from_triplets`].
    #[inline(always)]
    pub fn from_coo<I: IntoIterator<Item = (usize, usize, F)>>(
        rows: usize, cols: usize, entries: I,
    ) -> Self {
        Self::from_triplets(rows, cols, entries)
    }
}
"""
        if dense:
            additions.update(DENSE)
    sparse = checkout / SPARSE
    if not dense and sparse.exists():
        library = sparse.read_text() + additions.get(SPARSE, "")
        if "pub fn from_coo<" in library and "pub fn from_csr(" not in library:
            additions[SPARSE] = additions.get(SPARSE, "") + FROM_CSR
    for name, source in additions.items():
        with (checkout / name).open("a") as out:
            out.write(source)
    identity = checkout / IDENTITY
    if (not dense and identity.exists()
            and "fn prepare_resources(&self)" not in (checkout / ELEMENT).read_text()):
        text = identity.read_text()
        if text.count(IDENTITY_TRAIT) != 1:
            raise ValueError(f"{revision}: no FieldIdentity trait to extend")
        identity.write_text(text.replace(
            IDENTITY_TRAIT, IDENTITY_TRAIT + "    fn prepare_resources(&self) {}\n"))
        return (*additions, IDENTITY)
    return tuple(additions)
