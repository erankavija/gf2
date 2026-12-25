//! Code rate of the DVB-T2 concatenated code.

use gf2_coding::bch::CodeRate;
use gf2_coding::ldpc::dvb_t2::concat::DvbT2Concat;
use gf2_coding::ldpc::dvb_t2::FrameSize;
use gf2_coding::simulation::{BpskAwgnChannel, ChannelModel};
use gf2_coding::traits::block::BlockCode;
use gf2_coding::EbN0Db;
use gf2_core::BitVec;
use rand::rngs::StdRng;
use rand::SeedableRng;

#[test]
fn block_code_dimensions_and_rate_match_every_dvb_t2_configuration() {
    let rates = [
        CodeRate::Rate1_2,
        CodeRate::Rate3_5,
        CodeRate::Rate2_3,
        CodeRate::Rate3_4,
        CodeRate::Rate4_5,
        CodeRate::Rate5_6,
    ];
    let frame_sizes = [FrameSize::Short, FrameSize::Normal];

    for frame_size in frame_sizes {
        for code_rate in rates {
            let codec = DvbT2Concat::new(frame_size, code_rate).expect("supported configuration");
            assert_eq!(codec.k(), codec.k_bch());
            assert_eq!(codec.n(), codec.n_ldpc());
            assert_eq!(codec.rate(), codec.k_bch() as f64 / codec.n_ldpc() as f64);
        }
    }
}

#[test]
fn awgn_round_trip_uses_codec_rate() {
    let codec =
        DvbT2Concat::new(FrameSize::Normal, CodeRate::Rate1_2).expect("supported configuration");
    let frame = BitVec::random_seeded(codec.k_bch(), 1);
    let codeword = codec.encode(&frame);
    let mut rng = StdRng::seed_from_u64(42);
    let llrs =
        BpskAwgnChannel.transmit_and_demodulate(&codeword, EbN0Db(1.5), codec.rate(), &mut rng);

    assert_eq!(codec.decode_soft(&llrs).expect("decoded frame"), frame);
}
