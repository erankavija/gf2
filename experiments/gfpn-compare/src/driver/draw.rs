use super::*;
use crate::offgrid_config::FieldConfig;
use crate::offgrid_modulus;
use crate::Field;
use gf2_core::bench_seed::{derive_seed, splitmix64};
use gf2_core::field::{
    select_modulus_for_prime, BaseValidationError, FieldError, ModulusSelectionError,
};

#[derive(Clone, Copy, Serialize)]
struct Stratum {
    prime_bits: u32,
    min_degree: usize,
    max_degree: usize,
    tower: bool,
}

impl Stratum {
    fn all() -> impl Iterator<Item = Self> {
        [8, 16, 32, 62]
            .into_iter()
            .flat_map(|prime_bits| {
                [(2, 2), (3, 3), (4, 6), (7, 12)].into_iter().map(
                    move |(min_degree, max_degree)| Self {
                        prime_bits,
                        min_degree,
                        max_degree,
                        tower: false,
                    },
                )
            })
            .chain([
                Self {
                    prime_bits: 2,
                    min_degree: 9,
                    max_degree: 64,
                    tower: false,
                },
                Self {
                    prime_bits: 2,
                    min_degree: 65,
                    max_degree: 256,
                    tower: false,
                },
                Self {
                    prime_bits: 8,
                    min_degree: 6,
                    max_degree: 6,
                    tower: true,
                },
            ])
    }

    fn prime_bounds(self) -> (u64, u64) {
        if self.prime_bits == 2 {
            (2, 2)
        } else {
            ((1 << (self.prime_bits - 1)) + 1, (1 << self.prime_bits) - 1)
        }
    }

    fn draw(
        self,
        master: u64,
        index: usize,
        excluded: &BTreeSet<(u64, usize)>,
    ) -> Result<FieldConfig> {
        let mut state = derive_seed(master, "D-34", index as u64, 0, 0);
        let degrees: Vec<_> = (self.min_degree..=self.max_degree)
            .filter(|&degree| self.prime_bits != 2 || !excluded.contains(&(2, degree)))
            .collect();
        if degrees.is_empty() {
            return Err("no held-out degree in binary stratum".into());
        }
        let degree = degrees[below(&mut state, degrees.len() as u64) as usize];
        let high_bit = 1u64 << (self.prime_bits - 1);
        loop {
            let p = if self.prime_bits == 2 {
                2
            } else {
                high_bit | (splitmix64(&mut state) & (high_bit - 1)) | 1
            };
            if excluded.contains(&(p, degree)) || (self.tower && p % 6 != 1) {
                continue;
            }
            let modulus = if self.tower {
                match offgrid_modulus::tower(p) {
                    Ok(modulus) => modulus.ok_or("no binomial for tower draw")?,
                    Err(FieldError::CompositeCharacteristic { .. }) => continue,
                    Err(error) => return Err(error.into()),
                }
            } else {
                match select_modulus_for_prime(p, degree) {
                    Ok(modulus) => modulus,
                    Err(ModulusSelectionError::InvalidBase {
                        reason: BaseValidationError::CompositeCharacteristic,
                        ..
                    }) => continue,
                    Err(error) => return Err(error.into()),
                }
            };
            return Ok(FieldConfig {
                p,
                modulus,
                tower: self.tower,
            });
        }
    }
}

fn below(state: &mut u64, bound: u64) -> u64 {
    let threshold = bound.wrapping_neg() % bound;
    loop {
        let word = splitmix64(state);
        if word >= threshold {
            return word % bound;
        }
    }
}

/// Fields outside the two grids that were timed during the work, as (p, degree). A held-out
/// field must be new to it, so a field that a probe times before the closure pin joins them.
const TIMED_DURING_WORK: &[(u64, usize)] = &[
    (2, 9),
    (4_611_686_018_427_387_847, 3), // p62^3
];

fn candidates(
    seed: &str,
    include: impl FnMut(Stratum) -> bool,
) -> Result<Vec<(Stratum, FieldConfig)>> {
    candidates_outside(TIMED_DURING_WORK, seed, include)
}

/// Draws one field per included stratum, outside both grids and `timed`.
fn candidates_outside(
    timed: &[(u64, usize)],
    seed: &str,
    mut include: impl FnMut(Stratum) -> bool,
) -> Result<Vec<(Stratum, FieldConfig)>> {
    let digest = Sha256Digest::of(seed.as_bytes()).to_string();
    let master = u64::from_str_radix(&digest[..16], 16)?;
    let working: Vec<FieldConfig> = serde_json::from_slice(include_bytes!("../../offgrid.json"))?;
    let mut excluded: BTreeSet<_> = Field::ALL
        .iter()
        .map(|field| {
            let spec = field.spec();
            (spec.p, spec.degree)
        })
        .chain(working.iter().map(|field| (field.p, field.degree())))
        .chain(timed.iter().copied())
        .collect();
    Stratum::all()
        .enumerate()
        .filter(|&(_, stratum)| include(stratum))
        .map(|(index, stratum)| {
            let field = stratum.draw(master, index, &excluded)?;
            excluded.insert((field.p, field.degree()));
            Ok((stratum, field))
        })
        .collect()
}

// These FLINT contexts take the supplied monic modulus directly. The D-34
// ranges fit their limb and degree types without a field-order or table bound.
fn direct_flint(arm: &ArmConfig) -> bool {
    arm.command.first().is_some_and(|program| {
        Path::new(program)
            .file_name()
            .is_some_and(|name| name == "flint_arm")
    }) && arm
        .command
        .windows(2)
        .any(|args| args[0] == "--repr" && matches!(args[1].as_str(), "nmod" | "fq"))
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum StratumCapability {
    Guaranteed,
    Excluded,
    Probed,
}

impl StratumCapability {
    fn for_arm(arm: &ArmConfig, stratum: Stratum, prime_bounds: (u64, u64)) -> Self {
        let mut capability = if arm.rules.is_empty() && !direct_flint(arm) {
            Self::Probed
        } else {
            Self::Guaranteed
        };
        for rule in &arm.rules {
            match Self::for_rule(rule, stratum, prime_bounds) {
                Self::Excluded => return Self::Excluded,
                Self::Probed => capability = Self::Probed,
                Self::Guaranteed => {}
            }
        }
        capability
    }

    fn for_rule(rule: &ArmRule, stratum: Stratum, (min_p, max_p): (u64, u64)) -> Self {
        if matches!(rule, ArmRule::ZeroSubleadingCoefficient {}) {
            // A tower field has a binomial modulus. For p > d, `select_modulus_for_prime` finds a
            // zero coefficient of degree d-1: it has registry entries for p = 2 only, visits the
            // moduli with that zero first, and x - c/d maps any irreducible to one of them.
            return if stratum.tower || min_p > stratum.max_degree as u64 {
                Self::Guaranteed
            } else {
                Self::Probed
            };
        }
        if matches!(rule, ArmRule::Binomial {}) && min_p != max_p {
            // Odd primes vary modulo the binomial condition. The tower draw
            // restricts p to 1 mod 6, which also supplies its degree-6 binomial.
            let prime_congruence: u64 = if stratum.tower { 6 } else { 2 };
            return if (stratum.min_degree..=stratum.max_degree)
                .all(|degree| prime_congruence.is_multiple_of(ArmRule::binomial_congruence(degree)))
            {
                Self::Guaranteed
            } else {
                Self::Probed
            };
        }
        let (best_p, worst_p) = if matches!(rule, ArmRule::EvaluationPoints {}) {
            (max_p, min_p)
        } else {
            (min_p, max_p)
        };
        if rule.exclusion(best_p, stratum.min_degree, None).is_some() {
            Self::Excluded
        } else if rule.exclusion(worst_p, stratum.max_degree, None).is_some() {
            Self::Probed
        } else {
            Self::Guaranteed
        }
    }
}

struct Probe {
    scratch: verify::Scratch,
    cpus: String,
    variants: Vec<Variant>,
}

impl Probe {
    fn new(arms: &[u8]) -> Result<Self> {
        Ok(Self {
            scratch: verify::Scratch::new("draw")?,
            cpus: CpuSet::current()?.affinity(Budget::OneCore),
            variants: arm_configs(arms)?
                .iter()
                .map(verify::reference_variant)
                .collect(),
        })
    }

    fn field(&self, field: &FieldConfig, arms: &[ArmConfig]) -> Result<Vec<Check>> {
        use crate::protocol::write_words;
        let dir = &self.scratch.0;
        let out = dir.join("out");
        let one = || std::iter::once(1).chain(std::iter::repeat_n(0, field.degree() - 1));
        write_words(dir, "A.bin", one())?;
        write_words(dir, "B.bin", one())?;
        write_words(dir, "b.bin", one())?;
        write_words(dir, "A.offsets.bin", [0, 1])?;
        write_words(dir, "A.cols.bin", [0])?;
        write_words(dir, "A.vals.bin", one())?;
        let cases = [
            Operation::Gemm,
            Operation::SparseMatvec,
            Operation::SparseRref,
        ]
        .map(|operation| {
            let id = format!("{}/{}/n1", field.name(), operation.name());
            let fixture = serde_json::json!({
                "cell": id,
                "field": { "p": field.p, "degree": field.degree(), "modulus": field.modulus },
                "operands": [{ "rows": 1, "cols": 1 }],
            });
            (operation, id, fixture)
        });
        self.variants
            .iter()
            .zip(arms)
            .map(|(variant, arm)| {
                if let Some(reason) = arm
                    .exclusion(field.p, &field.modulus, None)
                    .or(variant.unavailable.as_deref())
                {
                    return Ok(Check::ineligible(reason));
                }
                let mut ineligible = Vec::new();
                for (operation, id, fixture) in &cases {
                    if let Some(reason) = arm.exclusion(field.p, &field.modulus, Some(*operation)) {
                        ineligible.push(reason.to_owned());
                        continue;
                    }
                    fs::write(dir.join("fixture.json"), serde_json::to_vec(fixture)?)?;
                    match verify::invoke_reference(variant, id, dir, &out, &self.cpus) {
                        Ok(Ok(_)) => return Ok(Check::Eligible),
                        Ok(Err(reason)) => ineligible.push(reason),
                        Err(error) => {
                            return Ok(Check::Failed {
                                reason: error.to_string(),
                            })
                        }
                    }
                }
                ineligible.dedup();
                Ok(Check::ineligible(ineligible.join(" / ")))
            })
            .collect()
    }
}

pub(super) fn main(args: &[String], out: &mut dyn Write) -> Result<()> {
    let (seed, list) = match args {
        [option, seed] if option == "--seed" => (Some(seed.as_str()), false),
        [option, seed, list] if option == "--seed" && list == "--list" => {
            (Some(seed.as_str()), true)
        }
        [option, grid, list] if option == "--grid" && grid == "offgrid" && list == "--list" => {
            (None, true)
        }
        _ => return Err("draw expects --seed SEED [--list] or --grid offgrid --list".into()),
    };
    let bytes = verify::read_arms()?;
    run(seed, list, &bytes, out)
}

pub(super) fn run(seed: Option<&str>, list: bool, bytes: &[u8], out: &mut dyn Write) -> Result<()> {
    let arms: Vec<ArmConfig> = serde_json::from_slice(bytes)?;
    let mut probe = None;
    let mut fields = Vec::new();
    let mut failures = false;
    let include = |stratum| {
        list || arms.iter().any(|arm| {
            StratumCapability::for_arm(arm, stratum, stratum.prime_bounds())
                != StratumCapability::Excluded
        })
    };
    let candidates = if let Some(seed) = seed {
        candidates(seed, include)?
    } else {
        let configured: Vec<FieldConfig> = serde_json::from_slice(crate::grid::OFF_GRID_BYTES)?;
        configured
            .into_iter()
            .map(|field| {
                let degree = field.degree();
                let stratum = Stratum {
                    prime_bits: field.p.ilog2() + 1,
                    min_degree: degree,
                    max_degree: degree,
                    tower: field.tower,
                };
                (stratum, field)
            })
            .collect()
    };
    for (stratum, field) in candidates {
        let prime_bounds = if seed.is_some() {
            stratum.prime_bounds()
        } else {
            (field.p, field.p)
        };
        let capabilities: Vec<_> = arms
            .iter()
            .map(|arm| StratumCapability::for_arm(arm, stratum, prime_bounds))
            .collect();
        if !list && capabilities.contains(&StratumCapability::Guaranteed) {
            fields.push(field);
            continue;
        }
        let probe = match &mut probe {
            Some(probe) => probe,
            None => probe.insert(Probe::new(bytes)?),
        };
        let checks = probe.field(&field, &arms)?;
        if list {
            for ((arm, capability), outcome) in arms.iter().zip(capabilities).zip(checks) {
                failures |= matches!(outcome, Check::Failed { .. });
                writeln!(
                    out,
                    "{}",
                    serde_json::json!({
                        "stratum": stratum,
                        "capability": capability,
                        "field": field,
                        "arm": arm.name,
                        "outcome": outcome
                    })
                )?;
            }
        } else if checks.contains(&Check::Eligible) {
            fields.push(field);
        } else if checks.iter().any(|outcome| {
            matches!(outcome, Check::Failed { .. })
                || matches!(outcome, Check::Ineligible { reason, .. } if reason == "absent")
        }) {
            return Err(
                format!("cannot resolve reference eligibility for {}", field.name()).into(),
            );
        }
    }
    if !list {
        writeln!(out, "{}", serde_json::to_string_pretty(&fields)?)?;
    }
    if failures {
        return Err("one or more field eligibility probes failed".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_classifies_binary_strata() -> Result<()> {
        let names = [
            "linbox-toomcook-integer-agreed-streaming-sequential-system",
            "flint-fq-auto-system",
            "flint-fq_zech-auto-system",
        ];
        let scratch = tempfile::tempdir()?;
        let bytes = include_str!("../../arms.json")
            .replace("${GF2_EXT_ROOT}", scratch.path().to_str().unwrap());
        let mut arms: Vec<serde_json::Value> = serde_json::from_str(&bytes)?;
        arms.retain(|arm| names.iter().any(|name| arm["name"] == *name));
        let mut output = Vec::new();
        run(
            Some("gfpn-d34-test"),
            true,
            &serde_json::to_vec(&arms)?,
            &mut output,
        )?;
        let rows: Vec<serde_json::Value> = std::str::from_utf8(&output)?
            .lines()
            .map(serde_json::from_str)
            .collect::<std::result::Result<_, _>>()?;
        for min_degree in [9, 65] {
            let row = |name| {
                rows.iter()
                    .find(|row| {
                        row["stratum"]["prime_bits"] == 2
                            && row["stratum"]["min_degree"] == min_degree
                            && row["arm"] == name
                    })
                    .unwrap()
            };
            assert_eq!(row(names[0])["capability"], "excluded");
            assert_eq!(
                row(names[0])["outcome"]["reason"],
                "Toom-Cook requires 2d-1 distinct prime-field evaluation points"
            );
            assert_eq!(row(names[1])["capability"], "guaranteed");
            assert_eq!(row(names[2])["capability"], "probed");
            assert_eq!(
                row(names[2])["outcome"],
                serde_json::json!({
                    "status": "ineligible", "reason": "absent"
                })
            );
        }
        assert!(rows
            .iter()
            .any(|row| { row["arm"] == names[0] && row["capability"] == "guaranteed" }));
        Ok(())
    }

    #[test]
    fn a_guaranteed_zero_subleading_coefficient_holds_for_every_drawn_modulus() -> Result<()> {
        let rule = ArmRule::ZeroSubleadingCoefficient {};
        for seed in 0..8 {
            for (stratum, field) in candidates(&format!("gfpn-d34-test-{seed}"), |_| true)? {
                let capability =
                    StratumCapability::for_rule(&rule, stratum, stratum.prime_bounds());
                if stratum.prime_bits == 2 {
                    assert!(capability == StratumCapability::Probed);
                } else {
                    assert!(capability == StratumCapability::Guaranteed);
                    assert_eq!(rule.defect(&field.modulus), None, "{}", field.name());
                }
            }
        }
        // Without p > d the selection gives no such promise.
        let stratum = Stratum {
            prime_bits: 3,
            min_degree: 7,
            max_degree: 7,
            tower: false,
        };
        assert!(StratumCapability::for_rule(&rule, stratum, (7, 7)) == StratumCapability::Probed);
        Ok(())
    }

    #[test]
    fn every_drawn_modulus_has_a_zero_subleading_coefficient() -> Result<()> {
        for seed in 0..8 {
            let seed = format!("gfpn-d34-test-{seed}");
            let draw = candidates(&seed, |_| true)?;
            assert!(draw.iter().any(|(_, field)| field.tower));
            for (_, field) in draw {
                let subleading = field.modulus[field.degree() - 1];
                assert_eq!(subleading, 0, "{} with seed {seed}", field.name());
            }
        }
        Ok(())
    }

    #[test]
    fn draw_skips_strata_excluded_by_all_configured_references() -> Result<()> {
        let arms = br#"[{
            "name": "table-reference", "command": ["absent"], "denominator": "native",
            "rules": [{"rule":"field-tables", "max_order":256, "bytes_per_entry":1, "max_bytes":512}]
        }]"#;
        let mut output = Vec::new();
        run(Some("gfpn-d34-test"), false, arms, &mut output)?;
        assert!(serde_json::from_slice::<Vec<FieldConfig>>(&output)?.is_empty());
        Ok(())
    }

    #[test]
    fn the_draw_yields_no_field_timed_during_the_work() -> Result<()> {
        // No test seed reaches the prime of p62^3.
        assert!(TIMED_DURING_WORK.contains(&(2, 9)));
        let p62d3 = (Field::P62D2.spec().p, 3);
        assert!(TIMED_DURING_WORK.contains(&p62d3));
        let seeds = || (0..400).map(|seed| format!("gfpn-d34-test-{seed}"));
        let binary = |stratum: Stratum| stratum.prime_bits == 2;
        let drawn = |fields: Vec<(Stratum, FieldConfig)>, field: (u64, usize)| {
            fields.iter().any(|(_, f)| (f.p, f.degree()) == field)
        };
        let mut reached = false;
        for seed in seeds() {
            reached |= drawn(candidates_outside(&[], &seed, binary)?, (2, 9));
            assert!(!drawn(candidates(&seed, binary)?, (2, 9)), "{seed}");
        }
        assert!(reached, "no test seed draws 2^9 without the exclusion");
        for seed in seeds().take(8) {
            for &field in TIMED_DURING_WORK {
                assert!(!drawn(candidates(&seed, |_| true)?, field), "{seed}");
            }
        }
        // An excluded odd-characteristic field is drawn again.
        let (stratum, field) = candidates("gfpn-d34-test", |s| s.prime_bits == 62)?.remove(1);
        let excluded = (field.p, field.degree());
        let again = candidates_outside(&[excluded], "gfpn-d34-test", |s| {
            s.prime_bits == 62 && s.min_degree == stratum.min_degree
        })?;
        assert!(!drawn(again, excluded));
        Ok(())
    }

    #[test]
    fn held_out_draw_pins_presentations_and_strata() -> Result<()> {
        let draw = candidates("gfpn-d34-test", |_| true)?;
        assert_eq!(draw.len(), 19);
        for (stratum, field) in &draw {
            assert_eq!(field.p.ilog2() + 1, stratum.prime_bits);
            assert!((stratum.min_degree..=stratum.max_degree).contains(&field.degree()));
            assert_eq!(field.tower, stratum.tower);
        }
        let config: Vec<_> = draw.iter().map(|(_, field)| field).collect();
        let digest = Sha256Digest::of(&serde_json::to_vec(&config)?);
        assert_eq!(
            digest.to_string(),
            "82ff6473d37b586bf7bd8477beaba0ab758b4a696cc945f43d1dea936531fe3d"
        );
        Ok(())
    }
}
