//! Conformance of the cubic field and inputs of the SoA batch benchmark.

use gf2_core::field::axiom_tests::{cubic_strategy, fp_strategy, test_const_field_axioms};
use gf2_core::field::FiniteFieldExt;
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{BatchExtField, ExtConfig};

#[path = "../benches/common/soa_cubic.rs"]
mod soa_cubic;
use soa_cubic::{make_fq3_inputs, CubicCfg, CUBIC_PRIME};

#[test]
fn cubic_has_no_root_and_satisfies_field_laws() {
    for i in 0..CUBIC_PRIME {
        let x = Fp::new(i);
        assert_ne!(x * x * x, CubicCfg::NON_RESIDUE, "root at {i}");
    }
    test_const_field_axioms(cubic_strategy::<CubicCfg>(fp_strategy()), CUBIC_PRIME);
}

#[test]
fn batch_products_and_squares_match_scalar() {
    for len in [
        0,
        1,
        63,
        64,
        65,
        256,
        1000,
        2 * gf2_core::compute::SOA_PARALLEL_CHUNK_LEN + 1,
    ] {
        let xs = make_fq3_inputs(len, 11);
        let ys = make_fq3_inputs(len, 23);
        let a = BatchExtField::from_cubic(&xs);
        let b = BatchExtField::from_cubic(&ys);
        let products = a.batch_mul_cubic::<CubicCfg>(&b).to_cubic::<CubicCfg>();
        let squares = a.batch_square_cubic::<CubicCfg>().to_cubic::<CubicCfg>();
        assert_eq!(products.len(), len);
        assert_eq!(squares.len(), len);
        for i in 0..len {
            assert_eq!(products[i], xs[i] * ys[i], "product {i} of {len}");
            assert_eq!(squares[i], xs[i].square(), "square {i} of {len}");
        }
    }
}
