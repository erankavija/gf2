//! DVB-T2 LDPC encoding and decoding against the first VV001-CR35 TP05 and
//! TP06 blocks (`@/citation/DvbVerification2010`).

#[path = "support/dvb_streams.rs"]
mod dvb_streams;

use dvb_streams::stream_blocks;
use gf2_coding::ldpc::{LdpcCode, LdpcDecoder, LdpcEncoder};
use gf2_coding::llr::Llr;
use gf2_coding::traits::block::BlockEncoder;
use gf2_coding::traits::IterativeSoftDecoder;
use gf2_coding::CodeRate;

#[test]
fn tp05_encodes_to_tp06_and_tp06_decodes_to_tp05() {
    let Some([tp05, tp06]) = stream_blocks(
        "tp05_encodes_to_tp06_and_tp06_decodes_to_tp05",
        "VV001-CR35",
        ["05", "06"],
        4,
    ) else {
        return;
    };
    let code = LdpcCode::dvb_t2_normal(CodeRate::Rate3_5);
    let encoder = LdpcEncoder::new(code.clone()).unwrap();
    let mut decoder = LdpcDecoder::new(code.clone());
    for (block, (message, fecframe)) in tp05.iter().zip(&tp06).enumerate() {
        assert_eq!(encoder.encode(message).unwrap(), *fecframe, "block {block}");
        assert!(code.is_valid_codeword(fecframe), "block {block}");
        let llrs: Vec<Llr> = (0..fecframe.len())
            .map(|i| Llr::new(if fecframe.get(i) { -10.0 } else { 10.0 }))
            .collect();
        let result = decoder.decode_iterative(&llrs, 50);
        assert!(result.converged, "block {block}");
        assert_eq!(result.decoded_bits, *message, "block {block}");
    }
}
