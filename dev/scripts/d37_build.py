"""Build and compare both D-37 witness pairs in a new external directory.

Supply base and tip Git revisions.
Each side contains a6 and a7 directories. Both arms take one harness, whose
revision build.json names: the guard checkout's HEAD, or the tip for
elimination_perfstat. A gfpn-compare arm is the harness revision's tree,
manifests and Cargo.lock included, with `LIBRARY_SOURCES` of the arm's
revision. An arm of the other drivers is its own revision's tree with the
driver's witness sources of the harness. `trees` in build.json names the Git
tree of each arm before the edits below. An optional harness patch applies to
both arms. Every arm builds without `test-support`: an overlay
replaces it in the manifests, and the build is refused if a gf2-core,
gf2-kernels-simd or gf2-coding unit still resolves it. The comparator runs on
the exact binaries used by the passes. Status 1 means differences and 3 means unresolved
differences only. build.json is written before the comparison and gains
`comparison_status` after it; the count and timed passes refuse arms whose
record lacks it. The same command on such an ARMS directory builds nothing: it
checks the driver, revisions, harness, inputs and witness digests against the record and
runs only the comparison, with the script then given.

Self-test: python3 dev/scripts/d37.test.py, from the repository root.
"""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys

import d37
import d37_compat
import repository_files
import timed_build


SEED = "crates/gf2-core/src/bench_seed.rs"
DENSE_SOURCES = (
    SEED,
    "crates/gf2-core/src/gf2m/presets.rs",
    "crates/gf2-core/benches/fieldmatrix_dense.rs",
    "crates/gf2-core/benches/fieldmatrix_gemm.rs",
    "crates/gf2-core/benches/common/d37.rs",
    "crates/gf2-core/benches/common/seed.rs",
    "crates/gf2-coding/benches/linear_codes.rs",
    "benchmarks/reference/comparison-primes.inc",
)
ELIMINATION_SOURCE = "crates/gf2-core/examples/elimination_perfstat.rs"
# What a gfpn-compare arm takes from its own revision.
LIBRARY_SOURCES = ("crates/gf2-core/src", "crates/gf2-kernels-simd/src")


# The sources that `drop_test_support` edits. The library file holds the module
# gate of the input generator.
TIMED_SOURCES = (
    "crates/gf2-core/Cargo.toml",
    "crates/gf2-core/src/lib.rs",
    "experiments/gfpn-compare/Cargo.toml",
    "crates/gf2-coding/Cargo.toml",
)


def arm_sources(driver, revision, harness):
    """The revision to check out for an arm, and the revision and paths laid over it."""
    if driver == d37.DEFAULT_DRIVER:
        return harness, revision, (*LIBRARY_SOURCES, f":(exclude){SEED}")
    if d37.DRIVERS[driver] is d37.Dense:
        return revision, harness, DENSE_SOURCES
    return revision, harness, (ELIMINATION_SOURCE,)


def prepare_arm(checkout, driver, revision, harness):
    """Stage the harness and baseline adapters. Return paths to restore after the arm."""
    tree, source, paths = arm_sources(driver, revision, harness)
    git = ["git", "-C", checkout]
    subprocess.run([*git, "checkout", "--quiet", "--detach", tree], check=True)
    # Staging the overlay lets the restore remove files that `tree` lacks.
    subprocess.run([*git, "restore", "--source", source, "--staged", "--worktree", "--", *paths],
                   check=True)
    if driver != "elimination_perfstat":
        edited = d37_compat.adapt(checkout, revision, d37.DRIVERS[driver] is d37.Dense)
        if edited:
            subprocess.run([*git, "add", "--", *edited], check=True)
            return (*paths, *edited)
    return paths


def drop_test_support(checkout):
    """Let the witnesses of a revision build without `test-support`.

    The crate's dev-dependency on itself gives the feature to its benches and
    examples, and revisions without `bench-seed` give it to gfpn-compare and to
    the input generator. The edits replace it by `bench-seed`, adding that
    feature where it is missing, and take `test-support` from the kernel
    dev-dependencies and from that of gf2-coding on itself. A manifest that the
    revision lacks is skipped. `timed_build` checks what Cargo then resolves.
    """
    core, library, gfpn, coding = (checkout / name for name in TIMED_SOURCES)
    for manifest in filter(Path.exists, (core, gfpn, coding)):
        text = re.sub(r'^gf2-core = .*', lambda line: line[0].replace('"test-support"', '"bench-seed"'),
                      manifest.read_text(), flags=re.M)
        text = re.sub(r'^(gf2-(?:kernels-simd|coding) = .*), features = \["test-support"\]', r"\1", text, flags=re.M)
        if manifest == core and not re.search(r"^bench-seed = ", text, re.M):
            text = text.replace("\n[features]\n", '\n[features]\nbench-seed = ["rand"]\n')
        manifest.write_text(text)
    library.write_text(library.read_text().replace(
        '#[cfg(any(test, feature = "test-support"))]\npub mod bench_seed;',
        '#[cfg(any(test, feature = "bench-seed"))]\npub mod bench_seed;'))


def locate(witness, executables):
    """Match each witness binary to its executable; Cargo appends a hash to a bench's name."""
    paths = {}
    for name in witness.binaries:
        matches = [path for path in executables
                   if re.fullmatch(re.escape(name) + "(-[0-9a-f]{16})?", path.name)]
        if len(matches) != 1:
            raise ValueError(f"expected one executable {name}, found {matches}")
        paths[name], = matches
    return paths


def build(arms, side, checkout, target, alignment, env, driver=d37.DEFAULT_DRIVER):
    """Build and retain one arm. Return its flags and resolved feature fields."""
    witness = d37.DRIVERS[driver]
    dest = d37.arm_path(arms, side, alignment)
    dest.mkdir(parents=True)
    flags = (f"-C llvm-args=-align-all-functions={alignment} -C llvm-args=-align-loops=64 "
             f"--remap-path-prefix={checkout}=/gf2-d37")
    with (dest / "build.log").open("w") as log:
        executables = timed_build.build(
            witness.cargo, cwd=checkout, stderr=log,
            env=dict(env, RUSTFLAGS=flags, CARGO_TARGET_DIR=str(target)))
    paths = locate(witness, executables)
    for name, path in paths.items():
        shutil.copy2(path, dest / name)
    accepted = timed_build.accepted_build(paths[witness.binaries[0]])
    return flags, {field: accepted[field] for field in timed_build.FEATURE_FIELDS.values()}


def compare(script, arms, alignment, driver=d37.DEFAULT_DRIVER):
    witness = d37.DRIVERS[driver]
    if witness is d37.Dense:
        return {name: compare_binary(script, arms, alignment, name, f"-{name}")
                for name in witness.binaries}
    return compare_binary(script, arms, alignment, witness.binaries[0], "")


def compare_binary(script, arms, alignment, name, suffix):
    env = dict(os.environ, PYTHONPATH=str(Path(repository_files.__file__).parent))
    binaries = [d37.arm_path(arms, s, alignment) / name for s in d37.SIDES]
    report = arms / f"comparison-a{alignment}{suffix}.txt"
    with report.open("w") as out:
        run = subprocess.run([sys.executable, script, *binaries], stdout=out, env=env)
    # A crashed Python script also exits 1, without a report.
    if run.returncode not in (0, 1, 3) or (run.returncode and not report.stat().st_size):
        run.check_returncode()
    return run.returncode


def write_record(arms, record):
    (arms / "build.json").write_text(json.dumps(record, indent=2) + "\n")


def unfinished_record(arms):
    """The record of retained arms that lack their comparison, or None."""
    path = arms / "build.json"
    if path.is_file():
        record = json.loads(path.read_text())
        if "comparison_status" not in record:
            return record
    return None


def complete(arms, record, script):
    """Compare the recorded arms and add the status to their record."""
    record.update(comparator=str(script), comparator_sha256=d37.digest(script))
    status = {a: compare(script, arms, a, record["driver"]) for a in d37.ALIGNMENTS}
    if d37.fingerprints(arms, record["driver"]) != record["sha256"]:
        raise ValueError(f"{arms}: witnesses changed during the comparison")
    record["comparison_status"] = status
    write_record(arms, record)
    print(json.dumps(status))


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    d37.add_driver(cli)
    cli.add_argument("base")
    cli.add_argument("tip")
    cli.add_argument("out", type=d37.external)
    cli.add_argument("--asm-compare", required=True, type=Path)
    cli.add_argument("--patch", type=Path)
    cli.add_argument("--offgrid", type=Path)
    args = cli.parse_args()
    dense = d37.DRIVERS[args.driver] is d37.Dense
    if dense and args.patch:
        cli.error("dense uses the committed guard harness")
    if args.offgrid and args.driver != d37.DEFAULT_DRIVER:
        cli.error("--offgrid requires gfpn-compare")
    arms = args.out
    script = args.asm_compare.resolve(strict=True)
    try:  # The comparator resolves this root itself, only after all builds.
        repository_files.repository_root(script)
    except subprocess.CalledProcessError:
        cli.error(f"--asm-compare: {script} lies in no git work tree")
    checkout, target = arms / "checkout", arms / "target"
    if any(c.isspace() for c in str(checkout)):
        cli.error("RUSTFLAGS requires a checkout path without whitespace")
    revisions = {side: subprocess.check_output(
        ["git", "-C", d37.ROOT, "rev-parse", "--verify", "--end-of-options",
         getattr(args, side) + "^{commit}"], text=True).strip() for side in d37.SIDES}
    harness = revisions["tip"] if args.driver == "elimination_perfstat" else subprocess.check_output(
        ["git", "-C", d37.ROOT, "rev-parse", "HEAD"], text=True).strip()
    inputs = {str(p.resolve()): d37.digest(p) for p in (args.patch, args.offgrid) if p}
    record = unfinished_record(arms)
    if record:
        found = dict(driver=args.driver, revisions=revisions, harness=harness, inputs=inputs,
                     sha256=d37.fingerprints(arms, args.driver))
        differing = [key for key, value in found.items() if record.get(key) != value]
        if differing:
            cli.error(f"{arms} holds an uncompared build with another {', '.join(differing)}")
        complete(arms, record, script)
        return
    arms.mkdir(parents=True)
    env = dict(os.environ, CARGO_NET_OFFLINE="true")
    env.pop("CARGO_ENCODED_RUSTFLAGS", None)
    env.pop("GFPN_OFFGRID_CONFIG", None)
    if args.offgrid:
        env["GFPN_OFFGRID_CONFIG"] = str(args.offgrid.resolve(strict=True))
    record = dict(driver=args.driver, host=d37.host(), revisions=revisions, harness=harness, trees={},
                  target=str(target), flags={},
                  **{field: {} for field in timed_build.FEATURE_FIELDS.values()},
                  inputs=inputs, comparator=str(script), comparator_sha256=d37.digest(script))
    # A private local checkout keeps both crate identities stable without
    # switching the caller's branch or maintaining a second target per use.
    # Copied objects let the output lie on another filesystem.
    subprocess.run(["git", "clone", "--quiet", "--local", "--no-hardlinks", "--no-checkout", d37.ROOT,
                    checkout], check=True)
    git = ["git", "-C", checkout]
    for side, revision in revisions.items():
        paths = prepare_arm(checkout, args.driver, revision, harness)
        record["trees"][side] = subprocess.check_output([*git, "write-tree"], text=True).strip()
        if dense:
            seed = d37.digest(checkout / SEED)
            if record.setdefault("bench_seed_sha256", seed) != seed:
                raise ValueError("dense input constructors differ between arms")
        drop_test_support(checkout)
        if args.patch:
            subprocess.run([*git, "apply", args.patch.resolve()], check=True)
        for alignment in d37.ALIGNMENTS:
            record["flags"][alignment], features = build(
                arms, side, checkout, target, alignment, env, args.driver)
            for field, units in features.items():
                record[field][d37.arm_name(side, alignment)] = units
        # The patch and the edits may lie on overlaid files, so they go first.
        if args.patch:
            subprocess.run([*git, "apply", "--reverse", args.patch.resolve()], check=True)
        subprocess.run([*git, "restore", "--", *TIMED_SOURCES], check=True)
        subprocess.run([*git, "restore", "--source", "HEAD", "--staged", "--worktree", "--", *paths],
                       check=True)
    record["sha256"] = d37.fingerprints(arms, args.driver)
    write_record(arms, record)  # A refused comparison keeps the record of the builds.
    complete(arms, record, script)


if __name__ == "__main__":
    main()
