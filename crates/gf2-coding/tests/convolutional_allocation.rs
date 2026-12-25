//! Allocation witness: streaming convolutional encoding into a sized output,
//! and Viterbi decoding within the reserved survivor memory, reach no
//! allocator.

use gf2_coding::traits::{StreamingDecoder, StreamingEncoder};
use gf2_coding::{ConvolutionalDecoder, ConvolutionalEncoder};
use gf2_core::BitVec;
use thread_allocations::{count, CountingAllocator};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[test]
fn prepared_streaming_calls_reach_no_allocator() {
    for len in [64usize, 65] {
        let generators = vec![0o171, 0o133];
        let mut encoder = ConvolutionalEncoder::new(7, generators.clone()).unwrap();
        let mut decoder = ConvolutionalDecoder::new(7, generators).unwrap();
        let message = BitVec::random_seeded(len, len as u64);
        let mut codeword = BitVec::zeros(encoder.encoded_len(len));
        let half = codeword.len() / 4 * 2;
        let head = BitVec::from_bitslice(codeword.bit_slice(..half));
        let mut tail = BitVec::zeros(codeword.len() - half);
        let mut head_decoded = BitVec::zeros(half / 2);
        let mut decoded = BitVec::zeros(len);
        decoder.reserve(codeword.len());

        let ((), counts) = count(|| {
            for _ in 0..3 {
                encoder.reset();
                encoder.encode_into(&message, &mut codeword).unwrap();
                decoder.reset();
                decoder.decode_into(&codeword, &mut decoded).unwrap();
                decoder.reset();
                decoder.decode_into(&head, &mut head_decoded).unwrap();
                tail.copy_bits(0, &codeword, half, tail.len());
                decoder.decode_into(&tail, &mut decoded).unwrap();
            }
        });
        assert_eq!(
            (counts.allocations, counts.reallocations),
            (0, 0),
            "len {len}"
        );
        assert_eq!(decoded.len(), len);
    }
}
