use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use crate::{cells, find_cell, run_cell, write_fixture, Budget, Cell, Field, Result};

type Arguments = HashMap<String, OsString>;

fn arguments(allowed: &[&str]) -> Result<Arguments> {
    let mut args = std::env::args_os().skip(1);
    let mut values = HashMap::new();
    while let Some(arg) = args.next() {
        let key = arg.to_str().ok_or("option must be UTF-8")?;
        if !allowed.contains(&key) {
            return Err(format!("unknown option: {key}").into());
        }
        let value = if matches!(key, "--list" | "--list-json" | "--list-markdown") {
            OsString::new()
        } else {
            args.next()
                .ok_or_else(|| format!("missing value for {key}"))?
        };
        if values.insert(key.to_owned(), value).is_some() {
            return Err(format!("duplicate option: {key}").into());
        }
    }
    Ok(values)
}

fn required<'a>(args: &'a Arguments, key: &str) -> Result<&'a OsString> {
    args.get(key).ok_or_else(|| format!("missing {key}").into())
}

fn selected(args: &Arguments) -> Result<Cell> {
    let id = required(args, "--cell")?
        .to_str()
        .ok_or("cell must be UTF-8")?;
    find_cell(id).ok_or_else(|| format!("unknown cell: {id}").into())
}

fn number(args: &Arguments, key: &str) -> Result<Option<u64>> {
    args.get(key)
        .map(|s| Ok(s.to_str().ok_or("number must be UTF-8")?.parse()?))
        .transpose()
}

/// Runs the fixture CLI. `--list` prints workload identifiers; `--list-json`
/// exports the grid, fields, input shapes, output contracts and budgets.
/// Otherwise requires `--cell ID --out DIR` and writes a seeded fixture.
/// Returns CLI, certification or IO errors.
pub fn fixture_main() -> Result<()> {
    let args = arguments(&[
        "--list",
        "--list-json",
        "--list-markdown",
        "--cell",
        "--out",
    ])?;
    let stdout = io::stdout();
    let mut out = stdout.lock();
    if args.contains_key("--list")
        || args.contains_key("--list-json")
        || args.contains_key("--list-markdown")
    {
        if args.len() != 1 {
            return Err("list mode takes no other options".into());
        }
        if args.contains_key("--list") {
            for cell in cells() {
                writeln!(out, "{}", cell.id())?;
            }
        } else if args.contains_key("--list-markdown") {
            write!(out, "{}", crate::grid::markdown())?;
        } else {
            let grid = serde_json::json!({
                "fields": Field::ALL.iter().map(|f| f.spec()).collect::<Vec<_>>(),
                "budgets": Budget::ALL.iter().map(|b| serde_json::json!({"budget": b, "policy": b.description()})).collect::<Vec<_>>(),
                "cells": cells().iter().map(|c| serde_json::json!({
                    "id": c.id(), "workload": c, "inputs": c.inputs(),
                    "output_contract": c.operation.output_contract(),
                })).collect::<Vec<_>>(),
            });
            serde_json::to_writer_pretty(&mut out, &grid)?;
            writeln!(out)?;
        }
    } else {
        let manifest = write_fixture(selected(&args)?, Path::new(required(&args, "--out")?))?;
        serde_json::to_writer(&mut out, &manifest)?;
        writeln!(out)?;
    }
    Ok(())
}

/// Runs the gf2 arm CLI, returning argument, fixture or execution errors.
/// Requires `--cell ID --fixture DIR --out DIR`; accepts positive `--workers N`
/// and `--min-sample-ms MS` (default zero). Prints exactly one timing JSON line.
pub fn gf2_arm_main() -> Result<()> {
    let args = arguments(&[
        "--cell",
        "--fixture",
        "--out",
        "--workers",
        "--min-sample-ms",
    ])?;
    let workers = number(&args, "--workers")?
        .map(usize::try_from)
        .transpose()?;
    let minimum = Duration::from_millis(number(&args, "--min-sample-ms")?.unwrap_or(0));
    let timing = run_cell(
        selected(&args)?,
        Path::new(required(&args, "--fixture")?),
        Path::new(required(&args, "--out")?),
        workers,
        minimum,
    )?;
    let stdout = io::stdout();
    let mut out = stdout.lock();
    serde_json::to_writer(&mut out, &timing)?;
    writeln!(out)?;
    Ok(())
}
