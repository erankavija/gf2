#!/usr/bin/env python3
"""Plan and run deadline-bounded dense reference cells."""

import argparse
import csv
import json
import math
import os
from pathlib import Path
import re
import shlex
import signal
import socket
import subprocess
import sys
import tempfile
import time

# The existing checker also provides the manifest decoder and validates inputs.
from runpy import run_path

check = run_path(str(Path(__file__).with_name("check-rect-gemm.py")))
run = check["run"]
integers = check["integers"]
check_rectangles = check["check"]

PRIME = {
    7: ("Fp_7", "GF(7)", ("fflas", "flint", "ntl")),
    31: ("Fp_31", "GF(31)", ("fflas",)),
    251: ("Fp_251", "GF(251)", ("fflas", "flint", "ntl")),
    65521: ("Fp_65521", "GF(65521)", ("fflas", "flint", "ntl")),
    2147483647: ("Fp_M31", "GF(2^31-1)", ("fflas", "flint", "ntl")),
}

BINARY = {
    2: ("Gf2", "GF(2)", ("m4ri",)),
    0x13: ("Gf2m4_0x13", "GF(2^4)", ("m4rie",)),
    0x11D: ("Gf2m8_0x11d", "GF(2^8)", ("m4rie",)),
    0x1002D: ("Gf2m16", "GF(2^16)", ("m4rie",)),
    0x100008299: ("Gf2m32_0x100008299", "GF(2^32)", ("ntl",)),
}

# The native loops use one thread and one measured call. The external deadline
# also covers native initialization, input generation and output cleanup.
ENV = dict(os.environ, OPENBLAS_NUM_THREADS="1", OMP_NUM_THREADS="1", RAYON_NUM_THREADS="1")
ENV.pop("CARGO_CRITERION_PORT", None)


def checked_run(command, budget, env=ENV):
    # A group deadline also stops ordinary child processes of executable
    # wrappers. Container wrappers must bound the native command internally.
    deadline = time.monotonic() + budget
    try:
        with subprocess.Popen(
            command, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            start_new_session=True, env=dict(env, GF2_REFERENCE_BUDGET_S=str(budget)), text=True,
        ) as process:
            try:
                stdout, stderr = process.communicate(timeout=max(0, deadline - time.monotonic()))
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                process.wait()
                return "timeout_pending", None
    except OSError as error:
        print(f"{shlex.join(command)}: {error}", file=sys.stderr)
        return "failed", None
    if process.returncode:
        print(stderr, file=sys.stderr, end="")
        status = {3: "singular", 124: "timeout_pending"}.get(process.returncode, "failed")
        return status, None
    return "ok", stdout


def plan_rectangles(rust, references):
    plan = []
    for mode, fields in (("--rect", PRIME), ("--rect-binary", BINARY)):
        descriptors = [integers(line, ",") for line in run(rust, mode + "-list")]
        expected = {(p, 1024, 1024, width) for p in fields for width in (8, 32)}
        if len(descriptors) != len(expected) or {cell[:4] for cell in descriptors} != expected:
            raise ValueError(f"invalid rectangle grid for {mode}")
        for p, m, k, n, seed_a, seed_b in descriptors:
            rust_label, label, drivers = fields[p]
            benchmark_id = f"gemm_rect/{rust_label}/{rust_label}/{m}x{k}x{n}"
            command = [rust, f"^{re.escape(benchmark_id)}$", "--bench", "--noplot"]
            plan.append(("gf2", "fgemm", label, m, k, n, seed_a, command, benchmark_id))
            for driver in drivers:
                native = [references[driver], mode, *map(str, (p, m, k, n, seed_a, seed_b)),
                          "--warmup", "0", "--iters", "1"]
                op = "matmul" if mode == "--rect-binary" else "fgemm"
                plan.append((driver, op, label, m, k, n, seed_a, native, None))
    return plan


def verify_criterion(rust, plan):
    expected = {cell[-1] for cell in plan if cell[-1]}
    pattern = "^(?:" + "|".join(map(re.escape, sorted(expected))) + ")$"
    listing = run(rust, "--list", pattern)
    found = [line.removesuffix(": benchmark") for line in listing if line.endswith(": benchmark")]
    if len(found) != len(expected) or set(found) != expected:
        raise ValueError(f"Criterion filter matched {found!r}, expected {sorted(expected)!r}")


def criterion_ns(output_dir, benchmark_id):
    descriptions = list(Path(output_dir).rglob("new/benchmark.json"))
    if len(descriptions) != 1 or json.loads(descriptions[0].read_text())["full_id"] != benchmark_id:
        raise ValueError(f"missing or unexpected fresh Criterion estimates for {benchmark_id}")
    estimate = json.loads(descriptions[0].with_name("estimates.json").read_text())
    return estimate["mean"]["point_estimate"]


def native_sample(output, lib, op, field, m, k, n, regime, seed):
    row, = csv.reader(output.splitlines())
    native_op = "echelon" if op == "rref" else op
    native_lib = "fflas-ffpack" if lib == "fflas" else lib
    if row[:7] != [native_lib, native_op, field, str(m), str(k), str(n), regime]:
        raise ValueError(f"unexpected native row {row!r}")
    observed_seed = int(row[7])
    if seed is not None and observed_seed != seed:
        raise ValueError(f"unexpected native seed {observed_seed!r}")
    return int(row[8]), observed_seed


def plan_flint(flint):
    plan = []
    descriptors = [line.split(",") for line in run(flint, "--dense-list")]
    expected = {
        (op, str(p), "4096")
        for op in ("rref", "invert", "solve", "charpoly", "minpoly")
        for p in check["SHARED_PRIMES"]
    }
    if len(descriptors) != len(expected) or set(map(tuple, descriptors)) != expected:
        raise ValueError("unexpected FLINT dense cell list")
    for op, p, order in descriptors:
        label = PRIME[int(p)][1]
        n = int(order)
        plan.append(("flint", op, label, n, n, n, None,
                     [flint, "--dense-cell", op, p, order], None))
    return plan


def execute(plan, budget, regime):
    host = socket.gethostname()
    print("Outer budget includes process startup, seed/input setup, measurement and cleanup.",
          file=sys.stderr)
    writer = csv.writer(sys.stdout)
    writer.writerow(("host", "lib", "operation", "field", "m", "k", "n", "seed", "budget_s", "status", "wall_ns"))
    okay = True
    for lib, op, field, m, k, n, seed, command, benchmark_id in plan:
        with tempfile.TemporaryDirectory(prefix="gf2-criterion-") as output_dir:
            status, output = checked_run(command, budget, dict(ENV, CRITERION_HOME=output_dir))
            ns = None
            if status == "ok":
                try:
                    if benchmark_id:
                        ns = criterion_ns(output_dir, benchmark_id)
                    else:
                        ns, seed = native_sample(output, lib, op, field, m, k, n, regime, seed)
                    if not math.isfinite(ns) or ns <= 0:
                        raise ValueError(f"invalid measured time {ns!r}")
                except (ValueError, OSError, KeyError, IndexError, TypeError) as error:
                    print(error, file=sys.stderr)
                    status = "failed"
                    ns = None
            writer.writerow((host, lib, op, field, m, k, n, seed, budget, status, ns))
            sys.stdout.flush()
            okay &= status == "ok"
    return okay


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("rust", nargs="?", help="compiled fieldmatrix_gemm benchmark")
    for driver in ("fflas", "flint", "ntl", "m4ri", "m4rie"):
        parser.add_argument(f"--{driver}", help="compiled driver or executable wrapper")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--list", action="store_true", help="validate and print commands without timing")
    mode.add_argument("--window", action="store_true", help="qualify and time the complete rectangle grid")
    mode.add_argument("--dense-list", action="store_true", help="validate and print FLINT 4096 commands")
    mode.add_argument("--dense-window", action="store_true", help="time the FLINT 4096 cells")
    parser.add_argument("--budget", type=int, default=30, help="outer wall deadline in seconds per cell")
    args = parser.parse_args()
    if args.budget < 1:
        parser.error("--budget must be positive")
    if (args.window or args.dense_window) and os.environ.get("GF2_BENCH_WINDOW") != "1":
        parser.error("measurements require the benchmark window")
    refs = vars(args)
    dense = args.dense_list or args.dense_window
    if dense:
        if not args.flint:
            parser.error("provide --flint for the dense cells")
        plan = plan_flint(args.flint)
    else:
        if not args.rust or not all(refs[driver] for driver in ("fflas", "flint", "ntl", "m4ri", "m4rie")):
            parser.error("provide the Rust executable and all five reference drivers")
        plan = plan_rectangles(args.rust, refs)
        verify_criterion(args.rust, plan)
    if args.list or args.dense_list:
        for *_, command, _ in plan:
            print(shlex.join(command))
        return 0
    if dense:
        return 0 if execute(plan, args.budget, "uniform") else 1
    # Preserve the CSV stream for timing rows.
    from contextlib import redirect_stdout
    with redirect_stdout(sys.stderr):
        check_rectangles(args.rust, {p: [refs[ref] for ref in entry[2]] for p, entry in PRIME.items()}, False)
        check_rectangles(args.rust, {p: [refs[ref] for ref in entry[2]] for p, entry in BINARY.items()}, True)
    return 0 if execute(plan, args.budget, "uniform_rect_owned") else 1


if __name__ == "__main__":
    sys.exit(main())
