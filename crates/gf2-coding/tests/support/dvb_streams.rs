//! The DVB-T2 reference streams of the gf2-coding integration tests.

#![allow(dead_code)] // each test binary uses only the helpers it needs

use gf2_coding::test_support::{dvb_stream_paths, dvb_vectors_available, parse_tp_block_prefix};
use gf2_core::BitVec;

/// [`required_stream_blocks`], or `None` after a skip notice on a host whose
/// `$DVB_TEST_VECTORS_PATH` names no directory.
pub fn stream_blocks<const N: usize>(
    test: &str,
    stream: &str,
    tps: [&str; N],
    count: usize,
) -> Option<[Vec<BitVec>; N]> {
    dvb_vectors_available(test).then(|| required_stream_blocks(stream, tps, count))
}

/// The first `count` blocks of each of the test points `tps` of a DVB-T2
/// reference stream (`@/citation/DvbVerification2010`).
///
/// # Panics
///
/// Panics if a test point is absent or shorter.
pub fn required_stream_blocks<const N: usize>(
    stream: &str,
    tps: [&str; N],
    count: usize,
) -> [Vec<BitVec>; N] {
    dvb_stream_paths(stream, tps).map(|path| {
        let blocks = parse_tp_block_prefix(&path, count);
        assert_eq!(blocks.len(), count, "{}", path.display());
        blocks
    })
}
