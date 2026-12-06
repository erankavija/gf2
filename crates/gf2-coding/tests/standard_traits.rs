//! `Clone` and `Debug` of the public encoder, decoder and code types.
use gf2_coding::ldpc::{
    LayeredConfig, LayeredDecoder, LdpcCode, LdpcDecoder, LdpcEncoder, QuasiCyclicLdpc,
};
use gf2_coding::llr::Llr;
use gf2_coding::traits::BlockEncoder;
use gf2_core::BitVec;
use rand::{rngs::StdRng, Rng, SeedableRng};

fn small_qc() -> LdpcCode {
    let base = vec![
        vec![0, 3, 7, 1, 0, -1],
        vec![-1, -1, 4, -1, -1, 0],
        vec![5, -1, -1, -1, 2, 6],
        vec![9, 13, 0, 6, -1, 4],
    ];
    LdpcCode::from_quasi_cyclic(&QuasiCyclicLdpc::new(base, 16))
}

fn random_messages(k: usize, count: usize, seed: u64) -> Vec<BitVec> {
    let mut rng = StdRng::seed_from_u64(seed);
    (0..count)
        .map(|_| {
            let mut message = BitVec::new();
            for _ in 0..k {
                message.push_bit(rng.gen());
            }
            message
        })
        .collect()
}

#[test]
fn encoder_clone_encodes_the_same_codewords() {
    let hand_made = LdpcCode::from_edges(
        3,
        7,
        &[
            (0, 0),
            (0, 2),
            (0, 3),
            (0, 4),
            (1, 1),
            (1, 3),
            (1, 5),
            (2, 2),
            (2, 3),
            (2, 6),
        ],
    );
    for code in [hand_made, small_qc()] {
        let encoder = LdpcEncoder::new(code);
        let clone = encoder.clone();
        for message in random_messages(encoder.k(), 32, 7) {
            assert_eq!(clone.encode(&message), encoder.encode(&message));
        }
    }
}

#[test]
fn layered_decoder_clone_returns_the_same_decisions_and_iterations() {
    let code = small_qc();
    let encoder = LdpcEncoder::new(code.clone());
    let mut rng = StdRng::seed_from_u64(11);
    let mut original = LayeredDecoder::new(&code, LayeredConfig::nr_5g()).unwrap();
    // Cloned after a decode, so the copy carries workspace state.
    let mut warmed = vec![Llr::new(0.5); code.n()];
    warmed[3] = Llr::new(-4.0);
    original.decode_codeword_into(&warmed, 5, &mut BitVec::new());
    let mut clone = original.clone();
    assert_eq!(clone.last_iterations(), original.last_iterations());
    for message in random_messages(encoder.k(), 16, 3) {
        let codeword = encoder.encode(&message);
        let llrs: Vec<Llr> = (0..code.n())
            .map(|i| {
                let sign = if codeword.get(i) { -1.0 } else { 1.0 };
                Llr::new(2.0 * sign + rng.gen_range(-2.5f32..2.5))
            })
            .collect();
        let (mut a, mut b) = (BitVec::new(), BitVec::new());
        let outcome_a = original.decode_codeword_into(&llrs, 30, &mut a);
        let outcome_b = clone.decode_codeword_into(&llrs, 30, &mut b);
        assert_eq!(a, b);
        assert_eq!(outcome_a, outcome_b);
        assert_eq!(clone.last_iterations(), original.last_iterations());
        assert_eq!(clone.posterior(), original.posterior());
    }
}

#[test]
fn debug_of_matrix_holders_omits_contents() {
    let code = LdpcCode::from_quasi_cyclic(&QuasiCyclicLdpc::nr_5g(1, 96));
    let layered = LayeredDecoder::new(&code, LayeredConfig::nr_5g()).unwrap();
    let encoder = LdpcEncoder::new(code.clone());
    let decoder = LdpcDecoder::new(code.clone());
    for text in [
        format!("{code:?}"),
        format!("{encoder:?}"),
        format!("{decoder:?}"),
        format!("{layered:?}"),
    ] {
        assert!(text.len() < 600, "{} bytes: {text}", text.len());
    }
    assert!(format!("{code:?}").contains(&format!("n: {}", code.n())));
    assert!(format!("{layered:?}").contains(&format!("n: {}", code.n())));
}

#[test]
fn debug_of_nested_tables_omits_contents() {
    use gf2_coding::ldpc::dvb_t2::{DvbT2BitInterleaver, DvbT2Modcod, DvbT2Modulation, FrameSize};
    use gf2_coding::modem::analysis::{HistogramConfig, PerBitLlrStats};
    use gf2_coding::transform::CoordinateMap;
    use gf2_coding::CodeRate;
    use std::num::NonZeroUsize;

    let permutation: Vec<usize> = (0..4000).rev().collect();
    let map = CoordinateMap::from_permutation(4000, permutation).unwrap();
    let interleaver = DvbT2BitInterleaver::new(DvbT2Modcod::new(
        FrameSize::Normal,
        CodeRate::Rate3_5,
        DvbT2Modulation::Qam64,
    ));
    let stats = PerBitLlrStats::new(6).with_histogram(HistogramConfig {
        min: -20.0,
        max: 20.0,
        num_bins: NonZeroUsize::new(4096).unwrap(),
    });
    let texts = [
        format!("{map:?}"),
        format!("{interleaver:?}"),
        format!("{stats:?}"),
    ];
    for text in &texts {
        assert!(text.len() < 400, "{} bytes: {text}", text.len());
    }
    assert!(texts[0].contains("4000"));
}

#[test]
fn debug_of_schedules_and_constellations_omits_contents() {
    use gf2_coding::modem::ModemSpec;
    use gf2_coding::product::chase_pyndiah::{ChasePyndiahConfig, ChasePyndiahDecoder};
    use gf2_coding::product::ExtendedBchComponent;

    let config = ChasePyndiahConfig {
        max_iterations: 500,
        p: 4,
        alpha: vec![0.123456; 1000],
        beta: vec![0.654321; 1000],
    };
    let config_text = format!("{config:?}");
    assert!(config_text.len() < 300, "{config_text}");
    assert!(config_text.contains("1000"));
    let decoder = ChasePyndiahDecoder::new(ExtendedBchComponent::ebch_16_11(), config);
    let decoder_text = format!("{decoder:?}");
    assert!(decoder_text.len() < 400, "{decoder_text}");
    assert!(!decoder_text.contains("0.123456"));

    let spec = ModemSpec::<f32>::gray_square_qam(256);
    let view_text = format!("{:?}", spec.view());
    assert!(view_text.len() < 400, "{view_text}");
    assert!(view_text.contains("256"));
    assert!(format!("{spec:?}").len() < 400);
}

fn bch_spec(
    m: usize,
    polynomial: u64,
) -> gf2_coding::BchSpec<gf2_core::field::extension::BinaryPrimeExt> {
    use gf2_coding::DesignedDistance;
    use gf2_core::field::extension::BinaryPrimeExt;
    use gf2_core::gf2m::Gf2mField;
    let extension = BinaryPrimeExt::new(Gf2mField::new(m, polynomial).with_tables())
        .expect("a valid binary BCH extension");
    gf2_coding::BchSpec::PrimitiveNarrowSense {
        extension,
        designed_distance: DesignedDistance::try_from(9).unwrap(),
    }
}

#[test]
fn debug_of_transforms_and_bch_omits_contents_and_names_sizes() {
    use gf2_coding::transform::{Punctured, Shortened};
    use gf2_coding::{BinaryBchCode, LinearBlockCode};

    let mother = LinearBlockCode::hamming(10);
    let shortened = Shortened::shorten_first(mother.clone(), 500).unwrap();
    let punctured = Punctured::new(mother, 0..300).unwrap();
    let small = format!("{:?}", bch_spec(8, 0x11D));
    let large = format!("{:?}", bch_spec(10, 0x409));
    let code = format!(
        "{:?}",
        BinaryBchCode::construct(bch_spec(10, 0x409)).unwrap()
    );
    for text in [
        format!("{shortened:?}"),
        format!("{punctured:?}"),
        small.clone(),
        large.clone(),
        code,
    ] {
        assert!(text.len() < 500, "{} bytes: {text}", text.len());
    }
    assert_ne!(small, large);
    assert!(large.contains("1023"), "{large}");
    assert!(format!("{punctured:?}").contains("generator_rows"));
}
