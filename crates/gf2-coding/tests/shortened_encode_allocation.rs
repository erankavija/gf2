//! Allocation witness for the shortened DVB-T2 outer codes: over a caller-held
//! workspace, the single encode `encode_with` and the batch `encode_batch_into`
//! reach no allocator on any call, the first included, at the W1 cells of the
//! encode workload contract, the rate-1/2 outer codes of both frame sizes.

use gf2_coding::bch::dvb_t2::{dvb_t2_bch_code, DvbT2BchCode, FrameSize};
use gf2_coding::traits::block::{BatchEncoder, BlockCode, BlockEncoder};
use gf2_coding::CodeRate;
use gf2_core::BitVec;
use std::num::NonZeroUsize;
use thread_allocations::{count_traced, CountingAllocator};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// The batch lengths of workload W1 in the encode workload contract.
const W1_BATCHES: [usize; 4] = [1, 16, 256, 4096];

fn codes() -> [(FrameSize, DvbT2BchCode); 2] {
    [FrameSize::Short, FrameSize::Normal]
        .map(|frame| (frame, dvb_t2_bch_code(frame, CodeRate::Rate1_2).unwrap()))
}

fn messages(code: &DvbT2BchCode, len: usize, seed: u64) -> Vec<BitVec> {
    (0..len)
        .map(|i| BitVec::random_seeded(code.k(), seed ^ i as u64))
        .collect()
}

#[test]
fn shortened_dvb_t2_single_encode_allocates_nothing_over_a_workspace() {
    for (frame, code) in codes() {
        let mut workspace = code
            .encode_workspace_with_batch_capacity(NonZeroUsize::MIN)
            .unwrap();
        let mut codeword = BitVec::zeros(code.n());
        for message in messages(&code, 3, 0xA33F_DA32) {
            let (result, counts, site) =
                count_traced(|| code.encode_with(&message, &mut workspace, &mut codeword));
            result.unwrap();
            assert!(counts.is_zero(), "{frame:?}: {counts:?} at {site:?}");
            assert_eq!(codeword, code.encode(&message).unwrap(), "{frame:?}");
        }
    }
}

#[test]
fn shortened_dvb_t2_w1_cells_allocate_nothing_over_a_workspace() {
    for (frame, code) in codes() {
        let mut workspace = code.encode_workspace().unwrap();
        for batch in W1_BATCHES {
            let mut codewords = vec![BitVec::zeros(code.n()); batch];
            for seed in [0, 1] {
                let messages = messages(&code, batch, seed);
                let (result, counts, site) = count_traced(|| {
                    code.encode_batch_into(&messages, &mut workspace, &mut codewords)
                });
                result.unwrap();
                assert!(
                    counts.is_zero(),
                    "{frame:?}, B={batch}: {counts:?} at {site:?}"
                );
                for (message, codeword) in messages.iter().zip(&codewords) {
                    assert_eq!(*codeword, code.encode(message).unwrap(), "{frame:?}");
                }
            }
        }
    }
}
