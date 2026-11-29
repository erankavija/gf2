#!/usr/bin/env python3
"""Compare the seeded forced KG and cubic Criterion arms in the benchmark window."""

import argparse
import json
import math
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile


def cells():
    for prime, group, sizes in (
        (2147483647, "dispatch", (64, 128, 256, 512, 1024)),
        (65521, "dispatch_fp65521", (64, 128)),
    ):
        for n in sizes:
            for route in ("cubic", "kg"):
                yield prime, n, route, f"charpoly/{group}/{route}/{n}"


def build():
    result = subprocess.run(
        ["timeout", "-k", "2", "150", "cargo", "bench", "--locked", "-p", "gf2-core",
         "--features", "rand", "--bench", "charpoly", "--no-run", "--message-format=json"],
        check=True, stdout=subprocess.PIPE, text=True,
    )
    artifacts = map(json.loads, result.stdout.splitlines())
    exe, = (a["executable"] for a in artifacts if a.get("executable")
            and a["target"]["name"] == "charpoly" and "bench" in a["target"]["kind"])
    return exe


def measure(exe, bench, seconds):
    lock = Path(__file__).resolve().with_name("ccx1-bench-flock.sh")
    with tempfile.TemporaryDirectory() as directory:
        subprocess.run(
            [lock, "timeout", "-k", "2", str(seconds), exe, "--bench", "--exact", bench,
             "--quick", "--measurement-time", "1", "--noplot"],
            env=dict(os.environ, CRITERION_HOME=directory, RAYON_NUM_THREADS="1"),
            check=True, stdout=sys.stderr,
        )
        # Only the exact arm in this invocation can supply the table's estimate.
        record, = Path(directory).glob("**/new/benchmark.json")
        if json.loads(record.read_text())["full_id"] != bench:
            raise ValueError("unexpected Criterion arm")
        value = json.loads(record.with_name("estimates.json").read_text())["median"]["point_estimate"]
        if not math.isfinite(value) or value <= 0:
            raise ValueError("invalid time")
        return value


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--list", action="store_true", help="list cells without building or timing")
    args = parser.parse_args()
    if not args.list and os.environ.get("GF2_BENCH_WINDOW") != "1":
        sys.exit("charpoly crossover requires the benchmark window")
    exe = None if args.list else build()
    print("host\tprime\tn\tkg_cardinality_gate\tforced_route\tstatus\tmedian_ns\tcriterion_id", flush=True)
    failed = False
    for prime, n, route, bench in cells():
        # Fp's hint h is floor(log2(prime)); dispatch requires strictly 2^h > 2n².
        gate = (1 << (prime.bit_length() - 1)) > 2 * n * n
        status, ns = "planned", "-"
        if n > 256:
            status = "unavailable:outside-slot"
        elif exe is not None:
            try:
                ns = measure(exe, bench, 35 if n == 256 and route == "kg" else 10)
                status = "measured"
            except (OSError, subprocess.CalledProcessError, KeyError, ValueError) as error:
                print(f"{bench}: {error}", file=sys.stderr)
                failed, status = True, "unavailable:failed"
        print(socket.gethostname(), prime, n, str(gate).lower(), route, status, ns, bench,
              sep="\t", flush=True)
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
