//! `Clone` and `Debug` of the public encoder, decoder and code types.
use gf2_coding::ldpc::{
    LayeredConfig, LayeredDecoder, LdpcCode, LdpcDecoder, LdpcEncoder, QuasiCyclicLdpc,
};
use gf2_coding::llr::Llr;
use gf2_coding::traits::block::{BlockCode, BlockEncoder, ParityCheckMatrixAccess};
use gf2_coding::EbN0Db;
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
            assert_eq!(
                clone.encode(&message).unwrap(),
                encoder.encode(&message).unwrap()
            );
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
        let codeword = encoder.encode(&message).unwrap();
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

    let decoder = ChasePyndiahDecoder::new(
        ExtendedBchComponent::ebch_16_11(),
        ChasePyndiahConfig::default(),
    );
    assert_bounded(&decoder, Some(16));

    let spec = ModemSpec::<f32>::gray_square_qam(256);
    let view_text = format!("{:?}", spec.view());
    assert!(view_text.len() < 400, "{view_text}");
    assert!(view_text.contains("256"));
    assert!(format!("{spec:?}").len() < 400);
}

fn bch_spec(m: usize) -> gf2_coding::BchSpec<gf2_core::field::extension::BinaryPrimeExt> {
    use gf2_coding::DesignedDistance;
    use gf2_core::field::extension::BinaryPrimeExt;
    use gf2_core::field::resources::ResourcePolicy;
    use gf2_core::gf2m::Gf2mField;
    use gf2_core::primitive_polys::PrimitivePolynomialDatabase;
    let polynomial = PrimitivePolynomialDatabase::standard(m).expect("a standard polynomial");
    let extension =
        BinaryPrimeExt::new(Gf2mField::new(m, polynomial).with_resources(ResourcePolicy::Prepare))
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

    let mother = LinearBlockCode::hamming(7);
    let shortened = Shortened::shorten_first(mother.clone(), 60).unwrap();
    let punctured = Punctured::new(mother, 0..40).unwrap();
    let small = format!("{:?}", bch_spec(8));
    let large = format!("{:?}", bch_spec(10));
    let code = format!("{:?}", BinaryBchCode::construct(bch_spec(10)).unwrap());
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

/// Upper bound on the `Debug` text of a type whose fixture holds thousands of
/// entries; printing the contents would exceed it many times over.
const DEBUG_BOUND: usize = 1500;

#[track_caller]
fn assert_bounded(value: &impl std::fmt::Debug, size: Option<usize>) {
    let text = format!("{value:?}");
    assert!(text.len() < DEBUG_BOUND, "{} bytes: {text}", text.len());
    if let Some(size) = size {
        assert!(text.contains(&size.to_string()), "omits {size}: {text}");
    }
}

fn hamming_11() -> (gf2_coding::LinearBlockCode, gf2_core::BitMatrix) {
    let code = gf2_coding::LinearBlockCode::hamming(11);
    let parity_check = code.parity_check_matrix().unwrap();
    (code, parity_check)
}

#[test]
fn debug_of_bch_types_is_bounded() {
    use gf2_coding::bch::dvb_t2::{dvb_t2_bch_code, DvbT2BchDecoder, FrameSize};
    use gf2_coding::bch::{
        BinaryBchDecoder, CachedMatrices, LayoutView, RootSelection, SystematicLayout,
    };
    use gf2_coding::traits::block::{BatchEncoder, BlockCode};
    use gf2_coding::{BinaryBchCode, CodeRate};

    let code = BinaryBchCode::construct(bch_spec(10)).unwrap();
    let n = code.n();
    let decoder = BinaryBchDecoder::new(&code);
    assert_bounded(&decoder, Some(n));
    assert_bounded(&decoder.workspace(), None);
    let report = decoder.decode(&BitVec::zeros(n)).unwrap();
    assert_bounded(&report, Some(n));
    let mut received = BitVec::zeros(n);
    for position in [3, 400, 900] {
        received.set(position, true);
    }
    let corrected = format!("{:?}", decoder.decode(&received).unwrap());
    assert!(corrected.contains("errors: 3"), "{corrected}");
    assert!(!corrected.contains("400"), "{corrected}");
    assert_bounded(&code.encode_workspace().unwrap(), None);
    assert_bounded(&RootSelection::Explicit(code.root().clone()), None);
    assert_bounded(&CachedMatrices::new(code.clone()), Some(n));
    assert_bounded(
        &LayoutView::new(code, SystematicLayout::MessageParityAscending),
        Some(n),
    );

    let dvb = dvb_t2_bch_code(FrameSize::Short, CodeRate::Rate1_2).unwrap();
    let dvb_decoder = DvbT2BchDecoder::new(&dvb);
    assert_bounded(&dvb_decoder, Some(BlockCode::n(&dvb)));
    assert_bounded(&dvb_decoder.workspace(), Some(16383));
    assert_bounded(&dvb.encode_workspace().unwrap(), Some(16383));
}

#[test]
fn debug_of_ldpc_types_is_bounded() {
    use gf2_coding::ldpc::density_evolution::{
        DeConfig, DeEvolution, DeOptimum, DeThreshold, Ensemble,
    };
    use gf2_coding::ldpc::encoding::{EncodingCache, RuEncodingMatrices};
    use gf2_coding::ldpc::nr_5g::{Nr5gRateMatchedBatchDecoder, Nr5gRateMatchedDecoder};
    use gf2_coding::ldpc::{
        DecodedWord, DecoderAlgorithm, DecoderConfig, EdgeLayout, LdpcBatchDecoder, QcCirculant,
        QcDecoder,
    };
    use gf2_coding::pooled::PooledBatchDecoder;
    use gf2_coding::traits::block::BatchEncoder;
    use gf2_coding::CodeRate;

    let nr = LdpcCode::nr_5g(2, 32);
    let n = nr.n();
    assert_bounded(
        &LdpcBatchDecoder::new(
            nr.clone(),
            DecoderConfig::default(),
            20,
            DecodedWord::Codeword,
        ),
        Some(n),
    );
    assert_bounded(
        &QcCirculant::new(0, 0, 5).with_masked_rows((0..4000).collect()),
        Some(4000),
    );
    assert_bounded(&QuasiCyclicLdpc::nr_5g(2, 384), Some(384));
    assert_bounded(
        &QcDecoder::new(&nr, DecoderConfig::default()).unwrap(),
        Some(32),
    );
    assert_bounded(&EdgeLayout::from_parity_check(nr.tanner_matrix()), Some(n));
    assert_bounded(&nr.encode_workspace().unwrap(), Some(n));
    let dvb = LdpcCode::dvb_t2_short(CodeRate::Rate1_2);
    assert_bounded(&dvb.encode_workspace().unwrap(), Some(dvb.m()));
    let cache = EncodingCache::new();
    cache.get_or_compute(nr.tanner_matrix()).unwrap();
    assert_bounded(&cache, None);
    let ru = RuEncodingMatrices::preprocess(nr.tanner_matrix()).unwrap();
    assert_bounded(&ru, Some(n));
    assert_bounded(&ru.encode_workspace().unwrap(), Some(n));
    assert_bounded(
        &PooledBatchDecoder::new(|| LdpcDecoder::new(nr.clone())),
        Some(n),
    );

    let rm = QuasiCyclicLdpc::nr_5g_rate_matched(2, 2048, 1024);
    assert_bounded(&rm, Some(2048));
    assert_bounded(&Nr5gRateMatchedDecoder::new(rm.clone()), Some(2048));
    assert_bounded(
        &Nr5gRateMatchedBatchDecoder::new(rm, DecoderAlgorithm::MinSum, 20),
        Some(2048),
    );

    assert_bounded(
        &DeConfig::dvb_t2(1024, 8, 0.01, [EbN0Db(-4.0), EbN0Db(8.0)]),
        Some(1024),
    );
    let evolution = DeEvolution {
        bit_error_probability: 0.0,
        variable_bit_error_probabilities: vec![0.0; 4000],
        error_history: vec![0.1; 3000],
        reached_target: false,
        variable_to_check: vec![vec![0.0; 2500]; 3],
        check_to_variable: vec![vec![0.0; 2500]; 3],
    };
    assert_bounded(&evolution, None);
    let text = format!("{evolution:?}");
    for field in [
        "iterations: 3000",
        "variable_types: 4000",
        "edge_types: 3",
        "population_width: 2500",
    ] {
        assert!(text.contains(field), "omits {field}: {text}");
    }
    let threshold = DeThreshold {
        factor: 0.5,
        failing_eb_n0_db: EbN0Db(1.0),
        passing_eb_n0_db: EbN0Db(1.1),
    };
    let optimum = DeOptimum {
        optimal: threshold,
        per_factor: vec![threshold; 4000],
    };
    assert_bounded(&optimum, Some(4000));
    let degrees: Vec<(usize, f64)> = (2..=60).map(|d| (d, 1.0)).collect();
    let ensemble = Ensemble::degree_distributions(&degrees, &[(80, 1.0)]).unwrap();
    assert_bounded(&ensemble, None);
    let text = format!("{ensemble:?}");
    for field in ["variable_types: 59", "edge_types: 1"] {
        assert!(text.contains(field), "omits {field}: {text}");
    }
}

#[test]
fn debug_of_dvb_t2_chain_types_is_bounded() {
    use gf2_coding::ldpc::dvb_t2::concat::{ConcatError, DvbT2Concat, DvbT2ConcatBatchDecoder};
    use gf2_coding::ldpc::dvb_t2::{
        DvbT2CellDemux, DvbT2CellMapper, DvbT2Modcod, DvbT2Modulation, FrameSize,
    };
    use gf2_coding::CodeRate;

    let modcod = DvbT2Modcod::new(FrameSize::Short, CodeRate::Rate1_2, DvbT2Modulation::Qam64);
    assert_bounded(&DvbT2CellDemux::new(modcod), Some(16200));
    assert_bounded(&DvbT2CellMapper::new(modcod), Some(16200));
    let codec = DvbT2Concat::new(FrameSize::Short, CodeRate::Rate1_2).unwrap();
    assert_bounded(&codec, Some(16200));
    assert_bounded(&DvbT2ConcatBatchDecoder::new(&codec), Some(16200));
    assert_bounded(
        &ConcatError::LdpcDecodeFailed {
            bbframe: BitVec::zeros(7032),
            iterations: 50,
        },
        Some(7032),
    );
}

#[test]
fn debug_of_codes_channels_and_grand_is_bounded() {
    use gf2_coding::bcjr::BcjrDecoder;
    use gf2_coding::fading::BitInterleaver;
    use gf2_coding::gldpc::{BchComponentCode, GldpcDecoder, QcGldpcCode};
    use gf2_coding::grand::{
        OrbGrand, OrbGrandConfig, OrbGrandResult, ScoredCodeword, SisoResult, SoGrand,
    };
    use gf2_coding::llr::ReliabilityPermutation;
    use gf2_coding::{ConvolutionalDecoder, SyndromeTableDecoder};

    let (code, h) = hamming_11();
    assert_bounded(&code, Some(2047));
    assert_bounded(&SyndromeTableDecoder::new(code), Some(2047));
    assert_bounded(&BcjrDecoder::new(&h), Some(2047));
    assert_bounded(
        &ConvolutionalDecoder::new(15, vec![0o54473, 0o77561]),
        Some(16384),
    );
    assert_bounded(&BitInterleaver::new(4000, 7), Some(4000));
    assert_bounded(
        &ReliabilityPermutation::from_magnitudes(&vec![1.0f32; 4000]),
        Some(4000),
    );
    assert_bounded(&BchComponentCode::new(1023, 1013, 1), Some(1023));
    assert_bounded(&QcGldpcCode::lentmaier_1024(), Some(1024));
    assert_bounded(
        &GldpcDecoder::new(QcGldpcCode::lentmaier_1024()),
        Some(1024),
    );

    assert_bounded(
        &OrbGrand::new(h.clone(), OrbGrandConfig::default()),
        Some(2047),
    );
    assert_bounded(
        &SoGrand::new(OrbGrand::new(h, OrbGrandConfig::default())),
        Some(2047),
    );
    let scored = ScoredCodeword {
        codeword: BitVec::zeros(4000),
        noise_log_probability: -1.0,
        noise_weight: 0,
    };
    assert_bounded(&scored, Some(4000));
    let result = OrbGrandResult {
        hard_decision: BitVec::zeros(4000),
        codewords: vec![scored; 3],
        query_count: 0,
        cumulative_log_probability: 0.0,
        log_parity_cap: 0.0,
        even_code: false,
    };
    assert_bounded(&result, Some(4000));
    let siso = SisoResult {
        app_llrs: vec![Llr::new(1.0); 4000],
        extrinsic_llrs: vec![Llr::new(1.0); 4000],
        list_bler_prediction: 0.0,
        query_count: 0,
    };
    assert_bounded(&siso, Some(4000));
    assert_bounded(
        &gf2_coding::DecoderResult::new(BitVec::zeros(4000), 1, true, true),
        Some(4000),
    );
}

#[test]
fn debug_of_modem_types_is_bounded() {
    use gf2_coding::modem::analysis::Histogram;
    use gf2_coding::modem::{
        DemapInput, DemapMethod, FastGrayQamDemapper, GrayQamMapper, ModemChannelAdapter,
        ModemSpec, ReferenceMapper, ReferenceSoftDemapper, SymbolPoint,
    };
    use std::num::NonZeroUsize;

    let spec = || ModemSpec::<f32>::gray_square_qam(256);
    assert_bounded(
        &Histogram::new(-20.0, 20.0, NonZeroUsize::new(4096).unwrap()),
        Some(4096),
    );
    assert_bounded(
        &ModemChannelAdapter::new(
            GrayQamMapper::from_preset_order(256),
            FastGrayQamDemapper::new(spec()),
            DemapMethod::MaxLog,
        ),
        Some(256),
    );
    assert_bounded(
        &ModemSpec::<f32>::builder()
            .bits_per_symbol(12)
            .points(vec![SymbolPoint::new(0.0f32, 0.0); 4096]),
        Some(4096),
    );
    let v = vec![0.0f32; 4000];
    let input = DemapInput {
        rx_i: &v,
        rx_q: &v,
        gain_i: None,
        gain_q: None,
        noise_var: &v,
        method: DemapMethod::MaxLog,
    };
    assert_bounded(&input, Some(4000));
    assert_bounded(&FastGrayQamDemapper::new(spec()), Some(256));
    assert_bounded(&GrayQamMapper::<f32>::from_preset_order(256), Some(256));
    assert_bounded(&ReferenceSoftDemapper::new(spec()), Some(256));
    assert_bounded(&ReferenceMapper::new(spec()), Some(256));
    assert_bounded(&spec().capabilities(), None);
}

struct RowSpaceSemantics;

impl gf2_coding::osd::OsdSemantics for RowSpaceSemantics {
    fn reprocessed_columns(&self) -> gf2_coding::osd::ReprocessedColumns {
        gf2_coding::osd::ReprocessedColumns::Basis
    }

    fn base_candidate(&self, basis: &gf2_coding::osd::MostReliableBasis) -> BitVec {
        let elimination = basis.elimination();
        let mut message = BitVec::zeros(elimination.reduced.rows());
        for (row, &col) in elimination.selected_cols.iter().enumerate() {
            message.set(row, basis.reference().get(col));
        }
        elimination.reduced.matvec_transpose(&message)
    }

    fn position_deltas(&self, basis: &gf2_coding::osd::MostReliableBasis) -> Vec<BitVec> {
        (0..basis.elimination().rank)
            .map(|row| basis.elimination().reduced.row_as_bitvec(row))
            .collect()
    }

    fn accepts(&self, _candidate: &BitVec) -> bool {
        true
    }
}

#[test]
fn debug_of_osd_types_is_bounded() {
    use gf2_coding::osd::{
        reprocess, BpOsdDecoder, ColumnPreference, GeneratorMatrixOsdDecoder, MostReliableBasis,
        OsdComplexityPolicy, OsdConfig, PatternControl, PatternEnumerator, PatternSegmentation,
        SyndromeOsdCorrector,
    };
    use gf2_coding::LinearBlockCode;
    use gf2_core::BitMatrix;

    let (_, h) = hamming_11();
    let magnitudes: Vec<f32> = (0..2047).map(|i| i as f32).collect();
    let basis = MostReliableBasis::build(
        &h,
        &magnitudes,
        &BitVec::zeros(2047),
        None,
        ColumnPreference::MostReliableFirst,
    )
    .unwrap();
    assert_bounded(&basis, Some(2047));
    let text = format!("{basis:?}");
    for field in ["rows: 11", "cols: 2047"] {
        assert!(text.contains(field), "omits {field}: {text}");
    }
    let outcome = reprocess(&basis, &RowSpaceSemantics, OsdConfig::new(1), None).unwrap();
    assert_bounded(&outcome, Some(2047));
    assert_bounded(outcome.work(), Some(11));

    let mut generator = BitMatrix::zeros(8, 2048);
    for c in 0..2048 {
        generator.set(c % 8, c, true);
    }
    let wide = LinearBlockCode::new_systematic(generator, None);
    let osd = GeneratorMatrixOsdDecoder::new(wide, OsdConfig::new(1));
    assert_bounded(&osd, Some(2048));
    let mut llrs = vec![Llr::new(1.0); 2048];
    llrs[5] = Llr::new(-0.1);
    let decoded = osd.decode(&llrs).unwrap();
    assert_bounded(&decoded, Some(2048));
    let candidate = format!("{:?}", decoded.candidate().unwrap());
    assert!(candidate.contains("pattern_weight: "), "{candidate}");

    // Order 60 gives 61 weight segments; the cap keeps the run short.
    let config = OsdConfig::new(60).with_candidate_cap(Some(16));
    assert_bounded(&PatternEnumerator::new(60, config).unwrap(), Some(60));
    // An uncapped order-12 run over 12 positions visits all 13 segments.
    assert_bounded(
        &PatternEnumerator::new(12, OsdConfig::new(12))
            .unwrap()
            .run(None, |_, _| PatternControl::Continue),
        Some(13),
    );
    assert_bounded(
        &PatternSegmentation::new(60, OsdConfig::new(60)).unwrap(),
        Some(61),
    );
    assert_bounded(
        &OsdComplexityPolicy::new(60, OsdConfig::new(60)).unwrap(),
        Some(61),
    );

    let corrector = SyndromeOsdCorrector::new(h, OsdConfig::new(1));
    assert_bounded(&corrector, Some(2047));
    let corrected = corrector
        .correct(&BitVec::zeros(2047), &vec![Llr::new(1.0); 2047])
        .unwrap();
    assert_bounded(&corrected, Some(2047));
    assert_bounded(corrected.outcome(), Some(2047));
    assert_bounded(corrected.candidate().unwrap(), Some(2047));

    let nr = LdpcCode::nr_5g(2, 32);
    let mut bp_osd = BpOsdDecoder::new(nr.clone(), OsdConfig::new(1));
    let result = bp_osd.decode(&vec![Llr::new(4.0); nr.n()], 20).unwrap();
    assert_bounded(&result, Some(nr.n()));
    assert_bounded(&bp_osd, Some(nr.n()));
}

#[test]
fn debug_of_erased_product_and_transform_types_is_bounded() {
    use gf2_coding::product::{
        ExtendedBchComponent, TurboDecoder, TurboDecoderConfig, TurboDecoderResult,
    };
    use gf2_coding::traits::{
        ErasedBlockCode, ErasedBlockEncoder, ErasedGeneratorMatrixAccess, ErasedMatrix,
        ErasedParityCheckMatrixAccess, ErasedSymbols,
    };
    use gf2_coding::transform::Extended;
    use gf2_coding::tuning::CodingTuning;

    let (code, _) = hamming_11();
    assert_bounded(&ErasedSymbols::new(&code, BitVec::zeros(2047)), Some(2047));
    let matrix = ErasedMatrix::new(&code, code.generator().clone());
    assert_bounded(&matrix, Some(2036));
    assert_bounded(&matrix, Some(2047));
    assert_bounded(&ErasedBlockCode::new(code.clone()), Some(2047));
    assert_bounded(&ErasedBlockEncoder::new(code.clone()), Some(2047));
    assert_bounded(&ErasedGeneratorMatrixAccess::new(code.clone()), Some(2047));
    assert_bounded(
        &ErasedParityCheckMatrixAccess::new(code.clone()),
        Some(2047),
    );
    assert_bounded(&Extended::new(code).unwrap(), Some(2047));

    let component = ExtendedBchComponent::ebch_64_57();
    assert_bounded(&component, Some(63));
    assert_bounded(
        &TurboDecoder::new(component, TurboDecoderConfig::default()),
        Some(64),
    );
    let turbo_result = TurboDecoderResult {
        decoded_bits: BitVec::zeros(4000),
        iterations: 1,
        converged: true,
        total_queries: 0,
        queries_per_bit: 0.0,
    };
    assert_bounded(&turbo_result, Some(4000));
    assert_bounded(&CodingTuning::CONSERVATIVE, None);
}

#[test]
fn debug_of_simulation_results_is_bounded() {
    use gf2_coding::simulation::{SimulationResult, SimulationResults};

    let results = SimulationResults {
        points: (0..4000)
            .map(|i| {
                SimulationResult::from_coded_counts(
                    EbN0Db(f64::from(i) * 0.01),
                    1000,
                    1,
                    10,
                    1,
                    0,
                    0,
                )
            })
            .collect(),
    };
    assert_bounded(&results, Some(4000));
}
