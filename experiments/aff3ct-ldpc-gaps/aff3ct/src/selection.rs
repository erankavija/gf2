//! The AFF3CT decoder an arm selects, the combinations the harness refuses,
//! and the one inventory of candidates the comparison script and the tests
//! read.

use aff3ct_ldpc_gaps::arm::{
    ArmSettings, DecoderCase, Normalization, NormalizationKind, Precision, Schedule, Stopping,
    StoppingKind,
};
use aff3ct_ldpc_gaps::batch::corpus_layered_factor;
use aff3ct_ldpc_gaps::fast::{Candidate, NORMALIZATION};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fmt;

/// AFF3CT's belief-propagation decoders by message schedule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Flooding,
    HorizontalLayered,
    VerticalLayered,
    /// The inter-frame horizontal-layered decoder with a built-in offset and
    /// normalized min-sum rule, which AFF3CT's factory calls legacy.
    LegacyLayered,
}

/// Pairwise check-node operator of approximate min-star.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MinStar {
    /// Plain minimum: min-sum decisions from the min-star kernel.
    Min,
    /// Minimum with a piecewise-linear correction.
    Linear,
    /// Minimum with the exact correction.
    Exact,
}

/// Check-node update rule.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rule {
    MinSum,
    /// Normalized min-sum with its factor.
    Normalized(f32),
    /// Offset min-sum with its offset in natural-log LLR units.
    Offset(f32),
    MinStar(MinStar),
    SumProduct,
    /// Sum-product computed on logarithms.
    LogSumProduct,
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MinSum => f.write_str("ms"),
            Self::Normalized(factor) => write!(f, "nms-{factor}"),
            Self::Offset(offset) => write!(f, "oms-{offset}"),
            Self::MinStar(MinStar::Min) => f.write_str("ams-min"),
            Self::MinStar(MinStar::Linear) => f.write_str("ams-minl"),
            Self::MinStar(MinStar::Exact) => f.write_str("ams-mins"),
            Self::SumProduct => f.write_str("spa"),
            Self::LogSumProduct => f.write_str("lspa"),
        }
    }
}

impl Rule {
    fn parse(text: &str) -> Result<Self, String> {
        let parameter = |value: &str| {
            value
                .parse()
                .map_err(|_| format!("the rule {text} has no numeric parameter"))
        };
        match text {
            "ms" => Ok(Self::MinSum),
            "ams-min" => Ok(Self::MinStar(MinStar::Min)),
            "ams-minl" => Ok(Self::MinStar(MinStar::Linear)),
            "ams-mins" => Ok(Self::MinStar(MinStar::Exact)),
            "spa" => Ok(Self::SumProduct),
            "lspa" => Ok(Self::LogSumProduct),
            _ => match text.split_once('-') {
                Some(("nms", factor)) => parameter(factor).map(Self::Normalized),
                Some(("oms", offset)) => parameter(offset).map(Self::Offset),
                _ => Err(format!("no AFF3CT update rule {text}")),
            },
        }
    }
}

/// The kebab-case name serde gives a unit variant.
fn token<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => name,
        other => unreachable!("a unit variant serializes to its name, not {other:?}"),
    }
}

fn from_token<T: DeserializeOwned>(text: &str, what: &str) -> Result<T, String> {
    serde_json::from_value(text.into()).map_err(|_| format!("no {what} {text}"))
}

/// LLR width in bits.
#[must_use]
pub fn bits(precision: Precision) -> i32 {
    match precision {
        Precision::I8 => 8,
        Precision::I16 => 16,
        Precision::F32 => 32,
        Precision::F64 => 64,
    }
}

/// LLR type of a decoder. A fixed-point one carries the scale of its
/// quantizer: an LLR becomes `round(llr * scale)`, saturated at the limit of
/// [`Self::quantizer`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Format {
    I8(f32),
    I16(f32),
    F32,
    F64,
}

impl Format {
    #[must_use]
    pub fn precision(self) -> Precision {
        match self {
            Self::I8(_) => Precision::I8,
            Self::I16(_) => Precision::I16,
            Self::F32 => Precision::F32,
            Self::F64 => Precision::F64,
        }
    }

    /// The fixed-point quantizer `(scale, limit)`: `i8` takes six bits and
    /// `i16` fourteen; floating point takes LLRs unchanged.
    #[must_use]
    pub fn quantizer(self) -> Option<(f32, f32)> {
        match self {
            Self::I8(scale) => Some((scale, 31.0)),
            Self::I16(scale) => Some((scale, 8191.0)),
            Self::F32 | Self::F64 => None,
        }
    }

    /// The largest value a fixed-point message holds. AFF3CT converts the
    /// offset to the message type.
    fn largest_message(self) -> Option<f32> {
        match self {
            Self::I8(_) => Some(f32::from(i8::MAX)),
            Self::I16(_) => Some(f32::from(i16::MAX)),
            Self::F32 | Self::F64 => None,
        }
    }

    /// Parses the [`fmt::Display`] form, such as `f32` or `i8q0.5`.
    fn parse(text: &str) -> Result<Self, String> {
        let bad = || format!("no AFF3CT precision {text}");
        match text.split_once('q') {
            None => match text {
                "f32" => Ok(Self::F32),
                "f64" => Ok(Self::F64),
                _ => Err(bad()),
            },
            Some((width, scale)) => {
                let scale = scale.parse().map_err(|_| bad())?;
                match width {
                    "i8" => Ok(Self::I8(scale)),
                    "i16" => Ok(Self::I16(scale)),
                    _ => Err(bad()),
                }
            }
        }
    }
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&token(&self.precision()))?;
        match self.quantizer() {
            Some((scale, _)) => write!(f, "q{scale}"),
            None => Ok(()),
        }
    }
}

/// The names AFF3CT's decoder factory takes.
pub(crate) struct FactoryNames {
    pub kind: &'static str,
    pub implem: &'static str,
    pub min: &'static str,
    pub simd: &'static str,
}

/// One AFF3CT decoder with syndrome stopping at depth one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Selection {
    pub kind: Kind,
    /// Whether one wave decodes a frame per SIMD lane.
    pub inter: bool,
    pub format: Format,
    pub rule: Rule,
    pub iteration_cap: u32,
}

impl Selection {
    /// Parses `KIND SIMD PRECISION` of a fast-bench cell: `KIND` is
    /// `<schedule>:<rule>:<cap>`, `SIMD` is `none` or `INTER`, and
    /// `PRECISION` is a [`Format`].
    ///
    /// # Errors
    ///
    /// Returns an error for a word that names no AFF3CT setting.
    /// [`Self::validate`] judges the combination.
    pub fn parse(kind: &str, simd: &str, precision: &str) -> Result<Self, String> {
        let [schedule, rule, cap] = kind.split(':').collect::<Vec<_>>()[..] else {
            return Err(format!("KIND is <schedule>:<rule>:<cap>, not {kind}"));
        };
        Ok(Self {
            kind: from_token(schedule, "AFF3CT schedule")?,
            inter: match simd {
                "none" => false,
                "INTER" => true,
                other => return Err(format!("SIMD is none or INTER, not {other}")),
            },
            format: Format::parse(precision)?,
            rule: Rule::parse(rule)?,
            iteration_cap: cap
                .parse()
                .map_err(|_| format!("the iteration cap is an integer, not {cap}"))?,
        })
    }

    /// Reads and validates the matched comparator's environment for `case`.
    ///
    /// # Errors
    /// Returns an error for settings outside flooding f32 NMS at syndrome depth one.
    pub fn from_environment(case: &DecoderCase) -> Result<Self, String> {
        for (name, supported) in [
            ("GF2_AFF3CT_TYPE", "flooding"),
            ("GF2_AFF3CT_IMPLEM", "NMS"),
            ("GF2_AFF3CT_SIMD", ""),
            ("GF2_AFF3CT_PRECISION", "f32"),
            ("GF2_AFF3CT_SYNDROME_DEPTH", "1"),
        ] {
            if std::env::var(name).is_ok_and(|value| value != supported) {
                return Err(
                    "only flooding f32 NMS without SIMD at syndrome depth one is supported"
                        .to_owned(),
                );
            }
        }
        Ok(Self {
            kind: Kind::Flooding,
            inter: false,
            format: Format::F32,
            rule: Rule::Normalized(case.normalization_factor),
            iteration_cap: case.iteration_cap,
        })
    }

    /// The words [`Self::parse`] reads this selection from.
    #[must_use]
    pub fn words(&self) -> [String; 3] {
        [
            format!("{}:{}:{}", token(&self.kind), self.rule, self.iteration_cap),
            if self.inter { "INTER" } else { "none" }.to_owned(),
            self.format.to_string(),
        ]
    }

    /// The offset of [`Rule::Offset`] in the decoder's own LLR units, else 0.
    #[must_use]
    pub fn offset(&self) -> f32 {
        match self.rule {
            Rule::Offset(offset) => {
                offset * self.format.quantizer().map_or(1.0, |(scale, _)| scale)
            }
            _ => 0.0,
        }
    }

    /// The factor of [`Rule::Normalized`], else 1.
    #[must_use]
    pub fn factor(&self) -> f32 {
        match self.rule {
            Rule::Normalized(factor) => factor,
            _ => 1.0,
        }
    }

    /// Checks that AFF3CT 4.7.0 implements the combination with the behavior
    /// its names state. No refused combination reaches a constructor.
    ///
    /// # Errors
    ///
    /// Returns the reason the harness leaves the combination out.
    pub fn validate(&self) -> Result<(), String> {
        let (precision, quantizer) = (self.format.precision(), self.format.quantizer());
        let fixed = quantizer.is_some();
        let refuse = |reason: &str| Err(reason.to_owned());
        if self.iteration_cap == 0 {
            return refuse("the iteration cap is positive");
        }
        if quantizer.is_some_and(|(scale, _)| !(scale > 0.0 && scale.is_finite())) {
            return refuse("the quantizer scale is finite and positive");
        }
        if self.kind == Kind::LegacyLayered {
            if !self.inter {
                return refuse("the legacy layered decoder exists for INTER only");
            }
            if !matches!(
                self.rule,
                Rule::MinSum | Rule::Normalized(_) | Rule::Offset(_)
            ) {
                return refuse("the legacy layered decoder implements MS, NMS and OMS only");
            }
        }
        if self.inter && precision == Precision::F64 {
            // `sat_val` and `saturation` in the constructors.
            return refuse(
                "undefined behavior: the INTER constructors shift a 32-bit integer past its width in f64",
            );
        }
        if self.inter && precision == Precision::I8 {
            if self.kind == Kind::LegacyLayered {
                return refuse("the legacy layered decoder rejects i8");
            }
            if matches!(self.rule, Rule::Normalized(_)) {
                return refuse("the INTER NMS rule rejects i8");
            }
        }
        match self.rule {
            Rule::SumProduct | Rule::LogSumProduct if fixed => {
                refuse("the sum-product rules take floating-point LLRs only")
            }
            // Established by @/issue/138bae60.
            Rule::MinStar(MinStar::Linear | MinStar::Exact) if fixed => refuse(
                "the fixed-point min-star corrections truncate to plain min-sum or are undefined in MIPP",
            ),
            Rule::Normalized(factor) if !(factor > 0.0 && factor <= 1.0) => {
                refuse("the normalization factor lies in (0, 1]")
            }
            Rule::Normalized(factor) if fixed && (factor * 8.0).fract() != 0.0 => {
                refuse("a fixed-point normalization factor is a whole number of eighths")
            }
            Rule::Offset(offset) if !(offset >= 0.0 && offset.is_finite()) => {
                refuse("the offset is finite and not negative")
            }
            Rule::Offset(_)
                if self
                    .format
                    .largest_message()
                    .is_some_and(|largest| self.offset() > largest) =>
            {
                refuse("the offset exceeds the largest fixed-point message")
            }
            Rule::Offset(offset) if offset > 0.0 && self.offset() == 0.0 => {
                refuse("the offset vanishes at the quantizer scale")
            }
            Rule::Offset(_) if fixed && self.offset().fract() != 0.0 => {
                refuse("a fixed-point offset is a whole number of quanta")
            }
            _ => Ok(()),
        }
    }

    pub(crate) fn factory_names(&self) -> FactoryNames {
        let (implem, min) = match self.rule {
            Rule::MinSum => ("MS", ""),
            Rule::Normalized(_) => ("NMS", ""),
            Rule::Offset(_) => ("OMS", ""),
            Rule::MinStar(MinStar::Min) => ("AMS", "MIN"),
            Rule::MinStar(MinStar::Linear) => ("AMS", "MINL"),
            Rule::MinStar(MinStar::Exact) => ("AMS", "MINS"),
            Rule::SumProduct => ("SPA", ""),
            Rule::LogSumProduct => ("LSPA", ""),
        };
        FactoryNames {
            kind: match self.kind {
                Kind::Flooding => "BP_FLOODING",
                Kind::HorizontalLayered => "BP_HORIZONTAL_LAYERED",
                Kind::VerticalLayered => "BP_VERTICAL_LAYERED",
                Kind::LegacyLayered => "BP_HORIZONTAL_LAYERED_LEGACY",
            },
            implem,
            min,
            simd: if self.inter { "INTER" } else { "" },
        }
    }

    /// Fragments of the C++ type of the decoder this selection names. The
    /// legacy decoder's type names no rule.
    pub(crate) fn specialization(&self) -> Vec<String> {
        let (decision, llr) = match self.format.precision() {
            Precision::I8 => ("signed char", "signed char"),
            Precision::I16 => ("short", "short"),
            Precision::F32 => ("int", "float"),
            Precision::F64 => ("long", "double"),
        };
        let simd = if self.inter { "_inter" } else { "" };
        let schedule = match self.kind {
            Kind::Flooding => "flooding",
            Kind::HorizontalLayered => "horizontal_layered",
            Kind::VerticalLayered => "vertical_layered",
            Kind::LegacyLayered => "horizontal_layered_ONMS",
        };
        let mut fragments = vec![format!(
            "::Decoder_LDPC_BP_{schedule}{simd}<{decision}, {llr}"
        )];
        if self.kind == Kind::LegacyLayered {
            return fragments;
        }
        let simd = if self.inter { "_simd" } else { "" };
        let implem = self.factory_names().implem;
        let mut rule = format!("::Update_rule_{implem}{simd}<{llr}");
        if let (Rule::Normalized(factor), true) = (self.rule, self.inter) {
            // The INTER rule carries a fixed-point factor in its type.
            let eighths = if self.format.quantizer().is_some() {
                (factor * 8.0) as u32
            } else {
                0
            };
            rule += &format!(", {eighths}>");
        }
        fragments.push(rule);
        if let Rule::MinStar(operator) = self.rule {
            let name = match operator {
                MinStar::Min => "min",
                MinStar::Linear => "min_star_linear2",
                MinStar::Exact => "min_star",
            };
            let simd = if self.inter { "_i" } else { "" };
            fragments.push(format!("::{name}{simd}<{llr}>"));
        }
        fragments
    }

    /// Settings of the matched comparator.
    #[must_use]
    pub fn settings(&self, syndrome: bool, wave: u32) -> ArmSettings {
        ArmSettings {
            precision: self.format.precision(),
            schedule: match self.kind {
                Kind::Flooding => Schedule::Flooding,
                _ => Schedule::Layered,
            },
            normalization: Normalization {
                kind: NormalizationKind::NormalizedMinSum,
                factor: Some(f64::from(self.factor())),
            },
            iteration_cap: self.iteration_cap,
            stopping: Stopping {
                kind: if syndrome {
                    StoppingKind::Syndrome
                } else {
                    StoppingKind::Fixed
                },
                crc: None,
            },
            batch_size: wave,
        }
    }
}

/// Offset of the offset min-sum candidates, in natural-log LLR units.
const OFFSET: f32 = 0.5;
/// Quantizer scale of the i8 candidates of every code: two fractional bits.
const I8_SCALE: f32 = 4.0;
/// Quantizer scale of the i16 candidates: six fractional bits.
const I16_SCALE: f32 = 64.0;

/// The i8 scale, besides [`I8_SCALE`], of a configuration that makes fewer
/// erroneous frames with it on the recorded bundle of `corpus`. Among 4, 2, 1,
/// 0.5 and 0.25 the scale with the fewest erroneous frames of
/// `aff3ct-fast-bench --errors` at the larger cap is taken, the larger scale
/// among equals. A configuration whose scales all fail on every frame keeps
/// the common scale alone. Min-sum with a plain minimum has one scale in both
/// forms.
fn selected_i8_scale(corpus: &str, kind: Kind, inter: bool, rule: Rule) -> Option<f32> {
    if corpus != "dvb-t2-r12" || kind == Kind::LegacyLayered {
        return None;
    }
    match rule {
        Rule::MinSum | Rule::MinStar(MinStar::Min) => match (kind, inter) {
            (Kind::Flooding, false) | (Kind::VerticalLayered, true) => Some(1.0),
            _ => Some(2.0),
        },
        Rule::Offset(_) => Some(2.0),
        _ => None,
    }
}

/// Iteration caps of the candidates.
const CAPS: [u32; 2] = [25, 50];

/// Every AFF3CT belief-propagation configuration considered for `corpus`: each
/// schedule, with and without inter-frame SIMD, in each precision, under each
/// rule and cap. The normalization factors are [`NORMALIZATION`] and that of
/// the corpus code's layered gf2 configuration. A configuration takes one
/// quantizer scale, and i8 a second one where the recorded bundle selects it.
/// [`Selection::validate`] tells
/// the runnable ones from the excluded ones.
///
/// # Errors
///
/// Returns an error for a corpus without a layered configuration.
pub fn inventory(corpus: &str) -> Result<Vec<Selection>, String> {
    let mut rules = vec![Rule::Normalized(NORMALIZATION)];
    let layered = Rule::Normalized(corpus_layered_factor(corpus)?);
    if !rules.contains(&layered) {
        rules.push(layered);
    }
    rules.extend([
        Rule::MinSum,
        Rule::Offset(OFFSET),
        Rule::MinStar(MinStar::Min),
        Rule::MinStar(MinStar::Linear),
        Rule::MinStar(MinStar::Exact),
        Rule::SumProduct,
        Rule::LogSumProduct,
    ]);
    let mut selections = Vec::new();
    for kind in [
        Kind::Flooding,
        Kind::HorizontalLayered,
        Kind::VerticalLayered,
        Kind::LegacyLayered,
    ] {
        for inter in [false, true] {
            for format in [
                Format::I8(I8_SCALE),
                Format::I16(I16_SCALE),
                Format::F32,
                Format::F64,
            ] {
                for &rule in &rules {
                    let selected = match format {
                        Format::I8(_) => selected_i8_scale(corpus, kind, inter, rule),
                        _ => None,
                    };
                    for format in [Some(format), selected.map(Format::I8)]
                        .into_iter()
                        .flatten()
                    {
                        selections.extend(CAPS.map(|iteration_cap| Selection {
                            kind,
                            inter,
                            format,
                            rule,
                            iteration_cap,
                        }));
                    }
                }
            }
        }
    }
    Ok(selections)
}

/// [`inventory`] for one cell of `batch` frames per call: a candidate is
/// excluded for the reason of [`Selection::validate`], or when its waves of
/// `lanes(precision)` frames do not divide the batch.
///
/// # Errors
///
/// As [`inventory`].
pub fn candidates(
    corpus: &str,
    batch: usize,
    lanes: impl Fn(Precision) -> usize,
) -> Result<Vec<Candidate>, String> {
    Ok(inventory(corpus)?
        .into_iter()
        .map(|selection| {
            let wave = if selection.inter {
                lanes(selection.format.precision())
            } else {
                1
            };
            let excluded = selection.validate().err().or_else(|| {
                (!batch.is_multiple_of(wave))
                    .then(|| format!("a wave of {wave} frames does not divide the batch"))
            });
            Candidate {
                words: selection.words(),
                excluded,
            }
        })
        .collect())
}
