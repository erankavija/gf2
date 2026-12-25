//! Diagnostic decoding runs of the 5G NR LDPC codes.

use gf2_coding::ldpc::nr_5g::NrBaseGraph;
use gf2_coding::ldpc::{LdpcCode, LdpcDecoder, LdpcEncoder};
use gf2_coding::simulation::{BpskAwgnChannel, ChannelModel};
use gf2_coding::traits::block::BlockEncoder;
use gf2_coding::traits::IterativeSoftDecoder;
use gf2_core::BitVec;
use rand::rngs::StdRng;
use rand::SeedableRng;

#[test]
fn diag_bler_simulation_mother_code() {
    let code = LdpcCode::nr_5g(NrBaseGraph::Bg2, 13);
    let encoder = LdpcEncoder::new(code.clone()).unwrap();

    let n = code.n();
    let k = code.k();
    let rate = encoder.rate();

    eprintln!("Mother code: n={}, k={}, rate={:.3}", n, k, rate);

    let mut rng = StdRng::seed_from_u64(42);
    let channel = BpskAwgnChannel;

    for &eb_n0_db in &[3.0, 4.0] {
        let num_frames = 100;
        let mut frame_errors = 0;
        let mut convergence_failures = 0;

        for _ in 0..num_frames {
            let msg = BitVec::random(k, &mut rng);
            let cw = encoder.encode(&msg).unwrap();

            let llrs =
                channel.transmit_and_demodulate(&cw, gf2_coding::EbN0Db(eb_n0_db), rate, &mut rng);

            let mut decoder = LdpcDecoder::new(code.clone());
            let result = decoder.decode_iterative(&llrs, 50);

            if !result.converged {
                convergence_failures += 1;
            }

            let has_error = (0..k).any(|i| result.decoded_bits.get(i) != msg.get(i));
            if has_error {
                frame_errors += 1;
            }
        }

        let bler = frame_errors as f64 / num_frames as f64;
        eprintln!(
            "  @{:.1}dB: BLER={:.3}, convergence_failures={}/{}",
            eb_n0_db, bler, convergence_failures, num_frames
        );

        if eb_n0_db >= 4.0 {
            assert!(
                bler < 1.0,
                "BLER=1.0 at {}dB: all frames have errors",
                eb_n0_db
            );
        }
    }
}
