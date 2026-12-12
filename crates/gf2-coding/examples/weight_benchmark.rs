//! Resident exact weight benchmark for the JSON Lines campaign protocol.
//! Build in release mode with `--features parallel` and set `RAYON_NUM_THREADS`.

use gf2_coding::error::CodeError;
use gf2_coding::weight::{
    macwilliams, macwilliams_over, weight_distribution, weight_distribution_over,
};
use gf2_core::field::{matrix::FieldMatrix, FieldIdentity};
use gf2_core::gf2m::{Gf2mWide, Gf2mWideConfig};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{ConstQuotient, ConstQuotientConfig};
use gf2_core::BitMatrix;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::env;
use std::error::Error;
use std::fs::File;
use std::io::{self, BufRead, Write};
use std::time::Instant;

struct Gf4Modulus;

impl Gf2mWideConfig<1> for Gf4Modulus {
    const M: usize = 2;
    const MODULUS: [u64; 1] = [0b11];
}

type Gf4 = Gf2mWide<1, Gf4Modulus>;

struct Gf9Modulus;

impl ConstQuotientConfig<2> for Gf9Modulus {
    type BaseField = Fp<3>;
    const MODULUS: [Fp<3>; 2] = [Fp::new(1), Fp::new(0)];
}

type Gf9 = ConstQuotient<2, Gf9Modulus>;

type RunnerResult<T> = Result<T, Box<dyn Error>>;

#[derive(Clone, Copy)]
enum Operation {
    Weights,
    Dual,
}

#[derive(Deserialize)]
struct Request {
    fixture: Fixture,
    batch: usize,
}

#[derive(Deserialize)]
struct Fixture {
    q: usize,
    n: usize,
    seed: u64,
    rows: Vec<Vec<usize>>,
    weights: Vec<u128>,
    dual: Vec<u128>,
}

#[derive(Serialize)]
struct Measurement {
    ns: u128,
    bins: Vec<u128>,
}

impl Fixture {
    fn measure(&self, operation: Operation, batch: usize) -> RunnerResult<Measurement> {
        if batch == 0 {
            return Err("batch must be positive".into());
        }
        let expected = match operation {
            Operation::Weights => &self.weights,
            Operation::Dual => &self.dual,
        };

        if self.q == 2 {
            return match operation {
                Operation::Weights => {
                    self.validate_rows()?;
                    let mut matrix = BitMatrix::zeros(self.rows.len(), self.n);
                    for (r, row) in self.rows.iter().enumerate() {
                        for (c, &symbol) in row.iter().enumerate() {
                            matrix.set(r, c, symbol == 1);
                        }
                    }
                    measure(matrix, batch, expected, |input| {
                        Ok(weight_distribution(input))
                    })
                }
                Operation::Dual => measure(self.weights.clone(), batch, expected, |input| {
                    macwilliams(input)
                }),
            };
        }

        match self.q {
            3 => self.measure_over(operation, batch, expected, &[0, 1, 2].map(Fp::<3>::new)),
            4 => self.measure_over(operation, batch, expected, &[0, 1, 2, 3].map(Gf4::from_u64)),
            5 => self.measure_over(
                operation,
                batch,
                expected,
                &[0, 1, 2, 3, 4].map(Fp::<5>::new),
            ),
            9 => {
                let alphabet: [Gf9; 9] = std::array::from_fn(|symbol| {
                    let symbol = symbol as u64;
                    Gf9::new([Fp::new(symbol % 3), Fp::new(symbol / 3)])
                });
                self.measure_over(operation, batch, expected, &alphabet)
            }
            _ => Err("unsupported field order".into()),
        }
    }

    fn validate_rows(&self) -> RunnerResult<()> {
        if self
            .rows
            .iter()
            .any(|row| row.len() != self.n || row.iter().any(|&symbol| symbol >= self.q))
        {
            return Err("invalid generator matrix".into());
        }
        Ok(())
    }

    fn measure_over<F: FieldIdentity>(
        &self,
        operation: Operation,
        batch: usize,
        expected: &[u128],
        alphabet: &[F],
    ) -> RunnerResult<Measurement> {
        match operation {
            Operation::Weights => {
                self.validate_rows()?;
                let mut matrix = FieldMatrix::new(self.rows.len(), self.n, alphabet[0].clone());
                for (r, row) in self.rows.iter().enumerate() {
                    for (c, &symbol) in row.iter().enumerate() {
                        matrix.set(r, c, alphabet[symbol].clone());
                    }
                }
                measure(matrix, batch, expected, weight_distribution_over)
            }
            Operation::Dual => {
                let field = alphabet[0].field_id();
                measure(self.weights.clone(), batch, expected, |input| {
                    macwilliams_over(&field, input)
                })
            }
        }
    }
}

fn measure<T: Clone>(
    input: T,
    batch: usize,
    expected: &[u128],
    operation: impl FnMut(&T) -> Result<Vec<u128>, CodeError>,
) -> RunnerResult<Measurement> {
    let inputs = vec![input; batch];
    let start = Instant::now();
    let answers = inputs
        .iter()
        .map(operation)
        .collect::<Result<Vec<_>, _>>()?;
    let ns = start.elapsed().as_nanos();

    if answers.iter().any(|answer| answer != expected) {
        return Err("histogram mismatch".into());
    }
    let bins = answers.into_iter().next().expect("batch is positive");
    Ok(Measurement { ns, bins })
}

fn main() -> RunnerResult<()> {
    let mut args = env::args().skip(1);
    let operation = match (args.next().as_deref(), args.next()) {
        (Some("weights"), None) => Operation::Weights,
        (Some("dual"), None) => Operation::Dual,
        _ => return Err("usage: weight_benchmark weights|dual".into()),
    };
    let threads = match env::var("RAYON_NUM_THREADS") {
        Ok(value) => value.parse::<usize>()?,
        Err(env::VarError::NotPresent) => 1,
        Err(error) => return Err(error.into()),
    };
    if threads == 0 {
        return Err("RAYON_NUM_THREADS must be positive".into());
    }
    #[cfg(feature = "parallel")]
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .use_current_thread()
        .build_global()?;
    #[cfg(not(feature = "parallel"))]
    if threads != 1 {
        return Err("multiple threads require the parallel feature".into());
    }

    let executable = env::current_exe()?;
    let mut hasher = Sha256::new();
    io::copy(&mut File::open(&executable)?, &mut hasher)?;
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(
        &mut stdout,
        &serde_json::json!({
            "name": "gf2",
            "version": env!("CARGO_PKG_VERSION"),
            "threads": threads,
            "executable": executable,
            "sha256": format!("{:x}", hasher.finalize()),
        }),
    )?;
    writeln!(stdout)?;
    stdout.flush()?;

    for line in io::stdin().lock().lines() {
        let request: Request = serde_json::from_str(&line?)?;
        let fixture = request.fixture;
        let result = fixture.measure(operation, request.batch).map_err(|error| {
            format!(
                "q={} n={} seed={}: {error}",
                fixture.q, fixture.n, fixture.seed
            )
        })?;
        serde_json::to_writer(&mut stdout, &result)?;
        writeln!(stdout)?;
        stdout.flush()?;
    }
    Ok(())
}
