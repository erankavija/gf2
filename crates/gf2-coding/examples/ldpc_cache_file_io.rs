//! Loads the DVB-T2 LDPC encoding cache from `data/ldpc/dvb_t2` and builds encoders from it.

use gf2_coding::ldpc::encoding::EncodingCache;
use gf2_coding::ldpc::{LdpcCode, LdpcEncoder};
use gf2_coding::test_support::dvb_t2_generator_cache_dir;
use gf2_coding::traits::block::BlockEncoder;
use gf2_coding::CodeRate;
use std::time::Instant;

fn main() {
    let Some(cache_dir) = dvb_t2_generator_cache_dir() else {
        eprintln!("DVB-T2 cache absent; run in crates/gf2-coding: cargo run --release --bin generate_ldpc_cache");
        std::process::exit(1);
    };

    println!("Loading cache from {}...", cache_dir.display());
    let load_start = Instant::now();

    let cache = match EncodingCache::from_directory(&cache_dir) {
        Ok(cache) => cache,
        Err(e) => {
            eprintln!("✗ Error loading cache: {}", e);
            std::process::exit(1);
        }
    };

    let load_time = load_start.elapsed();
    println!("✓ Cache loaded in {:.1}ms\n", load_time.as_millis());

    let configs = vec![
        ("Short 1/2", CodeRate::Rate1_2, true),
        ("Short 3/5", CodeRate::Rate3_5, true),
        ("Normal 1/2", CodeRate::Rate1_2, false),
        ("Normal 3/5", CodeRate::Rate3_5, false),
    ];

    println!("Creating encoders (should be instant with cache):\n");

    for (name, rate, is_short) in configs {
        let code = if is_short {
            LdpcCode::dvb_t2_short(rate)
        } else {
            LdpcCode::dvb_t2_normal(rate)
        };

        let start = Instant::now();
        let encoder = LdpcEncoder::with_cache(code, &cache);
        let create_time = start.elapsed();

        println!(
            "  DVB-T2 {} (n={}, k={}): {:?}",
            name,
            gf2_coding::traits::block::BlockCode::n(&encoder),
            gf2_coding::traits::block::BlockCode::k(&encoder),
            create_time
        );

        if create_time.as_millis() > 10 {
            eprintln!("    ⚠ Warning: Creation took >10ms (cache may not be working)");
        }
    }

    println!("\nEncoding example message...");
    let code = LdpcCode::dvb_t2_short(CodeRate::Rate1_2);
    let encoder = LdpcEncoder::with_cache(code, &cache);

    let message = gf2_core::BitVec::zeros(gf2_coding::traits::block::BlockCode::k(&encoder));
    let encode_start = Instant::now();
    let _codeword = encoder.encode(&message).unwrap();
    let encode_time = encode_start.elapsed();

    println!(
        "✓ Encoded {} bits → {} bits in {:?}",
        gf2_coding::traits::block::BlockCode::k(&encoder),
        gf2_coding::traits::block::BlockCode::n(&encoder),
        encode_time
    );

    println!("\n=== Summary ===");
    println!("Cache-backed encoder construction completed for the selected configuration.");
}
