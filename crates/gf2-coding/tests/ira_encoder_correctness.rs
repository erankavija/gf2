//! IRA staircase encoder tests for every supported DVB-T2 (frame, rate):
//! `H · c = 0` and systematic layout, which determine the systematic codeword
//! of a full-rank code uniquely.

use gf2_coding::ldpc::{LdpcCode, LdpcEncoder};
use gf2_coding::traits::block::BlockEncoder;
use gf2_coding::CodeRate;
use gf2_core::BitVec;

const ALL_RATES: [CodeRate; 6] = [
    CodeRate::Rate1_2,
    CodeRate::Rate3_5,
    CodeRate::Rate2_3,
    CodeRate::Rate3_4,
    CodeRate::Rate4_5,
    CodeRate::Rate5_6,
];

#[test]
fn test_ira_encoder_selected_for_all_short_rates() {
    for rate in ALL_RATES {
        let code = LdpcCode::dvb_t2_short(rate);
        let enc = LdpcEncoder::new(code).unwrap();
        assert!(
            enc.is_ira(),
            "DVB-T2 Short {rate:?} must use IRA encoder, not RREF"
        );
    }
}

#[test]
fn test_ira_encoder_selected_for_all_normal_rates() {
    for rate in ALL_RATES {
        let code = LdpcCode::dvb_t2_normal(rate);
        let enc = LdpcEncoder::new(code).unwrap();
        assert!(
            enc.is_ira(),
            "DVB-T2 Normal {rate:?} must use IRA encoder, not RREF"
        );
    }
}

#[test]
fn test_ira_short_syndrome_zero_all_rates() {
    for rate in ALL_RATES {
        let code = LdpcCode::dvb_t2_short(rate);
        let enc = LdpcEncoder::new(code.clone()).unwrap();

        for seed in 0u64..5 {
            let msg = BitVec::random_seeded(code.k(), seed);
            let cw = enc.encode(&msg).unwrap();

            assert_eq!(cw.len(), code.n(), "{rate:?} seed={seed}: codeword length");

            for i in 0..code.k() {
                assert_eq!(
                    cw.get(i),
                    msg.get(i),
                    "{rate:?} seed={seed}: systematic bit {i}"
                );
            }

            let syn = code.syndrome(&cw);
            assert_eq!(
                syn.count_ones(),
                0,
                "{rate:?} seed={seed}: syndrome must be zero"
            );
        }
    }
}

#[test]
fn test_ira_normal_syndrome_zero_all_rates() {
    for rate in ALL_RATES {
        let code = LdpcCode::dvb_t2_normal(rate);
        let enc = LdpcEncoder::new(code.clone()).unwrap();

        for seed in 0u64..3 {
            let msg = BitVec::random_seeded(code.k(), seed);
            let cw = enc.encode(&msg).unwrap();

            assert_eq!(cw.len(), code.n(), "{rate:?} seed={seed}: codeword length");

            for i in 0..code.k() {
                assert_eq!(
                    cw.get(i),
                    msg.get(i),
                    "{rate:?} seed={seed}: systematic bit {i}"
                );
            }

            let syn = code.syndrome(&cw);
            assert_eq!(
                syn.count_ones(),
                0,
                "{rate:?} seed={seed}: syndrome must be zero"
            );
        }
    }
}

#[test]
fn test_ira_short_rate_1_2_encode_decode_roundtrip() {
    use gf2_coding::ldpc::LdpcDecoder;
    use gf2_coding::llr::Llr;
    use gf2_coding::traits::IterativeSoftDecoder;

    let code = LdpcCode::dvb_t2_short(CodeRate::Rate1_2);
    let enc = LdpcEncoder::new(code.clone()).unwrap();
    let mut dec = LdpcDecoder::new(code.clone());

    let msg = BitVec::random_seeded(code.k(), 42);
    let cw = enc.encode(&msg).unwrap();

    let llrs: Vec<Llr> = (0..cw.len())
        .map(|i| {
            if cw.get(i) {
                Llr::new(-10.0)
            } else {
                Llr::new(10.0)
            }
        })
        .collect();

    let result = dec.decode_iterative(&llrs, 50);
    assert!(result.converged, "BP must converge on error-free Short 1/2");
    assert!(
        result.syndrome_check_passed,
        "Syndrome must pass after decoding"
    );

    let mut recovered = BitVec::with_capacity(code.k());
    for i in 0..code.k() {
        recovered.push_bit(result.decoded_bits.get(i));
    }
    assert_eq!(
        recovered, msg,
        "Roundtrip must recover the original message"
    );
}
