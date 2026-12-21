//! Writes gf2-core's shared polynomial cases as a text fixture and checks the
//! FLINT and NTL answers to it against the test oracle.
//!
//! `poly-oracle-compare emit <dir>` writes `<dir>/cases.txt`;
//! `poly-oracle-compare check <dir>` reads `cases.txt`, `flint.txt` and
//! `ntl.txt` there, prints one summary row per field and operation, and
//! exits non-zero on any disagreement. The line format is in `README.md`.

#[path = "../../../crates/gf2-core/tests/support/poly_cases.rs"]
mod cases;

use cases::{oracle, FieldSpec};
use gf2_core::field::two_adic::{BABYBEAR_P, KOALABEAR_P};
use gf2_core::field::TwoAdicField;
use gf2_core::gfp::Fp;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::process::ExitCode;
use std::{env, fs};

const FIELDS: [(&str, FieldSpec); 4] = [
    (
        "Fp<65537>",
        FieldSpec {
            p: 65537,
            transform_log2: Some(<Fp<65537> as TwoAdicField>::TWO_ADICITY),
        },
    ),
    (
        "BabyBear",
        FieldSpec {
            p: BABYBEAR_P,
            transform_log2: Some(<Fp<{ BABYBEAR_P }> as TwoAdicField>::TWO_ADICITY),
        },
    ),
    (
        "KoalaBear",
        FieldSpec {
            p: KOALABEAR_P,
            transform_log2: Some(<Fp<{ KOALABEAR_P }> as TwoAdicField>::TWO_ADICITY),
        },
    ),
    (
        "Fp<65521>",
        FieldSpec {
            p: 65521,
            transform_log2: None,
        },
    ),
];

enum Expect {
    /// The answer vectors.
    Exact(Vec<Vec<u64>>),
    /// A power-series inverse of `f` modulo `x^k`, checked by the oracle
    /// product.
    Inverse { f: Vec<u64>, k: usize },
}

struct Case {
    field: &'static str,
    p: u64,
    op: &'static str,
    name: String,
    inputs: Vec<Vec<u64>>,
    expect: Expect,
}

fn inventory() -> Vec<Case> {
    let mut out = Vec::new();
    for (field, spec) in FIELDS {
        let p = spec.p;
        let mut push = |op, name: String, inputs, expect| {
            out.push(Case {
                field,
                p,
                op,
                name,
                inputs,
                expect,
            })
        };
        // Padding boundaries up to 2^16 keep the fixture small.
        let padding = cases::padding_exponents(spec, 0..=cases::STRUCTURED_MAX_LOG2)
            .flat_map(|k| [1usize << k, (1 << k) + 1])
            .map(|out| cases::padding_product(spec, out));
        for c in cases::products(spec)
            .into_iter()
            .chain(cases::structured_products(spec))
            .chain(padding)
        {
            let want = oracle::mul(p, &c.a, &c.b);
            push("mul", c.name, vec![c.a, c.b], Expect::Exact(vec![want]));
        }
        for c in cases::divisions(spec)
            .into_iter()
            .chain(cases::structured_divisions(spec))
        {
            let (q, r) = oracle::div_rem(p, &c.dividend, &c.divisor);
            push(
                "divrem",
                c.name,
                vec![c.dividend, c.divisor],
                Expect::Exact(vec![q, r]),
            );
        }
        for c in cases::evaluations(spec)
            .into_iter()
            .chain(cases::structured_evaluations(spec))
        {
            let want = c.points.iter().map(|&x| oracle::horner(p, &c.poly, x));
            let want = want.collect();
            push(
                "eval",
                c.name,
                vec![c.poly, c.points],
                Expect::Exact(vec![want]),
            );
        }
        for c in cases::series(spec)
            .into_iter()
            .chain(cases::structured_series(spec))
        {
            let inputs = vec![c.f.clone(), vec![c.k as u64]];
            push("invser", c.name, inputs, Expect::Inverse { f: c.f, k: c.k });
        }
        for c in cases::interpolations(spec) {
            let ys =
                c.xs.iter()
                    .map(|&x| oracle::horner(p, &c.poly, x))
                    .collect();
            push(
                "interp",
                c.name,
                vec![c.xs, ys],
                Expect::Exact(vec![c.poly]),
            );
        }
    }
    out
}

fn vector(line: &mut String, v: &[u64]) {
    write!(line, " {}", v.len()).unwrap();
    for c in v {
        write!(line, " {c}").unwrap();
    }
}

fn emit(dir: &Path) -> std::io::Result<()> {
    let mut text = String::new();
    for (id, c) in inventory().iter().enumerate() {
        write!(text, "{id} {} {}", c.p, c.op).unwrap();
        for v in &c.inputs {
            vector(&mut text, v);
        }
        text.push('\n');
    }
    fs::write(dir.join("cases.txt"), text)
}

/// Parses answer lines `<id> <len> c… [<len> c…]`.
fn answers(path: &Path) -> Result<BTreeMap<usize, Vec<Vec<u64>>>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let mut words = line.split_ascii_whitespace().map(|w| {
            w.parse::<u64>()
                .map_err(|e| format!("{}: {w}: {e}", path.display()))
        });
        let id = words.next().ok_or("empty answer line")?? as usize;
        let mut vectors = Vec::new();
        while let Some(len) = words.next() {
            let v = (0..len?)
                .map(|_| words.next().ok_or("short answer vector")?)
                .collect::<Result<Vec<u64>, _>>()?;
            vectors.push(v);
        }
        out.insert(id, vectors);
    }
    Ok(out)
}

fn agrees(c: &Case, got: Option<&Vec<Vec<u64>>>) -> bool {
    match (&c.expect, got) {
        (_, None) => false,
        (Expect::Exact(want), Some(got)) => want == got,
        (Expect::Inverse { f, k }, Some(got)) => {
            let want = if *k == 0 { vec![] } else { vec![1] };
            got.len() == 1
                && got[0].len() <= *k
                && oracle::truncate(&oracle::mul(c.p, f, &got[0]), *k) == want
        }
    }
}

fn check(dir: &Path) -> Result<bool, String> {
    let cases = inventory();
    let flint = answers(&dir.join("flint.txt"))?;
    let ntl = answers(&dir.join("ntl.txt"))?;
    let mut rows: BTreeMap<(&str, &str), [usize; 4]> = BTreeMap::new();
    let mut ok = true;
    for (id, c) in cases.iter().enumerate() {
        let (f, n) = (flint.get(&id), ntl.get(&id));
        let verdict = [true, agrees(c, f), agrees(c, n), f.is_some() && f == n];
        let row = rows.entry((c.field, c.op)).or_default();
        for (count, pass) in row.iter_mut().zip(verdict) {
            *count += usize::from(pass);
        }
        if verdict.contains(&false) {
            ok = false;
            eprintln!(
                "case {id} {} {} {}: oracle-flint {} oracle-ntl {} flint-ntl {}",
                c.field, c.op, c.name, verdict[1], verdict[2], verdict[3]
            );
        }
    }
    println!("| field | operation | cases | FLINT agrees | NTL agrees | FLINT = NTL |");
    println!("|---|---|---|---|---|---|");
    for ((field, op), [n, f, t, e]) in rows {
        println!("| {field} | {op} | {n} | {f} | {t} | {e} |");
    }
    Ok(ok)
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    let result = match args.get(1..) {
        Some([mode, dir]) if mode == "emit" => emit(Path::new(dir))
            .map(|()| true)
            .map_err(|e| e.to_string()),
        Some([mode, dir]) if mode == "check" => check(Path::new(dir)),
        _ => Err("usage: poly-oracle-compare (emit|check) <dir>".into()),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
    }
}
