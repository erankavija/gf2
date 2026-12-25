//! Permanent algorithms over small prime fields.

use crate::packed::{PackedField, PackedFieldVec};
use gf2_core::gfp::Fp;

pub mod bipedal3;
pub mod compressed_rank;
pub mod exact;
pub mod rank;
pub mod reference;
pub mod ryser;

pub use bipedal3::permanent_bipedal3;
pub use bipedal3::permanent_bipedal3_batch;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use compressed_rank::canonical_subspaces_for_test;
pub use compressed_rank::{
    exact_permanental_rank_deficiency, CanonicalSubspace, CanonicalSubspaceDecodeError,
    CompressedRankState, CompressedStateDecodeError, CompressedTransition,
    CompressedTransitionTable, ResidueOutOfField, SupportedPrimeField, Vector3,
    CANONICAL_ENCODING_VERSION, CANONICAL_SUBSPACE_HASH_DOMAIN,
};
pub use exact::{
    determinant_singular_probability, enumerate_permanent_zero_probability,
    try_visit_permanent_anchor_matrices, ExactProbability,
};
pub use rank::{
    permanental_rank_status, permanental_rank_status_with_stats, PermanentalRank,
    PermanentalRankEvaluation,
};
pub use reference::permanent_mod3_reference;
pub use ryser::permanent_ryser;

/// Lane `i` of word `j` holds row `i` of column `j`; unused lanes stay zero.
pub(crate) fn pack_singleword_columns<'a, const P: u64, V>(
    n: usize,
    column: impl Fn(usize) -> &'a V,
) -> Vec<V::Element>
where
    V: PackedFieldVec<Fp<P>> + 'a,
{
    (0..n)
        .map(|j| {
            let col = column(j);
            (0..n).fold(V::Element::zero(), |word, i| word.with_lane(i, col.get(i)))
        })
        .collect()
}

/// Conservative number of Gray-code subsets assigned to one parallel worker
/// chunk. This permanent-owned declaration is available in every feature
/// layout; [`crate::tuning::CHUNK_SUBSETS`] re-exports it for tuning clients.
pub const CHUNK_SUBSETS: usize = 1 << 16;

/// Re-export of [`crate::gray`] so
/// `gf2_algebra::permanent::gray::gray_code_iter` resolves.
pub use crate::gray;

#[cfg(feature = "parallel")]
pub mod parallel_bipedal3;

#[cfg(feature = "parallel")]
pub use parallel_bipedal3::{permanent_bipedal3_parallel, permanent_bipedal3_parallel_with_chunk};

#[cfg(feature = "f5")]
pub mod packed5;

#[cfg(feature = "f5")]
pub use packed5::permanent_packed5;
#[cfg(all(feature = "parallel", feature = "f5"))]
pub use packed5::{permanent_packed5_parallel, permanent_packed5_parallel_with_chunk};

#[cfg(feature = "f7")]
pub mod packed7;

#[cfg(feature = "f7")]
pub use packed7::permanent_packed7;
#[cfg(all(feature = "parallel", feature = "f7"))]
pub use packed7::{permanent_packed7_parallel, permanent_packed7_parallel_with_chunk};
