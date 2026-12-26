//! GF(p^n) extension-field arithmetic in two forms: compile-time tower
//! constructions ([`QuadraticExt`], [`CubicExt`]), each defined by an
//! irreducible polynomial specified via [`ExtConfig`], and polynomial
//! quotient fields of arbitrary degree in [`quotient`], whose modulus is
//! certificate-validated at runtime or fixed by the type.
//!
//! For a compile-time field of absolute degree $d$,
//! [`order_log2`](crate::field::ConstField::order_log2) and the
//! [`cardinality hint`](crate::field::FiniteField::cardinality_log2_hint)
//! use the exact order. Binary orders and orders fitting `u128` need no
//! multiword buffer. Larger odd orders take $O(d^2)$ word operations
//! and $O(d)$ scratch.
//!
//! [`gemm`](crate::field::matrix::gemm) uses per-cell dot products below the
//! [structural volume threshold](crate::field::panel_gemm::structural_min_volume).
//! [`ConstQuotient`] can delay coefficient reduction and the modulus fold
//! across several terms of a dot product. At the threshold and above, the
//! carriers split the operands into coefficient panels over their immediate
//! base field, multiply via Karatsuba or evaluation and interpolation, and
//! fold by their defining modulus. Base-field products dispatch again, so
//! towers recurse.
//!
//! Multiply matrices over $\mathrm{GF}(7^2)$ with $t^2 + 6t + 3$ as modulus.
//!
//! ```
//! use gf2_core::field::matrix::{gemm, FieldMatrix};
//! use gf2_core::field::FieldPoly;
//! use gf2_core::gfp::Fp;
//! use gf2_core::gfpn::QuotientField;
//!
//! type F7 = Fp<7>;
//! let modulus = FieldPoly::new(vec![F7::new(3), F7::new(6), F7::new(1)]);
//! let field = QuotientField::new(F7::new(0), modulus).unwrap();
//! let element = |a, b| field.element(vec![F7::new(a), F7::new(b)]).unwrap();
//! let a = FieldMatrix::from_rows(vec![
//!     vec![element(0, 1), element(1, 0)].into(),
//!     vec![element(0, 0), element(1, 0)].into(),
//! ]);
//! let b = FieldMatrix::from_rows(vec![
//!     vec![element(0, 1), element(0, 0)].into(),
//!     vec![element(1, 0), element(0, 1)].into(),
//! ]);
//! let product = gemm(&a, &b);
//! assert_eq!(product.get(0, 0), element(5, 1)); // t² + 1 = 5 + t
//! ```

pub mod batch;
mod cubic;
mod ext_config;
mod quadratic;
pub mod quotient;

pub use batch::{BatchExtField, SimdKaratsubaHook};
pub use cubic::{CubicExt, CubicExtWide};
pub use ext_config::ExtConfig;
pub use quadratic::{QuadraticExt, QuadraticExtWide};
pub use quotient::{
    ConstQuotient, ConstQuotientConfig, ConstQuotientExt, QuotientElement, QuotientField,
};
