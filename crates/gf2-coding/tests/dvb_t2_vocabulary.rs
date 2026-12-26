//! The canonical fraction and names of the DVB-T2 code rates and modulations.

use gf2_coding::ldpc::dvb_t2::DvbT2Modulation;
use gf2_coding::CodeRate;

#[test]
fn every_code_rate_has_its_fraction_and_slash_name() {
    for (rate, fraction, name) in [
        (CodeRate::Rate1_2, 0.5_f64, "1/2"),
        (CodeRate::Rate3_5, 3.0 / 5.0, "3/5"),
        (CodeRate::Rate2_3, 2.0 / 3.0, "2/3"),
        (CodeRate::Rate3_4, 0.75, "3/4"),
        (CodeRate::Rate4_5, 4.0 / 5.0, "4/5"),
        (CodeRate::Rate5_6, 5.0 / 6.0, "5/6"),
    ] {
        assert_eq!(rate.fraction().to_bits(), fraction.to_bits(), "{rate:?}");
        assert_eq!(rate.to_string(), name);
    }
}

#[test]
fn every_modulation_has_its_constellation_name() {
    for (modulation, name) in [
        (DvbT2Modulation::Qpsk, "QPSK"),
        (DvbT2Modulation::Qam16, "16-QAM"),
        (DvbT2Modulation::Qam64, "64-QAM"),
        (DvbT2Modulation::Qam256, "256-QAM"),
    ] {
        assert_eq!(modulation.to_string(), name);
    }
}
