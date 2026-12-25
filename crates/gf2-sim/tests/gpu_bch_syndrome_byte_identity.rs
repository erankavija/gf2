//! CPU-vs-GPU identity of the BCH syndrome evaluator and of GPU-assisted
//! decoding. `BinaryBchDecoder::compute_syndromes_batch_gpu` returns exactly the
//! `2t` CPU syndromes `S_j = sum_i r_i beta^{ij}` on DVB-T2 Short and Normal
//! frames lifted into mother-code coordinates; `correct_batch_gpu` matches
//! `correct_in_place` in outcome and corrected word on the primitive
//! narrow-sense mother codes.
//!
//! Both calls fall back to the CPU, so identity alone does not show that the
//! device worked. Each test also runs its words through [`GpuBchSyndrome`], and
//! again in a process without a visible device, where a call that takes the
//! device route reports an error and one that takes the CPU route succeeds.

#![cfg(feature = "hip")]

use gf2_coding::bch::dvb_t2::{dvb_t2_bch_code, DvbBchParams, DvbT2BchCode, FrameSize};
use gf2_coding::bch::error::BchError;
use gf2_coding::bch::spec::{BchSpec, DesignedDistance};
use gf2_coding::bch::{BchDecodeOutcome, BinaryBchCode, BinaryBchDecoder};
use gf2_coding::traits::block::{BlockCode, BlockEncoder};
use gf2_coding::CodeRate;
use gf2_core::field::extension::BinaryPrimeExt;
use gf2_core::field::resources::ResourcePolicy;
use gf2_core::field::FiniteField;
use gf2_core::gf2m::{Gf2mElement, Gf2mField};
use gf2_core::BitVec;
use gf2_kernels_hip::{BchFieldTables, GpuBchSyndrome};
use gf2_sim::test_support::SplitMix64;
use rand::RngCore;

fn below(rng: &mut SplitMix64, bound: usize) -> usize {
    (rng.next_u64() % bound as u64) as usize
}

fn inject(word: &mut BitVec, errors: usize, rng: &mut SplitMix64) {
    let mut flipped = std::collections::HashSet::new();
    while flipped.len() < errors {
        let position = below(rng, word.len());
        if flipped.insert(position) {
            word.set(position, !word.get(position));
        }
    }
}

/// The error counts of the frames of a batch: a valid word, both ends of the
/// correctable range, and two uncorrectable words.
fn error_counts(t: usize) -> [usize; 5] {
    [0, 1, t, t + 1, 2 * t + 1]
}

fn build_frame(code: &DvbT2BchCode, errors: usize, rng: &mut SplitMix64) -> BitVec {
    let mut msg = BitVec::zeros(code.k());
    for i in 0..code.k() {
        if rng.next_u64() & 1 == 1 {
            msg.set(i, true);
        }
    }
    let mut cw = code.encode(&msg).expect("a K_bch-bit message encodes");
    inject(&mut cw, errors, rng);
    cw
}

/// Writes a shortened word into the mother code's internal coordinates, where
/// coordinate `i` carries the coefficient of `x^i`; the removed coordinates
/// carry zero.
fn lift(code: &DvbT2BchCode, word: &BitVec) -> BitVec {
    let map = code.coordinate_map();
    let plan = code.mother().plan();
    let mut lifted = BitVec::zeros(code.mother().code().n());
    for derived in 0..word.len() {
        let user = map.mother_position(derived).expect("a kept coordinate");
        let internal = plan.internal_coordinate(user).expect("a mother coordinate");
        lifted.set(internal, word.get(derived));
    }
    lifted
}

/// The CPU syndromes `S_j = sum_i r_i beta^{ij}` for `j = 1..=count`.
fn cpu_syndromes(word: &BitVec, root: &Gf2mElement, count: usize) -> Vec<Gf2mElement> {
    let zero = root.field().zero();
    let mut point = root.clone();
    let mut syndromes = Vec::with_capacity(count);
    for _ in 0..count {
        let mut sum = zero.clone();
        let mut power = root.field().one();
        for index in 0..word.len() {
            if word.get(index) {
                sum = &sum + &power;
            }
            power = &power * &point;
        }
        syndromes.push(sum);
        point = &point * root;
    }
    syndromes
}

/// Set in the process that runs a test without a visible device.
const DEVICE_HIDDEN: &str = "GF2_SIM_BCH_DEVICE_HIDDEN";

fn device_hidden() -> bool {
    std::env::var_os(DEVICE_HIDDEN).is_some()
}

/// Runs `test` of this binary in a process that sees no device.
fn rerun_without_device(test: &str) {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test])
        .env("HIP_VISIBLE_DEVICES", "-1")
        .env(DEVICE_HIDDEN, "1")
        .output()
        .expect("spawn the test binary");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{test} without a device: {stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The syndromes `S_1..=S_count` of each word from the device evaluator, which
/// has no CPU fallback.
fn device_syndromes(words: &[BitVec], root: &Gf2mElement, count: usize) -> Vec<Vec<u64>> {
    let field = root.field();
    let tables = BchFieldTables::new(
        field.degree(),
        field.exp_table().expect("a tabled field").to_vec(),
        field.log_table().expect("a tabled field").to_vec(),
    );
    let points: Vec<u16> = std::iter::successors(Some(root.clone()), |point| Some(point * root))
        .take(count)
        .map(|point| u16::try_from(point.value()).unwrap())
        .collect();
    let stream: Vec<u64> = words.iter().flat_map(|w| w.words().to_vec()).collect();
    GpuBchSyndrome::new(&tables, &points, words[0].len(), words.len(), 0)
        .expect("build the device evaluator")
        .evaluate_batch(&stream, words.len())
        .expect("evaluate on the device")
        .chunks_exact(count)
        .map(|row| row.iter().map(|&value| u64::from(value)).collect())
        .collect()
}

fn run_syndrome_identity(frame_size: FrameSize, label: &str) {
    let code = dvb_t2_bch_code(frame_size, CodeRate::Rate1_2).expect("a standard configuration");
    let mother = code.mother().code();
    let t = mother.correction_radius();
    let two_t = 2 * t;
    let decoder = BinaryBchDecoder::new(mother);

    let mut rng = SplitMix64::new(0x9012_F8A0_0000_0001 ^ (label.len() as u64));
    let population =
        error_counts(t).map(|errors| lift(&code, &build_frame(&code, errors, &mut rng)));

    let evaluated = decoder.compute_syndromes_batch_gpu(&population);
    if device_hidden() {
        assert!(matches!(evaluated, Err(BchError::Device(_))), "{label}");
        return;
    }
    let gpu_syndromes = evaluated.expect("GPU syndrome batch");
    let direct = device_syndromes(&population, mother.root(), two_t);
    assert_eq!(gpu_syndromes.len(), population.len());
    for (f, frame) in population.iter().enumerate() {
        let cpu = cpu_syndromes(frame, mother.root(), two_t);
        let gpu = &gpu_syndromes[f];
        assert_eq!(gpu.len(), two_t, "{label} frame {f}: syndrome count");
        let cpu_values: Vec<u64> = cpu.iter().map(|s| s.value()).collect();
        assert_eq!(direct[f], cpu_values, "{label} frame {f}: device evaluator");
        for i in 0..two_t {
            assert_eq!(
                gpu[i].value(),
                cpu[i].value(),
                "{label} frame {f}: S_{} GPU {} != CPU {}",
                i + 1,
                gpu[i].value(),
                cpu[i].value()
            );
        }
    }
}

/// The primitive narrow-sense mother code of one DVB-T2 configuration.
fn mother_code(params: &DvbBchParams) -> BinaryBchCode {
    let field = Gf2mField::new(params.field_m, params.primitive_poly)
        .with_resources(ResourcePolicy::Prepare);
    let code = BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
        extension: BinaryPrimeExt::new(field).expect("the DVB-T2 modulus is primitive"),
        designed_distance: DesignedDistance::try_from(2 * params.t as u64 + 1)
            .expect("a positive designed distance"),
    })
    .expect("a valid primitive narrow-sense spec");
    assert_eq!(code.correction_radius(), params.t);
    assert_eq!(
        code.n() - code.k(),
        params.n - params.k,
        "the mother code carries the DVB-T2 parity structure"
    );
    code
}

/// A canonical codeword: a sum of `shifts` random shifts of the generator, and
/// therefore a multiple of it. Building one this way costs `O(shifts * deg g)`
/// instead of the `O(k * deg g)` of an explicit message multiplication.
fn random_codeword(
    length: usize,
    generator_terms: &[usize],
    shifts: usize,
    rng: &mut SplitMix64,
) -> BitVec {
    let degree = *generator_terms.last().expect("a nonzero generator");
    let mut word = BitVec::zeros(length);
    for _ in 0..shifts {
        let offset = below(rng, length - degree);
        for term in generator_terms {
            let position = offset + term;
            word.set(position, !word.get(position));
        }
    }
    word
}

fn run_outcome_identity(frame_size: FrameSize, label: &str) {
    let params = DvbBchParams::for_code(frame_size, CodeRate::Rate1_2);
    let code = mother_code(&params);
    let decoder = BinaryBchDecoder::new(&code);
    let t = code.correction_radius();

    let generator = code.generator();
    let generator_terms: Vec<usize> = (0..=generator.degree().expect("a nonzero generator"))
        .filter(|&index| generator.coeff(index).is_one())
        .collect();

    let mut rng = SplitMix64::new(0xC3CC_5226_0000_0001 ^ (label.len() as u64));
    let population: Vec<BitVec> = error_counts(t)
        .into_iter()
        .map(|errors| {
            let mut word = random_codeword(code.n(), &generator_terms, 64, &mut rng);
            inject(&mut word, errors, &mut rng);
            word
        })
        .collect();

    let mut workspace = decoder.workspace();
    let mut expected_words = population.clone();
    let expected: Vec<BchDecodeOutcome> = expected_words
        .iter_mut()
        .map(|word| {
            decoder
                .correct_in_place_with(word, &mut workspace)
                .expect("the received word has length n")
        })
        .collect();

    let mut words = population.clone();
    let decoded = decoder.correct_batch_gpu(&mut words);
    if device_hidden() {
        assert!(matches!(decoded, Err(BchError::Device(_))), "{label}");
        return;
    }
    let outcomes = decoded.expect("GPU-assisted decode batch");
    let direct = device_syndromes(&population, code.root(), 2 * t);

    assert_eq!(outcomes.len(), population.len());
    for f in 0..population.len() {
        assert_eq!(
            outcomes[f], expected[f],
            "{label} frame {f}: GPU-assisted outcome != CPU outcome"
        );
        assert_eq!(
            words[f], expected_words[f],
            "{label} frame {f}: GPU-assisted corrected word != CPU corrected word"
        );
        assert_eq!(
            direct[f].iter().all(|&value| value == 0),
            expected[f] == BchDecodeOutcome::NoErrors,
            "{label} frame {f}: device evaluator"
        );
    }

    // Both sides of the correction radius are reached, or the identity above
    // would pin only the easy arm.
    assert_eq!(outcomes[0], BchDecodeOutcome::NoErrors);
    for outcome in &outcomes[1..3] {
        assert!(matches!(outcome, BchDecodeOutcome::Corrected { .. }));
    }
    assert!(outcomes[3..].contains(&BchDecodeOutcome::Uncorrectable));
}

#[test]
fn test_gpu_bch_syndrome_short_byte_identical_to_cpu() {
    run_syndrome_identity(FrameSize::Short, "dvb-t2-short-r1/2-gf14");
    if !device_hidden() {
        rerun_without_device("test_gpu_bch_syndrome_short_byte_identical_to_cpu");
    }
}

#[test]
fn test_gpu_bch_syndrome_normal_byte_identical_to_cpu() {
    run_syndrome_identity(FrameSize::Normal, "dvb-t2-normal-r1/2-gf16");
    if !device_hidden() {
        rerun_without_device("test_gpu_bch_syndrome_normal_byte_identical_to_cpu");
    }
}

#[test]
fn test_gpu_assisted_decode_outcome_identical_to_cpu_gf14() {
    run_outcome_identity(FrameSize::Short, "mother-gf14-t12");
    if !device_hidden() {
        rerun_without_device("test_gpu_assisted_decode_outcome_identical_to_cpu_gf14");
    }
}

#[test]
fn test_gpu_assisted_decode_outcome_identical_to_cpu_gf16() {
    run_outcome_identity(FrameSize::Normal, "mother-gf16-t12");
    if !device_hidden() {
        rerun_without_device("test_gpu_assisted_decode_outcome_identical_to_cpu_gf16");
    }
}
