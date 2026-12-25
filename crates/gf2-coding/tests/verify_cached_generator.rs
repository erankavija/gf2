//! Consistency of the cached DVB-T2 generator with the parity-check matrix:
//! H × G^T = 0 for G = [I_k | P]. The test encodes through the cached
//! `RuEncodingMatrices` directly, since `LdpcEncoder::with_cache` takes the
//! IRA path for DVB-T2 and never reads the cache.

use gf2_coding::ldpc::encoding::{CacheKey, EncodingCache};
use gf2_coding::ldpc::LdpcCode;
use gf2_coding::test_support::dvb_t2_generator_cache_dir;
use gf2_coding::CodeRate;
use gf2_core::BitVec;

mod host_data {
    use super::*;

    #[test]
    #[ignore = "host data: DVB-T2 generator cache of `generate_ldpc_cache all`"]
    fn cached_parity_columns_satisfy_the_parity_checks() {
        let cache_dir = dvb_t2_generator_cache_dir().expect("DVB-T2 generator cache absent");
        let cache = EncodingCache::from_directory(&cache_dir).expect("a readable cache");
        let code = LdpcCode::dvb_t2_normal(CodeRate::Rate3_5);
        let encoder = cache
            .get(&CacheKey::from_code(&code))
            .expect("a cache entry for DVB-T2 normal rate 3/5");
        for i in [0, 1, 63, 64, 65, 1000, 20_000, code.k() - 1] {
            let mut message = BitVec::zeros(code.k());
            message.set(i, true);
            let codeword = encoder.encode(&message);
            assert!(code.is_valid_codeword(&codeword), "message bit {i}");
        }
    }
}
