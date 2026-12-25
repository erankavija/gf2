//! Gating helpers for gf2-coding integration tests that need host-local data.
//! A skipped test prints `SKIP <name>: <reason>` to stderr and passes.

#![allow(dead_code)] // each test binary uses only the helpers it needs

use gf2_coding::test_support::{dvb_stream_paths, parse_tp_block_prefix};
use gf2_core::BitVec;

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
    let paths = dvb_stream_paths(test, stream, tps)?;
    Some(paths.map(|path| {
        let blocks = parse_tp_block_prefix(&path, count);
        assert_eq!(blocks.len(), count, "{}", path.display());
        blocks
    }))
}
