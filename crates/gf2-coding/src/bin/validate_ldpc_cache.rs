//! Validate LDPC cache with error correction tests

#![deny(unsafe_code)]

use gf2_coding::ldpc::encoding::EncodingCache;
use gf2_coding::ldpc::{LdpcCode, LdpcDecoder, LdpcEncoder};
use gf2_coding::llr::Llr;
use gf2_coding::traits::block::BlockEncoder;
use gf2_coding::traits::IterativeSoftDecoder;
use gf2_coding::CodeRate;
use std::path::Path;

fn main() {
    println!("=== LDPC Cache Validation with Error Correction ===\n");

    println!("Loading cache from data/ldpc/dvb_t2...");
    let cache =
        EncodingCache::from_directory(Path::new("data/ldpc/dvb_t2")).expect("Failed to load cache");

    println!("✓ Cache loaded: {} entries\n", cache.stats().entries);

    let code = LdpcCode::dvb_t2_short(CodeRate::Rate3_5);
    let encoder = LdpcEncoder::with_cache(code.clone(), &cache);
    let mut decoder = LdpcDecoder::new(code);

    println!("Testing DVB-T2 Short Rate 3/5:");
    println!(
        "  n = {} (codeword length)",
        gf2_coding::traits::block::BlockCode::n(&encoder)
    );
    println!(
        "  k = {} (message length)",
        gf2_coding::traits::block::BlockCode::k(&encoder)
    );
    println!(
        "  r = {} (parity length)\n",
        gf2_coding::traits::block::BlockCode::n(&encoder)
            - gf2_coding::traits::block::BlockCode::k(&encoder)
    );

    println!("Test 1: Error-free roundtrip");
    test_roundtrip(&encoder, &mut decoder, 0);

    println!("\nTest 2: Error correction capability");
    for num_errors in [1, 5, 10, 20, 50, 100, 200, 500, 1000] {
        test_roundtrip(&encoder, &mut decoder, num_errors);
    }

    println!("\n=== Validation Complete ===");
}

fn test_roundtrip(encoder: &LdpcEncoder, decoder: &mut LdpcDecoder, num_errors: usize) {
    use rand::Rng;

    let mut rng = rand::thread_rng();
    let mut message = gf2_core::BitVec::zeros(gf2_coding::traits::block::BlockCode::k(encoder));
    for i in 0..gf2_coding::traits::block::BlockCode::k(encoder) {
        if rng.gen_bool(0.5) {
            message.set(i, true);
        }
    }

    let codeword = encoder.encode(&message).unwrap();
    assert_eq!(
        codeword.len(),
        gf2_coding::traits::block::BlockCode::n(encoder)
    );

    let mut received = codeword.clone();
    if num_errors > 0 {
        let mut error_positions = Vec::new();
        while error_positions.len() < num_errors {
            let pos = rng.gen_range(0..gf2_coding::traits::block::BlockCode::n(encoder));
            if !error_positions.contains(&pos) {
                error_positions.push(pos);
            }
        }

        for &pos in &error_positions {
            received.set(pos, !received.get(pos));
        }
    }

    // Use finite values for numerical stability
    let llrs: Vec<Llr> = (0..gf2_coding::traits::block::BlockCode::n(encoder))
        .map(|i| Llr::new(if received.get(i) { -10.0 } else { 10.0 }))
        .collect();

    let result = decoder.decode_iterative(&llrs, 50);

    if result.converged {
        let decoded_cw = result.decoded_bits;

        // Extract message bits (first k bits for systematic code)
        let mut decoded_msg =
            gf2_core::BitVec::zeros(gf2_coding::traits::block::BlockCode::k(encoder));
        for i in 0..gf2_coding::traits::block::BlockCode::k(encoder) {
            decoded_msg.set(i, decoded_cw.get(i));
        }

        let success = decoded_msg == message;

        if success {
            if num_errors == 0 {
                println!(
                    "  ✓ Error-free: PASS (converged in {} iters)",
                    result.iterations
                );
            } else {
                println!(
                    "  ✓ {:4} errors: CORRECTED (converged in {} iters)",
                    num_errors, result.iterations
                );
            }
        } else {
            println!("  ✗ {:4} errors: INCORRECT DECODING", num_errors);

            let mut bit_errors = 0;
            for i in 0..message.len() {
                if decoded_msg.get(i) != message.get(i) {
                    bit_errors += 1;
                }
            }
            println!("     {} bit errors in decoded message", bit_errors);
        }
    } else {
        println!(
            "  ✗ {:4} errors: DID NOT CONVERGE (stopped at {} iters)",
            num_errors, result.iterations
        );
    }
}
