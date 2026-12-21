//! Fixture, arm protocol, configuration and reduction of the packed GF(2)
//! characteristic and minimal polynomial comparison (@/issue/8398f25e).

#![deny(unsafe_code)]

use std::fmt;
use std::io::{self, Write};
use std::str::FromStr;

use gf2_core::rng::splitmix64;
use gf2_core::{BitMatrix, BitPoly};
use serde::{Deserialize, Serialize};

/// The two matrix invariants the comparison times.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Operation {
    /// Characteristic polynomial, `n + 1` coefficients.
    Charpoly,
    /// Minimal polynomial of the matrix, at most `n + 1` coefficients.
    Minpoly,
}

impl Operation {
    /// The command-line and arm-protocol spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Charpoly => "charpoly",
            Self::Minpoly => "minpoly",
        }
    }

    /// Computes the invariant with the packed `BitMatrix` route.
    pub fn apply(self, a: &BitMatrix) -> BitPoly {
        match self {
            Self::Charpoly => a.charpoly(),
            Self::Minpoly => a.minpoly(),
        }
    }
}

impl FromStr for Operation {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "charpoly" => Ok(Self::Charpoly),
            "minpoly" => Ok(Self::Minpoly),
            _ => Err(format!("unknown operation {s:?}")),
        }
    }
}

impl fmt::Display for Operation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Writes the `n × n` fixture: entry `(i, j)` is the low bit of the
/// `(i n + j)`-th SplitMix64 output from `seed`, one row of `0`/`1` per line.
///
/// # Errors
///
/// Fails when `out` refuses the write.
pub fn write_fixture(out: &mut impl Write, n: usize, seed: u64) -> io::Result<()> {
    let mut state = seed;
    let mut row = vec![b'0'; n + 1];
    row[n] = b'\n';
    for _ in 0..n {
        for cell in &mut row[..n] {
            *cell = b'0' + (splitmix64(&mut state) & 1) as u8;
        }
        out.write_all(&row)?;
    }
    Ok(())
}

/// Parses a fixture written by [`write_fixture`].
///
/// # Errors
///
/// Fails unless the text is `n` lines of `n` binary digits each.
pub fn read_fixture(text: &[u8]) -> Result<BitMatrix, String> {
    let rows: Vec<&[u8]> = text
        .strip_suffix(b"\n")
        .unwrap_or(text)
        .split(|&b| b == b'\n')
        .filter(|_| !text.is_empty())
        .collect();
    let n = rows.len();
    let mut a = BitMatrix::zeros(n, n);
    for (i, row) in rows.iter().enumerate() {
        if row.len() != n {
            return Err(format!("row {i} has {} entries, expected {n}", row.len()));
        }
        for (j, &cell) in row.iter().enumerate() {
            match cell {
                b'0' => {}
                b'1' => a.set(i, j, true),
                _ => return Err(format!("row {i} column {j} is not a binary digit")),
            }
        }
    }
    Ok(a)
}

/// Ascending coefficients as binary digits, constant term first.
pub fn coefficients(p: &BitPoly) -> String {
    let len = p.degree().map_or(0, |d| d + 1);
    (0..len)
        .map(|i| char::from(b'0' + ((p.words()[i / 64] >> (i % 64)) & 1) as u8))
        .collect()
}

/// One arm reply: `<ns> <length> <coefficients>` on a single stdout line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// Nanoseconds of the timed public call, preserving copy included.
    pub ns: u64,
    /// Ascending binary coefficients, constant term first.
    pub coefficients: String,
}

/// Parses and validates a reply for `operation` at order `n`: a monic
/// polynomial of degree `n` for the characteristic polynomial and of degree
/// `1..=n` for the minimal polynomial.
///
/// # Errors
///
/// Names the first violated condition.
pub fn parse_reply(stdout: &str, operation: Operation, n: usize) -> Result<Reply, String> {
    let mut lines = stdout.lines();
    let line = lines.next().ok_or("empty reply")?;
    if lines.next().is_some() {
        return Err("reply has more than one line".into());
    }
    let fields: Vec<&str> = line.split(' ').collect();
    let [ns, len, bits] = fields[..] else {
        return Err(format!("reply has {} fields, expected 3", fields.len()));
    };
    let ns: u64 = ns.parse().map_err(|_| format!("bad nanoseconds {ns:?}"))?;
    let len: usize = len.parse().map_err(|_| format!("bad length {len:?}"))?;
    if len != bits.len() || !bits.bytes().all(|b| b == b'0' || b == b'1') {
        return Err("coefficients are not `length` binary digits".into());
    }
    if !bits.ends_with('1') {
        return Err("polynomial is not monic".into());
    }
    let degree = len - 1;
    let expected = match operation {
        Operation::Charpoly => degree == n,
        Operation::Minpoly => (1..=n).contains(&degree) || n == 0,
    };
    if !expected {
        return Err(format!("degree {degree} is impossible at order {n}"));
    }
    Ok(Reply {
        ns,
        coefficients: bits.to_owned(),
    })
}

/// Whether an arm configuration may be timed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    /// Qualified; timed when it also passes this run's qualification orders.
    Eligible,
    /// Rerun at the qualification orders only, never timed. Carries the
    /// failure the earlier qualification observed.
    Excluded {
        /// The observed failure that excluded the configuration.
        recorded: String,
    },
}

/// One reference configuration from `arms.tsv`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arm {
    /// Unique configuration name.
    pub name: String,
    /// Operations the configuration offers.
    pub operations: Vec<Operation>,
    /// Admission to timing.
    pub admission: Admission,
    /// Command tokens before `<operation> <fixture>`, with `${STAGE}` and
    /// `${EXPERIMENT}` unexpanded.
    pub command: Vec<String>,
}

impl Arm {
    /// Command tokens with the placeholders expanded.
    pub fn expanded(&self, stage: &str, experiment: &str) -> Vec<String> {
        self.command
            .iter()
            .map(|t| {
                t.replace("${STAGE}", stage)
                    .replace("${EXPERIMENT}", experiment)
            })
            .collect()
    }
}

/// Parses `arms.tsv`: tab-separated `name`, comma-separated operations,
/// `eligible` or `excluded`, the space-separated command, and the recorded
/// failure of an excluded configuration. `#` lines are comments.
///
/// # Errors
///
/// Names the first malformed line, a duplicate name, an eligible arm with a
/// recorded failure or an excluded arm without one.
pub fn parse_arms(text: &str) -> Result<Vec<Arm>, String> {
    let mut arms: Vec<Arm> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let at = |message: String| format!("arms line {}: {message}", index + 1);
        let fields: Vec<&str> = line.split('\t').collect();
        let [name, operations, admission, command, recorded] = fields[..] else {
            return Err(at(format!("{} fields, expected 5", fields.len())));
        };
        let operations = operations
            .split(',')
            .map(str::parse)
            .collect::<Result<Vec<Operation>, _>>()
            .map_err(at)?;
        let admission = match (admission, recorded) {
            ("eligible", "") => Admission::Eligible,
            ("excluded", recorded) if !recorded.is_empty() => Admission::Excluded {
                recorded: recorded.to_owned(),
            },
            _ => {
                return Err(at(format!(
                    "admission {admission:?} with failure {recorded:?}"
                )))
            }
        };
        if name == GF2 || arms.iter().any(|arm| arm.name == name) {
            return Err(at(format!("duplicate arm {name}")));
        }
        arms.push(Arm {
            name: name.to_owned(),
            operations,
            admission,
            command: command.split(' ').map(str::to_owned).collect(),
        });
    }
    Ok(arms)
}

/// The gf2 arm's name; every other arm's coefficients are checked against it.
pub const GF2: &str = "gf2";

/// The outcome of one arm call, decided outside its timed region.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum Outcome {
    /// Every coefficient equals gf2's.
    Match,
    /// A valid polynomial that differs from gf2's.
    Mismatch {
        /// First differing ascending coefficient, or the shorter length.
        first_difference: usize,
    },
    /// The configuration's executable is not staged.
    Absent {
        /// The missing path.
        path: String,
    },
    /// The per-call bound expired.
    Timeout {
        /// The bound in seconds.
        bound_s: u64,
    },
    /// A nonzero exit or a signal.
    Crash {
        /// Exit status or signal and the last line of standard error.
        detail: String,
    },
    /// Exit zero with a reply that violates the protocol.
    Invalid {
        /// The violated condition.
        detail: String,
    },
}

/// Index of the first differing coefficient, or `None` when equal.
pub fn first_difference(expected: &str, got: &str) -> Option<usize> {
    expected
        .bytes()
        .zip(got.bytes())
        .position(|(a, b)| a != b)
        .or_else(|| (expected.len() != got.len()).then(|| expected.len().min(got.len())))
}

/// The arms repeated after the first timed round: every reference whose
/// first-round time is within `factor` of the fastest reference's.
pub fn contenders<'a>(first_round: &[(&'a str, u64)], factor: f64) -> Vec<&'a str> {
    let Some(fastest) = first_round.iter().map(|&(_, ns)| ns).min() else {
        return Vec::new();
    };
    first_round
        .iter()
        .filter(|&&(_, ns)| ns as f64 <= factor * fastest as f64)
        .map(|&(name, _)| name)
        .collect()
}

/// The upper median: element `len / 2` of the sorted samples.
///
/// # Panics
///
/// Panics on an empty slice.
pub fn median(samples: &[u64]) -> u64 {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    sorted[sorted.len() / 2]
}

/// `names` rotated left by `round`, so each round starts with a different arm.
pub fn rotation<T: Clone>(names: &[T], round: usize) -> Vec<T> {
    let mut rotated = names.to_vec();
    if !rotated.is_empty() {
        let shift = round % rotated.len();
        rotated.rotate_left(shift);
    }
    rotated
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(n: usize, seed: u64) -> Vec<u8> {
        let mut out = Vec::new();
        write_fixture(&mut out, n, seed).unwrap();
        out
    }

    #[test]
    fn fixture_is_row_major_low_bits_of_splitmix64() {
        for n in [0, 1, 63, 64, 65] {
            let text = fixture(n, 12345);
            let a = read_fixture(&text).unwrap();
            assert_eq!((a.rows(), a.cols()), (n, n));
            let mut state = 12345;
            for i in 0..n {
                for j in 0..n {
                    assert_eq!(a.get(i, j), splitmix64(&mut state) & 1 == 1, "({i}, {j})");
                }
            }
        }
    }

    #[test]
    fn fixture_rejects_ragged_and_non_binary_rows() {
        assert!(read_fixture(b"01\n1\n").is_err());
        assert!(read_fixture(b"02\n10\n").is_err());
        assert!(read_fixture(b"010\n100\n").is_err());
    }

    #[test]
    fn coefficients_are_ascending_and_cross_word_boundaries() {
        assert_eq!(coefficients(&BitPoly::from_exponents(&[2, 0])), "101");
        assert_eq!(coefficients(&BitPoly::one()), "1");
        let high = coefficients(&BitPoly::from_exponents(&[64, 1]));
        assert_eq!(high.len(), 65);
        assert_eq!(&high[..2], "01");
        assert!(high.ends_with('1'));
    }

    #[test]
    fn gf2_arm_on_the_fixture_matches_the_field_matrix_route() {
        use gf2_core::field::matrix::FieldMatrix;
        use gf2_core::gfp::Fp;
        for n in [1, 63, 64, 65] {
            let a = read_fixture(&fixture(n, 12345)).unwrap();
            let mut f = FieldMatrix::<Fp<2>>::zeros(n, n);
            for i in 0..n {
                for j in 0..n {
                    f.set(i, j, Fp::<2>::new(a.get(i, j) as u64));
                }
            }
            for (operation, expected) in [
                (Operation::Charpoly, f.charpoly()),
                (Operation::Minpoly, f.minpoly()),
            ] {
                let bits: String = expected
                    .iter()
                    .map(|c| char::from(b'0' + c.value() as u8))
                    .collect();
                assert_eq!(coefficients(&operation.apply(&a)), bits, "{operation} {n}");
            }
        }
    }

    #[test]
    fn replies_are_validated_per_operation() {
        let ok = parse_reply("17 3 101\n", Operation::Charpoly, 2).unwrap();
        assert_eq!(ok.ns, 17);
        assert_eq!(ok.coefficients, "101");
        assert!(parse_reply("17 3 101", Operation::Charpoly, 3).is_err());
        assert!(parse_reply("17 2 11", Operation::Minpoly, 2).is_ok());
        assert!(parse_reply("17 3 110", Operation::Minpoly, 2).is_err());
        assert!(parse_reply("17 3 11", Operation::Minpoly, 2).is_err());
        assert!(parse_reply("17 3 1a1", Operation::Minpoly, 2).is_err());
        assert!(parse_reply("17 3 101\n1 1 1\n", Operation::Charpoly, 2).is_err());
        assert!(parse_reply("", Operation::Charpoly, 2).is_err());
    }

    #[test]
    fn differences_locate_the_first_coefficient_or_length() {
        assert_eq!(first_difference("1011", "1011"), None);
        assert_eq!(first_difference("1011", "1001"), Some(2));
        assert_eq!(first_difference("101", "1011"), Some(3));
    }

    #[test]
    fn arms_parse_and_reject_inconsistent_admission() {
        let text = "# comment\n\
            a\tcharpoly,minpoly\teligible\t${STAGE}/a --x\t\n\
            b\tcharpoly\texcluded\t${EXPERIMENT}/b\texit 255 at 63\n";
        let arms = parse_arms(text).unwrap();
        assert_eq!(arms.len(), 2);
        assert_eq!(
            arms[0].operations,
            [Operation::Charpoly, Operation::Minpoly]
        );
        assert_eq!(arms[0].expanded("/s", "/e"), ["/s/a", "--x"]);
        assert_eq!(
            arms[1].admission,
            Admission::Excluded {
                recorded: "exit 255 at 63".into()
            }
        );
        assert!(parse_arms("a\tcharpoly\teligible\tx\tfailure\n").is_err());
        assert!(parse_arms("a\tcharpoly\texcluded\tx\t\n").is_err());
        assert!(parse_arms("a\tcharpoly\teligible\tx\t\na\tminpoly\teligible\ty\t\n").is_err());
        assert!(parse_arms("gf2\tcharpoly\teligible\tx\t\n").is_err());
        assert!(parse_arms("a\tdet\teligible\tx\t\n").is_err());
    }

    #[test]
    fn the_tracked_arm_table_parses() {
        let arms = parse_arms(include_str!("../arms.tsv")).unwrap();
        assert!(arms.iter().any(|a| a.admission == Admission::Eligible));
        assert!(arms
            .iter()
            .any(|a| matches!(a.admission, Admission::Excluded { .. })));
    }

    #[test]
    fn contenders_are_within_the_factor_of_the_fastest() {
        let round = [("a", 100), ("b", 199), ("c", 201), ("d", 200)];
        assert_eq!(contenders(&round, 2.0), ["a", "b", "d"]);
        assert!(contenders(&[], 2.0).is_empty());
    }

    #[test]
    fn median_and_rotation() {
        assert_eq!(median(&[5, 1, 3]), 3);
        assert_eq!(median(&[4, 1, 3, 2]), 3);
        assert_eq!(rotation(&["g", "a", "b"], 1), ["a", "b", "g"]);
        assert_eq!(rotation(&["g", "a", "b"], 3), ["g", "a", "b"]);
    }
}
