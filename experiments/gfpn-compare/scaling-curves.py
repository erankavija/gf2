#!/usr/bin/env python3
"""Run one resumable, at most 14-minute indication on the inherited physical cores.

--timing first-use times one call of each fresh process. --timing steady-state makes one untimed
warm-up call in each process, then timed calls until their total reaches the floor, and records the
mean. The output of the last timed call equals that of the first, which agrees with gf2's."""
import argparse
import csv
import hashlib
from functools import cache
import itertools
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time

from timing_kind import FIRST_USE, STEADY_STATE

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(ROOT / "experiments/common"))
import timed_build  # noqa: E402

FIELDS = ("7^2", "(2^31-1)^2", "2^8")
OPS = ("gemm", "ple", "inv")
ORDERS = (1024, 2048, 4096)
WORKERS = (1, 2, 4, 6, 12)
BINARY_BUILDS = ("default", "m4ri-nosse2", "m4ri-l2-256k", "m4ri-l2-1m")
EXACT_BINARY_GEMM_ARMS = tuple(f"m4rie/{label}/sliced-blm-direct" for label in BINARY_BUILDS)
GF2_THREADS = {"gf2": "main", "gf2-pool-worker": "pool-worker"}
SEED = 0xC0FFEE
MAX_BUDGET_SECONDS = 820
# The summed duration of timed calls at which a steady-state sample of any arm stops.
STEADY_FLOOR_MS = 1000


def physical_cpus():
    distinct = {}
    for cpu in sorted(os.sched_getaffinity(0)):
        path = Path(f"/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list")
        distinct.setdefault(path.read_text().strip(), cpu)
    return list(distinct.values())


@cache
def executable_digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def record(path, value):
    with path.open("a") as out:
        print(json.dumps(value), file=out, flush=True)


def timed(command, cpus, stop, log, key):
    """The child inherits only its requested cores. Sample each selected CPU."""
    w = str(len(cpus))
    env = dict(os.environ, RAYON_NUM_THREADS=w, OPENBLAS_NUM_THREADS=w,
               OMP_NUM_THREADS=w, OMP_DYNAMIC="FALSE")
    mask = ",".join(map(str, cpus))
    freq = [Path(f"/sys/devices/system/cpu/cpu{i}/cpufreq/scaling_cur_freq") for i in cpus]
    with subprocess.Popen(["taskset", "-c", mask, *command], env=env, text=True, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE) as proc:
        try:
            while True:
                record(log, dict(key=key, unix_ns=time.time_ns(), cpus=cpus,
                                 khz=[int(p.read_text()) for p in freq]))
                remaining = stop - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError
                try:
                    output, errors = proc.communicate(timeout=min(0.1, remaining))
                    break
                except subprocess.TimeoutExpired:
                    pass
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    proc.kill()
                if command[0] == "podman":
                    cid = Path(command[command.index("--cidfile") + 1])
                    if cid.is_file() and cid.read_text().strip():
                        subprocess.run(["podman", "rm", "--force", "--time", "0",
                                        cid.read_text().strip()], timeout=15, check=False)
        if proc.returncode:
            if command[0] == "podman" and time.monotonic() >= stop - 3:
                raise TimeoutError
            raise RuntimeError(f"{key} exited {proc.returncode}: {output}{errors}")
        return output


def cell_id(field, op, n):
    return f"{field}/{op}/n{n}" + ("" if op == "gemm" else "-full-rank")


def build(name, ext, helper, commands):
    if name in GF2_THREADS:
        return helper, None
    if name in commands:
        return Path(commands[name][0].replace("${GF2_EXT_ROOT}", str(ext))), None
    _, label, _ = name.split("/")
    stage = ext / "3d593744"
    images = dict(line.split() for line in (stage / "images.txt").read_text().splitlines())
    return stage / "stage" / label / "m4rie_bench", images[label]


def m4rie(driver, image, method, op, n, cpus, remaining, directory, steady):
    floor = ["--steady-ms", str(STEADY_FLOOR_MS)]
    args = (["--rect-binary", "285", *[str(n)] * 3, str(SEED), str(SEED + 1), "--rect-config", method,
             *(floor if steady else ["--warmup", "0", "--iters", "1"])] if op == "gemm" else
            ["--dense-cell", {"ple": "pluq", "inv": "invert"}[op], "285", str(n),
             "--seed", str(SEED), *(floor if steady else [])])
    mask = ",".join(map(str, cpus))
    command = ["podman", "run", "--rm", "--pull=never", "--network=none", "--read-only",
               "--timeout", str(max(1, int(remaining) - 2)),
               "--cidfile", str(Path(directory) / "cid"),
               "-e", f"OMP_NUM_THREADS={len(cpus)}", "-e", "OMP_DYNAMIC=FALSE",
               "-v", f"{driver}:/m4rie_bench:ro", "--entrypoint", "/usr/bin/taskset",
               image, "-c", mask, "/m4rie_bench", *args]
    return command


def best_reference(rows, expected, point):
    names = [name for name in expected[point] if name not in GF2_THREADS]
    if any((*point, name) not in rows for name in names):
        return None
    return min((rows[(*point, name)], name) for name in names)


def output_files(directory):
    return {path.name: path.read_bytes() for path in directory.iterdir()
            if path.is_file() and path.name != "cid"}


def summary(rows, expected, out, seed_times, kind):
    with (out / "curves.csv").open("w") as stream:
        writer = csv.writer(stream)
        writer.writerow(["field", "operation", "order", "workers", "gf2_ms", "gf2_speedup",
                         "fastest_reference_ms", "reference_speedup", "reference_build",
                         "one_worker_reference_build", "fixed_reference_ms",
                         "fixed_reference_speedup", "pending_arms",
                         "gf2_pool_worker_ms", "gf2_pool_worker_speedup", "timing_kind"])
        for point, names in expected.items():
            baseline = (*point[:3], 1)
            gf2 = rows.get((*point, "gf2"))
            gf2_one = rows.get((*baseline, "gf2"))
            pooled = rows.get((*point, "gf2-pool-worker"))
            pooled_one = rows.get((*baseline, "gf2-pool-worker"))
            ref = best_reference(rows, expected, point)
            ref_one = best_reference(rows, expected, baseline)
            seeded = best_reference(seed_times, expected, baseline) if seed_times else None
            fixed_name = seeded[1] if seeded else ref_one[1] if ref_one else None
            fixed = rows.get((*point, fixed_name))
            fixed_one = rows.get((*baseline, fixed_name))
            pending = [name for name in names if (*point, name) not in rows]
            writer.writerow([*point, gf2 / 1e6 if gf2 else "",
                             gf2_one / gf2 if gf2 and gf2_one else "",
                             ref[0] / 1e6 if ref else "",
                             ref_one[0] / ref[0] if ref and ref_one else "",
                             ref[1] if ref else "", fixed_name or "",
                             fixed / 1e6 if fixed else "",
                             fixed_one / fixed if fixed and fixed_one else "", ",".join(pending),
                             pooled / 1e6 if pooled else "",
                             pooled_one / pooled if pooled and pooled_one else "", kind])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    parser.add_argument("--workers", type=int, nargs="+", choices=WORKERS, default=WORKERS)
    parser.add_argument("--field", choices=FIELDS, nargs="+", default=FIELDS)
    parser.add_argument("--order", type=int, choices=ORDERS, nargs="+", default=ORDERS)
    parser.add_argument("--op", choices=OPS, nargs="+", default=OPS)
    parser.add_argument("--arm", default="all",
                        help="all, fixed, fixed-reference, gf2 (from every listed calling thread), "
                             "reference or an exact arm "
                             "(including m4rie/<build>/sliced-blm-direct for GF(256) GEMM)")
    parser.add_argument("--winners-from", type=Path,
                        help="prior complete one-worker reference screen (timings.jsonl)")
    parser.add_argument("--budget-seconds", type=int, default=MAX_BUDGET_SECONDS,
                        help="stretch budget before cleanup, at most %(default)s seconds")
    parser.add_argument("--both-threads", type=Path, default=HERE / "both-threads.json",
                        help="JSON file whose scaling member lists the cells that gf2 calls "
                             "from the main thread and from a pool worker")
    parser.add_argument("--list", action="store_true", help="print the selected cells and arms")
    parser.add_argument("--timing", choices=(FIRST_USE, STEADY_STATE), default=FIRST_USE,
                        help="one call of a fresh process, or repeated calls after a warm-up")
    args = parser.parse_args()
    if not 1 <= args.budget_seconds <= MAX_BUDGET_SECONDS:
        parser.error(f"--budget-seconds must be between 1 and {MAX_BUDGET_SECONDS}")
    fixed = args.arm in ("fixed", "fixed-reference")
    steady = args.timing == STEADY_STATE
    if args.winners_from and not fixed:
        parser.error("--winners-from requires --arm fixed or fixed-reference")
    stop = time.monotonic() + args.budget_seconds
    out = args.out.resolve()
    if out == ROOT or ROOT in out.parents:
        parser.error("output must be outside the worktree")
    pool = physical_cpus()
    arms = json.loads((HERE / "arms.json").read_text())
    commands = {arm["name"]: arm["command"] for arm in arms}
    both_threads = set(json.loads(args.both_threads.read_text())["scaling"])
    unknown = both_threads - {cell_id(*cell) for cell in itertools.product(FIELDS, OPS, ORDERS)}
    if unknown:
        parser.error(f"unknown scaling cells in {args.both_threads}: {', '.join(sorted(unknown))}")
    expected = {}
    for n, field, op, w in itertools.product(ORDERS, FIELDS, OPS, WORKERS):
        methods = ("auto", "newton-john", "sliced-karatsuba") if op == "gemm" else (op,)
        names = ([f"m4rie/{label}/{method}" for label in BINARY_BUILDS for method in methods]
                 if field == "2^8" else
                 [arm["name"] for arm in arms if f"{op}/{field}" in arm["pairs"]])
        if field == "2^8" and op == "gemm" and args.arm in EXACT_BINARY_GEMM_ARMS:
            names.append(args.arm)
        gf2_arms = list(GF2_THREADS) if cell_id(field, op, n) in both_threads else ["gf2"]
        expected[field, op, n, w] = [*gf2_arms, *names]
    selected = {point: [name for name in names if args.arm in ("all", "fixed", name) or
                         (args.arm == "gf2" and name in GF2_THREADS) or
                         (args.arm in ("reference", "fixed-reference") and name not in GF2_THREADS)]
                for point, names in expected.items()
                if all(value in allowed for value, allowed in
                       zip(point, (args.field, args.op, args.order, args.workers)))}
    if not any(selected.values()):
        parser.error("no arms match the selection")
    seeds = {}
    seed_times = {}
    if args.winners_from:
        with args.winners_from.open() as stream:
            for line in stream:
                row = json.loads(line)
                if row.get("timing_kind", FIRST_USE) != args.timing:
                    parser.error(f"--winners-from is not a {args.timing} screen")
                key = tuple(row["key"])
                if key[3] == 1 and key[4] not in GF2_THREADS:
                    seeds[key] = row
        seed_times = {key: row["ns"] for key, row in seeds.items()}
        for point, names in selected.items():
            baseline = (*point[:3], 1)
            winner = best_reference(seed_times, expected, baseline)
            if winner is None:
                parser.error(f"{point[:3]} needs a complete one-worker reference screen")
            selected[point] = [name for name in names if name in (*GF2_THREADS, winner[1])]
    if args.list:
        for point, names in selected.items():
            if names:
                if fixed and not seeds and point[3] > 1:
                    names = [name for name in names if name in GF2_THREADS]
                    names.append("fastest-one-worker-reference")
                print(*point, *names, sep="\t")
        return 0
    if len(pool) < max(args.workers):
        parser.error("insufficient distinct physical cores in inherited affinity")
    ext = Path(os.environ["GF2_EXT_ROOT"]).resolve()
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    helper = (Path.cwd() / target / "release/examples/scaling-cell").resolve()
    gf2_build = None
    if any(name in GF2_THREADS for names in selected.values() for name in names):
        try:
            gf2_build = timed_build.accepted_build(helper)
        except timed_build.RefusedBuild as refusal:
            parser.error(f"{refusal} (run.sh build)")
    if seeds:
        checked = set()
        for point, names in selected.items():
            for name in names:
                if name in GF2_THREADS:
                    continue
                row = seeds[(*point[:3], 1, name)]
                identity = (name, row["sha256"], row["image"])
                if identity in checked:
                    continue
                binary, image = build(name, ext, helper, commands)
                if executable_digest(binary) != row["sha256"] or image != row["image"]:
                    parser.error(f"{name} build changed since the one-worker screen")
                checked.add(identity)
    out.mkdir(parents=True, exist_ok=True)
    journal = out / "timings.jsonl"
    rows = {}
    walls = {}
    for line in journal.read_text().splitlines() if journal.exists() else []:
        r = json.loads(line)
        if r.get("timing_kind", FIRST_USE) != args.timing:
            parser.error("use a separate output directory for another timing kind")
        if r["host"] != socket.gethostname() or r["cpus"] != pool[:r["key"][3]]:
            parser.error("use a separate output directory for another host or affinity")
        name = r["key"][-1]
        binary, image = build(name, ext, helper, commands)
        if executable_digest(binary) != r["sha256"] or image != r["image"]:
            parser.error(f"{name} build changed, start a new output directory")
        rows[tuple(r["key"])] = r["ns"]
        walls[tuple(r["key"])] = r["wall_s"]
    completed = 0
    binary_checks = {}
    try:
        for point, names in selected.items():
            field, op, n, w = point
            cpus = pool[:w]
            fixture = out / "fixtures" / f"{field}-{op}-{n}"
            if fixed and not seeds and w > 1:
                winner = best_reference(rows, expected, (*point[:3], 1))
                if winner is None:
                    parser.error(f"{point[:3]} needs a --workers 1 screen in this directory")
                names = [name for name in names if name in (*GF2_THREADS, winner[1])]
            for name in names:
                key = (*point, name)
                if key in rows:
                    continue
                remaining = stop - time.monotonic()
                smaller = walls.get((field, op, n // 2, w, name), 0)
                if remaining < 5 or (completed and remaining < 8 * smaller):
                    raise TimeoutError
                if field != "2^8" and not (fixture / "fixture.json").is_file():
                    fixture.parent.mkdir(parents=True, exist_ok=True)
                    with tempfile.TemporaryDirectory(dir=fixture.parent) as temp:
                        ready = Path(temp) / "fixture"
                        timed([helper, "fixture", field, op, str(n), ready, ready],
                              pool[:min(4, len(pool))], stop,
                              out / "frequency.jsonl", [*point, "fixture"])
                        ready.rename(fixture)
                with tempfile.TemporaryDirectory(dir=out) as directory:
                    binary, image_id = build(name, ext, helper, commands)
                    # The reference clients call from the main thread by their protocol.
                    thread = GF2_THREADS.get(name, "main")
                    if name in GF2_THREADS:
                        command = [helper, "run", field, op, str(n), fixture, directory,
                                   *(["steady", str(STEADY_FLOOR_MS)] if steady else []),
                                   *([thread] if thread != "main" else [])]
                    elif field == "2^8":
                        method = name.split("/")[-1]
                        command = m4rie(binary, image_id, method, op, n, cpus,
                                        stop - time.monotonic(), directory, steady)
                    else:
                        command = [binary, *commands[name][1:]]
                        command += ["--cell", cell_id(field, op, n), "--fixture", fixture, "--out", directory,
                                    "--workers", str(w), "--min-sample-ms",
                                    *([str(STEADY_FLOOR_MS), "--warmup", "1"] if steady else ["0"])]
                    print(*key, flush=True)
                    wall = time.monotonic()
                    start_ns = time.time_ns()
                    output = timed(command, cpus, stop, out / "frequency.jsonl", key)
                    end_ns = time.time_ns()
                    if image_id:
                        row, = csv.reader(output.splitlines())
                        ns = int(row[8])
                        if steady:
                            data = dict(calls=int(row[10]), cold_ns=int(row[11]), output_check=int(row[12]))
                    else:
                        data = json.loads(output)
                        if data["workers"] != w:
                            raise ValueError(f"{key}: worker count mismatch")
                        if name in GF2_THREADS and data["calling_thread"] != thread:
                            raise ValueError(f"{key}: calling thread {data['calling_thread']}")
                        ns = data["ns_per_call"]
                    if ns <= 0:
                        raise ValueError(f"{key}: nonpositive timing")
                    # GF(2^8) arms write no file: each compares its own outputs and prints a check.
                    if steady and field == "2^8":
                        if (op, n) not in binary_checks:
                            reference = timed([helper, "run", field, op, str(n), fixture, directory,
                                               "steady", "1"], cpus, stop, out / "frequency.jsonl", key)
                            binary_checks[op, n] = json.loads(reference)["output_check"]
                        if data["output_check"] != binary_checks[op, n]:
                            raise ValueError(f"{key}: output differs from gf2's")
                    elif steady:
                        first = output_files(Path(directory))
                        if not first or output_files(Path(directory) / "last") != first:
                            raise ValueError(f"{key}: the last output differs from the first")
                        expected_dir = out / "expected" / f"{field}-{op}-{n}"
                        cell = [field, op, str(n), fixture]
                        if not expected_dir.is_dir():
                            expected_dir.parent.mkdir(exist_ok=True)
                            with tempfile.TemporaryDirectory(dir=expected_dir.parent) as temp:
                                ready = Path(temp) / "expected"
                                timed([helper, "run", *cell, ready], cpus, stop, out / "frequency.jsonl", key)
                                ready.rename(expected_dir)
                        timed([helper, "check", *cell, directory, expected_dir], cpus, stop,
                              out / "frequency.jsonl", key)
                    walls[key] = time.monotonic() - wall
                    record(journal, dict(key=key, ns=ns, wall_s=walls[key],
                                         start_ns=start_ns, end_ns=end_ns,
                                         host=socket.gethostname(), cpus=cpus, image=image_id,
                                         sha256=executable_digest(binary), calling_thread=thread,
                                         timing_kind=args.timing,
                                         **(dict(calls=data["calls"], warmup_ns=data["cold_ns"])
                                            if steady else {}),
                                         **(dict(gf2_core_features=gf2_build["gf2_core_features"])
                                            if name in GF2_THREADS else {})))
                    rows[key] = ns
                    completed += 1
    except TimeoutError:
        print("Stretch ended. Resume the same command in the next stretch.", file=sys.stderr)
        return 3
    finally:
        summary(rows, expected, out, seed_times, args.timing)
    return 0


if __name__ == "__main__":
    sys.exit(main())
