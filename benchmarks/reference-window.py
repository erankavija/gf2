#!/usr/bin/env python3
"""Qualify and time deadline-bounded dense and rectangular reference cells."""

import argparse
from collections import Counter, defaultdict
from dataclasses import dataclass, replace
import csv
from functools import cache
from hashlib import file_digest
from itertools import groupby, product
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
from statistics import mean
import tempfile
import time
import uuid

# The existing checker also provides the manifest decoder and validates inputs.
from runpy import run_path

check = run_path(str(Path(__file__).with_name("check-rect-gemm.py")))
integers = check["integers"]

PRIME = {
    7: ("Fp_7", "GF(7)", ("fflas", "flint", "ntl")),
    31: ("Fp_31", "GF(31)", ("fflas",)),
    251: ("Fp_251", "GF(251)", ("fflas", "flint", "ntl")),
    65521: ("Fp_65521", "GF(65521)", ("fflas", "flint", "ntl")),
    2147483647: ("Fp_M31", "GF(2^31-1)", ("fflas", "flint", "ntl")),
}

BINARY = {
    2: ("Gf2", "GF(2)", ("m4ri",)),
    0x100008299: ("Gf2m32_0x100008299", "GF(2^32)", ("ntl",)),
}
for modulus in check["M4RIE_FIELDS"]:
    degree = modulus.bit_length() - 1
    rust_label = "Gf2m16" if degree == 16 else f"Gf2m{degree}_{modulus:#x}"
    BINARY[modulus] = (rust_label, f"GF(2^{degree})", ("m4rie",))
RECT_FIELDS = {"--rect": PRIME, "--rect-binary": BINARY}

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

# Key each library's exclusions by (operation, field ID, order).
# An entry cites the host, budget and complexity of the selected algorithm
# after a window expiry: "cannot run the cell within the printed cell budget
# on the measured host". Keep the underlying native manifest intact.
@dataclass(frozen=True)
class Exclusion:
    host: str
    budget: int
    algorithm_order: str


DENSE_EXCLUSIONS = {library: {} for library in DENSE}
FULL_RANK_OPS = {"invert", "solve"}
STATUSES = ("ok", "timeout_pending", "singular", "qualification_failed", "failed")
RECT_SAMPLES = 3


@dataclass(frozen=True)
class Cell:
    library: str
    op: str
    field_id: int
    field: str
    shape: tuple
    seed: int
    command: tuple
    config: str
    seed_b: int | None = None
    benchmark_id: str | None = None
    mode: str | None = None

    @property
    def fixture_key(self):
        return (self.mode, self.field_id, *self.shape, self.seed, self.seed_b)

    @property
    def identity(self):
        return f"{self.library}/{self.op} {self.field} {self.shape} {self.config}"


# The external deadline covers native initialization, inputs and cleanup.
ENV = dict(os.environ, OPENBLAS_NUM_THREADS="1", OMP_NUM_THREADS="1", RAYON_NUM_THREADS="1")
ENV.pop("CARGO_CRITERION_PORT", None)


# A podman control call on a host under build load can take several seconds.
CLEANUP_SECONDS = 30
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


def parse_selection(value):
    parts = value.split(":")
    if len(parts) != 3 or any(not token for part in parts for token in part.split(",")):
        raise argparse.ArgumentTypeError("expected LIB:OP:FIELD with comma-separated alternatives")
    return set(product(*(part.split(",") for part in parts)))


def field_matches(value, key):
    label, field_id, binary = key
    if value == "*" or value == label:
        return True
    if binary and re.fullmatch(r"0[xX][0-9a-fA-F]+", value):
        return int(value, 16) == field_id
    return re.fullmatch(r"[0-9]+", value) and (not binary or field_id == 2) and int(value) == field_id


def selection_matches(selection, lib, op, field):
    return any((l in ("*", lib) and o in ("*", op) and field_matches(f, field))
               for l, o, f in selection)


def field_key(field_id, binary):
    return (BINARY if binary else PRIME)[field_id][1], field_id, binary


def dense_field(field_id):
    return field_key(field_id, field_id not in PRIME)


def rect_config_applies(lib, config, field_id, width):
    if lib == "fflas":
        if field_id != 251 and config not in ("auto", "classical", "parallel"):
            return False
        match = re.search(r"-winograd-([1-5])$", config)
        return not match or 2 ** int(match[1]) <= width
    if lib == "m4rie":
        match = re.search(r"strassen-(17|9|5)$", config)
        if match:
            # Packed Strassen aligns split points to one native word.
            degree = field_id.bit_length() - 1
            slots = 64 // (1 << (degree - 1).bit_length())
            cutoff = int(match[1])
            splits = {8: {5: 2}, 32: {17: 2, 9: 4, 5: 8}}[width].get(cutoff)
            return splits is not None and width // splits >= slots
    return True


def plan_rectangles(rust, references, budget, image, selected):
    @cache
    def configs(library):
        names = bounded_read([references[library], "--rect-config-list"], budget, image)
        if ("auto" not in names or len(set(names)) != len(names)
                or any(not re.fullmatch(r"[a-z][a-z0-9-]*", name) for name in names)):
            raise ValueError(f"invalid entry-point manifest for {library}")
        return names

    plan = []
    grids = {}
    for mode, fields in RECT_FIELDS.items():
        binary = mode == "--rect-binary"
        descriptors = check["grid"](rust, mode, lambda exe, arg: bounded_read([exe, arg], budget))
        grids[mode] = descriptors
        for field_id, m, k, n, seed_a, seed_b in descriptors:
            rust_label, label, libraries = fields[field_id]
            field = field_key(field_id, binary)
            if selected("gf2", "fgemm", field):
                benchmark_id = f"gemm_rect/{rust_label}/{rust_label}/{m}x{k}x{n}"
                command = (rust, f"^{re.escape(benchmark_id)}$", "--bench", "--noplot")
                plan.append(Cell("gf2", "fgemm", field_id, label, (m, k, n), seed_a,
                                 command, "owned", seed_b, benchmark_id, mode))
            for library in libraries:
                if not selected(library, "fgemm", field):
                    continue
                for config in configs(library):
                    if rect_config_applies(library, config, field_id, n):
                        native = (references[library], mode, *map(str, (field_id, m, k, n, seed_a, seed_b)),
                                  "--rect-config", config, "--warmup", "1", "--iters", "1")
                        plan.append(Cell(library, "fgemm", field_id, label, (m, k, n), seed_a,
                                         native, config, seed_b, mode=mode))
    return plan, grids


def verify_criterion(rust, plan, budget):
    expected = {cell.benchmark_id for cell in plan if cell.benchmark_id}
    if not expected:
        return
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


def plan_dense(references, seed, budget, image, selected):
    plan = []
    for driver, fields in DENSE.items():
        binary = references[driver]
        if not binary or not any(selected(driver, op, dense_field(field))
                                 for field, operations in fields.items() for op in operations):
            continue
        descriptors = [line.split(",") for line in bounded_read([binary, "--dense-list"], budget, image)]
        expected = {(op, str(p), "4096") for p, operations in fields.items() for op in operations}
        if len(descriptors) != len(expected) or set(map(tuple, descriptors)) != expected:
            raise ValueError(f"unexpected {driver} dense cell list")
        for op, p, order in descriptors:
            field_id, n = int(p), int(order)
            field = dense_field(field_id)
            if selected(driver, op, field):
                command = (binary, "--dense-cell", op, p, order, "--seed", str(seed))
                plan.append(Cell(driver, op, field_id, field[0], (n, n, n), seed, command, "native"))
    return plan


def advance_dense_seeds(plan, probe, budget, image):
    @cache
    def seed_for(field, shape, seed):
        size = shape[0]
        lines = bounded_read([probe, str(field), str(size), str(seed)], budget, image)
        if len(lines) != 1:
            raise ValueError(f"unexpected dense seed probe result: {lines}")
        return effective_seed(lines[0])

    return [
        replace(cell, seed=seed, command=(*cell.command[:-1], str(seed)))
        if cell.op in FULL_RANK_OPS and
        (seed := seed_for(cell.field_id, cell.shape, cell.seed)) != cell.seed else cell
        for cell in plan
    ]


def print_pinned_build(image):
    recipe = Path(__file__).with_name("Containerfile").read_text().replace("\\\n", " ")
    flags = dict(re.findall(r'^ENV (CFLAGS|CXXFLAGS)="([^"]+)"$', recipe, re.MULTILINE))
    openblas, = re.findall(r"\blibopenblas-dev=(\S+)", recipe)
    lines = [f"# comparison against the pinned build (image {image}, Containerfile)"]
    for name in ("givaro", "fflas-ffpack", "flint", "linbox", "m4ri", "m4rie", "ntl"):
        key = "FFLAS" if name == "fflas-ffpack" else name.upper()
        version, = re.findall(rf"^ARG {key}_VERSION=(\S+)$", recipe, re.MULTILINE)
        options, = re.findall(
            rf"\$\{{{key}_VERSION\}}(?:/src)?\s+&& \./configure (.*?)\s+&& make ", recipe,
        )
        configure = shlex.join(shlex.split(options))
        blas = f"OpenBLAS {openblas}" if "--with-blas-libs=-lopenblas" in configure else "none"
        lines.append(f"# {name} {version} CFLAGS={flags['CFLAGS']!r} CXXFLAGS={flags['CXXFLAGS']!r} "
                     f"BLAS={blas!r} configure={configure!r}")
    print("\n".join(lines), flush=True)


def print_plan(rectangles, dense, budget, image):
    print_pinned_build(image)
    for cell in (*rectangles, *dense):
        if cell.mode is None:
            excluded = exclusion(cell)
            if excluded:
                print(f"# excluded {cell.identity}: {exclusion_reason(excluded)}")
                continue
        print(f"# {cell.identity} budget_s={budget}")
        print(shlex.join(cell.command))


def exclusion(cell):
    return DENSE_EXCLUSIONS[cell.library].get((cell.op, cell.field_id, cell.shape[0]))


def exclusion_reason(entry):
    return ("cannot run the cell within the printed cell budget on the measured host "
            f"{entry.host}, budget {entry.budget} s, algorithm order {entry.algorithm_order}")


def qualify(rust, plan, grids, budget, image):
    def rust_invoke(binary, mode):
        return bounded_read([binary, mode], budget)

    fixtures = {}
    for mode, grid in grids.items():
        for full, fixture in check["fixtures"](rust, mode, grid, rust_invoke):
            fixtures[(mode, *full)] = fixture

    @cache
    def extra_fixture(case, binary):
        return check["seeded_fixture"](case, binary)

    failed = set()
    for cell in plan:
        if cell.benchmark_id:
            continue
        case, expected = fixtures[cell.fixture_key]
        checks = [(case, expected)]
        # Invoke the forced recursive routes on a reduced shape that also
        # enters their full-depth branch. The regular fixture covers tails.
        field, rows, inner, cols, seed_a, seed_b = case
        width = cell.shape[2]
        if re.search(r"-winograd-[1-5]$|strassen-(17|9|5)$", cell.config):
            alternate = (field, width, inner, width, seed_a, seed_b)
            checks.append((alternate, extra_fixture(alternate, cell.mode == "--rect-binary")))
        elif cell.library == "m4rie" and cell.config in (
            "auto", "add-auto", "newton-john", "add-newton-john", "strassen-base", "add-strassen-base",
        ):
            # The native eight-table entry falls back to naive when m < degree.
            degree = field.bit_length() - 1
            if rows < degree:
                alternate = (field, degree, inner, cols, seed_a, seed_b)
                checks.append((alternate, extra_fixture(alternate, True)))

        for parameters, matrices in checks:
            command = (cell.command[0], cell.mode + "-smoke", *map(str, parameters),
                       "--rect-config", cell.config)
            try:
                actual = tuple(integers(row) for row in bounded_read(command, budget, image))
                if actual != matrices:
                    raise ValueError(f"exact input or product mismatch: {parameters}")
            except (ValueError, OSError) as error:
                print(f"qualification failed for {cell.identity}: {error}", file=sys.stderr)
                failed.add(cell.fixture_key + (cell.library, cell.config))
                break
    return failed


def print_summary(counts):
    print("summary " + " ".join(f"{status}={counts[status]}" for status in STATUSES),
          file=sys.stderr, flush=True)


def result_writer(image):
    print_pinned_build(image)
    writer = csv.writer(sys.stdout)
    writer.writerow(("host", "lib", "operation", "field", "m", "k", "n", "seed", "seed_b",
                     "config", "image", "executable_sha256", "budget_s", "status",
                     "wall_ns", "min_ns", "max_ns", "fastest_library", "fastest_reference",
                     "gf2_over_fastest_reference_against_pinned_build"))
    return writer


@cache
def executable_digest(binary):
    with open(binary, "rb") as stream:
        return file_digest(stream, "sha256").hexdigest()


def write_result(writer, cell, budget, image, status, samples=(), library_winner=False, winner=False,
                 ratio=None):
    writer.writerow((socket.gethostname(), cell.library, cell.op, cell.field, *cell.shape, cell.seed,
                     cell.seed_b, cell.config, None if cell.benchmark_id else image,
                     executable_digest(cell.command[0]),
                     budget, status, mean(samples) if samples else None,
                     min(samples) if len(samples) > 1 else None, max(samples) if len(samples) > 1 else None,
                     "yes" if library_winner else "", "yes" if winner else "", ratio))
    sys.stdout.flush()


def time_cell(cell, budget, image):
    if budget <= 0:
        return "timeout_pending", None
    with tempfile.TemporaryDirectory(prefix="gf2-criterion-") as output_dir:
        status, output = checked_run(
            cell.command, budget, dict(ENV, CRITERION_HOME=output_dir),
            image=None if cell.benchmark_id else image,
            singular=cell.mode is None and cell.op in FULL_RANK_OPS,
        )
        if status != "ok":
            return status, None
        try:
            if cell.benchmark_id:
                ns = criterion_ns(output_dir, cell.benchmark_id)
            else:
                regime = "uniform_rect_owned" if cell.mode else "uniform"
                op = "matmul" if cell.mode == "--rect-binary" else cell.op
                ns, _ = native_sample(output, cell.library, op, cell.field, *cell.shape, regime, cell.seed)
            if not math.isfinite(ns) or ns <= 0:
                raise ValueError(f"invalid measured time {ns!r}")
            return "ok", ns
        except (ValueError, OSError, KeyError, IndexError, TypeError) as error:
            print(f"{cell.identity}: {error}", file=sys.stderr)
            return "failed", None


def fastest(indices, results):
    if indices and all(results[i][0] == "ok" for i in indices):
        return min(indices, key=lambda i: mean(results[i][1]))
    return None


def execute_rectangles(plan, budget, image, failed, writer, counts):
    for _, group in groupby(plan, key=lambda cell: cell.fixture_key):
        cells = list(group)
        results = [("ok", []) for _ in cells]
        remaining = [float(budget) for _ in cells]
        reference = defaultdict(list)
        for i, cell in enumerate(cells):
            if cell.benchmark_id:
                status, ns = time_cell(cell, budget, image)
                results[i] = (status, [ns] if status == "ok" else [])
            else:
                reference[cell.library].append(i)
                if cell.fixture_key + (cell.library, cell.config) in failed:
                    results[i] = ("qualification_failed", [])

        for _ in range(RECT_SAMPLES):
            for i, cell in enumerate(cells):
                if cell.benchmark_id or results[i][0] != "ok":
                    continue
                start = time.monotonic()
                status, ns = time_cell(cell, remaining[i], image)
                remaining[i] -= time.monotonic() - start
                if status == "ok":
                    results[i][1].append(ns)
                else:
                    results[i] = (status, [])

        library_winners = {fastest(indices, results) for indices in reference.values()}
        winner = fastest([i for indices in reference.values() for i in indices], results)
        for i, (cell, (status, samples)) in enumerate(zip(cells, results, strict=True)):
            counts[status] += 1
            ratio = mean(samples) / mean(results[winner][1]) if (
                cell.benchmark_id and winner is not None and status == "ok"
            ) else None
            write_result(writer, cell, budget, image, status, samples, i in library_winners, i == winner, ratio)


def execute_dense(plan, budget, image, writer, counts):
    for cell in plan:
        status, ns = time_cell(cell, budget, image)
        counts[status] += 1
        write_result(writer, cell, budget, image, status, [ns] if status == "ok" else [])


def resolve_image(image, budget):
    if image is None:
        tag = os.environ.get("GF2_BENCH_TAG", "gf2-bench:ref")
        status, output = checked_run(
            ["podman", "image", "inspect", "--format", "{{.Id}}", tag], budget,
        )
        if status != "ok":
            raise ValueError(f"cannot resolve the existing pinned image {tag}")
        return image_id(output.strip())
    if checked_run(["podman", "image", "exists", image], budget)[0] != "ok":
        raise ValueError("the pinned image must exist locally")
    return image


def describe_worker():
    cpus = sorted(os.sched_getaffinity(0))
    policies = set()
    for cpu in cpus:
        governor = Path(f"/sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_governor")
        try:
            policies.add(governor.read_text().strip())
        except OSError:
            policies.add("unavailable")
    print(f"host={socket.gethostname()} workers=1 cpus={','.join(map(str, cpus))} "
          f"governor={','.join(sorted(policies))}", file=sys.stderr)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("rust", nargs="?", help="compiled fieldmatrix_gemm benchmark")
    for driver in DENSE:
        parser.add_argument(f"--{driver}", help="compiled native driver path")
    parser.add_argument("--staged", type=Path, help="directory of standard-named prebuilt executables")
    parser.add_argument("--seed-probe", help="compiled independent dense_seed executable")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--list", action="store_true", help="validate and print rectangle commands without timing")
    mode.add_argument("--check", action="store_true", help="check every selected reduced exact rectangle fixture")
    mode.add_argument("--window", action="store_true", help="qualify and time selected rectangle configurations")
    mode.add_argument("--dense-list", action="store_true", help="validate and print selected 4096 commands")
    mode.add_argument("--dense-window", action="store_true", help="time the selected 4096 cells")
    mode.add_argument("--all-window", action="store_true", help="time both selected grids under one lock")
    parser.add_argument("--cell", type=parse_selection, action="append", default=[],
                        help="select LIB:OP:FIELD, with comma-separated alternatives or *")
    parser.add_argument("--budget", type=int, default=30, help="outer deadline in seconds per cell")
    parser.add_argument("--seed", type=effective_seed, help="initial dense seed (default 0xC0FFEE)")
    parser.add_argument("--image", type=image_id, help="full local ID of the pinned image")
    args = parser.parse_args()
    if args.budget < 1:
        parser.error("--budget must be positive")

    if args.staged:
        for library in DENSE:
            candidate = args.staged / f"{library}_bench"
            if not getattr(args, library) and candidate.is_file():
                setattr(args, library, str(candidate))
        args.rust = args.rust or str(args.staged / "fieldmatrix_gemm")
        args.seed_probe = args.seed_probe or str(args.staged / "dense_seed")
    dense = args.dense_list or args.dense_window or args.all_window
    rectangles = args.list or args.check or args.window or args.all_window
    if not dense and (args.seed is not None or args.seed_probe and not args.staged):
        parser.error("--seed and --seed-probe apply to dense cells")

    selectors = set().union(*args.cell)

    def selected(lib, op, field):
        return not selectors or selection_matches(selectors, lib, op, field)

    refs = vars(args)
    candidates = set()
    if dense:
        if not any(refs[driver] for driver in DENSE):
            parser.error("provide at least one dense driver: " + ", ".join(DENSE))
        if args.all_window and not selectors and not all(refs[lib] for lib in DENSE):
            parser.error("provide all six reference drivers for the combined window")
        candidates.update((lib, op, dense_field(field_id))
                          for lib, fields in DENSE.items() if refs[lib]
                          for field_id, operations in fields.items() for op in operations)

    if args.window or args.dense_window or args.all_window:
        if os.environ.get("GF2_BENCH_WINDOW") != "1":
            parser.error("measurements require the benchmark window")
    for signum in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(signum, shutdown)

    if rectangles:
        if not args.rust:
            parser.error("provide the Rust benchmark executable")
        for mode, fields in RECT_FIELDS.items():
            for field_id, (_, _, libraries) in fields.items():
                key = field_key(field_id, mode == "--rect-binary")
                candidates.add(("gf2", "fgemm", key))
                for lib in libraries:
                    if selected(lib, "fgemm", key) and not refs[lib]:
                        parser.error(f"provide a {lib} rectangle driver")
                    if refs[lib]:
                        candidates.add((lib, "fgemm", key))
    for item in sorted(selectors):
        if not any(selection_matches((item,), *entry) for entry in candidates):
            parser.error(f"no requested cell matches {':'.join(item)}")

    image = resolve_image(args.image, args.budget)
    dense_plan = []
    if dense:
        seed = DENSE_DEFAULT_SEED if args.seed is None else args.seed
        dense_plan = plan_dense(refs, seed, args.budget, image, selected)
        active = [cell for cell in dense_plan if not exclusion(cell)]
        if any(cell.op in FULL_RANK_OPS for cell in active):
            probe = args.seed_probe or str(Path(active[0].command[0]).resolve().with_name("dense_seed"))
            effective = iter(advance_dense_seeds(active, probe, max(600, args.budget), image))
            dense_plan = [cell if exclusion(cell) else next(effective) for cell in dense_plan]

    rect_plan = []
    if rectangles:
        rect_plan, grids = plan_rectangles(args.rust, refs, args.budget, image, selected)
        verify_criterion(args.rust, rect_plan, args.budget)

    if args.list or args.dense_list:
        print_plan(rect_plan, dense_plan, args.budget, image)
        return 0

    if rectangles:
        failed = qualify(args.rust, rect_plan, grids, args.budget, image)
        if args.check:
            print_summary(Counter(ok=len(rect_plan) - len(failed), qualification_failed=len(failed)))
            return int(bool(failed))

    describe_worker()
    print(f"Native rectangles use {RECT_SAMPLES} interleaved samples with one warmup per sample. "
          "Criterion supplies its sample mean. Dense native rows time one call.", file=sys.stderr)
    writer = result_writer(image)
    counts = Counter()
    try:
        if rectangles:
            execute_rectangles(rect_plan, args.budget, image, failed, writer, counts)
        execute_dense([cell for cell in dense_plan if not exclusion(cell)], args.budget, image, writer, counts)
    finally:
        print_summary(counts)
    return int(any(counts[status] for status in STATUSES if status != "ok"))


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, RuntimeError, ValueError, argparse.ArgumentTypeError, subprocess.SubprocessError) as error:
        print(error, file=sys.stderr)
        sys.exit(1)
    except KeyboardInterrupt:
        sys.exit(130)
