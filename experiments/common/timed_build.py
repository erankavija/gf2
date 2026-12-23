#!/usr/bin/env python3
"""Build timed gf2 executables and refuse the `test-support` feature.

    timed_build.py CARGO_BUILD_ARGUMENTS...

runs `cargo build --locked --release` with the arguments. Cargo reports the
resolved features of every gf2-core, gf2-kernels-simd and gf2-coding unit of
the build, cached units included, so a feature that arrives by unification or
through a dev-dependency counts. An accepted build leaves
`<executable>.build.json` beside each executable with its SHA-256 and those
features. A harness reads it with `accepted_build` before timing, which refuses
an executable that another cargo command has replaced.
"""

import hashlib
import json
from pathlib import Path
import subprocess
import sys

CORE = "gf2-core"
# Each checked crate and the record field that holds the features of its units.
FEATURE_FIELDS = {CORE: "gf2_core_features", "gf2-kernels-simd": "gf2_kernels_simd_features",
                  "gf2-coding": "gf2_coding_features"}
REFUSED_FEATURE = "test-support"


class RefusedBuild(Exception):
    """An executable that must not be timed."""


def digest(path):
    with Path(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def record_path(executable):
    return Path(f"{executable}.build.json")


def artifacts(lines):
    """Return the executables and each checked crate's distinct feature lists of a Cargo JSON log.

    One build can hold several units of a crate, such as a build script's. Cargo
    does not say which unit an executable links, so every unit counts.
    """
    executables = []
    units = {crate.replace("-", "_"): set() for crate in FEATURE_FIELDS}
    for line in lines:
        if not line.startswith("{"):
            continue
        message = json.loads(line)
        if message.get("reason") != "compiler-artifact":
            continue
        if message.get("executable"):
            executables.append(Path(message["executable"]))
        if message["target"]["name"] in units:
            units[message["target"]["name"]].add(tuple(sorted(message["features"])))
    return executables, {field: sorted(map(list, units[crate.replace("-", "_")]))
                         for crate, field in FEATURE_FIELDS.items()}


def check(record):
    """Refuse a record that lacks a crate's features or gf2-core units, or states the feature.

    A build without the kernels or gf2-coding has an empty list for them.
    """
    for crate, field in FEATURE_FIELDS.items():
        units = record.get(field)
        if units is None:
            raise RefusedBuild(f"the record states no {crate} features")
        if any(REFUSED_FEATURE in unit for unit in units):
            raise RefusedBuild(f"{crate} was built with {REFUSED_FEATURE}, whose bookkeeping "
                               f"would be timed: {units}")
    if not record[FEATURE_FIELDS[CORE]]:
        raise RefusedBuild(f"the build reports no {CORE} unit")


def build(arguments, **options):
    """Build, check and record. `options` go to the Cargo process."""
    run = subprocess.run(["cargo", "build", "--locked", "--release",
                          "--message-format=json-render-diagnostics", *arguments],
                         stdout=subprocess.PIPE, text=True, check=True, **options)
    executables, features = artifacts(run.stdout.splitlines())
    for executable in executables:
        record_path(executable).unlink(missing_ok=True)
    check(features)
    for executable in executables:
        record_path(executable).write_text(json.dumps(
            dict(sha256=digest(executable), **features)) + "\n")
    return executables


def accepted_build(executable):
    """Return the record of an accepted build of exactly this executable."""
    path = record_path(executable)
    if not path.is_file():
        raise RefusedBuild(f"{path} is missing: build {executable} with timed_build.py")
    record = json.loads(path.read_text())
    if record["sha256"] != digest(executable):
        raise RefusedBuild(f"{executable} changed after its accepted build: rebuild it with timed_build.py")
    check(record)
    return record


if __name__ == "__main__":
    try:
        build(sys.argv[1:])
    except RefusedBuild as refusal:
        sys.exit(f"timed_build.py: {refusal}")
    except subprocess.CalledProcessError as failure:
        sys.exit(failure.returncode)
