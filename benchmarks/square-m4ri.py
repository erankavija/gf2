#!/usr/bin/env python3
"""Compare the owned square BitMatrix product with M4RI on one pinned core."""

import argparse
import json
import os
from pathlib import Path
from runpy import run_path
import signal
import socket
from statistics import median

ref = run_path(str(Path(__file__).with_name("reference-window.py")))
ORDERS = (1024, 2048, 4096)
SEEDS = (0xC0FFEE, 0xC0FFEF)
BUDGET = 30
CALLS = 5
ROUNDS = ref["RECT_SAMPLES"]
PAIR_ROUNDS = 5


def builds():
    labels = {build.candidate.value for (lib, *_), build in ref["DENOMINATORS"].items()
              if lib in (ref["Library"].M4RI, ref["Library"].M4RIE) and build.candidate}
    return ["default", *sorted(labels)]


def candidates(order):
    cutoffs = [str(1 << power) for power in range(6, order.bit_length())]
    return [(label, config) for label in builds() for config in ("m4rm", "auto", *cutoffs)]


def load_images(stage, manifest):
    images = dict(line.split() for line in manifest.read_text().splitlines() if line.strip())
    pinned = {}
    for label in builds():
        pinned[label] = ref["image_id"](images[label])
        staged = (stage / label / "image-id.txt").read_text().strip()
        if ref["image_id"](staged) != pinned[label]:
            raise ValueError(f"{label}: staged image differs from {manifest}")
    if len(set(pinned.values())) != len(pinned):
        raise ValueError("the M4RI builds require distinct images")
    return pinned


def command(label, config, n, rust, stage, *, smoke=False):
    a, b = map(str, SEEDS)
    if label == "gf2":
        return [str(rust), "--bit-square", str(n), a, b, "smoke" if smoke else str(CALLS)]
    args = [str(stage / label / "m4ri_bench"), "--rect-binary-smoke" if smoke else "--rect-binary",
            "2", str(n), str(n), str(n), a, b, "--rect-config"]
    args.extend(["auto", "--cutoff", config] if config.isdecimal() else [config])
    if not smoke:
        args.extend(["--warmup", "1", "--iters", str(CALLS)])
    return args


def qualify(plan, rust, stage, images, read=ref["bounded_read"]):
    n = 65
    expected = ref["check"]["seeded_fixture"]((2, n, n, n, *SEEDS), True)
    for label, config in [("gf2", "owned"), *plan]:
        cmd = command(label, config, n, rust, stage, smoke=True)
        actual = tuple(ref["integers"](line) for line in read(cmd, BUDGET, images.get(label)))
        if actual != expected:
            raise ValueError(f"{label}/{config}: reduced inputs or product differ")


def winner(samples):
    return min(samples, key=lambda route: median(samples[route]))


def measure(n, route, rust, stage, images):
    label, config = route
    library = ref["Library"].GF2 if label == "gf2" else ref["Library"].M4RI
    field = ref["field_key"](2, ref["FieldFamily"].BINARY)
    cmd = command(label, config, n, rust, stage)
    name = f"cutoff-{config}" if config.isdecimal() else config
    cell = ref["Cell"](library, ref["Operation"].FGEMM, field, (n,) * 3, SEEDS[0],
                       tuple(cmd), ref["Route"](name), SEEDS[1])
    status, ns = ref["time_cell"](cell, BUDGET, images.get(label))
    if status is not ref["Status"].OK:
        raise ValueError(f"{label}/{config}/{n}: {status.value}")
    return ns


def compare(sample):
    for n in ORDERS:
        routes = candidates(n)
        timings = {route: [] for route in routes}
        for rep in range(ROUNDS):
            for route in routes if rep % 2 == 0 else reversed(routes):
                timings[route].append(sample("sweep", n, rep, route))
        selected = winner(timings)
        pair = [("gf2", "owned"), selected]
        paired = {route: [] for route in pair}
        for rep in range(PAIR_ROUNDS):
            for route in pair if rep % 2 == 0 else reversed(pair):
                paired[route].append(sample("paired", n, rep, route))
        numerator, denominator = (median(paired[route]) for route in pair)
        print(json.dumps({"order": n, "build": selected[0], "config": selected[1],
                          "sweep_median_ns": median(timings[selected]),
                          "paired_gf2_ns": numerator, "paired_m4ri_ns": denominator,
                          "gf2_over_m4ri": numerator / denominator}), flush=True)


def run(stage, manifest, check_only):
    rust = str(stage / "fieldmatrix_gemm")
    images = load_images(stage, manifest)
    if not check_only and (os.environ.get("GF2_BENCH_WINDOW") != "1" or len(os.sched_getaffinity(0)) != 1):
        raise ValueError("use the benchmark-window row on one pinned core")
    for signum in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(signum, ref["shutdown"])
    qualify(candidates(max(ORDERS)), rust, stage, images)
    if check_only:
        return
    ref["describe_worker"]()
    cpu, = os.sched_getaffinity(0)
    frequency = Path(f"/sys/devices/system/cpu/cpu{cpu}/cpufreq")
    pins = {"host": socket.gethostname(), "cpu": cpu, "images": images,
            "cpufreq": {p.name: p.read_text().strip() for p in frequency.glob("scaling_*")
                        if p.name in ("scaling_governor", "scaling_min_freq", "scaling_max_freq")},
            "seed_a": SEEDS[0], "seed_b": SEEDS[1], "warmup": 1, "calls": CALLS,
            "sweep_rounds": ROUNDS, "paired_rounds": PAIR_ROUNDS,
            "sweep": {str(n): [list(route) for route in candidates(n)] for n in ORDERS},
            "executable_sha256": {label: ref["executable_digest"](stage / label / "m4ri_bench")
                                  for label in builds()} | {"gf2": ref["executable_digest"](rust)}}
    path = stage / "square-product.jsonl"
    completed = {}
    with path.open("a+") as log:
        log.seek(0)
        first = log.readline()
        if first:
            if json.loads(first) != pins:
                raise ValueError(f"recorded configuration differs in {path}")
            for line in log:
                row = json.loads(line)
                completed[tuple(row["key"])] = row["ns"]
        else:
            print(json.dumps(pins), file=log, flush=True)

        def sample(phase, order, rep, route):
            key = (phase, order, rep, *route)
            if key not in completed:
                ns = measure(order, route, rust, stage, images)
                print(json.dumps({"key": key, "ns": ns}), file=log, flush=True)
                completed[key] = ns
            return completed[key]

        compare(sample)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("stage", type=Path)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("--check", action="store_true", help="only qualify all reduced products")
    args = parser.parse_args()
    run(args.stage, args.manifest, args.check)
