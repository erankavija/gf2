#!/usr/bin/env python3
"""Build timed gf2 executables and refuse gf2-core's `test-support` feature.

    timed_build.py CARGO_BUILD_ARGUMENTS...

runs `cargo build --locked --release` with the arguments. Cargo reports the
resolved features of every gf2-core unit of the build, cached units included,
so a feature that arrives by unification or through a dev-dependency counts.
An accepted build leaves `<executable>.build.json` beside each executable with
its SHA-256 and those features. A harness reads it with `accepted_build` before
timing, which refuses an executable that another cargo command has replaced.
"""

import hashlib
import json
from pathlib import Path
import subprocess
import sys

CORE = "gf2-core"
REFUSED_FEATURE = "test-support"


class RefusedBuild(Exception):
    """An executable that must not be timed."""


def digest(path):
    with Path(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def record_path(executable):
    return Path(f"{executable}.build.json")


def artifacts(lines):
    """Return the executables and the distinct gf2-core feature lists of a Cargo JSON log.

    One build can hold several gf2-core units, such as a build script's. Cargo
    does not say which unit an executable links, so every unit counts.
    """
    executables, features = [], set()
    for line in lines:
        if not line.startswith("{"):
            continue
        message = json.loads(line)
        if message.get("reason") != "compiler-artifact":
            continue
        if message.get("executable"):
            executables.append(Path(message["executable"]))
        if message["target"]["name"] == CORE.replace("-", "_"):
            features.add(tuple(sorted(message["features"])))
    return executables, sorted(map(list, features))


def check(features):
    """Refuse a build whose gf2-core units are absent or carry the feature."""
    if not features:
        raise RefusedBuild(f"the build reports no {CORE} unit")
    if any(REFUSED_FEATURE in unit for unit in features):
        raise RefusedBuild(f"{CORE} was built with {REFUSED_FEATURE}, whose bookkeeping "
                           f"would be timed: {features}")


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
            dict(sha256=digest(executable), gf2_core_features=features)) + "\n")
    return executables


def accepted_build(executable):
    """Return the record of an accepted build of exactly this executable."""
    path = record_path(executable)
    if not path.is_file():
        raise RefusedBuild(f"{path} is missing: build {executable} with timed_build.py")
    record = json.loads(path.read_text())
    if record["sha256"] != digest(executable):
        raise RefusedBuild(f"{executable} changed after its accepted build: rebuild it with timed_build.py")
    check(record["gf2_core_features"])
    return record


if __name__ == "__main__":
    try:
        build(sys.argv[1:])
    except RefusedBuild as refusal:
        sys.exit(f"timed_build.py: {refusal}")
    except subprocess.CalledProcessError as failure:
        sys.exit(failure.returncode)
