//! Gating helpers for gf2-coding integration tests that need host-local data.
//! A skipped test prints `SKIP <name>: <reason>` to stderr and passes.

#![allow(dead_code)] // each test binary uses only the helpers it needs

use gf2_coding::test_support::{dvb_vectors_path, parse_tp_block_prefix, tp_path_for};
use gf2_core::BitVec;
use std::path::PathBuf;

/// Emits the skip notice only; the calling test returns by itself.
pub fn skip(test: &str, reason: &str) {
    eprintln!("SKIP {test}: {reason}");
}

/// The first `count` blocks of each of the test points `tps` of a DVB-T2
/// reference stream (`@/citation/DvbVerification2010`), or `None` after a
/// skip notice when one is absent under `$DVB_TEST_VECTORS_PATH`.
pub fn stream_blocks<const N: usize>(
    test: &str,
    stream: &str,
    tps: [&str; N],
    count: usize,
) -> Option<[Vec<BitVec>; N]> {
    let dir = dvb_vectors_path().join(format!("{stream}_CSP"));
    let paths = tps.map(|tp| tp_path_for(&dir, tp));
    if let Some(absent) = paths.iter().find(|path| !path.is_file()) {
        skip(
            test,
            &format!("{} absent; set DVB_TEST_VECTORS_PATH", absent.display()),
        );
        return None;
    }
    Some(paths.map(|path| {
        let blocks = parse_tp_block_prefix(&path, count);
        assert_eq!(blocks.len(), count, "{}", path.display());
        blocks
    }))
}

/// The uncommitted DVB-T2 RREF generator cache directory written by
/// `EncodingCache::precompute_and_save_dvb_t2`, or `None` when it is absent.
pub fn dvb_t2_generator_cache_dir() -> Option<PathBuf> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/ldpc/dvb_t2");
    path.is_dir().then_some(path)
}
