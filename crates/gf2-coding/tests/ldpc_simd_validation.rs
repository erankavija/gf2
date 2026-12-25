//! LDPC decode convergence on a DVB-T2 short code.

use gf2_coding::ldpc::{LdpcCode, LdpcDecoder};
use gf2_coding::llr::Llr;
use gf2_coding::traits::IterativeSoftDecoder;

#[test]
fn test_ldpc_decode_with_simd() {
    use gf2_coding::bch::CodeRate;

    #[cfg(feature = "simd")]
    gf2_kernels_simd::contract::require_detected("avx2", gf2_kernels_simd::llr::detect());

    let code = LdpcCode::dvb_t2_short(CodeRate::Rate1_2);
    let mut decoder = LdpcDecoder::new(code.clone());

    let llrs: Vec<Llr> = (0..code.n()).map(|_| Llr::new(5.0f32)).collect();

    let result = decoder.decode_iterative(&llrs, 10);

    assert!(result.converged, "Should converge for clean signal");
    println!("Converged in {} iterations", result.iterations);
    println!("Decoded bits: {}", result.decoded_bits.len());
}
