#![forbid(unsafe_code)]

mod corpus;
mod flint;
mod measure;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::Path;
use std::{env, fs};

use experiments_common::{
    ExecutionLog, RepositoryRoot, RngAlgorithm, RngIdentity, RunRecord, Sha256Digest,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tuning_campaign_support::host::{inherited_lock, CpuAffinity};
use tuning_campaign_support::timing::TARGET;

use corpus::{Carrier, Cell, SEEDS};
use flint::{Arm, Arms};
use measure::{Sample, ROUNDS};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Samples = BTreeMap<String, [Option<Sample>; ROUNDS]>;

#[derive(Serialize, Deserialize)]
enum Entry {
    Start {
        run: Box<RunRecord>,
        configuration: Value,
    },
    Check {
        arm: String,
        result: std::result::Result<Sha256Digest, String>,
    },
    Batch {
        arm: String,
        round: usize,
        result: std::result::Result<Sample, String>,
    },
}

fn window_cpu(cell: Cell) -> Result<u32> {
    if !cell.timed() || env::var("GF2_BENCH_WINDOW").as_deref() != Ok("1") {
        return Err("timing requires a benchmark-window cell".into());
    }
    let lock = env::var("GF2_CCX1_LOCK").unwrap_or_else(|_| "/tmp/gf2-ccx1.lock".into());
    inherited_lock(Path::new(&lock))?;
    let affinity = CpuAffinity::observe()?;
    let &[cpu] = affinity.cpus() else {
        return Err("select a single CPU".into());
    };
    Ok(cpu)
}

fn resume(entries: &[Entry], run: &RunRecord) -> Samples {
    let mut samples = Samples::new();
    let mut matching = false;
    for entry in entries {
        match entry {
            Entry::Start { run: old, .. } => matching = run.identity == old.identity,
            Entry::Batch {
                arm,
                round,
                result: Ok(sample),
            } if matching => {
                samples.entry(arm.clone()).or_default()[*round] = Some(*sample);
            }
            _ => {}
        }
    }
    samples
}

fn start(cell: Cell, data: &[u8], arms: &Arms, path: &Path) -> Result<(ExecutionLog, Samples)> {
    let cpu = window_cpu(cell)?;
    let policy = fs::read_to_string(format!(
        "/sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_governor"
    ))?;
    let configuration = json!({
        "cell":cell, "corpus":Sha256Digest::of(data), "seeds":SEEDS,
        "gf2_seed":0, "flint_rng":"library-internal flint_rand_init",
        "arms":arms.keys().collect::<Vec<_>>(), "references":flint::provenance(arms)?,
        "threads":1, "cpu":cpu, "governor":policy.trim(),
        "host":fs::read_to_string("/proc/sys/kernel/hostname")?.trim(),
        "rounds":ROUNDS, "warm_cycles":2, "minimum_ns":TARGET.as_nanos(),
        "timeout_seconds":tuning_campaign_support::campaign::CHILD_TIMEOUT_SECONDS,
    });
    let run = RunRecord::observe(
        &RepositoryRoot::containing(&env::current_dir()?)?,
        Sha256Digest::of(&serde_json::to_vec(&configuration)?),
        SEEDS[0],
        RngIdentity {
            algorithm: RngAlgorithm::SplitMix64,
            version: "gf2_core::rng::splitmix64".into(),
        },
    )?;
    if run.identity.build.profile != "release" {
        return Err("measurement requires a release build".into());
    }
    let mut log = ExecutionLog::open(path)?;
    let samples = resume(&ExecutionLog::read(path)?, &run);
    log.append(&Entry::Start {
        run: Box::new(run),
        configuration,
    })?;
    Ok((log, samples))
}

fn validate(
    cell: Cell,
    data: &[u8],
    arms: &Arms,
    mut log: Option<&mut ExecutionLog>,
) -> Result<BTreeSet<String>> {
    let mut valid = BTreeSet::new();
    let mut expected = None;
    // The Rust worker certifies each factor and reconstructs every input.
    // Equality of the complete canonical bytes transfers that check to FLINT.
    for rust in [true, false] {
        for (name, arm) in arms {
            if matches!(arm, Arm::Gf2(_)) != rust {
                continue;
            }
            let result = measure::invoke(cell, arm, data, false)
                .and_then(|bytes| {
                    if let Some(reference) = &expected {
                        if reference != &bytes {
                            return Err(format!(
                                "canonical result differs ({})",
                                Sha256Digest::of(&bytes)
                            )
                            .into());
                        }
                    } else if rust {
                        expected = Some(bytes);
                    } else {
                        return Err("no validated gf2 result".into());
                    }
                    Ok(Sha256Digest::of(expected.as_ref().unwrap()))
                })
                .map_err(|e| e.to_string());
            match &result {
                Ok(hash) => {
                    println!("verified {name} {hash}");
                    valid.insert(name.clone());
                }
                Err(reason) => eprintln!("{name} {reason}"),
            }
            if let Some(writer) = log.as_deref_mut() {
                writer.append(&Entry::Check {
                    arm: name.clone(),
                    result,
                })?;
            }
        }
    }
    Ok(valid)
}

fn report(arms: &Arms, samples: &Samples, valid: &BTreeSet<String>) -> Result<()> {
    let mut fastest = [None, None];
    for name in valid {
        let series = samples.get(name).ok_or("missing batches")?;
        let [q1, median, q3] = measure::quartiles(series.map(|s| s.unwrap().ns()))?;
        println!(
            "{name} median_ns={median} q1_ns={q1} q3_ns={q3} iqr_ns={}",
            q3 - q1
        );
        let side = usize::from(matches!(arms[name], Arm::Flint { .. }));
        if fastest[side].is_none_or(|(_, best)| median < best) {
            fastest[side] = Some((name, median));
        }
    }
    let [Some((gf2, g)), Some((flint, f))] = fastest else {
        return Err("no matched comparison".into());
    };
    println!("fastest verified {gf2} {flint} FLINT/gf2={}", f / g);
    Ok(())
}

fn pending(valid: &BTreeSet<String>, samples: &Samples) -> Vec<(String, usize)> {
    let mut order: Vec<_> = valid.iter().collect();
    let mut batches = Vec::new();
    for round in 0..ROUNDS {
        for &name in &order {
            if samples
                .get(name)
                .is_none_or(|series| series[round].is_none())
            {
                batches.push((name.clone(), round));
            }
        }
        order.rotate_left(1);
    }
    batches
}

fn compare(cell: Cell, dir: &Path, args: &[String]) -> Result<()> {
    let arms = flint::configurations(cell, dir);
    let data = cell.inputs();
    let [flag, path, budget] = args else {
        if !args.is_empty() {
            return Err("expected --window LOG MAX_BATCHES".into());
        }
        flint::provenance(&arms)?;
        let valid = validate(cell, &data, &arms, None)?;
        return if valid.len() == arms.len() {
            Ok(())
        } else {
            Err("incomplete verification".into())
        };
    };
    let mut budget: usize = budget.parse()?;
    if flag != "--window" || budget == 0 {
        return Err("expected --window LOG MAX_BATCHES with positive batch limit".into());
    }
    let (mut log, mut samples) = start(cell, &data, &arms, Path::new(path))?;
    let mut valid = validate(cell, &data, &arms, Some(&mut log))?;
    if valid.is_empty() {
        return Err("no valid configurations".into());
    }
    for (name, round) in pending(&valid, &samples) {
        if !valid.contains(&name) {
            continue;
        }
        if budget == 0 {
            println!("batch limit reached, resume with the same command");
            return Ok(());
        }
        budget -= 1;
        let result = measure::invoke(cell, &arms[&name], &data, true)
            .and_then(|bytes| Sample::parse(&bytes))
            .map_err(|e| e.to_string());
        match &result {
            Ok(sample) => samples.entry(name.clone()).or_default()[round] = Some(*sample),
            Err(message) => {
                eprintln!("{name} round={round} {message}");
                valid.remove(&name);
            }
        }
        log.append(&Entry::Batch {
            arm: name,
            round,
            result,
        })?;
    }
    report(&arms, &samples, &valid)?;
    if valid.len() != arms.len() {
        return Err("incomplete comparison, see execution log".into());
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [worker, task] if worker == "--worker" => {
            let (cell, carrier, timed): (Cell, Carrier, bool) = serde_json::from_str(task)?;
            if timed {
                window_cpu(cell)?;
            }
            let mut data = Vec::new();
            std::io::stdin().read_to_end(&mut data)?;
            std::io::stdout().write_all(&cell.run(carrier, &data, timed)?)?;
            Ok(())
        }
        [field, degree, family, clients, tail @ ..] => {
            let cell = Cell::parse(field, degree, family)?;
            eprintln!("{cell:?}");
            compare(cell, Path::new(clients), tail)
        }
        _ => Err(
            "usage: poly-factor-compare FIELD DEGREE FAMILY CLIENT_DIR [--window LOG MAX_BATCHES]"
                .into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gf2_core::gfp::Fp;

    fn run_record() -> RunRecord {
        RunRecord::observe(
            &RepositoryRoot::containing(Path::new(".")).unwrap(),
            Sha256Digest::of(b"test"),
            1,
            RngIdentity {
                algorithm: RngAlgorithm::SplitMix64,
                version: "test".into(),
            },
        )
        .unwrap()
    }

    fn start_entry(run: &RunRecord) -> Entry {
        Entry::Start {
            run: Box::new(run.clone()),
            configuration: Value::Null,
        }
    }

    #[test]
    fn resume_one_batch_rotates_through_unseen_slots_then_retries() {
        let run = run_record();
        let valid = BTreeSet::from(["a".into(), "b".into()]);
        let mut entries = Vec::new();
        for _ in 0..3 {
            for round in 0..ROUNDS {
                let expected = if round % 2 == 0 {
                    ["a", "b"]
                } else {
                    ["b", "a"]
                };
                for name in expected {
                    entries.push(start_entry(&run));
                    let samples = resume(&entries, &run);
                    let first = pending(&valid, &samples).into_iter().next().unwrap();
                    assert_eq!((first.0.as_str(), first.1), (name, round));
                    entries.push(Entry::Batch {
                        arm: first.0,
                        round,
                        result: Err("timeout".into()),
                    });
                }
            }
        }
    }

    #[test]
    fn resume_keeps_first_success_and_scopes_failures_to_run_identity() {
        let run = run_record();
        let mut other = run.clone();
        other.identity.seed += 1;
        let sample = |calls: u64| {
            let elapsed = TARGET.as_nanos() as u64;
            Sample::parse(&[elapsed.to_le_bytes(), calls.to_le_bytes()].concat()).unwrap()
        };
        let batch = |arm: &str, result| Entry::Batch {
            arm: arm.into(),
            round: 0,
            result,
        };
        let entries = [
            start_entry(&run),
            batch("a", Err("timeout".into())),
            batch("b", Ok(sample(4))),
            start_entry(&other),
            batch("a", Ok(sample(4))),
            batch("c", Err("timeout".into())),
            start_entry(&run),
            batch("b", Ok(sample(8))),
            batch("b", Err("timeout".into())),
        ];
        let samples = resume(&entries, &run);
        assert_eq!(samples["b"][0].unwrap().ns(), sample(4).ns());
        let valid = BTreeSet::from(["a".into(), "b".into(), "c".into()]);
        let work = pending(&valid, &samples);
        assert_eq!(work.len(), ROUNDS * valid.len() - 1);
        assert_eq!(work[0], ("c".into(), 0));
        assert_eq!(work.last().unwrap(), &("a".into(), 0));
    }

    #[test]
    fn seven_repeated_uses_every_multiplicity_and_a_nontrivial_unit() {
        let cell = Cell::parse("7", "16", "repeated").unwrap();
        for seed in SEEDS {
            let input = corpus::generate(cell, Fp::<7>::new(0), seed);
            let result = gf2_core::field::factor(&input).unwrap();
            let mut powers: Vec<_> = result
                .factors
                .iter()
                .map(|f| f.multiplicity.get())
                .collect();
            powers.sort_unstable();
            assert_eq!(powers, [2, 3, 4, 7]);
            assert_ne!(result.unit, Fp::new(1));
            assert_eq!(input.len(), 17);
        }
    }

    #[test]
    fn equal_degree_compares_the_full_ordered_result_across_carriers() {
        let cell = Cell::parse("2^8", "16", "equal").unwrap();
        let inputs = cell.inputs();
        let expected = cell.run(Carrier::Byte, &inputs, false).unwrap();
        for carrier in cell.carriers() {
            assert_eq!(cell.run(carrier, &inputs, false).unwrap(), expected);
        }
    }

    #[test]
    fn repeated_corpus_matches_on_every_binary_presentation() {
        for field in ["2^8", "2^16", "2^32"] {
            let cell = Cell::parse(field, "16", "repeated").unwrap();
            let inputs = cell.inputs();
            let reference = cell.run(Carrier::U64, &inputs, false).unwrap();
            for carrier in cell.carriers() {
                assert_eq!(cell.run(carrier, &inputs, false).unwrap(), reference);
            }
        }
    }

    #[test]
    fn a_different_presentation_or_partial_corpus_fails_import() {
        let cell = Cell::parse("2^8", "16", "dense").unwrap();
        let data = cell.inputs();
        let other = Cell::parse("2^16", "16", "dense").unwrap();
        assert!(other.run(Carrier::U64, &data, false).is_err());
        assert!(cell.run(Carrier::U64, &data[..7], false).is_err());
        assert!(cell
            .run(Carrier::U64, &data[..data.len() - 1], false)
            .is_err());
    }

    #[test]
    fn only_dense_boundary_cases_are_valid_and_never_timed() {
        for degree in ["63", "65"] {
            assert!(Cell::parse("2^32", degree, "equal").is_err());
            assert!(!Cell::parse("2^32", degree, "dense").unwrap().timed());
        }
    }

    #[test]
    fn batch_requires_whole_seed_cycles() {
        let fixture = |calls: u64| {
            let elapsed = TARGET.as_nanos() as u64;
            [elapsed.to_le_bytes(), calls.to_le_bytes()].concat()
        };
        assert!(Sample::parse(&fixture(0)).is_err());
        assert!(Sample::parse(&fixture(3)).is_err());
        assert!(Sample::parse(&fixture(4)).is_ok());
        assert!(Sample::parse(&fixture(7)).is_err());
        assert!(Sample::parse(&fixture(8)).is_ok());
    }

    #[test]
    fn quartiles_use_per_factorization_samples() {
        let samples = [81., 25., 49., 16., 9., 64., 4., 1., 36.];
        assert_eq!(measure::quartiles(samples).unwrap(), [9., 25., 49.]);
    }
}
