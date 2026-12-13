"""Build and compare both D-37 witness pairs in a new external directory.

Supply base and tip Git revisions.
Each side contains a6 and a7 directories. An optional harness patch applies
to both revisions. Both elimination builds use the tip's example source
before patching. The comparator runs on the exact binaries used by the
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


def build(arms, side, checkout, target, alignment, env, driver=d37.DEFAULT_DRIVER):
    witness = d37.DRIVERS[driver]
    dest = d37.arm_path(arms, side, alignment)
    dest.mkdir(parents=True)
    flags = (f"-C llvm-args=-align-all-functions={alignment} -C llvm-args=-align-loops=64 "
             f"--remap-path-prefix={checkout}=/gf2-d37")
    with (dest / "build.log").open("w") as log:
        subprocess.run(["cargo", "build", "--locked", "--release", *witness.cargo],
                       cwd=checkout, env=dict(env, RUSTFLAGS=flags, CARGO_TARGET_DIR=str(target)),
                       stdout=log, stderr=subprocess.STDOUT, check=True)
    for name in witness.binaries:
        shutil.copy2(target / "release" / witness.release_dir / name, dest)
    return flags


def compare(script, arms, alignment, driver=d37.DEFAULT_DRIVER):
    env = dict(os.environ, PYTHONPATH=str(Path(repository_files.__file__).parent))
    name = d37.DRIVERS[driver].binaries[0]
    binaries = [d37.arm_path(arms, s, alignment) / name for s in d37.SIDES]
    with (arms / f"comparison-a{alignment}.txt").open("w") as out:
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
    for side, revision in revisions.items():
        subprocess.run([*git, "checkout", "--detach", revision], check=True)
        if args.driver == "elimination_perfstat":
            example = "crates/gf2-core/examples/elimination_perfstat.rs"
            subprocess.run([*git, "restore", "--source", revisions["tip"], "--", example], check=True)
        if args.patch:
            subprocess.run([*git, "apply", args.patch.resolve()], check=True)
        for alignment in d37.ALIGNMENTS:
            record["flags"][alignment] = build(arms, side, checkout, target, alignment, env, args.driver)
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
