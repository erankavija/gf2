#!/usr/bin/env python3
"""Compare the owned square BitMatrix product with M4RI on pinned sets of k physical cores."""

import argparse
from contextlib import contextmanager
from dataclasses import dataclass
from datetime import datetime, timezone
from enum import Enum
import json
import os
from pathlib import Path
from runpy import run_path
import signal
import socket
from statistics import median
import uuid

HERE = Path(__file__).resolve().parent
ref = run_path(str(HERE / "reference-window.py"))
topology = run_path(str(HERE.parent / "experiments" / "common" / "bench_topology.py"))
SYSFS = Path("/sys/devices/system/cpu")
ORDERS = (1024, 2048, 4096)
SEEDS = (0xC0FFEE, 0xC0FFEF)
BUDGET = 30
CALLS = 5
ROUNDS = ref["RECT_SAMPLES"]
PAIR_ROUNDS = 5
GF2 = "gf2"
# Every gf2 arm runs this build of the driver.
GF2_BUILD = "cargo bench -p gf2-core --features parallel --bench fieldmatrix_gemm --no-run"
# gf2-core's dev-dependency on itself enables `test-support`, which records the strip count.
GF2_FEATURES = "parallel,test-support"
# A parallel product from there includes the hand-over to the pool and the wait for it.
GF2_CALLER = "main thread, outside the Rayon pool"


class Claim(Enum):
    """A parallel arm's cell is refused when a sample ran on one row strip at k > 1; an
    observed arm's label gains the route its strips show."""
    PARALLEL = "parallel"
    OBSERVED = "observed"


SERIAL_AT_POOL = "missing evidence: serial route at pool k"


@dataclass(frozen=True)
class Gf2Arm:
    route: str
    claim: Claim
    label: str


def load_arms(path=HERE / "square-m4ri-arms.tsv"):
    arms = []
    for line in path.read_text().splitlines():
        if line and not line.startswith("#"):
            route, claim, label = line.split("\t")
            arms.append(Gf2Arm(route, Claim(claim), label))
    if not arms or len({arm.route for arm in arms}) != len(arms):
        raise ValueError(f"{path}: expected distinct gf2 arms")
    return tuple(arms)


ARMS = load_arms()


def gf2_routes(arms=ARMS):
    return [(GF2, arm.route) for arm in arms]
# The pinned M4RI configured with --enable-openmp, timed only with more than one worker.
# Its mzd_mul and mzd_mul_m4rm parallelize M4RM row blocks; its mzd_mul_mp ("mp")
# splits the product into four OpenMP sections above the cutoff.
OPENMP_BUILD = "m4ri-openmp"
M4RI_THREADS = "threads started for the timed calls, the caller included; not threads busy"
MP_BUSY_SECTIONS = 4


def observed_route(threads):
    """The route an arm's paired samples took: serial on one row strip."""
    return "serial route" if all(sample["strips"] == 1 for sample in threads) else "pool route"


def partly_used(strips, workers):
    """The label of a gf2 product with fewer row strips than its pool has workers."""
    return f"{strips} strips on {workers} workers" if strips < workers else None


def builds(workers=1):
    labels = {build.candidate.value for (lib, *_), build in ref["DENOMINATORS"].items()
              if lib in (ref["Library"].M4RI, ref["Library"].M4RIE) and build.candidate}
    return ["default", *sorted(labels), *([OPENMP_BUILD] if workers > 1 else [])]


def candidates(order, workers=1):
    cutoffs = [str(1 << power) for power in range(6, order.bit_length())]
    plan = [(label, config) for label in builds(workers) for config in ("m4rm", "auto", *cutoffs)]
    if workers > 1:
        plan.extend((OPENMP_BUILD, entry) for entry in ("mp", *(f"mp-{cutoff}" for cutoff in cutoffs)))
    return plan


def observed_threads(route, workers, line, arms=ARMS):
    """Parse a driver's thread line and refuse a count that differs from the configured one.

    Every gf2 arm must run the `parallel` build with a Rayon pool of k and
    report the row strips the product ran on, between one and k. Its active
    count, which includes the caller waiting outside the pool, is recorded and
    never refused. M4RI is held to the threads that ran: k for
    the OpenMP build, so a smaller team fails, and one for every other build.
    """
    label, config = route
    name, *fields = line.split()
    pairs = [field.partition("=") for field in fields]
    if name != "threads" or not pairs or not all(key and sep and value.isdecimal()
                                                 for key, sep, value in pairs):
        raise ValueError(f"{label}/{config}: unexpected thread line {line!r}")
    values = {key: int(value) for key, _, value in pairs}
    if label == GF2:
        if config not in {arm.route for arm in arms}:
            raise ValueError(f"{label}/{config}: not a configured gf2 arm")
        refused = values.get("parallel") != 1 or values.get("pool") != workers \
            or not 1 <= values.get("strips", 0) <= workers
    else:
        refused = values.get("active") != (workers if label == OPENMP_BUILD else 1)
    if refused:
        raise ValueError(f"{label}/{config}: observed {values} with {workers} workers")
    return values


def m4ri_entry(config):
    if config.isdecimal():
        return ["auto", "--cutoff", config]
    entry, _, cutoff = config.partition("-")
    return [entry, *(["--cutoff", cutoff] if cutoff else [])]


def command(label, config, n, rust, stage, mode="time"):
    """Driver argv for `mode`: smoke dumps all bits, digest hashes them, time measures."""
    a, b = map(str, SEEDS)
    if label == GF2:
        return [str(rust), "--bit-square", config, str(n), a, b, str(CALLS) if mode == "time" else mode]
    args = [str(stage / label / "m4ri_bench"), "--rect-binary-smoke" if mode == "smoke" else "--rect-binary",
            "2", str(n), str(n), str(n), a, b, "--rect-config", *m4ri_entry(config)]
    if mode == "digest":
        args.append("--digest")
    elif mode == "time":
        args.extend(["--warmup", "1", "--iters", str(CALLS), "--report-threads"])
    return args


def load_images(stage, manifest, labels):
    images = dict(line.split() for line in manifest.read_text().splitlines() if line.strip())
    pinned = {}
    for label in labels:
        pinned[label] = ref["image_id"](images[label])
        staged = (stage / label / "image-id.txt").read_text().strip()
        if ref["image_id"](staged) != pinned[label]:
            raise ValueError(f"{label}: staged image differs from {manifest}")
    if len(set(pinned.values())) != len(pinned):
        raise ValueError("the M4RI builds require distinct images")
    return pinned


def cpu_sets(lists, allowed, root=SYSFS):
    """Validate each CPU list as k online CPUs on distinct physical cores within the affinity."""
    sets = []
    for value in lists or [topology["taskset"](allowed)]:
        cpus = topology["cpu_set"](value)
        if cpus - allowed:
            raise ValueError(f"CPU set {value} lies outside the inherited affinity")
        host = topology["observe"](root, cpus)
        if host.cores != len(cpus) or len(host.order) != len(cpus):
            raise ValueError(f"CPU set {value} must hold online CPUs on distinct physical cores")
        sets.append({"cpus": sorted(cpus), "workers": len(cpus),
                     "placement": "one-CCX" if len(host.group) == len(cpus) else "cross-CCD"})
    return sets


@contextmanager
def pinned(cpus):
    """Run children, Podman's taskset included, on `cpus` only."""
    previous = os.sched_getaffinity(0)
    os.sched_setaffinity(0, cpus)
    try:
        yield
    finally:
        os.sched_setaffinity(0, previous)


def qualify(plan, workers, rust, stage, images, read=ref["bounded_read"]):
    n = 65
    expected = ref["check"]["seeded_fixture"]((2, n, n, n, *SEEDS), True)
    for label, config in [*gf2_routes(), *plan]:
        cmd = command(label, config, n, rust, stage, "smoke")
        lines = read(cmd, BUDGET, images.get(label), threads=workers)
        actual = tuple(ref["integers"](line) for line in lines)
        if actual != expected:
            raise ValueError(f"{label}/{config}: reduced inputs or product differ")


def check_order(n, plan, workers, rust, stage, images, read=ref["bounded_read"]):
    """Require every route to reproduce the gf2 digests of A, B and AB with its thread count."""
    digests = {}
    for route in [*gf2_routes(), *plan]:
        lines = read(command(*route, n, rust, stage, "digest"), BUDGET, images.get(route[0]), threads=workers)
        if len(lines) != 2 or not lines[0].startswith("digest "):
            raise ValueError(f"{'/'.join(route)}/{n}: unexpected digest output {lines!r}")
        observed_threads(route, workers, lines[1])
        digests[route] = lines[0]
    reference = digests[gf2_routes()[0]]
    differing = [route for route, digest in digests.items() if digest != reference]
    if differing:
        raise ValueError(f"order {n} with {workers} workers: products differ from gf2 in {differing}")


def winner(samples):
    return min(samples, key=lambda route: median(samples[route]))


def measure(n, route, workers, rust, stage, images):
    label, config = route
    library = ref["Library"].GF2 if label == GF2 else ref["Library"].M4RI
    field = ref["field_key"](2, ref["FieldFamily"].BINARY)
    cmd = command(label, config, n, rust, stage)
    name = f"cutoff-{config}" if config.isdecimal() else config
    cell = ref["Cell"](library, ref["Operation"].FGEMM, field, (n,) * 3, SEEDS[0],
                       tuple(cmd), ref["Route"](name), SEEDS[1])
    status, output = ref["checked_run"](cmd, BUDGET, image=images.get(label), threads=workers)
    if status is not ref["Status"].OK:
        raise ValueError(f"{label}/{config}/{n} with {workers} workers: {status.value}")
    lines = output.splitlines()
    if len(lines) != 2:
        raise ValueError(f"{label}/{config}/{n}: expected a timing row and a thread line, got {lines!r}")
    ns, _ = ref["csv_sample"](lines[0], cell)
    return ns, observed_threads(route, workers, lines[1])


def compare(sample, sets, verify):
    """Per order and CPU set: verify, sweep M4RI, then pair the winner with every gf2 arm.

    Prints one JSON row per cell and returns the rows.
    """
    rows = []
    for n in ORDERS:
        for cpu_set in sets:
            verify(n, cpu_set)
            routes = candidates(n, cpu_set["workers"])
            timings = {route: [] for route in routes}
            for rep in range(ROUNDS):
                for route in routes if rep % 2 == 0 else reversed(routes):
                    timings[route].append(sample("sweep", n, cpu_set, rep, route)[0])
            selected = winner(timings)
            pair = [*gf2_routes(), selected]
            paired = {route: [] for route in pair}
            for rep in range(PAIR_ROUNDS):
                for route in pair if rep % 2 == 0 else reversed(pair):
                    paired[route].append(sample("paired", n, cpu_set, rep, route))
            denominator = median(ns for ns, _ in paired[selected])
            arms = {}
            for arm, route in zip(ARMS, gf2_routes()):
                numerator = median(ns for ns, _ in paired[route])
                threads = [threads for _, threads in paired[route]]
                fewest = min(t["strips"] for t in threads)
                label = [arm.label,
                         observed_route(threads) if arm.claim is Claim.OBSERVED else None,
                         partly_used(fewest, cpu_set["workers"])]
                arms[arm.route] = {"label": ", ".join(filter(None, label)), "features": GF2_FEATURES,
                                   "paired_ns": numerator, "threads": threads}
                if arm.claim is Claim.PARALLEL and fewest == 1 < cpu_set["workers"]:
                    # The cell is refused for this arm only; the other arms and cells go on.
                    arms[arm.route]["refused"] = SERIAL_AT_POOL
                else:
                    arms[arm.route]["gf2_over_m4ri"] = numerator / denominator
            m4ri_threads = {"observed": [threads for _, threads in paired[selected]], "meaning": M4RI_THREADS}
            if selected[1].startswith("mp"):
                m4ri_threads["busy_sections_max"] = MP_BUSY_SECTIONS
            rows.append({"order": n, "workers": cpu_set["workers"], "cpus": cpu_set["cpus"],
                         "placement": cpu_set["placement"], "build": selected[0], "config": selected[1],
                         "sweep_median_ns": median(timings[selected]), "paired_m4ri_ns": denominator,
                         "m4ri_threads": m4ri_threads,
                         "gf2": arms})
            print(json.dumps(rows[-1]), flush=True)
    return rows


def report_table(rows):
    """Markdown table of the cells; each gf2 time carries its arm's record label."""
    head = ["n", "k", "placement", "M4RI fastest", "M4RI ns"]
    for arm in ARMS:
        head += [f"{arm.route} ns", f"{arm.route} / M4RI"]
    lines = [head, ["---"] * len(head)]
    for row in rows:
        line = [row["order"], row["workers"], row["placement"], f"{row['build']}, {row['config']}",
                f"{row['paired_m4ri_ns']:.0f}"]
        for arm in ARMS:
            cell = row["gf2"][arm.route]
            line += [f"{cell['paired_ns']:.0f} ({cell['label']})",
                     f"refused: {cell['refused']}" if "refused" in cell else f"{cell['gf2_over_m4ri']:.3f}"]
        lines.append(line)
    return "\n".join("| " + " | ".join(map(str, line)) + " |" for line in lines)


def quick_sets(workers, allowed):
    """Check-only sets of k workers on the whole affinity, which may share cores."""
    return [{"cpus": sorted(allowed), "workers": k, "placement": "unvalidated"} for k in workers]


def run(stage, manifest, check_only, lists=None, quick=None):
    """Time every cell in one invocation, or with `check_only` check without timing.

    `quick` names worker counts to check at the smallest order only, on the
    inherited affinity without the one-thread-per-core rule.
    """
    rust = stage / "fieldmatrix_gemm"
    sets = quick_sets(quick, os.sched_getaffinity(0)) if quick else cpu_sets(lists, os.sched_getaffinity(0))
    check_only = check_only or bool(quick)
    labels = builds(max(cpu_set["workers"] for cpu_set in sets))
    images = load_images(stage, manifest, labels)
    for signum in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(signum, ref["shutdown"])
    for cpu_set in sets:
        with pinned(cpu_set["cpus"]):
            qualify(candidates(ORDERS[0] if quick else max(ORDERS), cpu_set["workers"]),
                    cpu_set["workers"], rust, stage, images)

    def verify(order, cpu_set):
        with pinned(cpu_set["cpus"]):
            check_order(order, candidates(order, cpu_set["workers"]), cpu_set["workers"], rust, stage, images)

    if check_only:
        for n in ORDERS[:1] if quick else ORDERS:
            for cpu_set in sets:
                verify(n, cpu_set)
        return
    for cpu_set in sets:
        with pinned(cpu_set["cpus"]):
            ref["describe_worker"](cpu_set["workers"])
    union = sorted({cpu for cpu_set in sets for cpu in cpu_set["cpus"]})
    pins = {"host": socket.gethostname(), "cpu_sets": sets, "images": images,
            "cpufreq": {str(cpu): {p.name: p.read_text().strip()
                                   for p in (SYSFS / f"cpu{cpu}/cpufreq").glob("scaling_*")
                                   if p.name in ("scaling_governor", "scaling_min_freq", "scaling_max_freq")}
                        for cpu in union},
            "gf2_build": GF2_BUILD, "gf2_features": GF2_FEATURES, "gf2_caller": GF2_CALLER,
            "gf2_arms": [{"route": arm.route, "claim": arm.claim.value, "label": arm.label}
                         for arm in ARMS],
            "m4ri_threads": M4RI_THREADS, "mp_busy_sections_max": MP_BUSY_SECTIONS,
            "seed_a": SEEDS[0], "seed_b": SEEDS[1], "warmup": 1, "calls": CALLS,
            "timing": "steady-state",
            "sweep_rounds": ROUNDS, "paired_rounds": PAIR_ROUNDS,
            "sweep": {f"{n}/{cpu_set['workers']}": [list(route) for route in candidates(n, cpu_set["workers"])]
                      for n in ORDERS for cpu_set in sets},
            "executable_sha256": {label: ref["executable_digest"](stage / label / "m4ri_bench")
                                  for label in labels} | {GF2: ref["executable_digest"](rust)}}
    # One invocation measures every cell, the one-worker cells included. A rerun
    # starts the whole grid in a new log, never resuming.
    started = datetime.now(timezone.utc)
    invocation = uuid.uuid4().hex
    path = stage / f"square-product-{started:%Y%m%dT%H%M%SZ}-{invocation[:8]}.jsonl"
    with path.open("x") as log:
        print(json.dumps(pins | {"invocation": invocation, "utc": started.isoformat()}), file=log, flush=True)

        def sample(phase, order, cpu_set, rep, route):
            with pinned(cpu_set["cpus"]):
                ns, threads = measure(order, route, cpu_set["workers"], rust, stage, images)
            key = (phase, order, topology["taskset"](cpu_set["cpus"]), rep, *route)
            label = partly_used(threads["strips"], cpu_set["workers"]) if route[0] == GF2 else None
            record = {"key": key, "ns": ns, "threads": threads} | ({"label": label} if label else {})
            print(json.dumps(record), file=log, flush=True)
            return ns, threads

        print(report_table(compare(sample, sets, verify)))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("stage", type=Path)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("--cpus", action="append", metavar="LIST",
                        help="a taskset CPU list of k physical cores; repeat for each worker count "
                             "(default: the inherited affinity)")
    parser.add_argument("--quick-workers", type=int, nargs="+", metavar="K",
                        help="check only, at the smallest order, with each K workers on the inherited affinity")
    parser.add_argument("--check", action="store_true",
                        help="only qualify reduced products and compare product digests per order")
    args = parser.parse_args()
    run(args.stage, args.manifest, args.check, args.cpus, args.quick_workers)
