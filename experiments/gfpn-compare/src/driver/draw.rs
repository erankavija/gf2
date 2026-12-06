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

fn candidates(seed: &str) -> Result<Vec<(Stratum, FieldConfig)>> {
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
        .collect();
    Stratum::all()
        .enumerate()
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

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
enum StratumCapability {
    Guaranteed,
    Unknown,
}

impl StratumCapability {
    fn for_arm(arm: &ArmConfig) -> Self {
        if direct_flint(arm) {
            Self::Guaranteed
        } else {
            Self::Unknown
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

    fn field(&self, field: &FieldConfig) -> Result<Vec<Check>> {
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
            (id, fixture)
        });
        self.variants
            .iter()
            .map(|variant| {
                if let Some(reason) = &variant.unavailable {
                    return Ok(Check::ineligible(reason));
                }
                let mut ineligible = Vec::new();
                for (id, fixture) in &cases {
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
                Ok(Check::ineligible(ineligible.join(" / ")))
            })
            .collect()
    }
}

pub(super) fn main(args: &[String], out: &mut dyn Write) -> Result<()> {
    let (seed, list) = match args {
        [option, seed] if option == "--seed" => (seed, false),
        [option, seed, list] if option == "--seed" && list == "--list" => (seed, true),
        _ => return Err("draw expects --seed SEED [--list]".into()),
    };
    let bytes = verify::read_arms()?;
    let arms: Vec<ArmConfig> = serde_json::from_slice(&bytes)?;
    let guaranteed = arms.iter().any(direct_flint);
    let probe = (list || !guaranteed)
        .then(|| Probe::new(&bytes))
        .transpose()?;
    let mut fields = Vec::new();
    let mut failures = false;
    for (stratum, field) in candidates(seed)? {
        let checks = probe
            .as_ref()
            .map(|probe| probe.field(&field))
            .transpose()?;
        if list {
            for (arm, outcome) in arms
                .iter()
                .zip(checks.as_ref().expect("listing probes arms"))
            {
                failures |= matches!(outcome, Check::Failed { .. });
                writeln!(
                    out,
                    "{}",
                    serde_json::json!({
                        "stratum": stratum,
                        "capability": StratumCapability::for_arm(arm),
                        "field": field,
                        "arm": arm.name,
                        "outcome": outcome
                    })
                )?;
            }
        } else {
            if guaranteed
                || checks
                    .as_ref()
                    .is_some_and(|checks| checks.contains(&Check::Eligible))
            {
                fields.push(field);
            } else if checks.is_some_and(|checks| {
                checks.iter().any(|outcome| {
                    matches!(outcome, Check::Failed { .. })
                        || matches!(outcome, Check::Ineligible { reason, .. } if reason == "absent")
                })
            }) {
                return Err(
                    format!("cannot resolve reference eligibility for {}", field.name()).into(),
                );
            }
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
    fn held_out_draw_pins_presentations_and_strata() -> Result<()> {
        let draw = candidates("gfpn-d34-test")?;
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
            "7c54b50e930481c8bae00a22ba7e23e61083f151f77ea9ee1ed2622bf944834b"
        );
        Ok(())
    }
}
