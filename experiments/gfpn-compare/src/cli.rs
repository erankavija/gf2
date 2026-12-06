use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use crate::grid::Grid;
use crate::runner::{run_cell_variant, Carrier, RrefMode};
use crate::{find_cell, write_fixture, Budget, Cell, Result};

type Arguments = HashMap<String, OsString>;

fn arguments(allowed: &[&str]) -> Result<Arguments> {
    let mut args = std::env::args_os().skip(1);
    let mut values = HashMap::new();
    while let Some(arg) = args.next() {
        let key = arg.to_str().ok_or("option must be UTF-8")?;
        if !allowed.contains(&key) {
            return Err(format!("unknown option: {key}").into());
        }
        let value = if matches!(
            key,
            "--list" | "--list-json" | "--list-markdown" | RrefMode::TRANSFORM_FLAG
        ) {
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

/// Runs the fixture CLI, writing to `out`. `--list` writes workload identifiers; `--list-json`
/// exports the grid, fields, input shapes, output contracts and budgets.
/// Otherwise requires `--cell ID --out DIR` and writes a seeded fixture.
/// Returns CLI, certification or IO errors.
pub fn fixture_main(mut out: &mut dyn Write) -> Result<()> {
    let args = arguments(&[
        "--list",
        "--list-json",
        "--list-markdown",
        "--grid",
        "--cell",
        "--out",
    ])?;
    if args.contains_key("--list")
        || args.contains_key("--list-json")
        || args.contains_key("--list-markdown")
    {
        if args.len() != 1 + usize::from(args.contains_key("--grid")) {
            return Err("list mode only accepts --grid frozen|offgrid".into());
        }
        let grid = args
            .get("--grid")
            .map(|value| Grid::parse(value.to_str().ok_or("grid must be UTF-8")?))
            .transpose()?
            .unwrap_or_default();
        if args.contains_key("--list") {
            for cell in grid.cells() {
                writeln!(out, "{}", cell.id())?;
            }
        } else if args.contains_key("--list-markdown") {
            if grid == Grid::OffGrid {
                return Err("the Markdown projection describes the frozen grid".into());
            }
            write!(out, "{}", crate::grid::markdown())?;
        } else {
            let projection = serde_json::json!({
                "fields": grid.fields().iter().map(|f| f.spec()).collect::<Vec<_>>(),
                "budgets": Budget::ALL.iter().map(|b| serde_json::json!({"budget": b, "policy": b.description()})).collect::<Vec<_>>(),
                "cells": grid.cells().iter().map(|c| serde_json::json!({
                    "id": c.id(), "workload": c, "inputs": c.inputs(),
                    "output_contract": c.operation.output_contract(),
                })).collect::<Vec<_>>(),
            });
            serde_json::to_writer_pretty(&mut out, &projection)?;
            writeln!(out)?;
        }
    } else {
        if args.contains_key("--grid") {
            return Err("select a fixture by --cell ID".into());
        }
        let manifest = write_fixture(selected(&args)?, Path::new(required(&args, "--out")?))?;
        serde_json::to_writer(&mut out, &manifest)?;
        writeln!(out)?;
    }
    Ok(())
}

/// Runs the gf2 arm CLI, returning argument, fixture or execution errors.
/// Requires `--cell ID --fixture DIR --out DIR`; accepts positive `--workers N`
/// and `--min-sample-ms MS` (default zero). Writes exactly one timing JSON line to `out`.
/// `--carrier tower` selects the configured tower, and `--carrier runtime`
/// selects the run-time field carrier for off-grid cells.
/// `--rref-with-transform` times the transform form for a dense RREF cell.
pub fn gf2_arm_main(mut out: &mut dyn Write) -> Result<()> {
    let args = arguments(&[
        "--cell",
        "--fixture",
        "--out",
        "--workers",
        "--min-sample-ms",
        "--carrier",
        RrefMode::TRANSFORM_FLAG,
    ])?;
    let workers = number(&args, "--workers")?
        .map(usize::try_from)
        .transpose()?;
    let minimum = Duration::from_millis(number(&args, "--min-sample-ms")?.unwrap_or(0));
    let carrier = match args.get("--carrier") {
        None => Carrier::Quotient,
        Some(value) => Carrier::ALL
            .into_iter()
            .find(|carrier| carrier.option().is_some_and(|option| value == option))
            .ok_or("expected --carrier tower|runtime")?,
    };
    let rref_mode = if args.contains_key(RrefMode::TRANSFORM_FLAG) {
        RrefMode::WithTransform
    } else {
        RrefMode::Reduced
    };
    let timing = run_cell_variant(
        selected(&args)?,
        Path::new(required(&args, "--fixture")?),
        Path::new(required(&args, "--out")?),
        workers,
        minimum,
        carrier,
        rref_mode,
    )?;
    serde_json::to_writer(&mut out, &timing)?;
    writeln!(out)?;
    Ok(())
}
