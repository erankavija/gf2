//! The DVB-T2 outer BCH code and its decoder against the first VV001-CR35
//! TP04 BBFRAMEs and TP05 BCH codewords (`@/citation/DvbVerification2010`).

#[path = "support/dvb_streams.rs"]
mod dvb_streams;

use dvb_streams::stream_blocks;
use gf2_coding::bch::dvb_t2::{dvb_t2_bch_code, DvbT2BchCode, DvbT2BchDecoder, FrameSize};
use gf2_coding::bch::BchDecodeOutcome;
use gf2_coding::traits::block::{BatchEncoder, BlockEncoder};
use gf2_coding::CodeRate;
use rand::rngs::StdRng;
use rand::SeedableRng;

fn stream_code() -> DvbT2BchCode {
    dvb_t2_bch_code(FrameSize::Normal, CodeRate::Rate3_5).unwrap()
}

#[test]
fn tp04_encodes_to_tp05() {
    let Some([tp04, tp05]) = stream_blocks("tp04_encodes_to_tp05", "VV001-CR35", ["04", "05"], 8)
    else {
        return;
    };
    let bch = stream_code();
    assert_eq!(bch.encode_batch(&tp04).unwrap(), tp05);
    for (block, (bbframe, codeword)) in tp04.iter().zip(&tp05).enumerate() {
        assert_eq!(bch.encode(bbframe).unwrap(), *codeword, "block {block}");
    }
}

/// Block `e` carries `e` errors, up to the correction radius.
#[test]
fn tp05_decodes_to_tp04_through_every_correctable_error_count() {
    let bch = stream_code();
    let decoder = DvbT2BchDecoder::new(&bch);
    let radius = decoder.correction_radius();
    let Some([tp04, tp05]) = stream_blocks(
        "tp05_decodes_to_tp04_through_every_correctable_error_count",
        "VV001-CR35",
        ["04", "05"],
        radius + 1,
    ) else {
        return;
    };
    let mut rng = StdRng::seed_from_u64(0xAE03_BCD0);
    for (count, (bbframe, codeword)) in tp04.iter().zip(&tp05).enumerate() {
        let mut word = codeword.clone();
        for position in rand::seq::index::sample(&mut rng, word.len(), count) {
            word.set(position, !word.get(position));
        }
        let expected = match count {
            0 => BchDecodeOutcome::NoErrors,
            count => BchDecodeOutcome::Corrected { count },
        };
        let (outcome, decoded) = decoder.decode(&word).unwrap();
        assert_eq!(outcome, expected);
        assert_eq!(decoded, *bbframe, "{count} errors");
    }
}
