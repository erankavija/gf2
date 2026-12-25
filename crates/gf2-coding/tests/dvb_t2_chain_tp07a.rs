//! `DvbT2BitInterleaver` against `@/citation/Etsi2015` §6.1.3 and against the
//! TP06 and TP07a blocks of DVB-T2 reference streams
//! (`@/citation/DvbVerification2010`).

#[path = "support/dvb_streams.rs"]
mod dvb_streams;

use gf2_coding::ldpc::dvb_t2::bit_interleaver::{
    DvbT2BitInterleaver, DvbT2Modcod, DvbT2Modulation,
};
use gf2_coding::ldpc::dvb_t2::FrameSize;
use gf2_coding::llr::Llr;
use gf2_coding::CodeRate;
use gf2_core::BitVec;

/// `N_ldpc` with the `(code rate, K_ldpc, Q_ldpc)` of Tables 6 and 8.
type Frame = (FrameSize, usize, &'static [(CodeRate, usize, usize)]);

const FRAMES: [Frame; 2] = [
    (
        FrameSize::Normal,
        64_800,
        &[
            (CodeRate::Rate1_2, 32_400, 90),
            (CodeRate::Rate3_5, 38_880, 72),
            (CodeRate::Rate2_3, 43_200, 60),
            (CodeRate::Rate3_4, 48_600, 45),
        ],
    ),
    (
        FrameSize::Short,
        16_200,
        &[
            (CodeRate::Rate1_2, 7_200, 25),
            (CodeRate::Rate2_3, 10_800, 15),
            (CodeRate::Rate3_4, 11_880, 12),
        ],
    ),
];

/// The twisting parameters `t_c` of Table 10, one per column.
fn twist(modulation: DvbT2Modulation, frame: FrameSize) -> &'static [usize] {
    match (modulation, frame) {
        (DvbT2Modulation::Qpsk, _) => unreachable!("§6.1.3 leaves QPSK out"),
        (DvbT2Modulation::Qam16, FrameSize::Normal) => &[0, 0, 2, 4, 4, 5, 7, 7],
        (DvbT2Modulation::Qam16, FrameSize::Short) => &[0, 0, 0, 1, 7, 20, 20, 21],
        (DvbT2Modulation::Qam64, FrameSize::Normal) => &[0, 0, 2, 2, 3, 4, 4, 5, 5, 7, 8, 9],
        (DvbT2Modulation::Qam64, FrameSize::Short) => &[0, 0, 0, 2, 2, 2, 3, 3, 3, 6, 7, 7],
        (DvbT2Modulation::Qam256, FrameSize::Normal) => {
            &[0, 2, 2, 2, 2, 3, 7, 15, 16, 20, 22, 22, 27, 27, 28, 32]
        }
        (DvbT2Modulation::Qam256, FrameSize::Short) => &[0, 0, 0, 1, 7, 20, 20, 21],
    }
}

/// The parity interleaver output `U`.
fn parity_interleave(lambda: &[usize], k: usize, q: usize) -> Vec<usize> {
    let mut u = lambda.to_vec();
    for s in 0..360 {
        for t in 0..q {
            u[k + 360 * t + s] = lambda[k + q * s + t];
        }
    }
    u
}

/// The column twist interleaver output `V`: `u_i` is written to column
/// `i div N_r`, row `(i + t_c) mod N_r`, and the rows are read in turn.
fn column_twist(u: &[usize], tc: &[usize]) -> Vec<usize> {
    let rows = u.len() / tc.len();
    let mut matrix = vec![vec![usize::MAX; tc.len()]; rows];
    for (i, &bit) in u.iter().enumerate() {
        let column = i / rows;
        matrix[(i + tc[column]) % rows][column] = bit;
    }
    matrix.concat()
}

/// The clause lists the first and the last twelve indices for 64-QAM and
/// `N_ldpc` = 64 800.
#[test]
fn the_column_twist_gives_the_worked_example_of_the_standard() {
    let u: Vec<usize> = (0..64_800).collect();
    let v = column_twist(&u, twist(DvbT2Modulation::Qam64, FrameSize::Normal));
    assert_eq!(
        v[..12],
        [0, 5400, 16198, 21598, 26997, 32396, 37796, 43195, 48595, 53993, 59392, 64791]
    );
    assert_eq!(
        v[64_788..],
        [5399, 10799, 16197, 21597, 26996, 32395, 37795, 43194, 48594, 53992, 59391, 64790]
    );
}

/// Every position of every permutation, both directions.
#[test]
fn the_interleaver_is_the_permutation_of_the_standard() {
    use DvbT2Modulation::{Qam16, Qam256, Qam64};
    for (frame, n, rates) in FRAMES {
        let indices: Vec<usize> = (0..n).collect();
        // Every index is exact in f32.
        let tags: Vec<Llr> = indices.iter().map(|&j| Llr::new(j as f32)).collect();
        let lambda = BitVec::random_seeded(n, 0x7302);
        for &(rate, k, q) in rates {
            let u = parity_interleave(&indices, k, q);
            for modulation in [Qam16, Qam64, Qam256] {
                let modcod = DvbT2Modcod::new(frame, rate, modulation);
                let interleaver = DvbT2BitInterleaver::new(modcod).unwrap();
                let v = column_twist(&u, twist(modulation, frame));

                let received = interleaver.deinterleave_llrs(&tags);
                for (j, &i) in v.iter().enumerate() {
                    assert_eq!(received[i].value(), j as f32, "{modcod:?} λ_{i}");
                }
                let sent = interleaver.interleave(&lambda);
                assert!(
                    v.iter()
                        .enumerate()
                        .all(|(j, &i)| sent.get(j) == lambda.get(i)),
                    "{modcod:?}"
                );
                assert_eq!(interleaver.deinterleave(&sent), lambda, "{modcod:?}");
            }
        }
    }
}

/// Streams that few hosts hold. An ignored test fails without its stream.
mod host_data {
    use super::*;

    fn assert_interleaves(stream: &str, rate: CodeRate, modulation: DvbT2Modulation) {
        let [tp06, tp07a] = dvb_streams::required_stream_blocks(stream, ["06", "07a"], 2);
        let modcod = DvbT2Modcod::new(FrameSize::Normal, rate, modulation);
        let interleaver = DvbT2BitInterleaver::new(modcod).unwrap();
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
    #[ignore = "host data: DVB-T2 reference stream VV020-FEF"]
    fn vv020_16qam_rate_1_2_tp06_interleaves_to_tp07a() {
        assert_interleaves("VV020-FEF", CodeRate::Rate1_2, DvbT2Modulation::Qam16);
    }

    #[test]
    #[ignore = "host data: DVB-T2 reference stream VV009-4KFFT"]
    fn vv009_64qam_rate_2_3_tp06_interleaves_to_tp07a() {
        assert_interleaves("VV009-4KFFT", CodeRate::Rate2_3, DvbT2Modulation::Qam64);
    }

    #[test]
    #[ignore = "host data: DVB-T2 reference stream VV014-64QAM34"]
    fn vv014_64qam_rate_3_4_tp06_interleaves_to_tp07a() {
        assert_interleaves("VV014-64QAM34", CodeRate::Rate3_4, DvbT2Modulation::Qam64);
    }
}
