//! The LDPC and BCH batch paths agree with per-item encoding and decoding.

use gf2_coding::bch::spec::{BinaryBchCode, DesignedDistance};
use gf2_coding::ldpc::{LdpcCode, LdpcDecoder, LdpcEncoder};
use gf2_coding::llr::Llr;
use gf2_coding::test_support::pooled_decode;
use gf2_coding::traits::block::BatchEncoder;
use gf2_coding::traits::block::BlockEncoder as CanonicalBlockEncoder;
use gf2_coding::traits::IterativeSoftDecoder;
use gf2_core::field::extension::BinaryPrimeExt;
use gf2_core::field::resources::ResourcePolicy;
use gf2_core::gf2m::Gf2mField;
use gf2_core::BitVec;

#[test]
fn test_ldpc_encoder_batch_matches_single_encoding() {
    let edges = vec![(0, 0), (0, 1), (0, 2)];
    let code = LdpcCode::from_edges(1, 3, &edges);
    let encoder = LdpcEncoder::new(code).unwrap();

    let messages: Vec<BitVec> = (0..100)
        .map(|i| {
            let mut msg = BitVec::with_capacity(2);
            msg.push_bit(i % 2 == 0);
            msg.push_bit(i % 3 == 0);
            msg
        })
        .collect();

    let codewords = encoder.encode_batch(&messages).expect("k-bit messages");

    let expected: Vec<BitVec> = messages
        .iter()
        .map(|msg| encoder.encode(msg).unwrap())
        .collect();
    assert_eq!(codewords, expected);
}

#[test]
fn test_ldpc_decoder_uses_backend_for_batch() {
    let edges = vec![(0, 0), (0, 1), (0, 2)];
    let code = LdpcCode::from_edges(1, 3, &edges);

    let llr_blocks: Vec<Vec<Llr>> = (0..50)
        .map(|i| {
            if i % 2 == 0 {
                vec![Llr::new(10.0f32), Llr::new(10.0f32), Llr::new(10.0f32)]
            } else {
                vec![Llr::new(-10.0f32), Llr::new(-10.0f32), Llr::new(10.0f32)]
            }
        })
        .collect();

    let results = pooled_decode(&code, &llr_blocks, 10);

    let mut single = LdpcDecoder::new(code.clone());
    for (llrs, result) in llr_blocks.iter().zip(&results) {
        assert_eq!(result, &single.decode_iterative(llrs, 10));
    }
    assert_eq!(results.len(), 50);
    for (i, result) in results.iter().enumerate() {
        assert!(result.converged);
        if i % 2 == 0 {
            assert_eq!(result.decoded_bits.count_ones(), 0);
        } else {
            assert_eq!(result.decoded_bits.count_ones(), 2);
        }
    }
}

#[test]
fn test_bch_encode_batch_matches_single_encoding() {
    let extension =
        BinaryPrimeExt::new(Gf2mField::new(4, 0b10011).with_resources(ResourcePolicy::Prepare))
            .expect("x^4 + x + 1 presents GF(16)");
    let code = BinaryBchCode::primitive_narrow_sense(
        extension,
        DesignedDistance::try_from(3).expect("a positive designed distance"),
    )
    .expect("the primitive narrow-sense BCH(15, 11) code");

    let messages: Vec<BitVec> = (0..100)
        .map(|i| {
            let mut msg = BitVec::with_capacity(11);
            for j in 0..11 {
                msg.push_bit((i + j) % 2 == 0);
            }
            msg
        })
        .collect();

    let codewords = code
        .encode_batch(&messages)
        .expect("every message has k bits");

    assert_eq!(codewords.len(), 100);
    for (msg, cw) in messages.iter().zip(codewords.iter()) {
        let expected = CanonicalBlockEncoder::encode(&code, msg).expect("a k-bit message encodes");
        assert_eq!(cw.len(), expected.len());
        for i in 0..cw.len() {
            assert_eq!(cw.get(i), expected.get(i));
        }
    }
}

#[test]
fn test_ldpc_batch_operations_are_deterministic() {
    let edges = vec![(0, 0), (0, 1), (0, 2), (1, 1), (1, 2), (1, 3)];
    let code = LdpcCode::from_edges(2, 4, &edges);
    let encoder = LdpcEncoder::new(code.clone()).unwrap();

    let messages: Vec<BitVec> = (0..20)
        .map(|i| {
            let mut msg = BitVec::with_capacity(2);
            msg.push_bit(i % 2 == 0);
            msg.push_bit(i % 3 == 0);
            msg
        })
        .collect();

    let codewords1 = encoder.encode_batch(&messages).expect("k-bit messages");
    let mut workspace = encoder.encode_workspace().expect("a full-rank code");
    let mut codewords2 = vec![BitVec::zeros(4); messages.len()];
    for _ in 0..2 {
        encoder
            .encode_batch_into(&messages, &mut workspace, &mut codewords2)
            .expect("k-bit messages");
        assert_eq!(codewords1, codewords2);
    }
}

#[test]
fn test_backend_batch_operations_empty_input() {
    let edges = vec![(0, 0), (0, 1), (0, 2)];
    let code = LdpcCode::from_edges(1, 3, &edges);
    let encoder = LdpcEncoder::new(code.clone()).unwrap();

    let empty_messages: Vec<BitVec> = vec![];
    let codewords = encoder.encode_batch(&empty_messages).expect("empty batch");
    assert_eq!(codewords.len(), 0);
    let mut workspace = encoder.encode_workspace().expect("a full-rank code");
    encoder
        .encode_batch_into(&empty_messages, &mut workspace, &mut [])
        .expect("empty batch");

    let empty_llrs: Vec<Vec<Llr>> = vec![];
    let results = pooled_decode(&code, &empty_llrs, 10);
    assert_eq!(results.len(), 0);
}

#[test]
fn test_backend_batch_single_item() {
    let edges = vec![(0, 0), (0, 1), (0, 2)];
    let code = LdpcCode::from_edges(1, 3, &edges);
    let encoder = LdpcEncoder::new(code.clone()).unwrap();

    let mut msg = BitVec::with_capacity(2);
    msg.push_bit(true);
    msg.push_bit(false);

    let codewords = encoder
        .encode_batch(&[msg.clone()])
        .expect("a k-bit message");
    assert_eq!(codewords, vec![encoder.encode(&msg).unwrap()]);
}

#[test]
fn test_ldpc_batch_parallel_correctness() {
    let edges: Vec<(usize, usize)> = (0..10)
        .flat_map(|i| (0..5).map(move |j| (i, (i * 3 + j) % 20)))
        .collect();
    let code = LdpcCode::from_edges(10, 20, &edges);
    let encoder = LdpcEncoder::new(code).unwrap();

    let messages: Vec<BitVec> = (0..1000)
        .map(|i| {
            let mut msg = BitVec::with_capacity(10);
            for j in 0..10 {
                msg.push_bit((i ^ j) % 2 == 0);
            }
            msg
        })
        .collect();

    let workers = std::num::NonZeroUsize::new(4).expect("nonzero");
    let codewords = encoder
        .encode_batch_parallel(&messages, workers)
        .expect("k-bit messages");

    let expected: Vec<BitVec> = messages
        .iter()
        .map(|msg| encoder.encode(msg).unwrap())
        .collect();
    assert_eq!(codewords, expected);
}
