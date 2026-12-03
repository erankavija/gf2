//! Lights Out nullity campaign for @/issue/f277809b.

#![forbid(unsafe_code)]

mod campaign;

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use clap::{error::ErrorKind, value_parser, Arg, ArgMatches, Command as Cli};
use experiments_common::{CpuIdentity, ExecutionLog, Sha256Digest};
use serde::Serialize;

use campaign::{Results, Sweep};

#[derive(Serialize)]
struct Run {
    executable_sha256: Sha256Digest,
    configuration: Sweep,
    seed: Option<u64>,
    host: Host,
    workers: usize,
    results: Results,
}

#[derive(Serialize)]
struct Host {
    hostname: String,
    cpu: CpuIdentity,
}

impl Host {
    fn observe() -> io::Result<Self> {
        let hostname = fs::read_to_string("/proc/sys/kernel/hostname")?
            .trim()
            .to_owned();
        let summary = lscpu(&[])?;
        let cpu_model = summary
            .lines()
            .find_map(|line| line.strip_prefix("Model name:"))
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .ok_or_else(|| io::Error::other("lscpu did not report the CPU model"))?
            .to_owned();
        let topology = lscpu(&["--parse=SOCKET,CORE"])?;
        let threads = topology
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'));
        let logical_threads = threads.clone().count();
        if logical_threads == 0 {
            return Err(io::Error::other("lscpu did not report the CPU topology"));
        }
        let physical_cores = threads.collect::<BTreeSet<_>>().len();
        Ok(Self {
            hostname,
            cpu: CpuIdentity {
                model: cpu_model,
                physical_cores: u32::try_from(physical_cores).map_err(io::Error::other)?,
                logical_threads: u32::try_from(logical_threads).map_err(io::Error::other)?,
            },
        })
    }
}

fn lscpu(args: &[&str]) -> io::Result<String> {
    let output = Command::new("lscpu")
        .env("LC_ALL", "C")
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "lscpu exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    String::from_utf8(output.stdout).map_err(io::Error::other)
}

fn cli() -> Cli {
    let bound = |name| Arg::new(name).long(name).value_parser(value_parser!(usize));
    let exponent = |name| Arg::new(name).long(name).value_parser(value_parser!(u32));

    Cli::new("lights-out-nullity")
        .about("Evaluate Lights Out nullities by Sutner's formula")
        .subcommand_required(true)
        .arg(
            Arg::new("output")
                .long("output")
                .global(true)
                .value_parser(value_parser!(PathBuf))
                .help("Directory outside the checkout for the append-only run log"),
        )
        .subcommand(
            Cli::new("check-bfile")
                .about("Compare a contiguous range with a supplied OEIS b-file")
                .arg(
                    Arg::new("path")
                        .required(true)
                        .value_parser(value_parser!(PathBuf)),
                )
                .arg(bound("min-side").default_value("1"))
                .arg(bound("max-side").default_value("25000")),
        )
        .subcommand(
            Cli::new("conjecture-5-1")
                .about("Evaluate the nullity at side 2 × 3^k − 1")
                .arg(exponent("min-k").default_value("1"))
                .arg(exponent("max-k").required(true)),
        )
        .subcommand(
            Cli::new("powers")
                .about("Compare nullities for odd bases and their powers")
                .arg(bound("min-base").default_value("1"))
                .arg(bound("max-base").required(true))
                .arg(bound("cube-max-side").required(true)),
        )
        .subcommand(
            Cli::new("primes")
                .about("Compare nullities for primes and their squares")
                .arg(bound("min-prime").default_value("2"))
                .arg(bound("max-prime").required(true)),
        )
}

fn configuration(command: &str, args: &ArgMatches) -> Sweep {
    let number = |name| *args.get_one::<usize>(name).expect("bound has a value");
    let exponent = |name| *args.get_one::<u32>(name).expect("exponent has a value");
    match command {
        "check-bfile" => Sweep::CheckBfile {
            path: args
                .get_one::<PathBuf>("path")
                .expect("path is required")
                .clone(),
            min_side: number("min-side"),
            max_side: number("max-side"),
        },
        "conjecture-5-1" => Sweep::Conjecture51 {
            min_k: exponent("min-k"),
            max_k: exponent("max-k"),
        },
        "powers" => Sweep::Powers {
            min_base: number("min-base"),
            max_base: number("max-base"),
            cube_max_side: number("cube-max-side"),
        },
        "primes" => Sweep::Primes {
            min_prime: number("min-prime"),
            max_prime: number("max-prime"),
        },
        _ => unreachable!("clap checks the command name"),
    }
}

fn main() -> io::Result<ExitCode> {
    let args = cli().get_matches();
    let Some(output) = args.get_one::<PathBuf>("output") else {
        cli()
            .error(
                ErrorKind::MissingRequiredArgument,
                "--output <DIRECTORY> is required",
            )
            .exit();
    };
    let (command, options) = args.subcommand().expect("subcommand is required");
    let configuration = configuration(command, options);
    let mut log = ExecutionLog::open(&output.join("execution.jsonl"))?;
    let executable_sha256 = Sha256Digest::of_file(Path::new("/proc/self/exe"))?;
    let host = Host::observe()?;
    let workers = rayon::current_num_threads();
    let results = configuration.evaluate()?;
    let mismatch = matches!(&results, Results::Bfile { mismatches, .. } if !mismatches.is_empty());
    log.append(&Run {
        executable_sha256,
        configuration,
        seed: None,
        host,
        workers,
        results,
    })?;
    if mismatch {
        eprintln!("b-file mismatch; see the run log for the computed and supplied values");
        Ok(ExitCode::FAILURE)
    } else {
        Ok(ExitCode::SUCCESS)
    }
}
