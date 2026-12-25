//! TP06 to TP07a validation of `DvbT2BitInterleaver` against the first blocks
//! of DVB-T2 reference streams (`@/citation/DvbVerification2010`). TP07a is
//! the output of `@/citation/Etsi2015` §6.1.3 (parity interleaving and
//! column-twist interleaving).

mod common;

use common::stream_blocks;
use gf2_coding::ldpc::dvb_t2::bit_interleaver::{
    DvbT2BitInterleaver, DvbT2Modcod, DvbT2Modulation,
};
use gf2_coding::ldpc::dvb_t2::FrameSize;
use gf2_coding::CodeRate;

fn assert_interleaves(test: &str, stream: &str, rate: CodeRate, modulation: DvbT2Modulation) {
    let Some([tp06, tp07a]) = stream_blocks(test, stream, ["06", "07a"], 2) else {
        return;
    };
    let modcod = DvbT2Modcod::new(FrameSize::Normal, rate, modulation);
    let interleaver = DvbT2BitInterleaver::new(modcod);
    for (block, (fecframe, interleaved)) in tp06.iter().zip(&tp07a).enumerate() {
        assert_eq!(
            interleaver.interleave(fecframe),
            *interleaved,
            "block {block}"
        );
        assert_eq!(
            interleaver.deinterleave(interleaved),
            *fecframe,
            "block {block}"
        );
    }
}

#[test]
fn vv020_16qam_rate_1_2_tp06_interleaves_to_tp07a() {
    assert_interleaves(
        "vv020_16qam_rate_1_2_tp06_interleaves_to_tp07a",
        "VV020-FEF",
        CodeRate::Rate1_2,
        DvbT2Modulation::Qam16,
    );
}

#[test]
fn vv009_64qam_rate_2_3_tp06_interleaves_to_tp07a() {
    assert_interleaves(
        "vv009_64qam_rate_2_3_tp06_interleaves_to_tp07a",
        "VV009-4KFFT",
        CodeRate::Rate2_3,
        DvbT2Modulation::Qam64,
    );
}

#[test]
fn vv014_64qam_rate_3_4_tp06_interleaves_to_tp07a() {
    assert_interleaves(
        "vv014_64qam_rate_3_4_tp06_interleaves_to_tp07a",
        "VV014-64QAM34",
        CodeRate::Rate3_4,
        DvbT2Modulation::Qam64,
    );
}
