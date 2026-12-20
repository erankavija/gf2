use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use experiments_common::Sha256Digest;
use serde_json::{json, Value};
use tuning_campaign_support::host::command_text;

use crate::{Carrier, Cell, Result};

#[derive(Debug)]
pub enum Arm {
    Gf2(Carrier),
    Flint {
        client: PathBuf,
        algorithm: &'static str,
    },
}

pub type Arms = BTreeMap<String, Arm>;

pub fn configurations(cell: Cell, dir: &Path) -> Arms {
    let mut arms = Arms::new();
    for carrier in cell.carriers() {
        arms.insert(format!("gf2-{carrier:?}"), Arm::Gf2(carrier));
    }
    let representations: &[&str] = match cell.m {
        1 => &["nmod"],
        8 | 16 => &["fq_nmod", "fq_zech"],
        _ => &["fq_nmod"],
    };
    for build in ["system", "native", "native-lto"] {
        for repr in representations {
            let client = dir.join(format!("{build}-{repr}"));
            for algorithm in [
                "default",
                "cantor_zassenhaus",
                "kaltofen_shoup",
                "berlekamp",
            ] {
                arms.insert(
                    format!("flint-{build}-{repr}-{algorithm}"),
                    Arm::Flint {
                        client: client.clone(),
                        algorithm,
                    },
                );
            }
        }
    }
    arms
}

// Resolve again when running, since a loader override can change a staged build.
pub fn provenance(arms: &Arms) -> Result<Value> {
    let mut clients = BTreeMap::new();
    let mut libraries = BTreeMap::new();
    for arm in arms.values() {
        let Arm::Flint { client, .. } = arm else {
            continue;
        };
        if clients.contains_key(client) {
            continue;
        }
        let build = fs::read_to_string(client.with_extension("build"))?;
        let expected = build.lines().last().ok_or("missing FLINT prefix")?;
        let linked = command_text("ldd", &[client.to_str().ok_or("non-UTF8 executable path")?])?;
        let mut paths = Vec::new();
        let mut matched = false;
        for line in linked.lines() {
            let Some((name, path)) = line.split_once(" => ") else {
                continue;
            };
            let path =
                fs::canonicalize(path.split_whitespace().next().ok_or("empty library path")?)?;
            if name.trim().starts_with("libflint.") {
                matched = path == Path::new(expected);
            }
            if !libraries.contains_key(&path) {
                libraries.insert(path.clone(), Sha256Digest::of_file(&path)?);
            }
            paths.push(path);
        }
        if !matched {
            return Err(format!("{} did not resolve {expected}", client.display()).into());
        }
        clients.insert(
            client,
            json!({
                "sha256": Sha256Digest::of_file(client)?, "build": build, "linked": paths,
            }),
        );
    }
    Ok(json!({"clients":clients, "libraries":libraries, "flint":"3.6.0"}))
}
