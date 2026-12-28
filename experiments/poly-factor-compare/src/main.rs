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
use tuning_campaign_support::host::CpuAffinity;
use tuning_campaign_support::timing::TARGET;

use corpus::{Carrier, Cell, SEEDS};
use flint::{Arm, Arms};
use measure::{Sample, ROUNDS};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Samples = BTreeMap<String, [Slot; ROUNDS]>;

#[derive(Clone, Copy, Default)]
enum Slot {
    #[default]
    Unseen,
    Failed(usize),
    Complete(Sample),
}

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

fn timing_cpu(cell: Cell) -> Result<u32> {
    if !cell.timed() {
        return Err("this cell has only an untimed check".into());
    }
    let affinity = CpuAffinity::observe()?;
    let &[cpu] = affinity.cpus() else {
        return Err("timing requires a single-CPU affinity".into());
    };
    Ok(cpu)
}

fn resume(entries: &[Entry], run: &RunRecord) -> Samples {
    let mut samples = Samples::new();
    let mut matching = false;
    for (position, entry) in entries.iter().enumerate() {
        match entry {
            Entry::Start { run: old, .. } => matching = run.identity == old.identity,
            Entry::Batch { arm, round, result } if matching => {
                let slot = &mut samples.entry(arm.clone()).or_default()[*round];
                if !matches!(slot, Slot::Complete(_)) {
                    *slot = match result {
                        Ok(sample) => Slot::Complete(*sample),
                        Err(_) => Slot::Failed(position),
                    };
                }
            }
            _ => {}
        }
    }
    samples
}

fn start(cell: Cell, data: &[u8], arms: &Arms, path: &Path) -> Result<(ExecutionLog, Samples)> {
    let cpu = timing_cpu(cell)?;
    let policy = fs::read_to_string(format!(
        "/sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_governor"
    ))?;
    let configuration = json!({
        "cell":cell, "corpus":Sha256Digest::of(data), "seeds":SEEDS,
        "gf2_seed":0, "flint_rng":"library-internal flint_rand_init",
        "arms":arms.keys().collect::<Vec<_>>(), "references":flint::provenance(arms)?,
        "threads":1, "cpu":cpu, "governor":policy.trim(),
        "host":fs::read_to_string("/proc/sys/kernel/hostname")?.trim(),
        "rounds":ROUNDS, "warm_cycles":2, "timing":"steady-state", "minimum_ns":TARGET.as_nanos(),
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

fn complete_series(series: &[Slot; ROUNDS]) -> Option<[f64; ROUNDS]> {
    let mut times = [0.; ROUNDS];
    for (time, slot) in times.iter_mut().zip(series) {
        let Slot::Complete(sample) = slot else {
            return None;
        };
        *time = sample.ns();
    }
    Some(times)
}

/// Writes a line for every arm and returns whether the comparison is complete.
fn report(
    out: &mut impl Write,
    arms: &Arms,
    samples: &Samples,
    valid: &BTreeSet<String>,
) -> Result<bool> {
    let mut fastest = [None, None];
    let mut complete = 0;
    for (name, arm) in arms {
        if !valid.contains(name) {
            writeln!(out, "{name} incomplete, not verified")?;
            continue;
        }
        let series = samples.get(name).copied().unwrap_or_default();
        let Some(times) = complete_series(&series) else {
            let done = series
                .iter()
                .filter(|slot| matches!(slot, Slot::Complete(_)))
                .count();
            writeln!(out, "{name} incomplete, rounds={done}/{ROUNDS}")?;
            continue;
        };
        complete += 1;
        let [q1, median, q3] = measure::quartiles(times)?;
        writeln!(
            out,
            "{name} median_ns={median} q1_ns={q1} q3_ns={q3} iqr_ns={}",
            q3 - q1
        )?;
        let side = usize::from(matches!(arm, Arm::Flint { .. }));
        if fastest[side].is_none_or(|(_, best)| median < best) {
            fastest[side] = Some((name, median));
        }
    }
    if complete < arms.len() {
        writeln!(
            out,
            "partial comparison, {complete}/{} configurations complete",
            arms.len()
        )?;
    }
    let [Some((gf2, g)), Some((flint, f))] = fastest else {
        writeln!(out, "no matched comparison")?;
        return Ok(false);
    };
    writeln!(out, "fastest verified {gf2} {flint} FLINT/gf2={}", f / g)?;
    Ok(complete == arms.len())
}

fn pending(valid: &BTreeSet<String>, samples: &Samples) -> Vec<(String, usize)> {
    let mut order: Vec<_> = valid.iter().collect();
    let mut batches = Vec::new();
    let mut retries = BTreeMap::new();
    for round in 0..ROUNDS {
        for &name in &order {
            match samples
                .get(name)
                .map_or(Slot::Unseen, |series| series[round])
            {
                Slot::Unseen => batches.push((name.clone(), round)),
                Slot::Failed(position) => {
                    retries.insert(position, (name.clone(), round));
                }
                Slot::Complete(_) => {}
            }
        }
        order.rotate_left(1);
    }
    // A retry that fails moves behind every other retry, even with a one-batch limit.
    batches.extend(retries.into_values());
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
    let valid = validate(cell, &data, &arms, Some(&mut log))?;
    if valid.is_empty() {
        return Err("no valid configurations".into());
    }
    let mut out = std::io::stdout();
    let mut failed = BTreeSet::new();
    for (name, round) in pending(&valid, &samples) {
        if failed.contains(&name) {
            continue;
        }
        if budget == 0 {
            report(&mut out, &arms, &samples, &valid)?;
            println!("batch limit reached, resume with the same command");
            return Ok(());
        }
        budget -= 1;
        let result = measure::invoke(cell, &arms[&name], &data, true)
            .and_then(|bytes| Sample::parse(&bytes))
            .map_err(|e| e.to_string());
        match &result {
            Ok(sample) => samples.entry(name.clone()).or_default()[round] = Slot::Complete(*sample),
            Err(message) => {
                eprintln!("{name} round={round} {message}");
                failed.insert(name.clone());
            }
        }
        log.append(&Entry::Batch {
            arm: name,
            round,
            result,
        })?;
    }
    if !report(&mut out, &arms, &samples, &valid)? {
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
                timing_cpu(cell)?;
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

    fn report_text(arms: &Arms, samples: &Samples, valid: &BTreeSet<String>) -> (String, bool) {
        let mut out = Vec::new();
        let complete = report(&mut out, arms, samples, valid).unwrap();
        (String::from_utf8(out).unwrap(), complete)
    }

    fn sample_bytes(calls: u64) -> Vec<u8> {
        let elapsed = TARGET.as_nanos() as u64;
        [elapsed.to_le_bytes(), calls.to_le_bytes()].concat()
    }

    #[test]
    fn resume_one_batch_rotates_through_unseen_slots_then_retries() {
        let run = run_record();
        let valid = BTreeSet::from(["a".into(), "b".into()]);
        let mut entries = Vec::new();
        for _ in 0..3 {
            for round in 0..ROUNDS {
                let expected = if round.is_multiple_of(2) {
                    ["a", "b"]
                } else {
                    ["b", "a"]
                };
                for name in expected {
                    entries.push(start_entry(&run));
                    let samples = resume(&entries, &run);
                    let (arm, selected) = pending(&valid, &samples).into_iter().next().unwrap();
                    assert_eq!((arm.as_str(), selected), (name, round));
                    entries.push(Entry::Batch {
                        arm,
                        round: selected,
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
        let sample = |calls| Sample::parse(&sample_bytes(calls)).unwrap();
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
        let Slot::Complete(first) = samples["b"][0] else {
            panic!("success was lost");
        };
        assert_eq!(first.ns(), sample(4).ns());
        let valid = BTreeSet::from(["a".into(), "b".into(), "c".into()]);
        let work = pending(&valid, &samples);
        assert_eq!(work.len(), ROUNDS * valid.len() - 1);
        assert_eq!(work[0], ("c".into(), 0));
        assert_eq!(work.last().unwrap(), &("a".into(), 0));
    }

    #[test]
    fn resume_requires_complete_verified_series_to_finish() {
        let cell = Cell::parse("7", "16", "dense").unwrap();
        let arms = flint::configurations(cell, Path::new("."));
        let mut valid: BTreeSet<_> = arms.keys().cloned().collect();
        let run = run_record();
        let mut entries = vec![start_entry(&run)];
        let sample = Sample::parse(&sample_bytes(4)).unwrap();
        let mut work = pending(&valid, &Samples::new());
        let (name, round) = work.pop().unwrap();
        for (arm, round) in work {
            entries.push(Entry::Batch {
                arm,
                round,
                result: Ok(sample),
            });
        }
        entries.push(Entry::Batch {
            arm: name.clone(),
            round,
            result: Err("timeout".into()),
        });
        let partial = resume(&entries, &run);
        assert!(complete_series(&partial[&name]).is_none());
        assert!(!report_text(&arms, &partial, &valid).1);
        assert_eq!(pending(&valid, &partial), [(name.clone(), round)]);
        entries.push(start_entry(&run));
        entries.push(Entry::Batch {
            arm: name.clone(),
            round,
            result: Ok(sample),
        });
        let complete = resume(&entries, &run);
        assert!(pending(&valid, &complete).is_empty());
        assert!(report_text(&arms, &complete, &valid).1);
        valid.remove(&name);
        assert!(!report_text(&arms, &complete, &valid).1);
    }

    #[test]
    fn report_names_every_arm_and_its_completed_rounds() {
        let cell = Cell::parse("7", "16", "dense").unwrap();
        let arms = flint::configurations(cell, Path::new("."));
        let sample = Slot::Complete(Sample::parse(&sample_bytes(4)).unwrap());
        let mut samples: Samples = arms.keys().map(|n| (n.clone(), [sample; ROUNDS])).collect();
        let mut valid: BTreeSet<_> = arms.keys().cloned().collect();
        let (partial, unseen, unverified) = (
            "flint-native-nmod-berlekamp",
            "flint-native-lto-nmod-berlekamp",
            "flint-system-nmod-berlekamp",
        );
        let series = samples.get_mut(partial).unwrap();
        series[2..].fill(Slot::Unseen);
        series[2] = Slot::Failed(0);
        samples.remove(unseen);
        valid.remove(unverified);

        let (text, complete) = report_text(&arms, &samples, &valid);
        assert!(!complete);
        for line in [
            format!("{partial} incomplete, rounds=2/9"),
            format!("{unseen} incomplete, rounds=0/9"),
            format!("{unverified} incomplete, not verified"),
            format!(
                "partial comparison, {}/{} configurations complete",
                arms.len() - 3,
                arms.len()
            ),
        ] {
            assert!(text.lines().any(|found| found == line), "{line}: {text}");
        }
        for name in arms.keys() {
            let prefix = format!("{name} ");
            assert_eq!(text.lines().filter(|l| l.starts_with(&prefix)).count(), 1);
        }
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
        assert!(Sample::parse(&sample_bytes(0)).is_err());
        assert!(Sample::parse(&sample_bytes(3)).is_err());
        assert!(Sample::parse(&sample_bytes(4)).is_ok());
        assert!(Sample::parse(&sample_bytes(7)).is_err());
        assert!(Sample::parse(&sample_bytes(8)).is_ok());
    }

    #[test]
    fn quartiles_use_per_factorization_samples() {
        let samples = [81., 25., 49., 16., 9., 64., 4., 1., 36.];
        assert_eq!(measure::quartiles(samples).unwrap(), [9., 25., 49.]);
    }
}
