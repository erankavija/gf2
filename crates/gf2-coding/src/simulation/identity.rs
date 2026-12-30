//! The code, channel and decoder that stored results belong to.

use super::campaign::LdpcAlgorithm;
use crate::gldpc::GldpcDecoderConfig;
use crate::grand::{OneLineIntercept, OrbGrandConfig};
use crate::ldpc::{DecoderAlgorithm, DecoderConfig};
use crate::product::{
    ChasePyndiahConfig, ComponentEngine, ProductComponent, TurboDecoder, TurboDecoderConfig,
};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::str::FromStr;

/// The description of one part of a [`LinkIdentity`], such as
/// `nr_5g bg=2 n=1024 k=441`.
///
/// The text is nonempty printable ASCII that neither starts nor ends with a
/// space and holds no comma, semicolon, double quote or backslash, so it is
/// stored unescaped in a CSV field and a JSON string.
///
/// The decoder configurations of the library, and [`TurboDecoder`] in place of
/// its configuration, convert into the part that states every parameter which
/// affects their decisions or counters. Floating-point parameters print as the
/// shortest decimal that parses back to the value.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IdentityPart(String);

impl IdentityPart {
    pub(super) fn described(text: String) -> Self {
        text.parse()
            .expect("the library prints valid identity parts")
    }
}

impl fmt::Display for IdentityPart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for IdentityPart {
    type Err = ParseIdentityError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let allowed = |c| matches!(c, ' '..='~') && !matches!(c, ',' | ';' | '"' | '\\');
        if text.is_empty() || text.trim() != text || !text.chars().all(allowed) {
            return Err(ParseIdentityError(text.to_owned()));
        }
        Ok(Self(text.to_owned()))
    }
}

/// A text that is no [`IdentityPart`] or no [`LinkIdentity`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseIdentityError(String);

impl fmt::Display for ParseIdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} does not identify a code, channel or decoder",
            self.0
        )
    }
}

impl std::error::Error for ParseIdentityError {}

impl From<DecoderAlgorithm> for IdentityPart {
    fn from(algorithm: DecoderAlgorithm) -> Self {
        Self::described(match algorithm {
            DecoderAlgorithm::MinSum => LdpcAlgorithm::MinSum.name().to_owned(),
            DecoderAlgorithm::NormalizedMinSum(alpha) => {
                format!("{} alpha={alpha}", LdpcAlgorithm::NormalizedMinSum.name())
            }
            DecoderAlgorithm::OffsetMinSum(beta) => {
                format!("{} beta={beta}", LdpcAlgorithm::OffsetMinSum.name())
            }
            DecoderAlgorithm::SumProduct => LdpcAlgorithm::SumProduct.name().to_owned(),
        })
    }
}

/// The destructuring is exhaustive: a field added to [`DecoderConfig`] does not
/// compile until it is described here.
impl From<DecoderConfig> for IdentityPart {
    fn from(config: DecoderConfig) -> Self {
        let DecoderConfig {
            algorithm,
            early_termination,
        } = config;
        Self::described(format!(
            "{} early_termination={early_termination}",
            Self::from(algorithm)
        ))
    }
}

fn optional<T: fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| "none".to_owned(), |value| value.to_string())
}

fn schedule(values: &[f32]) -> String {
    let values: Vec<_> = values.iter().map(f32::to_string).collect();
    format!("[{}]", values.join(" "))
}

/// The part names [`TurboDecoder::engine`], the engine that decodes, which is
/// [`ComponentEngine::Bcjr`] where it replaced [`ComponentEngine::GpuBcjr`].
/// The SOGRAND parameters are stated for the engine that reads them.
impl<C: ProductComponent + Clone> From<&TurboDecoder<C>> for IdentityPart {
    fn from(decoder: &TurboDecoder<C>) -> Self {
        Self::turbo(decoder.config(), decoder.engine())
    }
}

impl IdentityPart {
    /// The turbo decoder of `config` with `engine` in place of the configured
    /// one.
    fn turbo(config: &TurboDecoderConfig, engine: ComponentEngine) -> Self {
        let TurboDecoderConfig {
            max_iterations,
            alpha,
            engine: _,
            list_size,
            max_queries,
            list_bler_threshold,
            alpha_final,
            extrinsic_clamp,
            no_early_termination,
            pyndiah_extrinsic,
        } = config;
        let engine = match engine {
            ComponentEngine::Sogrand => format!(
                "{} list_size={list_size} max_queries={max_queries} list_bler_threshold={}",
                engine.name(),
                optional(*list_bler_threshold)
            ),
            ComponentEngine::Bcjr | ComponentEngine::GpuBcjr => engine.name().to_owned(),
        };
        Self::described(format!(
            "turbo {engine} iterations={max_iterations} alpha={alpha} alpha_final={} \
             extrinsic_clamp={} early_termination={} pyndiah_extrinsic={pyndiah_extrinsic}",
            optional(*alpha_final),
            optional(*extrinsic_clamp),
            !no_early_termination,
        ))
    }
}

impl From<&ChasePyndiahConfig> for IdentityPart {
    fn from(config: &ChasePyndiahConfig) -> Self {
        let ChasePyndiahConfig {
            max_iterations,
            p,
            alpha,
            beta,
        } = config;
        Self::described(format!(
            "chase_pyndiah p={p} iterations={max_iterations} alpha={} beta={}",
            schedule(alpha),
            schedule(beta)
        ))
    }
}

impl From<&GldpcDecoderConfig> for IdentityPart {
    fn from(config: &GldpcDecoderConfig) -> Self {
        let GldpcDecoderConfig {
            component,
            alpha,
            llr_saturation,
        } = config;
        let OrbGrandConfig {
            max_queries,
            list_size,
            even_code,
            systematic,
            list_bler_stop_threshold,
            one_line_intercept,
        } = component;
        let intercept = match one_line_intercept {
            OneLineIntercept::Auto => "auto".to_owned(),
            OneLineIntercept::Basic => "basic".to_owned(),
            OneLineIntercept::Fixed(intercept) => intercept.to_string(),
        };
        Self::described(format!(
            "gldpc_bp alpha={alpha} llr_saturation={llr_saturation} list_size={list_size} \
             max_queries={max_queries} even_code={even_code} systematic={systematic} \
             list_bler_threshold={} intercept={intercept}",
            optional(*list_bler_stop_threshold),
        ))
    }
}

/// What a sweep simulates: the code, the channel with its modulation and
/// demapping, and the decoder with its parameters.
///
/// Stored results resume only under the identity that they record. Each part
/// states every choice that affects a result, with the values that the sweep
/// runs with: a decoder that was built with defaults is described by the values
/// they resolve to.
///
/// The text form, which the serde implementations use, is
/// `code=<part>;channel=<part>;decoder=<part>`, followed by
/// `;max_iterations=<n>` when an iteration cap is set.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LinkIdentity {
    code: IdentityPart,
    channel: IdentityPart,
    decoder: IdentityPart,
    max_iterations: Option<usize>,
}

impl LinkIdentity {
    /// The identity of `code` over `channel` with `decoder`, without an
    /// iteration cap.
    #[must_use]
    pub const fn new(code: IdentityPart, channel: IdentityPart, decoder: IdentityPart) -> Self {
        Self {
            code,
            channel,
            decoder,
            max_iterations: None,
        }
    }

    /// The identity of an uncoded transmission over `channel`.
    #[must_use]
    pub fn uncoded(channel: IdentityPart) -> Self {
        let part = |text: &str| IdentityPart(text.to_owned());
        Self::new(part("uncoded"), channel, part("none"))
    }

    /// This identity with the iteration cap that the caller of the decoder
    /// passes to it. The runners of [`SimulationRunner`](super::SimulationRunner)
    /// set [`SimulationConfig::max_decoder_iterations`](super::SimulationConfig::max_decoder_iterations).
    #[must_use]
    pub fn with_max_iterations(self, max_iterations: usize) -> Self {
        Self {
            max_iterations: Some(max_iterations),
            ..self
        }
    }

    fn fields(&self) -> [(&'static str, String); 4] {
        [
            ("code", self.code.to_string()),
            ("channel", self.channel.to_string()),
            ("decoder", self.decoder.to_string()),
            ("max_iterations", optional(self.max_iterations)),
        ]
    }

    /// Writes each field in which `self`, the stored identity, differs from
    /// `requested`, on a line of its own.
    ///
    /// # Errors
    ///
    /// Returns the error of the formatter.
    pub fn write_differences(&self, requested: &Self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for ((name, stored), (_, requested)) in self.fields().iter().zip(requested.fields()) {
            if *stored != requested {
                write!(
                    f,
                    "\n  {name}:\n    stored:    {stored}\n    requested: {requested}"
                )?;
            }
        }
        Ok(())
    }
}

impl fmt::Display for LinkIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            code,
            channel,
            decoder,
            max_iterations,
        } = self;
        write!(f, "code={code};channel={channel};decoder={decoder}")?;
        if let Some(cap) = max_iterations {
            write!(f, ";max_iterations={cap}")?;
        }
        Ok(())
    }
}

fn parse(text: &str) -> Option<LinkIdentity> {
    let mut fields = text.split(';');
    let mut part = |prefix: &str| -> Option<IdentityPart> {
        fields.next()?.strip_prefix(prefix)?.parse().ok()
    };
    let link = LinkIdentity::new(part("code=")?, part("channel=")?, part("decoder=")?);
    let link = match fields.next() {
        Some(cap) => {
            link.with_max_iterations(cap.strip_prefix("max_iterations=")?.parse::<usize>().ok()?)
        }
        None => link,
    };
    // Refuses further fields and other spellings of the cap.
    (link.to_string() == text).then_some(link)
}

impl FromStr for LinkIdentity {
    type Err = ParseIdentityError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        parse(text).ok_or_else(|| ParseIdentityError(text.to_owned()))
    }
}

impl Serialize for LinkIdentity {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for LinkIdentity {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(D::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(text: &str) -> IdentityPart {
        text.parse().unwrap()
    }

    #[test]
    fn the_text_form_round_trips() {
        let link = LinkIdentity::new(part("a b=1"), part("c"), part("d e=0.75"));
        let text = "code=a b=1;channel=c;decoder=d e=0.75";
        let capped = link.clone().with_max_iterations(50);
        for (link, text) in [
            (
                LinkIdentity::uncoded(part("c")),
                "code=uncoded;channel=c;decoder=none".to_owned(),
            ),
            (link, text.to_owned()),
            (capped, format!("{text};max_iterations=50")),
        ] {
            assert_eq!(link.to_string(), text);
            assert_eq!(text.parse(), Ok(link.clone()));
            let json = serde_json::to_string(&link).unwrap();
            assert_eq!(json, format!("\"{text}\""));
            assert_eq!(serde_json::from_str::<LinkIdentity>(&json).unwrap(), link);
        }
    }

    #[test]
    fn other_texts_are_refused() {
        for text in [
            "", " a", "a ", "a,b", "a;b", "a\"b", "a\\b", "a\nb", "a\tb", "é",
        ] {
            assert!(text.parse::<IdentityPart>().is_err(), "{text:?}");
        }
        for text in [
            "",
            "a",
            "code=a;channel=b",
            "code=;channel=b;decoder=c",
            "channel=b;code=a;decoder=c",
            "code=a;channel=b;decoder=c;",
            "code=a;channel=b;decoder=c;max_iterations=",
            "code=a;channel=b;decoder=c;max_iterations=+5",
            "code=a;channel=b;decoder=c;max_iterations=5;x=1",
        ] {
            assert!(text.parse::<LinkIdentity>().is_err(), "{text:?}");
        }
    }

    fn assert_distinct(parts: &[IdentityPart]) {
        let distinct: std::collections::HashSet<_> = parts.iter().collect();
        assert_eq!(distinct.len(), parts.len(), "{parts:#?}");
    }

    #[test]
    fn ldpc_parts_separate_algorithms_factors_and_stopping() {
        let nms = DecoderAlgorithm::NormalizedMinSum;
        let algorithms = [
            DecoderAlgorithm::MinSum,
            DecoderAlgorithm::SumProduct,
            nms(0.75),
            nms(0.75f32.next_up()),
            DecoderAlgorithm::OffsetMinSum(0.75),
        ];
        let parts: Vec<IdentityPart> = algorithms
            .into_iter()
            .flat_map(|a| [true, false].map(|stop| DecoderConfig::new(a, stop).into()))
            .collect();
        assert_distinct(&parts);
    }

    /// The destructuring keeps the identity complete whatever form the
    /// conversion has: an added field does not compile until a variant shows
    /// how it changes the part.
    #[test]
    fn every_decoder_config_field_changes_the_part() {
        let base = DecoderConfig::default();
        let DecoderConfig {
            algorithm,
            early_termination,
        } = base;
        assert_ne!(algorithm, DecoderAlgorithm::SumProduct);
        let variants = [
            DecoderConfig {
                algorithm: DecoderAlgorithm::SumProduct,
                ..base
            },
            DecoderConfig {
                early_termination: !early_termination,
                ..base
            },
        ];
        for variant in variants {
            assert_ne!(IdentityPart::from(variant), base.into(), "{variant:?}");
        }
    }

    #[test]
    fn turbo_parts_state_what_the_engine_reads() {
        let base = TurboDecoderConfig::default;
        let sogrand = [
            base(),
            TurboDecoderConfig {
                max_iterations: 3,
                ..base()
            },
            TurboDecoderConfig {
                alpha: 0.6,
                ..base()
            },
            TurboDecoderConfig {
                list_size: 3,
                ..base()
            },
            TurboDecoderConfig {
                max_queries: 9,
                ..base()
            },
            TurboDecoderConfig {
                list_bler_threshold: Some(1e-5),
                ..base()
            },
            TurboDecoderConfig {
                alpha_final: Some(0.5),
                ..base()
            },
            TurboDecoderConfig {
                extrinsic_clamp: Some(8.0),
                ..base()
            },
            TurboDecoderConfig {
                no_early_termination: true,
                ..base()
            },
            TurboDecoderConfig {
                pyndiah_extrinsic: true,
                ..base()
            },
        ];
        let mut parts: Vec<_> = sogrand
            .iter()
            .map(|config| IdentityPart::turbo(config, ComponentEngine::Sogrand))
            .collect();
        let bcjr = |engine, list_size| {
            let config = TurboDecoderConfig {
                list_size,
                ..base()
            };
            IdentityPart::turbo(&config, engine)
        };
        parts.push(bcjr(ComponentEngine::GpuBcjr, 4));
        parts.push(bcjr(ComponentEngine::Bcjr, 4));
        assert_distinct(&parts);
        assert_eq!(parts.last(), Some(&bcjr(ComponentEngine::Bcjr, 1)));
    }

    #[test]
    fn chase_pyndiah_and_gldpc_parts_state_their_parameters() {
        let chase = ChasePyndiahConfig::default;
        let grand = OrbGrandConfig::default;
        let gldpc = |component, alpha, llr_saturation| {
            IdentityPart::from(&GldpcDecoderConfig {
                component,
                alpha,
                llr_saturation,
            })
        };
        assert_distinct(&[
            (&chase()).into(),
            (&ChasePyndiahConfig { p: 2, ..chase() }).into(),
            (&ChasePyndiahConfig {
                max_iterations: 2,
                ..chase()
            })
                .into(),
            (&ChasePyndiahConfig {
                alpha: vec![0.1, 0.2],
                ..chase()
            })
                .into(),
            (&ChasePyndiahConfig {
                beta: vec![0.1, 0.2],
                ..chase()
            })
                .into(),
            gldpc(grand(), 0.7, 25.0),
            gldpc(grand(), 0.6, 25.0),
            gldpc(grand(), 0.7, 20.0),
            gldpc(
                OrbGrandConfig {
                    max_queries: 5,
                    ..grand()
                },
                0.7,
                25.0,
            ),
            gldpc(
                OrbGrandConfig {
                    one_line_intercept: OneLineIntercept::Basic,
                    ..grand()
                },
                0.7,
                25.0,
            ),
            gldpc(
                OrbGrandConfig {
                    one_line_intercept: OneLineIntercept::Fixed(0),
                    ..grand()
                },
                0.7,
                25.0,
            ),
        ]);
    }
}
