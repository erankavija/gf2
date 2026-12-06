//! `BlockCode` dimensions and `rate()` for one configuration of each public
//! gf2-coding type with packed binary block encoding
//! (@/issue/c4d9932c).

use gf2_coding::bch::encode::{LayoutView, SystematicLayout};
use gf2_coding::bch::spec::{BchSpec, BinaryBchCode, DesignedDistance};
use gf2_coding::bch::CodeRate;
use gf2_coding::crc::CrcCode;
use gf2_coding::drm::DrmCode;
use gf2_coding::dvb_t2_bicm_harness::BicmFecEncoder;
use gf2_coding::gldpc::QcGldpcCode;
use gf2_coding::ldpc::dvb_t2::{concat::DvbT2Concat, FrameSize};
use gf2_coding::ldpc::nr_5g::Nr5gRateMatchedCode;
use gf2_coding::ldpc::{LdpcCode, LdpcEncoder, QuasiCyclicLdpc};
use gf2_coding::linear::LinearBlockCode;
use gf2_coding::product::{ExtendedBchComponent, ProductCode};
use gf2_coding::traits::block::conformance;
use gf2_coding::traits::block::{
    BinaryBlockCode, BinaryGeneratorMatrixAccess, BinaryParityCheckMatrixAccess, BlockCode,
    BlockEncoder,
};
use gf2_coding::traits::{ErasedBlockEncoder, ErasedSymbols};
use gf2_coding::transform::{Extended, Punctured, Shortened};
use gf2_coding::{CodeCapability, CodeError};
use gf2_core::field::extension::BinaryPrimeExt;
use gf2_core::{BitMatrix, BitVec};

fn assert_binary_shape<C>(code: &C, n: usize, k: usize)
where
    C: BinaryBlockCode + BlockEncoder,
{
    assert_eq!(BlockCode::n(code), n);
    assert_eq!(BlockCode::k(code), k);

    conformance::block_encoder_contract(code, &BitVec::random_seeded(k, 42));
}

fn assert_binary_matrices<C>(code: &C)
where
    C: BinaryGeneratorMatrixAccess + BinaryParityCheckMatrixAccess,
{
    conformance::generator_matrix_contract(code);
    conformance::parity_check_matrix_contract(code);
    let g = code.generator_matrix().unwrap();
    let h = code.parity_check_matrix().unwrap();
    assert_eq!(h.rows(), code.redundancy());
    assert_eq!(gf2_core::alg::rref::rref(&h, false).rank, h.rows());
    assert_eq!(&g * &h.transpose(), BitMatrix::zeros(code.k(), h.rows()));
}

fn small_binary_code() -> LinearBlockCode {
    let mut generator = BitMatrix::zeros(2, 4);
    generator.set(0, 0, true);
    generator.set(0, 2, true);
    generator.set(1, 1, true);
    generator.set(1, 2, true);
    generator.set(1, 3, true);
    LinearBlockCode::new_systematic(generator, None)
}

fn binary_bch_15_7() -> BinaryBchCode {
    let extension = BinaryPrimeExt::new(gf2_core::gf2m::Gf2mField::new(4, 0b10011))
        .expect("the degree-four binary extension is valid");
    BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
        extension,
        designed_distance: DesignedDistance::try_from(5).expect("distance is positive"),
    })
    .expect("the primitive narrow-sense BCH(15, 7) code is valid")
}

#[test]
fn extended_bch_component_has_canonical_dimensions_and_rate() {
    let code = ExtendedBchComponent::ebch_16_11();

    assert_binary_shape(&code, 16, 11);
    assert_eq!(code.rate(), 11.0 / 16.0);
}

#[test]
fn linear_block_code_has_canonical_dimensions_and_rate() {
    let code = small_binary_code();

    assert_binary_shape(&code, 4, 2);
    assert_eq!(code.rate(), 2.0 / 4.0);
}

#[test]
fn ldpc_encoder_has_canonical_dimensions_and_rate() {
    let code = LdpcCode::from_edges(1, 3, &[(0, 0), (0, 1)]);
    assert_binary_matrices(&code);
    let encoder = LdpcEncoder::new(code.clone());
    let generator =
        gf2_coding::traits::block::GeneratorMatrixAccess::generator_matrix(&code).unwrap();
    for row in 0..code.k() {
        let mut basis = BitVec::zeros(code.k());
        basis.set(row, true);
        assert_eq!(
            encoder.encode(&basis).unwrap(),
            generator.row_as_bitvec(row)
        );
    }

    assert_binary_shape(&encoder, 3, 2);
    assert_eq!(encoder.rate(), 2.0 / 3.0);
}

#[test]
fn bch_code_has_canonical_dimensions_and_rate() {
    let code = binary_bch_15_7();

    assert_binary_shape(&code, 15, 7);
    assert_eq!(code.rate(), 7.0 / 15.0);
}

#[test]
fn layout_view_has_canonical_dimensions_and_rate() {
    let code = LayoutView::new(binary_bch_15_7(), SystematicLayout::MessageParityDescending);

    assert_binary_shape(&code, 15, 7);
    assert_eq!(code.rate(), 7.0 / 15.0);
}

#[test]
fn extended_code_has_canonical_dimensions_and_rate() {
    let code = Extended::new(small_binary_code()).expect("the extended code fits in memory");

    assert_binary_shape(&code, 5, 2);
    assert_eq!(code.rate(), 2.0 / 5.0);
}

#[test]
fn shortened_code_has_canonical_dimensions_and_rate() {
    let code = Shortened::new(small_binary_code(), [0]).expect("the shortening is valid");

    assert_binary_shape(&code, 3, 1);
    assert_eq!(code.rate(), 1.0 / 3.0);
}

#[test]
fn punctured_code_has_canonical_dimensions_and_rate() {
    let code = Punctured::new(small_binary_code(), [3]).expect("the puncturing is valid");

    assert_binary_shape(&code, 3, 2);
    assert_eq!(code.rate(), 2.0 / 3.0);
}

#[test]
fn product_code_has_canonical_dimensions_and_rate() {
    let code = ProductCode::new(ExtendedBchComponent::ebch_16_11());

    assert_binary_shape(&code, 16 * 16, 11 * 11);
    assert_eq!(code.rate(), 121.0 / 256.0);
}

#[test]
fn qc_gldpc_code_has_canonical_dimensions_and_rate() {
    let code = QcGldpcCode::lentmaier_1024();

    assert_binary_shape(&code, 1024, 646);
    assert_eq!(code.rate(), 646.0 / 1024.0);
    assert_binary_matrices(&code);
    let small = QcGldpcCode::lentmaier(7, 4, 1);
    conformance::generator_rows_encode_basis(&small, &gf2_core::gfp::Fp::new(1));
}

#[test]
fn nr_5g_rate_matched_code_has_canonical_dimensions_and_rate() {
    let code: Nr5gRateMatchedCode = QuasiCyclicLdpc::nr_5g_rate_matched(2, 256, 121);

    assert_binary_shape(&code, 256, 121);
    assert_eq!(code.rate(), 121.0 / 256.0);
}

#[test]
fn drm_code_has_canonical_dimensions_and_rate() {
    let code = DrmCode::drm_32_21();

    assert_binary_shape(&code, 32, 21);
    assert_binary_matrices(&code);
    conformance::generator_rows_encode_basis(&code, &gf2_core::gfp::Fp::new(1));
    assert_eq!(code.rate(), 21.0 / 32.0);
}

#[test]
fn crc_code_has_canonical_dimensions_and_rate() {
    let code = CrcCode::crc_25_15();

    assert_binary_shape(&code, 25, 15);
    assert_binary_matrices(&code);
    conformance::generator_rows_encode_basis(&code, &gf2_core::gfp::Fp::new(1));
    assert_eq!(code.rate(), 15.0 / 25.0);
}

#[test]
fn bicm_fec_encoder_has_canonical_dimensions_and_rate() {
    let concat = DvbT2Concat::new(FrameSize::Short, CodeRate::Rate1_2)
        .expect("the short-frame rate-1/2 DVB-T2 configuration is supported");
    let code = BicmFecEncoder::new(concat);

    assert_binary_shape(&code, 16_200, 7_032);
    assert_eq!(code.rate(), 7_032.0 / 16_200.0);
    conformance::block_encoder_contract(&code.concat, &BitVec::random_seeded(code.k(), 42));

    let message = BitVec::random_seeded(code.k(), 43);
    let expected = code.encode(&message).unwrap();
    let input = ErasedSymbols::new(&code, message);
    let encoder = ErasedBlockEncoder::new(code);
    let output = encoder.encode(&input).unwrap();
    let code = encoder.code().downcast_ref::<BicmFecEncoder>().unwrap();
    assert_eq!(output.downcast_ref(code).unwrap(), &expected);
}

#[test]
fn dependent_ldpc_checks_are_available_to_the_decoder() {
    use gf2_coding::traits::block::ParityCheckMatrixAccess;

    let code = LdpcCode::from_edges(2, 4, &[(0, 0), (0, 2), (1, 0), (1, 2)]);
    assert_eq!(code.tanner_matrix().rows(), 2);
    conformance::parity_check_matrix_contract(&code);
    assert_eq!(
        code.parity_check_matrix(),
        Err(CodeError::CapabilityUnavailable {
            capability: CodeCapability::ParityCheckMatrix,
        })
    );
}

#[test]
fn overdetermined_ldpc_checks_materialize_an_independent_basis() {
    let code = LdpcCode::from_edges(3, 2, &[(0, 0), (1, 1), (2, 0), (2, 1)]);
    assert_eq!(code.tanner_matrix().rows(), 3);
    assert_binary_matrices(&code);
}
