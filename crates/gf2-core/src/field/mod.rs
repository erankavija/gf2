//! Generic finite field trait hierarchy.

pub mod batch_ops;
pub mod charpoly;
pub(crate) mod coordinates;
pub mod expr;
pub mod extension;
pub mod extension_wiedemann;
#[cfg(not(verify_lean))]
mod flat;
#[cfg(not(verify_lean))]
pub use flat::{FlatPresentation, FlatShape};
pub mod inverse;
pub mod irreducibility;
pub mod matrix;
pub mod modulus_select;
pub mod ntt;
pub(crate) mod packed_powers;
pub mod panel_gemm;
pub mod ple;
pub mod poly;
pub mod poly_factor;
pub mod poly_interpolate;
mod poly_mod;
#[cfg(all(feature = "simd", not(verify_lean)))]
mod prime_panels;
pub mod resources;
mod runtime_prime;
pub mod sparse_matrix;
mod traits;
pub mod triangular;
pub mod two_adic;
pub mod vec;
pub mod winograd;

#[cfg(any(test, feature = "test-support"))]
pub mod axiom_tests;

#[cfg(any(test, feature = "test-support"))]
pub mod test_random_matrix;

pub use batch_ops::{
    batch_inverse, batch_inverse_in_place, batch_inverse_skip_zeros,
    batch_inverse_skip_zeros_in_place, batch_inverse_with_scratch,
};
#[cfg(not(verify_lean))]
pub use coordinates::ResolvedCoordinates;
pub use coordinates::{CoordinateLayout, PresentationCoordinates};
pub use extension::{
    convert_element, convert_into_const, Basis, BinaryPrimeExt, CertificateBasis, ConstExt,
    ConstSimpleExtension, ElementRepr, ExtensionCertificate, FactorWitness, FieldError,
    FieldExtension, FieldId, FieldIdentity, ModulusId, OrderCertificate, TrivialExt,
    ELEMENT_REPR_VERSION, FIELD_ID_ENCODING_VERSION,
};
pub use irreducibility::{
    prove_irreducible, prove_irreducible_over_prime, IrreducibilityCertificate,
    IrreducibilityMethod,
};
pub use modulus_select::{
    select_modulus, select_modulus_for_prime, select_modulus_id, select_modulus_with_registry,
    BaseValidationError, EmptyRegistry, ModulusRegistry, ModulusSelectionError, RegistryEntry,
    RegistryProvenance,
};
pub use ntt::ntt_inplace;
pub use ple::{Permutation, Ple};
pub use poly::FieldPoly;
pub use poly_factor::{factor, factor_with_seed, PolynomialFactor, PolynomialFactorization};
pub use poly_interpolate::{
    formal_derivative, interpolate, interpolate_auto, interpolate_fast, InterpolationError,
    INTERPOLATE_THRESHOLD,
};
pub use traits::{ConstField, FiniteField, FiniteFieldExt, PlePanelLane};
pub use two_adic::TwoAdicField;
pub use vec::{FieldVec, StridedIter};
