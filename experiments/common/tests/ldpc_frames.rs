#![cfg(feature = "ldpc-frames")]

use experiments_common::ldpc::{
    differs, mask_total, wave_variance, Code, CodeFrames, Stream, WaveMasks,
};
use experiments_common::Sha256Digest;
use gf2_coding::channel::AwgnChannel;
use gf2_coding::EbN0Db;
use gf2_core::BitVec;
use serde::Deserialize;

#[derive(Deserialize)]
struct Reference {
    seed: u64,
    ebn0_db: f64,
    libm: String,
    frames: Vec<FrameReference>,
    points: Vec<PointReference>,
}

#[derive(Deserialize)]
struct FrameReference {
    code: Code,
    stage: u8,
    point: u16,
    frame: u64,
    key: String,
    word_sha256: String,
    llrs_sha256: String,
}

#[derive(Deserialize)]
struct PointReference {
    code: Code,
    stage: u8,
    point: u16,
    arm: String,
    ebn0_db: f64,
    waves: usize,
    info: u64,
    word: u64,
    invalid: u64,
    failed: u64,
    masks_sha256: String,
    wave_variance_bits: String,
}

fn reference() -> Reference {
    serde_json::from_str(include_str!("ldpc-reference.json")).unwrap()
}

#[test]
fn the_pilot_keys_and_frame_bytes_are_reproduced() {
    let reference = reference();
    for code in Code::ALL {
        let source = CodeFrames::new(code.build());
        for row in reference.frames.iter().filter(|row| row.code == code) {
            let stream = Stream {
                seed: reference.seed,
                code,
                stage: row.stage,
                point: row.point,
            };
            let key: String = stream
                .key(row.frame)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let label = (code, row.stage, row.point, row.frame);
            assert_eq!(key, row.key, "{label:?} stream key");
            let frame = source.draw(&stream, row.frame, reference.ebn0_db);
            let word: Vec<_> = (0..frame.word.len())
                .map(|i| u8::from(frame.word.get(i)))
                .collect();
            let llrs: Vec<_> = frame.llrs.iter().flat_map(|x| x.to_le_bytes()).collect();
            assert_eq!(
                Sha256Digest::of(&word).to_string(),
                row.word_sha256,
                "{label:?} transmitted bits"
            );
            assert_eq!(
                Sha256Digest::of(&llrs).to_string(),
                row.llrs_sha256,
                "{label:?} LLRs, reference libm coverage: {}",
                reference.libm
            );
        }
    }
}

#[test]
fn the_pilot_scoring_totals_masks_and_variances_are_reproduced() {
    for row in reference().points {
        let coupled = row.arm.ends_with("InterF32");
        let label = (row.code, row.stage, row.point, &row.arm);
        let mut masks = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
        for wave in 0..row.waves {
            let mut scored = WaveMasks::default();
            for lane in 0..8 {
                let index = 8 * wave + lane;
                let (a, b) = (index & 1 == 1, index & 2 == 2);
                let bits = [a, b, a ^ b, b];
                let info = if coupled {
                    index % 8 == 5
                } else {
                    index % 4 == 0
                };
                let flips: &[usize] = if row.ebn0_db >= 1.3 {
                    &[]
                } else if info || index % 16 == 7 {
                    &[0]
                } else if index % 11 == 3 {
                    &[3]
                } else if index % 13 == 6 {
                    &[0, 2]
                } else {
                    &[]
                };
                let mut returned = bits;
                for &i in flips {
                    returned[i] = !returned[i];
                }
                let [a, b, c, d] = returned;
                let valid = !(a ^ b ^ c) && b == d;
                scored.score(
                    lane,
                    2,
                    &BitVec::from_bools(&bits),
                    |i| returned[i],
                    valid,
                    flips.len() != 1,
                );
            }
            for (column, mask) in
                masks
                    .iter_mut()
                    .zip([scored.info, scored.word, scored.invalid, scored.failed])
            {
                column.push(mask);
            }
        }
        let totals = masks.each_ref().map(|column| mask_total(column));
        assert_eq!(
            totals,
            [row.info, row.word, row.invalid, row.failed],
            "{label:?}"
        );
        assert_eq!(
            Sha256Digest::of(&serde_json::to_vec(&masks).unwrap()).to_string(),
            row.masks_sha256,
            "{label:?}"
        );
        let variance = wave_variance(&masks[0], 8).unwrap();
        assert_eq!(
            format!("{:016x}", variance.to_bits()),
            row.wave_variance_bits,
            "{label:?}"
        );
    }
}

#[test]
fn locations_share_messages_and_standardized_noise_and_stages_are_disjoint() {
    for code in Code::ALL {
        let built = code.build();
        let rate = built.rate();
        let source = CodeFrames::new(built);
        let stream = Stream {
            seed: 1,
            stage: 16,
            code,
            point: 7,
        };
        let other = Stream {
            stage: 17,
            ..stream
        };
        assert_ne!(stream.key(0), other.key(0));
        let noise = |ebn0| {
            let frame = source.draw(&stream, 0, ebn0);
            let variance = AwgnChannel::from_eb_n0_db(EbN0Db(ebn0), rate).variance();
            let standardized: Vec<_> = frame
                .llrs
                .iter()
                .enumerate()
                .map(|(i, llr)| {
                    let symbol = if frame.word.get(i) { -1.0 } else { 1.0 };
                    (f64::from(*llr) * variance / 2.0 - symbol) / variance.sqrt()
                })
                .collect();
            (frame.word, standardized)
        };
        let (word, first) = noise(1.0);
        let (second_word, second) = noise(2.0);
        assert_eq!(word, second_word);
        assert!(first.iter().zip(second).all(|(a, b)| (a - b).abs() < 1e-6));
    }
}

#[test]
fn scoring_reads_the_complete_information_window_at_word_boundaries() {
    for k in [0, 1, 63, 64, 65] {
        let sent = BitVec::zeros(k + 1);
        assert!(!differs(&sent, 0..k, |i| i == k));
        assert_eq!(differs(&sent, 0..k, |i| i + 1 == k), k != 0);
    }
}
