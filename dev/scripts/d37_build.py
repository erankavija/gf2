"""Build and compare both D-37 witness pairs in a new external directory.

Supply base and tip Git revisions.
Each side contains a6 and a7 directories. An optional harness patch applies
to both revisions. Both elimination builds use the tip's example source
before patching. Dense builds use the guard checkout's committed benchmark
sources in both arms. The comparator runs on the exact binaries used by the
passes. Status 1 means differences and 3 means unresolved differences only.

Self-test: python3 dev/scripts/d37_test.py, from the repository root.
"""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

import d37
import repository_files


DENSE_SOURCES = (
    "crates/gf2-core/benches/fieldmatrix_dense.rs",
    "crates/gf2-core/benches/fieldmatrix_gemm.rs",
    "crates/gf2-core/benches/common/d37.rs",
    "crates/gf2-core/benches/common/seed.rs",
    "benchmarks/reference/comparison-primes.inc",
)


def bench_artifacts(log):
    """Use only the executable records emitted by this build, even on cache hits."""
    paths = {}
    with log.open() as stream:
        for line in stream:
            if not line.startswith("{"):
                continue
            message = json.loads(line)
            if message.get("reason") != "compiler-artifact" or not message.get("executable"):
                continue
            target = message["target"]
            name = target["name"]
            if name in d37.Dense.binaries and "bench" in target["kind"]:
                if name in paths:
                    raise ValueError(f"duplicate bench artifact: {name}")
                paths[name] = Path(message["executable"])
    if paths.keys() != set(d37.Dense.binaries):
        raise ValueError(f"missing dense bench artifact in {log}")
    return paths


def build(arms, side, checkout, target, alignment, env, driver=d37.DEFAULT_DRIVER):
    witness = d37.DRIVERS[driver]
    dest = d37.arm_path(arms, side, alignment)
    dest.mkdir(parents=True)
    flags = (f"-C llvm-args=-align-all-functions={alignment} -C llvm-args=-align-loops=64 "
             f"--remap-path-prefix={checkout}=/gf2-d37")
    output = dest / "build.log"
    messages = ["--message-format=json-render-diagnostics"] if witness is d37.Dense else []
    with output.open("w") as log:
        subprocess.run(["cargo", "build", "--locked", "--release", *messages, *witness.cargo],
                       cwd=checkout, env=dict(env, RUSTFLAGS=flags, CARGO_TARGET_DIR=str(target)),
                       stdout=log, stderr=subprocess.STDOUT, check=True)
    paths = bench_artifacts(output) if messages else {
        name: target / "release" / witness.release_dir / name for name in witness.binaries}
    for name, path in paths.items():
        shutil.copy2(path, dest / name)
    return flags


def compare(script, arms, alignment, driver=d37.DEFAULT_DRIVER):
    witness = d37.DRIVERS[driver]
    if witness is d37.Dense:
        return {name: compare_binary(script, arms, alignment, name, f"-{name}")
                for name in witness.binaries}
    return compare_binary(script, arms, alignment, witness.binaries[0], "")


def compare_binary(script, arms, alignment, name, suffix):
    env = dict(os.environ, PYTHONPATH=str(Path(repository_files.__file__).parent))
    binaries = [d37.arm_path(arms, s, alignment) / name for s in d37.SIDES]
    with (arms / f"comparison-a{alignment}{suffix}.txt").open("w") as out:
        run = subprocess.run([sys.executable, script, *binaries], stdout=out, env=env)
    if run.returncode not in (0, 1, 3):
        run.check_returncode()
    return run.returncode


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
    checkout, target = arms / "checkout", arms / "target"
    if any(c.isspace() for c in str(checkout)):
        cli.error("RUSTFLAGS requires a checkout path without whitespace")
    revisions = {side: subprocess.check_output(
        ["git", "-C", d37.ROOT, "rev-parse", "--verify", "--end-of-options",
         getattr(args, side) + "^{commit}"], text=True).strip() for side in d37.SIDES}
    arms.mkdir(parents=True)
    env = dict(os.environ, CARGO_POOL="off", CARGO_NET_OFFLINE="true")
    env.pop("CARGO_ENCODED_RUSTFLAGS", None)
    env.pop("GFPN_OFFGRID_CONFIG", None)
    if args.offgrid:
        env["GFPN_OFFGRID_CONFIG"] = str(args.offgrid.resolve(strict=True))
    record = dict(driver=args.driver, host=d37.host(), revisions=revisions, target=str(target), flags={},
                  inputs={str(p.resolve()): d37.digest(p) for p in (args.patch, args.offgrid) if p},
                  comparator=str(script), comparator_sha256=d37.digest(script))
    # A private local checkout keeps both crate identities stable without
    # switching the caller's branch or maintaining a second target per use.
    # Copied objects let the output lie on another filesystem.
    subprocess.run(["git", "clone", "--local", "--no-hardlinks", "--no-checkout", d37.ROOT,
                    checkout], check=True)
    git = ["git", "-C", checkout]
    if dense:
        record["harness"] = subprocess.check_output(
            ["git", "-C", d37.ROOT, "rev-parse", "HEAD"], text=True).strip()
    for side, revision in revisions.items():
        subprocess.run([*git, "checkout", "--detach", revision], check=True)
        if dense:
            # Stage even files absent from this revision so restoring the arm
            # removes just the overlay, including a newly introduced module.
            subprocess.run([*git, "restore", "--source", record["harness"], "--staged",
                            "--worktree", "--", *DENSE_SOURCES], check=True)
            seed = d37.digest(checkout / "crates/gf2-core/src/bench_seed.rs")
            if record.setdefault("bench_seed_sha256", seed) != seed:
                raise ValueError("dense input constructors differ between arms")
        if args.driver == "elimination_perfstat":
            example = "crates/gf2-core/examples/elimination_perfstat.rs"
            subprocess.run([*git, "restore", "--source", revisions["tip"], "--", example], check=True)
        if args.patch:
            subprocess.run([*git, "apply", args.patch.resolve()], check=True)
        for alignment in d37.ALIGNMENTS:
            record["flags"][alignment] = build(arms, side, checkout, target, alignment, env, args.driver)
        if dense:
            subprocess.run([*git, "restore", "--source", "HEAD", "--staged",
                            "--worktree", "--", *DENSE_SOURCES], check=True)
        if args.patch:
            subprocess.run([*git, "apply", "--reverse", args.patch.resolve()], check=True)
        if args.driver == "elimination_perfstat":
            subprocess.run([*git, "restore", "--", example], check=True)
    record["sha256"] = d37.fingerprints(arms, args.driver)
    record["comparison_status"] = {a: compare(script, arms, a, args.driver) for a in d37.ALIGNMENTS}
    (arms / "build.json").write_text(json.dumps(record, indent=2) + "\n")
    print(json.dumps(record["comparison_status"]))


if __name__ == "__main__":
    main()
