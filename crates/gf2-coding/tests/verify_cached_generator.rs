//! Consistency of the cached DVB-T2 generator with the parity-check matrix:
//! H × G^T = 0 for G = [I_k | P]. The cache is host-local and the test skips
//! when it is absent. It encodes through the cached [`RuEncodingMatrices`]
//! directly, since `LdpcEncoder::with_cache` takes the IRA path for DVB-T2 and
//! never reads the cache.

mod common;

use gf2_coding::ldpc::encoding::{CacheKey, RuEncodingMatrices};
use gf2_coding::ldpc::LdpcCode;
use gf2_coding::CodeRate;
use gf2_core::BitVec;
use std::sync::Arc;

/// Loads the cached RREF matrices for DVB-T2 Normal Rate 3/5, or `None` when
/// the host-local cache is absent.
fn load_normal_r35() -> Option<(LdpcCode, Arc<RuEncodingMatrices>)> {
    let cache_dir = gf2_coding::test_support::dvb_t2_generator_cache_dir()?;
    let cache = gf2_coding::ldpc::encoding::EncodingCache::from_directory(&cache_dir)
        .expect("generator cache directory exists but failed to load");

    let code = LdpcCode::dvb_t2_normal(CodeRate::Rate3_5);
    let key = CacheKey::from_code(&code);
    let matrices = cache.get(&key).unwrap_or_else(|| {
        panic!(
            "generator cache at {} has no entry for DVB-T2 Normal Rate3/5; \
             regenerate it with EncodingCache::precompute_and_save_dvb_t2",
            cache_dir.display()
        )
    });

    Some((code, matrices))
}

const NO_CACHE: &str = "precomputed DVB-T2 generator cache absent \
    (DVB-T2 generator cache); generate it with \
    EncodingCache::precompute_and_save_dvb_t2";

#[test]
fn cached_parity_columns_satisfy_the_parity_checks() {
    let Some((code, encoder)) = load_normal_r35() else {
        common::skip("cached_parity_columns_satisfy_the_parity_checks", NO_CACHE);
        return;
    };
    for i in [0, 1, 63, 64, 65, 1000, 20_000, code.k() - 1] {
        let mut message = BitVec::zeros(code.k());
        message.set(i, true);
        let codeword = encoder.encode(&message);
        assert!(code.is_valid_codeword(&codeword), "message bit {i}");
    }
}
