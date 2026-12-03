//! Canonical block-code form for `ProductCode`, `QcGldpcCode`,
//! `Nr5gRateMatchedCode`, `DrmCode`, `CrcCode`, and `BicmFecEncoder`, the
//! public legacy `BlockEncoder` implementations covered by @/issue/c4d9932c.

use gf2_coding::bch::CodeRate;
use gf2_coding::crc::CrcCode;
use gf2_coding::drm::DrmCode;
use gf2_coding::dvb_t2_bicm_harness::BicmFecEncoder;
use gf2_coding::gldpc::QcGldpcCode;
use gf2_coding::ldpc::dvb_t2::{concat::DvbT2Concat, FrameSize};
use gf2_coding::ldpc::nr_5g::Nr5gRateMatchedCode;
use gf2_coding::ldpc::QuasiCyclicLdpc;
use gf2_coding::product::{ExtendedBchComponent, ProductCode};
use gf2_coding::traits::block::BlockCode;
use gf2_core::gfp::Fp;
use gf2_core::BitVec;

fn assert_binary_shape<C>(code: &C, n: usize, k: usize)
where
    C: BlockCode<Symbol = Fp<2>, Symbols = BitVec>,
{
    assert_eq!(BlockCode::n(code), n);
    assert_eq!(BlockCode::k(code), k);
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
    assert_eq!(code.rate(), 21.0 / 32.0);
}

#[test]
fn crc_code_has_canonical_dimensions_and_rate() {
    let code = CrcCode::crc_25_15();

    assert_binary_shape(&code, 25, 15);
    assert_eq!(code.rate(), 15.0 / 25.0);
}

#[test]
fn bicm_fec_encoder_has_canonical_dimensions_and_rate() {
    let concat = DvbT2Concat::new(FrameSize::Short, CodeRate::Rate1_2)
        .expect("the short-frame rate-1/2 DVB-T2 configuration is supported");
    let code = BicmFecEncoder::new(concat);

    assert_binary_shape(&code, 16_200, 7_032);
    assert_eq!(code.rate(), 7_032.0 / 16_200.0);
}
