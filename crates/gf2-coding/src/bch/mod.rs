//! BCH (Bose-Chaudhuri-Hocquenghem) codes: [`spec`] constructs them over any
//! supported base field, [`encode`] and [`matrix`] encode them systematically
//! and materialize $G$ and $H$, and [`BinaryBchDecoder`] decodes the binary
//! ones. Extended, shortened, and punctured BCH codes are
//! [`Extended`](crate::transform::Extended),
//! [`Shortened`](crate::transform::Shortened), and
//! [`Punctured`](crate::transform::Punctured) over a canonical code.
//!
//! # Coordinate conventions
//!
//! Internal coordinate $i$ is the coefficient of $x^i$
//! ([`spec`](spec#coordinate-convention)), a [`SystematicLayout`] maps user
//! coordinates to internal ones, and [`matrix`] states the layout of $G$ and
//! $H$. [`BinaryBchDecoder::correct_in_place`] reads internal coordinates, and
//! [`BinaryBchDecoder::correct_systematic_in_place`] reads a word in a
//! declared layout through that layout's map, so a word decodes in the layout
//! it was encoded in and the reported error positions index the supplied
//! word. A reversed codeword belongs to the reciprocal code, which in general
//! differs, so a descending-layout word decodes only through its layout.
//!
//! See [`BinaryBchCode`] for a construction, encoding, and correction example.

mod core;
pub mod dvb_t2;
pub mod encode;
pub mod error;
pub mod matrix;
pub mod spec;
pub use encode::{LayoutView, SystematicLayout};

pub use core::{BchDecodeOutcome, BchDecodeReport, BchDecodeWorkspace, BinaryBchDecoder, CodeRate};
pub use matrix::{CachedMatrices, MatrixFill};
pub use spec::{
    BchCode, BchDistanceBound, BchLength, BchSpec, BinaryBchCode, DenseBchCode, DesignedDistance,
    RootExponent, RootSelection,
};
