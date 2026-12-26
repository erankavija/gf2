//! The closed vocabularies of a simulation campaign file: what a curve
//! simulates, by the spelling the file uses.

use serde::Deserialize;

/// Defines enums with one spelling per variant, which deserialization accepts
/// and `name` returns.
macro_rules! vocabulary {
    ($(
        $(#[$meta:meta])*
        pub enum $type:ident {
            $($(#[$variant_meta:meta])* $variant:ident = $name:literal,)+
        }
    )+) => {$(
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
        pub enum $type {
            $($(#[$variant_meta])* #[serde(rename = $name)] $variant,)+
        }

        impl $type {
            /// The serialized spelling.
            #[must_use]
            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)+
                }
            }
        }
    )+};
}

vocabulary! {
    /// The code family of a curve.
    pub enum CurveType {
        /// Rate-matched 5G NR LDPC code.
        Ldpc = "ldpc",
        /// Square product code of a [`ComponentCode`].
        Product = "product",
        /// Generalized LDPC code of a [`GldpcVariant`].
        Gldpc = "gldpc",
    }

    /// The channel of a curve, with its modulation.
    pub enum ChannelKind {
        /// BPSK over AWGN.
        Awgn = "awgn",
        /// QPSK over Rician block fading.
        Rician = "rician",
    }

    /// The check-node rule of an LDPC curve, without the scale or offset that
    /// [`DecoderAlgorithm`](crate::ldpc::DecoderAlgorithm) carries.
    pub enum LdpcAlgorithm {
        /// Min-sum with scaled messages.
        NormalizedMinSum = "nms",
        /// Min-sum.
        MinSum = "min_sum",
        /// Sum-product.
        SumProduct = "sum_product",
        /// Min-sum with offset messages.
        OffsetMinSum = "offset_ms",
    }

    /// The component code of a product curve.
    pub enum ComponentCode {
        /// Extended BCH (16, 11).
        Ebch16x11 = "ebch_16_11",
        /// Extended BCH (16, 7).
        Ebch16x7 = "ebch_16_7",
        /// Extended BCH (32, 26).
        Ebch32x26 = "ebch_32_26",
        /// Extended BCH (64, 57).
        Ebch64x57 = "ebch_64_57",
        /// CRC (25, 15).
        Crc25x15 = "crc_25_15",
        /// dRM (32, 21).
        Drm32x21 = "drm_32_21",
        /// dRM (32, 21) with dynamic frozen bits.
        Drm32x21Dynamic = "drm_32_21_dynamic",
    }

    /// The code of a GLDPC curve.
    pub enum GldpcVariant {
        /// [`QcGldpcCode::lentmaier_1024`](crate::gldpc::QcGldpcCode::lentmaier_1024).
        Lentmaier1024 = "lentmaier_1024",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::de::{value, IntoDeserializer};
    use std::fmt::Debug;

    fn parse<T: for<'de> Deserialize<'de>>(spelling: &str) -> Result<T, value::Error> {
        T::deserialize(spelling.into_deserializer())
    }

    /// Asserts that `T` accepts exactly the spellings of `expected`, each for
    /// its variant, and that `name` returns them.
    fn check<T>(name: fn(T) -> &'static str, expected: &[(&str, T)])
    where
        T: for<'de> Deserialize<'de> + Copy + Debug + PartialEq,
    {
        for &(spelling, variant) in expected {
            assert_eq!(parse::<T>(spelling).unwrap(), variant);
            assert_eq!(name(variant), spelling);
        }
        // The error of an unknown value quotes it, then every accepted one.
        let error = parse::<T>("unknown").unwrap_err().to_string();
        let quoted: Vec<&str> = error.split('`').skip(1).step_by(2).collect();
        let spellings = expected.iter().map(|&(spelling, _)| spelling);
        let all: Vec<&str> = std::iter::once("unknown").chain(spellings).collect();
        assert_eq!(quoted, all);
    }

    #[test]
    fn every_spelling_parses_to_the_variant_that_it_names() {
        check(
            CurveType::name,
            &[
                ("ldpc", CurveType::Ldpc),
                ("product", CurveType::Product),
                ("gldpc", CurveType::Gldpc),
            ],
        );
        check(
            ChannelKind::name,
            &[("awgn", ChannelKind::Awgn), ("rician", ChannelKind::Rician)],
        );
        check(
            LdpcAlgorithm::name,
            &[
                ("nms", LdpcAlgorithm::NormalizedMinSum),
                ("min_sum", LdpcAlgorithm::MinSum),
                ("sum_product", LdpcAlgorithm::SumProduct),
                ("offset_ms", LdpcAlgorithm::OffsetMinSum),
            ],
        );
        check(
            ComponentCode::name,
            &[
                ("ebch_16_11", ComponentCode::Ebch16x11),
                ("ebch_16_7", ComponentCode::Ebch16x7),
                ("ebch_32_26", ComponentCode::Ebch32x26),
                ("ebch_64_57", ComponentCode::Ebch64x57),
                ("crc_25_15", ComponentCode::Crc25x15),
                ("drm_32_21", ComponentCode::Drm32x21),
                ("drm_32_21_dynamic", ComponentCode::Drm32x21Dynamic),
            ],
        );
        check(
            GldpcVariant::name,
            &[("lentmaier_1024", GldpcVariant::Lentmaier1024)],
        );
    }
}
