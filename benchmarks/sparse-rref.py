#!/usr/bin/env python3
"""Qualify or time gf2 sparse RREF and LinBox dense RREF on the same sparse input.

Stage the Rust executable from cargo build --release -p gf2-coding --features
bench-csv --example sparse_smoke_emit_expected and the linbox_sparse_rref target
from benchmarks/reference/Makefile. For the native image, build that target in
the pinned image and pass its local ID with --image. Use --check for untimed
full-output qualification. In the benchmark window run this command through
dev/scripts/ccx1-bench-flock.sh. Both drivers time canonical nonzero coordinate
extraction. LinBox also times allocating and populating its dense matrix.
"""
import argparse
import csv
import hashlib
import os
from pathlib import Path
import random
import socket
import statistics
import subprocess
import sys


def fixture(rows, cols, degree, weight, seed):
    rng = random.Random(seed)
    coordinates = [
        (row, col, rng.randrange(1, 1 << degree))
        for row in range(rows)
        for col in sorted(rng.sample(range(cols), weight))
    ]
    text = [f"{rows} {cols} {len(coordinates)}"]
    text.extend(f"{row} {col} {value}" for row, col, value in coordinates)
    return ("\n".join(text) + "\n").encode()


def run(command, payload, samples):
    proc = subprocess.run(command, input=payload, capture_output=True, timeout=30)
    if proc.returncode:
        raise RuntimeError(f"{command[0]} exited {proc.returncode}: {proc.stderr.decode()}")
    times = [int(x) for x in proc.stderr.splitlines()]
    if len(times) != samples or any(x <= 0 for x in times):
        raise ValueError(f"expected {samples} positive durations, received {times}")
    return proc.stdout, times


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--staged", required=True, type=Path,
                        help="directory with sparse_smoke_emit_expected and linbox_sparse_rref")
    parser.add_argument("--image", help="local native image ID, default runs host LinBox")
    parser.add_argument("--check", action="store_true", help="compare forms without sampling")
    parser.add_argument("--rows", type=int, action="append", help="default 64 and 256; columns are twice the rows")
    parser.add_argument("--weight", type=int, default=8)
    parser.add_argument("--seed", type=lambda s: int(s, 0), help="default benchmarks/seeds/seed.txt")
    args = parser.parse_args()
    if not args.check and os.environ.get("GF2_BENCH_WINDOW") != "1":
        parser.error("timing requires the benchmark window")
    row_counts = args.rows or [64, 256]
    if min(row_counts) <= 0 or not 0 < args.weight <= 2 * min(row_counts):
        parser.error("row weight must be between 1 and every requested column count")
    seed = args.seed
    if seed is None:
        seed_file = Path(__file__).with_name("seeds") / "seed.txt"
        seed = int(next(line for line in seed_file.read_text().splitlines()
                        if line.strip() and not line.startswith("#")), 0)
    samples = 0 if args.check else 3
    stage = args.staged.resolve()
    os.environ.update(OPENBLAS_NUM_THREADS="1", OMP_NUM_THREADS="1", RAYON_NUM_THREADS="1")
    cpus = ",".join(map(str, sorted(os.sched_getaffinity(0))))
    native = [stage / "linbox_sparse_rref"]
    if args.image:
        native = ["podman", "run", "--rm", "-i", "--network=none", "--pull=never",
                  "--userns=keep-id", "-e", "OPENBLAS_NUM_THREADS=1",
                  "-e", "OMP_NUM_THREADS=1", "-v", f"{stage}:/stage:ro",
                  "--entrypoint", "/usr/bin/taskset", args.image, "-c", cpus, "/stage/linbox_sparse_rref"]
    rust = [stage / "sparse_smoke_emit_expected", "--compare-sparse-rref"]
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["host", "degree", "modulus", "rows", "cols", "row_weight", "seed", "input_sha256",
                     "cpu_affinity", "implementation", "median_ns", "samples_ns"])
    for degree, modulus in ((8, "0x11b"), (16, "0x1002d")):
        for rows in row_counts:
            cols = 2 * rows
            payload = fixture(rows, cols, degree, args.weight, seed)
            suffix = [str(degree), str(samples)]
            rust_form, rust_samples = run([*rust, *suffix], payload, samples)
            native_form, native_samples = run([*native, *suffix], payload, samples)
            if rust_form != native_form:
                raise ValueError(f"full RREF disagrees for GF(2^{degree}), shape {rows}x{cols}")
            common = [socket.gethostname(), degree, modulus, rows, cols, args.weight,
                      hex(seed), hashlib.sha256(payload).hexdigest(), cpus]
            for label, durations in (
                ("gf2 SparseFieldMatrix::rref", rust_samples),
                ("LinBox DenseElimination / FFPACK SlabRecursive RREF, classic GFqDom GEMM (dense internal storage)",
                 native_samples),
            ):
                writer.writerow([*common, label, statistics.median(durations) if samples else "qualified",
                                 " ".join(map(str, durations))])


if __name__ == "__main__":
    main()
