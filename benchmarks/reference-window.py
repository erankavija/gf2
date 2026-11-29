#!/usr/bin/env python3
"""Plan and run deadline-bounded dense reference cells."""

import argparse
from contextlib import redirect_stdout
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
import uuid

# The existing checker also provides the manifest decoder and validates inputs.
from runpy import run_path

check = run_path(str(Path(__file__).with_name("check-rect-gemm.py")))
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

# Operation tokens mirror each native manifest. Legacy CSV aliases are
# validated below before the more precise planned name is printed.
FFPACK_DENSE_OPS = ("pluq", "ref", "rref", "invert", "solve", "charpoly")
DENSE = {
    "fflas": dict.fromkeys(PRIME, FFPACK_DENSE_OPS),
    "flint": {p: ("rref", "invert", "solve", "charpoly", "minpoly") for p in check["SHARED_PRIMES"]},
    "linbox": dict.fromkeys(check["SHARED_PRIMES"], FFPACK_DENSE_OPS),
    "m4ri": {2: ("rref", "pluq", "invert", "solve")},
    "m4rie": {p: ("pluq", "rref", "invert") for p in (0x13, 0x11D, 0x1002D)},
    "ntl": {
        **{p: ("ref", "invert", "solve", "charpoly") for p in check["SHARED_PRIMES"]},
        0x100008299: ("ref", "invert", "solve"),
    },
}

DENSE_DEFAULT_SEED = 0xC0FFEE

DENSE_CSV_OP = {
    ("flint", "rref"): "echelon",
    ("m4ri", "rref"): "echelon",
}

# The native loops use one thread and one measured call. The external deadline
# also covers native initialization, input generation and output cleanup.
ENV = dict(os.environ, OPENBLAS_NUM_THREADS="1", OMP_NUM_THREADS="1", RAYON_NUM_THREADS="1")
ENV.pop("CARGO_CRITERION_PORT", None)


CLEANUP_SECONDS = 3
STOP_SIGNALS = {signal.SIGINT, signal.SIGTERM, signal.SIGHUP}


def kill_group(process):
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    process.wait(timeout=CLEANUP_SECONDS)


def capture(command, deadline, env=ENV):
    if deadline <= time.monotonic():
        return None, "", ""
    try:
        process = subprocess.Popen(
            command, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            start_new_session=True, env=env, text=True,
        )
    except OSError as error:
        return 125, "", str(error)
    try:
        stdout, stderr = process.communicate(timeout=max(0, deadline - time.monotonic()))
        return process.returncode, stdout, stderr
    except subprocess.TimeoutExpired as error:
        kill_group(process)
        return None, "", (error.stderr or b"").decode(errors="replace")
    except BaseException:
        kill_group(process)
        raise
    finally:
        process.stdout.close()
        process.stderr.close()


def control(*args):
    return capture(["podman", *args], time.monotonic() + CLEANUP_SECONDS)


def clean_container(identifier, interrupted):
    # Keep the targeted cleanup active if a second interrupt arrives.
    previous = signal.pthread_sigmask(signal.SIG_BLOCK, STOP_SIGNALS)
    try:
        exists, _, _ = control("container", "exists", identifier)
        if exists == 1:
            return
        if interrupted:
            stopped, _, _ = control("stop", "--ignore", "--time", "0", identifier)
            if stopped != 0:
                control("kill", identifier)
            control("wait", identifier)
        _, _, error = control("rm", "--force", "--ignore", identifier)
        if control("container", "exists", identifier)[0] != 1:
            raise RuntimeError(f"could not confirm cleanup of container {identifier}: {error.strip()}")
    finally:
        signal.pthread_sigmask(signal.SIG_SETMASK, previous)


def capture_container(image, binary, args, budget, deadline):
    executable = Path(binary).resolve(strict=True)
    name = "gf2-ref-window-" + uuid.uuid4().hex
    identifier = name
    interrupted = True
    # Start the in-container deadline before the outer cutoff when possible.
    # Podman's runtime limit also applies if this controlling process dies.
    inside = max(0.05, budget - min(1, budget / 4))
    cpus = ",".join(map(str, sorted(os.sched_getaffinity(0))))
    create = [
        "podman", "create", "--pull=never", "--network=none", "--read-only",
        "--name", name, "--timeout", str(max(1, math.ceil(budget))),
        "--mount", f"type=bind,src={executable.parent},target=/qualified,ro",
        "--env", "OPENBLAS_NUM_THREADS=1", "--env", "OMP_NUM_THREADS=1",
        "--env", "RAYON_NUM_THREADS=1", "--env", f"GF2_REFERENCE_BUDGET_S={budget:g}",
        "--entrypoint", "/usr/bin/timeout", image, "--kill-after=0.1s", f"{inside:g}s",
        "/usr/bin/taskset", "-c", cpus, f"/qualified/{executable.name}", *args,
    ]
    try:
        status, cid, error = capture(create, deadline)
        if status != 0:
            return status, "", f"creating {name}: {error}"
        if not re.fullmatch(r"[0-9a-f]{64}", cid.strip()):
            return 125, "", f"unexpected Podman CID for {name}: {cid.strip()}"
        identifier = cid.strip()
        status, stdout, error = capture(["podman", "start", "--attach", identifier], deadline)
        interrupted = status is None or status == 125
        if status != 0:
            error = f"container {identifier}: {error}"
        return status, stdout, error
    finally:
        clean_container(identifier, interrupted)


def checked_run(command, budget, env=ENV, *, image=None, singular=False):
    deadline = time.monotonic() + budget
    try:
        result = (
            capture_container(image, command[0], command[1:], budget, deadline)
            if image else capture(command, deadline, env)
        )
    except OSError as error:
        result = 125, "", str(error)
    code, stdout, stderr = result
    if code == 0:
        return "ok", stdout
    if stderr:
        print(stderr.rstrip(), file=sys.stderr)
    if code is None or code == 124:
        return "timeout_pending", None
    if code == 3 and singular:
        return "singular", None
    return "failed", None


def bounded_read(command, budget, image=None):
    status, output = checked_run(command, budget, image=image)
    if status != "ok":
        raise ValueError(f"{shlex.join(command)}: {status}")
    return output.splitlines()


def shutdown(signum, _frame):
    raise KeyboardInterrupt


def image_id(value):
    value = value.removeprefix("sha256:")
    if not re.fullmatch(r"[0-9a-f]{64}", value):
        raise argparse.ArgumentTypeError("provide the full local image ID or sha256 digest")
    return value


def plan_rectangles(rust, references, budget):
    plan = []
    for mode, fields in (("--rect", PRIME), ("--rect-binary", BINARY)):
        descriptors = [integers(line, ",") for line in bounded_read([rust, mode + "-list"], budget)]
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


def verify_criterion(rust, plan, budget):
    expected = {cell[-1] for cell in plan if cell[-1]}
    pattern = "^(?:" + "|".join(map(re.escape, sorted(expected))) + ")$"
    listing = bounded_read([rust, "--list", pattern], budget)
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
    native_op = DENSE_CSV_OP.get((lib, op), op)
    native_lib = "fflas-ffpack" if lib == "fflas" else lib
    if len(row) != 10 or row[:7] != [native_lib, native_op, field, str(m), str(k), str(n), regime]:
        raise ValueError(f"unexpected native row {row!r}")
    observed_seed = int(row[7])
    if not 0 <= observed_seed < 2**64 or (seed is not None and observed_seed != seed):
        raise ValueError(f"unexpected native seed {observed_seed!r}")
    return int(row[8]), observed_seed


def effective_seed(value):
    if re.fullmatch(r"[0-9]+", value):
        seed = int(value, 10)
    elif re.fullmatch(r"0[xX][0-9a-fA-F]+", value):
        seed = int(value, 16)
    else:
        raise argparse.ArgumentTypeError("seed must be unsigned decimal or 0x hexadecimal")
    if seed >= 2**64:
        raise argparse.ArgumentTypeError("seed exceeds uint64_t")
    return seed


def plan_dense(references, seed, budget, image):
    plan = []
    for driver, fields in DENSE.items():
        binary = references[driver]
        if not binary:
            continue
        descriptors = [line.split(",") for line in bounded_read([binary, "--dense-list"], budget, image)]
        expected = {(op, str(p), "4096") for p, operations in fields.items() for op in operations}
        if len(descriptors) != len(expected) or set(map(tuple, descriptors)) != expected:
            raise ValueError(f"unexpected {driver} dense cell list")
        for op, p, order in descriptors:
            field_id = int(p)
            label = (PRIME if field_id in PRIME else BINARY)[field_id][1]
            n = int(order)
            plan.append((driver, op, label, n, n, n, seed,
                         [binary, "--dense-cell", op, p, order, "--seed", str(seed)], None))
    return plan


def result_writer():
    print("Criterion reports its sample mean in ns/call. Each native row is one measured call.",
          file=sys.stderr)
    print("The outer budget covers startup, seed/input setup, the call and driver cleanup. "
          "Container recovery has separate bounded control calls.", file=sys.stderr)
    writer = csv.writer(sys.stdout)
    writer.writerow(("host", "lib", "operation", "field", "m", "k", "n", "seed", "budget_s", "status", "wall_ns"))
    return writer


def execute(plan, budget, regime, image, writer):
    host = socket.gethostname()
    okay = True
    for lib, op, field, m, k, n, seed, command, benchmark_id in plan:
        with tempfile.TemporaryDirectory(prefix="gf2-criterion-") as output_dir:
            status, output = checked_run(
                command, budget, dict(ENV, CRITERION_HOME=output_dir),
                image=None if benchmark_id else image,
                singular=regime == "uniform" and not benchmark_id and op in ("invert", "solve"),
            )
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
    for driver in DENSE:
        parser.add_argument(f"--{driver}", help="compiled native driver path")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--list", action="store_true", help="validate and print commands without timing")
    mode.add_argument("--check", action="store_true", help="check reduced exact rectangle fixtures")
    mode.add_argument("--window", action="store_true", help="qualify and time the complete rectangle grid")
    mode.add_argument("--dense-list", action="store_true", help="validate and print requested 4096 commands")
    mode.add_argument("--dense-window", action="store_true", help="time the requested 4096 cells")
    mode.add_argument("--all-window", action="store_true", help="time both full grids under one lock")
    parser.add_argument("--budget", type=int, default=30, help="outer wall deadline in seconds per cell")
    parser.add_argument("--seed", type=effective_seed, help="effective dense-cell seed (default 0xC0FFEE)")
    parser.add_argument("--image", type=image_id, help="override the local locked image ID")
    args = parser.parse_args()
    if args.budget < 1:
        parser.error("--budget must be positive")
    if args.window or args.dense_window or args.all_window:
        if os.environ.get("GF2_BENCH_WINDOW") != "1":
            parser.error("measurements require the benchmark window")
        if not args.image:
            tag = os.environ.get("GF2_BENCH_TAG", "gf2-bench:ref")
            status, output = checked_run(
                ["podman", "image", "inspect", "--format", "{{.Id}}", tag], args.budget,
            )
            if status != "ok":
                parser.error(f"cannot resolve the existing locked image {tag}")
            args.image = image_id(output.strip())
    if args.image:
        print(f"Reference image ID {args.image}", file=sys.stderr)
        if checked_run(["podman", "image", "exists", args.image], args.budget)[0] != "ok":
            parser.error("the reference image must exist locally; the launcher never pulls images")
        for signum in (signal.SIGTERM, signal.SIGHUP):
            signal.signal(signum, shutdown)
    refs = vars(args)
    dense = args.dense_list or args.dense_window or args.all_window
    rectangles = args.list or args.check or args.window or args.all_window
    if dense:
        if not any(refs[driver] for driver in DENSE):
            parser.error("provide at least one dense driver: " + ", ".join(DENSE))
        if args.all_window and not all(refs[driver] for driver in DENSE):
            parser.error("provide all six reference drivers for the combined window")
        seed = DENSE_DEFAULT_SEED if args.seed is None else args.seed
        dense_plan = plan_dense(refs, seed, args.budget, args.image)
    elif args.seed is not None:
        parser.error("--seed applies to the dense cells; rectangles use their paired seeds")

    if rectangles:
        if not args.rust or not all(refs[driver] for driver in ("fflas", "flint", "ntl", "m4ri", "m4rie")):
            parser.error("provide the Rust executable and all five rectangle reference drivers")
        rect_plan = plan_rectangles(args.rust, refs, args.budget)
        verify_criterion(args.rust, rect_plan, args.budget)

    if args.list or args.dense_list:
        plan = dense_plan if dense else rect_plan
        for *_, command, _ in plan:
            print(shlex.join(command))
        return 0

    if rectangles:
        def invoke(binary, mode, *values):
            image = None if binary == args.rust else args.image
            return bounded_read([binary, mode, *map(str, values)], args.budget, image)

        # Preserve the CSV stream for timing rows.
        with redirect_stdout(sys.stderr):
            for fields, binary in ((PRIME, False), (BINARY, True)):
                selected = {p: [refs[ref] for ref in entry[2]] for p, entry in fields.items()}
                check_rectangles(args.rust, selected, binary, invoke=invoke)
        if args.check:
            return 0

    writer = result_writer()
    rectangles_ok = not rectangles or execute(rect_plan, args.budget, "uniform_rect_owned", args.image, writer)
    dense_ok = not dense or execute(dense_plan, args.budget, "uniform", args.image, writer)
    return 0 if rectangles_ok and dense_ok else 1


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (RuntimeError, ValueError, argparse.ArgumentTypeError, subprocess.SubprocessError) as error:
        print(error, file=sys.stderr)
        sys.exit(1)
    except KeyboardInterrupt:
        sys.exit(130)
