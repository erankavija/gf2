#!/usr/bin/env python3
"""Qualify and time deadline-bounded dense and paired product reference cells."""

import argparse
from collections import Counter, defaultdict
from dataclasses import dataclass, field, replace
import csv
from enum import Enum
from functools import cache, cached_property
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
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "experiments/common"))
import accepted_builds  # noqa: E402
import timed_build  # noqa: E402


class Status(Enum):
    OK = "ok"
    TIMEOUT_PENDING = "timeout_pending"
    SINGULAR = "singular"
    QUALIFICATION_FAILED = "qualification_failed"
    UNSUPPORTED = "unsupported"
    EXCLUDED = "excluded"
    FAILED = "failed"


class DenseNote(Enum):
    PLE_WITHOUT_COLUMN_PERMUTATION = (
        "PLE without the column permutation applied; Q would cost no field arithmetic"
    )
    REFERENCE_DENSE_EXPIRY = "reached the 30 s outer budget on a Ryzen 9 5900X; see @/issue/720f5f74"
    REFERENCE_DENSE_600S_EXPIRY = (
        "reached the 600 s outer budget on a Ryzen 9 5900X in the window of 2026-12-07; see @/issue/100ac24f"
    )


class Library(Enum):
    GF2 = "gf2"
    FFLAS = "fflas"
    FLINT = "flint"
    LINBOX = "linbox"
    M4RI = "m4ri"
    M4RIE = "m4rie"
    NTL = "ntl"

    @property
    def native_name(self):
        return "fflas-ffpack" if self is Library.FFLAS else self.value


class Operation(Enum):
    PLUQ = "pluq"
    REF = "ref"
    RREF = "rref"
    INVERT = "invert"
    SOLVE = "solve"
    CHARPOLY = "charpoly"
    MINPOLY = "minpoly"
    FGEMM = "fgemm"


class Mode(Enum):
    PRIME_ELIGIBILITY = "--prime-eligibility"
    LIST = "--list"
    CHECK = "--check"
    CHECK_FIXTURES = "--check-fixtures"
    WINDOW = "--window"
    DENSE_LIST = "--dense-list"
    DENSE_WINDOW = "--dense-window"
    ALL_WINDOW = "--all-window"


FieldFamily = check["FieldFamily"]


class Wildcard(Enum):
    ANY = "*"


@dataclass(frozen=True)
class Field:
    label: str
    id: int
    family: FieldFamily


@dataclass(frozen=True)
class FieldSelector:
    value: str
    field_id: int | None = None
    family: FieldFamily | None = None

    @classmethod
    def parse(cls, value):
        if re.fullmatch(r"0[xX][0-9a-fA-F]+", value):
            return cls(value, int(value, 16), FieldFamily.BINARY)
        if re.fullmatch(r"[0-9]+", value):
            field_id = int(value)
            return cls(value, field_id, None if field_id == 2 else FieldFamily.PRIME)
        return cls(value)

    def matches(self, field):
        if self.field_id is None:
            return self.value == field.label
        return self.field_id == field.id and (self.family is None or self.family is field.family)


@dataclass(frozen=True)
class Selection:
    library: Library | Wildcard
    op: Operation | Wildcard
    field: FieldSelector | Wildcard

    @property
    def value(self):
        return f"{self.library.value}:{self.op.value}:{self.field.value}"


@dataclass(frozen=True)
class Route:
    value: str
    winograd_depth: int | None = field(init=False, default=None)
    strassen_cutoff: int | None = field(init=False, default=None)

    def __post_init__(self):
        if not re.fullmatch(r"[a-z][a-z0-9-]*", self.value):
            raise ValueError(f"invalid entry-point name {self.value!r}")
        if match := re.search(r"-winograd-([1-5])$", self.value):
            object.__setattr__(self, "winograd_depth", int(match[1]))
        if match := re.search(r"strassen-(17|9|5)$", self.value):
            object.__setattr__(self, "strassen_cutoff", int(match[1]))


AUTO_ROUTE = Route("auto")
NATIVE_ROUTE = Route("native")
OWNED_ROUTE = Route("owned")
FFLAS_ALL_FIELDS = {AUTO_ROUTE, Route("classical"), Route("parallel")}
M4RIE_EIGHT_TABLE = {
    AUTO_ROUTE, Route("add-auto"), Route("newton-john"), Route("add-newton-john"),
    Route("strassen-base"), Route("add-strassen-base"),
}

SHARED_RECT_LIBRARIES = (Library.FFLAS, Library.FLINT, Library.NTL)


def prime_fields(primes):
    return {
        p.modulus: (p.criterion, p.label, SHARED_RECT_LIBRARIES
                    if p.scope is check["ComparisonScope"].SHARED else (Library.FFLAS,))
        for p in primes
    }


BINARY = {
    2: ("Gf2", "GF(2)", (Library.M4RI,)),
    0x100008299: ("Gf2m32_0x100008299", "GF(2^32)", (Library.NTL,)),
}
for modulus in check["M4RIE_FIELDS"]:
    degree = modulus.bit_length() - 1
    rust_label = "Gf2m16" if degree == 16 else f"Gf2m{degree}_{modulus:#x}"
    BINARY[modulus] = (rust_label, f"GF(2^{degree})", (Library.M4RIE,))
BINARY_SQUARES = {(0x13, order, order, order) for order in (64, 256, 1024)}

# Operation tokens mirror each native manifest. Legacy CSV aliases are
# validated below before the more precise planned name is printed.
FFPACK_DENSE_OPS = (Operation.PLUQ, Operation.REF, Operation.RREF,
                    Operation.INVERT, Operation.SOLVE, Operation.CHARPOLY)
DENSE_BINARY = {
    Library.M4RI: {2: (Operation.RREF, Operation.PLUQ, Operation.INVERT, Operation.SOLVE)},
    Library.M4RIE: dict.fromkeys((0x13, 0x11D, 0x1002D), (Operation.PLUQ, Operation.RREF, Operation.INVERT)),
    Library.NTL: {0x100008299: (Operation.REF, Operation.INVERT, Operation.SOLVE)},
}
# FLINT's dense square product cell covers the Mersenne prime only.
FLINT_DENSE_FGEMM_FIELD = 2**31 - 1


@dataclass(frozen=True)
class ComparisonGrid:
    primes: dict
    paired: dict | None = None
    paired_squares: set | None = None

    @property
    def rectangles(self):
        return {FieldFamily.PRIME: self.primes, FieldFamily.BINARY: BINARY}

    @cached_property
    def dense(self):
        shared = [p for p, (_, _, libraries) in self.primes.items() if libraries == SHARED_RECT_LIBRARIES]
        return {
            Library.FFLAS: dict.fromkeys(self.primes, FFPACK_DENSE_OPS),
            Library.FLINT: {
                p: (Operation.RREF, Operation.INVERT, Operation.SOLVE, Operation.CHARPOLY, Operation.MINPOLY,
                    *((Operation.FGEMM,) if p == FLINT_DENSE_FGEMM_FIELD else ()))
                for p in shared
            },
            Library.LINBOX: dict.fromkeys(shared, FFPACK_DENSE_OPS),
            Library.M4RI: DENSE_BINARY[Library.M4RI],
            Library.M4RIE: DENSE_BINARY[Library.M4RIE],
            Library.NTL: {
                **dict.fromkeys(shared, (Operation.REF, Operation.INVERT, Operation.SOLVE, Operation.CHARPOLY)),
                **DENSE_BINARY[Library.NTL],
            },
        }

    @cached_property
    def gf2_dense(self):
        union = defaultdict(set)
        for library, fields in self.dense.items():
            for field_id, operations in fields.items():
                union[dense_field(library, field_id, self)].update(operations)
        return union


def read_pinned_grid(path):
    """Recover the grid of a stage that predates comparison-primes.inc."""
    families = {family.value: family for family in FieldFamily}
    rust_names = {}
    native = {family: {} for family in FieldFamily}
    heading = ""
    for line in path.read_text().splitlines():
        if line.startswith("#"):
            heading = line
        elif line.strip():
            exe, mode, *args = shlex.split(line)
            driver = Path(exe).name
            if driver == "fieldmatrix_gemm":
                criterion = re.fullmatch(r"\^gemm_rect/([^/]+)/\1/(\d+)x(\d+)x(\d+)\$", mode)
                if criterion is None or not heading.startswith("# gf2/fgemm "):
                    raise ValueError(f"{path}: invalid gf2 rectangle command: {line}")
                name, *shape = criterion.groups()
                label = heading.removeprefix("# gf2/fgemm ").split(" (", 1)[0]
                rust_names[(label, *map(int, shape))] = name
            elif mode in families and args[6:8] == ["--rect-config", "auto"]:
                library = Library(driver.removesuffix("_bench"))
                label = heading.removeprefix(f"# {library.value}/fgemm ").split(" (", 1)[0]
                field, m, k, n, seed_a, seed_b = map(int, args[:6])
                routes = native[families[mode]].setdefault((field, m, k, n), {})
                if library in routes:
                    raise ValueError(f"{path}: duplicate auto rectangle command: {line}")
                routes[library] = (label, seed_a, seed_b)

    primes = {}
    paired = {family: set() for family in FieldFamily}
    squares = set()
    for family, cells in native.items():
        for (field, m, k, n), routes in cells.items():
            witnesses = set(routes.values())
            if len(witnesses) != 1:
                raise ValueError(f"{path}: conflicting auto rectangle descriptors for {field}, {m}x{k}x{n}")
            (label, seed_a, seed_b), = witnesses
            if family is FieldFamily.PRIME:
                # The full plan records either all shared references or FFLAS alone.
                libraries = SHARED_RECT_LIBRARIES if len(routes) > 1 else (Library.FFLAS,)
                criterion = rust_names.get((label, m, k, n))
                entry = (criterion, label, libraries)
                if not criterion or set(routes) != set(libraries) or primes.setdefault(field, entry) != entry:
                    raise ValueError(f"{path}: inconsistent prime rectangle plan for {field}")
            descriptors = squares if family is FieldFamily.BINARY and m == k == n else paired[family]
            descriptors.add((field, m, k, n, seed_a, seed_b))
    result = ComparisonGrid(primes, paired, squares)
    if not primes or any({cell[:4] for cell in paired[family]} != check["paired_shapes"](fields)
                         for family, fields in result.rectangles.items()):
        raise ValueError(f"{path}: incomplete rectangle plan")
    if squares and {cell[:4] for cell in squares} != BINARY_SQUARES:
        raise ValueError(f"{path}: incomplete square product plan")
    return result


PRIME = prime_fields(check["PRIMES"])
DEFAULT_GRID = ComparisonGrid(PRIME)
DENSE = DEFAULT_GRID.dense


def field_key(field_id, family, grid=DEFAULT_GRID):
    return Field(grid.rectangles[family][field_id][1], field_id, family)


def dense_family(library, field_id):
    return FieldFamily.BINARY if field_id in DENSE_BINARY.get(library, ()) else FieldFamily.PRIME


def dense_field(library, field_id, grid=DEFAULT_GRID):
    return field_key(field_id, dense_family(library, field_id), grid)


def dense_operations(library, field, grid=DEFAULT_GRID):
    operations = grid.dense[library].get(field.id, ())
    return operations if operations and dense_field(library, field.id, grid) == field else ()


def dense_argument(field, grid=DEFAULT_GRID):
    # A binary modulus can also be a configured prime (e.g. 0x13 and 19).
    return hex(field.id) if field.family is FieldFamily.BINARY and field.id in grid.primes else str(field.id)


PACKED_GF2 = field_key(2, FieldFamily.BINARY)
DENSE_DEFAULT_SEED = 0xC0FFEE
DENSE_ORDER = 4096
DENSE_QUALIFICATION_ORDER = 17

DENSE_CSV_OP = {
    (Library.FLINT, Operation.RREF): "echelon",
    (Library.M4RI, Operation.RREF): "echelon",
}

# Key each library's exclusions by (operation, field, order).
# An expiry exclusion cites the measured host, budget and algorithmic order.
# Exclusions preserve the underlying grid.
class DenseAlgorithm(Enum):
    FFPACK_LU_KRYLOV = (
        "LU-Krylov, O(n^3) field operations (FFLAS-FFPACK 2.5.0 ffpack_charpoly.inl, LUKrylov)"
    )
    FFPACK_BLOCK_KRYLOV = (
        "block-Krylov arithmetic progression, expected O(n^omega) field operations over sufficiently "
        "large fields (Pernet and Storjohann, ISSAC 2007), with an O(n^3) LU-Krylov fallback "
        "(FFLAS-FFPACK 2.5.0 ffpack_charpoly.inl, FfpackArithProgKrylovPrecond)"
    )
    FLINT_DANILEVSKY = (
        "Danilevsky reduction, O(n^3) field operations "
        "(FLINT 3.5.0 nmod_mat/charpoly.c, nmod_mat_charpoly_danilevsky)"
    )
    FLINT_KRYLOV = (
        "Krylov chains with row reduction, O(n^4) worst-case field operations "
        "(FLINT 3.5.0 nmod_mat/minpoly.c, nmod_mat_minpoly_with_gens)"
    )
    M4RIE_PLUQ = (
        "recursive sliced PLE and column permutation, O(n^3) upper bound at fixed field "
        "(M4RIE 20250128 ple.c, _mzd_slice_pluq)"
    )
    M4RIE_RREF = (
        "sliced PLUQ with triangular solve, O(n^3) upper bound at fixed field "
        "(M4RIE 20250128 echelonform.c, mzd_slice_echelonize_ple)"
    )
    M4RIE_INVERT = (
        "PLE rank preflight and augmented Newton-John elimination, O(n^3) upper bound at fixed field "
        "(M4RIE 20250128 echelonform.c and newton_john.c, mzed_invert_newton_john)"
    )


@dataclass(frozen=True)
class Exclusion:
    status: Status
    reason: DenseNote
    algorithm: DenseAlgorithm | None = None

    @property
    def description(self):
        if self.algorithm is None:
            return self.reason.value
        return f"{self.reason.value}. {self.algorithm.value}"


DENSE_EXCLUSIONS: dict[Library, dict[tuple[Operation, FieldFamily, int, int], Exclusion]] = {
    library: {} for library in (Library.GF2, *DENSE)
}
# Rows r2 and r3 of @/issue/89934c1b timed NTL charpoly and FLINT minpoly within 600 s on December 4.
# The 2026-12-07 window adds four order-4096 reference expiries at 600 s (@/issue/100ac24f).
# LinBox 1.7.1 blas-matrix-domain.inl delegates charpoly to FFPACK::CharPoly.
for _library, _op, _fields, _algorithm, _note in (
    (Library.FFLAS, Operation.CHARPOLY, (7, 31), DenseAlgorithm.FFPACK_LU_KRYLOV, DenseNote.REFERENCE_DENSE_EXPIRY),
    (Library.FFLAS, Operation.CHARPOLY, (2147483647,), DenseAlgorithm.FFPACK_BLOCK_KRYLOV, DenseNote.REFERENCE_DENSE_EXPIRY),
    (Library.FLINT, Operation.CHARPOLY, (7, 251, 65521, 2147483647), DenseAlgorithm.FLINT_DANILEVSKY, DenseNote.REFERENCE_DENSE_EXPIRY),
    (Library.FLINT, Operation.MINPOLY, (251,), DenseAlgorithm.FLINT_KRYLOV, DenseNote.REFERENCE_DENSE_EXPIRY),
    (Library.LINBOX, Operation.CHARPOLY, (7, 251), DenseAlgorithm.FFPACK_LU_KRYLOV, DenseNote.REFERENCE_DENSE_EXPIRY),
    (Library.LINBOX, Operation.CHARPOLY, (2147483647,), DenseAlgorithm.FFPACK_BLOCK_KRYLOV, DenseNote.REFERENCE_DENSE_EXPIRY),
    (Library.M4RIE, Operation.PLUQ, (0x1002D,), DenseAlgorithm.M4RIE_PLUQ, DenseNote.REFERENCE_DENSE_EXPIRY),
    (Library.M4RIE, Operation.RREF, (0x1002D,), DenseAlgorithm.M4RIE_RREF, DenseNote.REFERENCE_DENSE_EXPIRY),
    (Library.M4RIE, Operation.INVERT, (0x1002D,), DenseAlgorithm.M4RIE_INVERT, DenseNote.REFERENCE_DENSE_EXPIRY),
    (Library.FLINT, Operation.CHARPOLY, (1000003, 4294967291), DenseAlgorithm.FLINT_DANILEVSKY, DenseNote.REFERENCE_DENSE_600S_EXPIRY),
    (Library.FFLAS, Operation.CHARPOLY, (4294967291,), DenseAlgorithm.FFPACK_BLOCK_KRYLOV, DenseNote.REFERENCE_DENSE_600S_EXPIRY),
    (Library.LINBOX, Operation.CHARPOLY, (4294967291,), DenseAlgorithm.FFPACK_BLOCK_KRYLOV, DenseNote.REFERENCE_DENSE_600S_EXPIRY),
):
    DENSE_EXCLUSIONS[_library].update({
        (_op, dense_family(_library, field), field, DENSE_ORDER): Exclusion(
            Status.EXCLUDED, _note, _algorithm
        )
        for field in _fields
    })
FULL_RANK_OPS = {Operation.INVERT, Operation.SOLVE}
RECT_SAMPLES = 3


@dataclass(frozen=True)
class Cell:
    library: Library
    op: Operation
    field: Field
    shape: tuple
    seed: int
    command: tuple
    config: Route
    seed_b: int | None = None
    benchmark_id: str | None = None
    note: DenseNote | None = None

    @property
    def rectangle(self):
        """Paired products carry a second operand seed; dense cells derive theirs."""
        return self.seed_b is not None

    @property
    def fixture_key(self):
        return (self.field.family, self.field.id, *self.shape, self.seed, self.seed_b)

    @property
    def identity(self):
        return (f"{self.library.value}/{self.op.value} {self.field.label} "
                f"{self.shape} {self.config.value}")


class BuildKind(Enum):
    PINNED = "pinned"
    CANDIDATE = "candidate"
    NONE = "none"


def load_candidates():
    path = Path(__file__).with_name("build-triples.tsv")
    names = dict.fromkeys(line.split("\t")[1] for line in path.read_text().splitlines()
                          if line and not line.startswith("#"))
    return Enum("Candidate", {name: name for name in names})


Candidate = load_candidates()


@dataclass(frozen=True)
class Denominator:
    kind: BuildKind
    candidate: Candidate | None = None

    def __post_init__(self):
        if (self.kind is BuildKind.CANDIDATE) != (self.candidate is not None):
            raise ValueError(f"build kind {self.kind} with candidate {self.candidate}")

    @classmethod
    def parse(cls, text):
        for kind in (BuildKind.PINNED, BuildKind.NONE):
            if text == kind.value:
                return cls(kind)
        try:
            return cls(BuildKind.CANDIDATE, Candidate(text))
        except ValueError:
            raise ValueError(f"unknown denominator build {text!r}") from None

    def __str__(self):
        return self.candidate.value if self.candidate else self.kind.value


PINNED_BUILD = Denominator(BuildKind.PINNED)


def parse_denominator_key(library, operation, field, shape):
    dimensions = tuple(map(int, shape.split("x")))
    if len(dimensions) == 1:
        dimensions *= 3
    if len(dimensions) != 3:
        raise ValueError(f"invalid denominator shape {shape!r}")
    family, _, field_id = field.partition(":")
    families = {family.name.lower(): family for family in FieldFamily}
    if family not in families or not field_id.isdecimal():
        raise ValueError(f"invalid denominator field {field!r}")
    return (Library(library), Operation(operation),
            field_key(int(field_id), families[family]), dimensions)


def load_denominators():
    path = Path(__file__).with_name("denominators.tsv")
    denominators = {}
    for line_number, line in enumerate(path.read_text().splitlines(), 1):
        if not line or line.startswith("#"):
            continue
        parts = line.split("\t")
        if len(parts) != 5:
            raise ValueError(f"{path}:{line_number}: expected five tab-separated fields")
        library, operation, field, shape, build = parts
        try:
            key = parse_denominator_key(library, operation, field, shape)
            value = Denominator.parse(build)
        except (KeyError, ValueError) as error:
            raise ValueError(f"{path}:{line_number}: {error}") from None
        if key in denominators:
            raise ValueError(f"{path}:{line_number}: duplicate denominator cell {key!r}")
        denominators[key] = value
    return denominators


DENOMINATORS = load_denominators()


def denominator_key(cell):
    return cell.library, cell.op, cell.field, cell.shape


def denominator_build(cell):
    return DENOMINATORS.get(denominator_key(cell), PINNED_BUILD)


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


def capture_container(image, binary, args, budget, deadline, *, in_image=False, threads=1):
    """Run a host executable mounted read-only, or with ``in_image`` a program of the image.

    OpenMP and Rayon get ``threads`` workers; OpenBLAS keeps one."""
    executable = None if in_image else Path(binary).resolve(strict=True)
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
        *(() if in_image else ("--mount", f"type=bind,src={executable.parent},target=/qualified,ro")),
        "--env", "OPENBLAS_NUM_THREADS=1", "--env", f"OMP_NUM_THREADS={threads}",
        "--env", f"RAYON_NUM_THREADS={threads}", "--env", f"GF2_REFERENCE_BUDGET_S={budget:g}",
        "--entrypoint", "/usr/bin/timeout", image, "--kill-after=0.1s", f"{inside:g}s",
        "/usr/bin/taskset", "-c", cpus, binary if in_image else f"/qualified/{executable.name}", *args,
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


def checked_run(command, budget, env=ENV, *, image=None, singular=False,
                threads=1) -> tuple[Status, str | None]:
    deadline = time.monotonic() + budget
    try:
        result = (
            capture_container(image, command[0], command[1:], budget, deadline, threads=threads)
            if image else capture(command, deadline, dict(env, OMP_NUM_THREADS=str(threads),
                                                          RAYON_NUM_THREADS=str(threads)))
        )
    except OSError as error:
        result = 125, "", str(error)
    code, stdout, stderr = result
    if code == 0:
        return Status.OK, stdout
    if stderr:
        print(stderr.rstrip(), file=sys.stderr)
    if code is None or code == 124:
        return Status.TIMEOUT_PENDING, None
    if code == 3 and singular:
        return Status.SINGULAR, None
    return Status.FAILED, None


def bounded_read(command, budget, image=None, *, threads=1):
    status, output = checked_run(command, budget, image=image, threads=threads)
    if status is not Status.OK:
        raise ValueError(f"{shlex.join(command)}: {status.value}")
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
        raise argparse.ArgumentTypeError("argument --cell: expected LIB:OP:FIELD with comma-separated alternatives")
    selection = set()
    wildcard = Wildcard.ANY
    for lib, op, field in sorted(product(*(part.split(",") for part in parts))):
        try:
            library = wildcard if lib == wildcard.value else Library(lib)
            operation = wildcard if op == wildcard.value else Operation(op)
        except ValueError:
            raise argparse.ArgumentTypeError(f"no requested cell matches {lib}:{op}:{field}") from None
        field_selector = wildcard if field == wildcard.value else FieldSelector.parse(field)
        selection.add(Selection(library, operation, field_selector))
    return selection


class SelectCells(argparse.Action):
    def __call__(self, parser, namespace, values, option_string=None):
        try:
            selection = parse_selection(values)
        except argparse.ArgumentTypeError as error:
            parser.error(str(error))
        setattr(namespace, self.dest, [*getattr(namespace, self.dest), selection])


def selection_matches(selection, library, op, field):
    return any(
        item.library in (Wildcard.ANY, library)
        and item.op in (Wildcard.ANY, op)
        and (item.field is Wildcard.ANY or item.field.matches(field))
        for item in selection
    )


def rect_config_applies(lib, config, field_id, min_dimension):
    if lib is Library.FFLAS:
        if field_id != 251 and config not in FFLAS_ALL_FIELDS:
            return False
        return config.winograd_depth is None or 2 ** config.winograd_depth <= min_dimension
    if lib is Library.M4RIE and config.strassen_cutoff is not None:
        # Match m4rie_bench's legal_strassen and require a recursive step.
        degree = field_id.bit_length() - 1
        slots = 64 // (1 << (degree - 1).bit_length())
        cutoff = 4 * config.strassen_cutoff
        if 3 * min_dimension < cutoff:
            return False
        while cutoff <= 3 * min_dimension:
            min_dimension = min_dimension // (2 * slots) * slots
            if not min_dimension:
                return False
    return True


def rectangle_grids(rust, budget, grid):
    grids = {
        family: check["grid"](rust, family, lambda exe, arg: bounded_read([exe, arg], budget),
                              fields=fields, paired=grid.paired[family] if grid.paired else None)
        for family, fields in grid.rectangles.items()
    }
    if grid.paired_squares is None or grid.paired_squares:
        listed = bounded_read([rust, FieldFamily.BINARY.value + "-list", "square"], budget)
        squares = [integers(line, ",") for line in listed]
        if (len(squares) != len(BINARY_SQUARES) or any(len(cell) != 6 for cell in squares)
                or {cell[:4] for cell in squares} != BINARY_SQUARES
                or (grid.paired_squares is not None and set(squares) != grid.paired_squares)):
            raise ValueError(f"unexpected paired square grid: {squares}")
        grids[FieldFamily.BINARY].extend(squares)
    return grids


def plan_rectangles(rust, references, budget, image, selected, grid=DEFAULT_GRID):
    @cache
    def configs(library):
        names = bounded_read([references[library], "--rect-config-list"], budget, image)
        try:
            routes = [Route(name) for name in names]
        except ValueError:
            raise ValueError(f"invalid entry-point manifest for {library.value}") from None
        if AUTO_ROUTE not in routes or len(set(routes)) != len(routes):
            raise ValueError(f"invalid entry-point manifest for {library.value}")
        return routes

    plan = []
    grids = rectangle_grids(rust, budget, grid)
    for family, descriptors in grids.items():
        fields = grid.rectangles[family]
        for field_id, m, k, n, seed_a, seed_b in descriptors:
            rust_label, label, libraries = fields[field_id]
            field = Field(label, field_id, family)
            if selected(Library.GF2, Operation.FGEMM, field):
                benchmark_id = f"gemm_rect/{rust_label}/{rust_label}/{m}x{k}x{n}"
                command = (rust, f"^{re.escape(benchmark_id)}$", "--bench", "--noplot")
                plan.append(Cell(Library.GF2, Operation.FGEMM, field, (m, k, n), seed_a,
                                 command, OWNED_ROUTE, seed_b, benchmark_id))
            for library in libraries:
                if not selected(library, Operation.FGEMM, field):
                    continue
                for config in configs(library):
                    if rect_config_applies(library, config, field_id, min(m, k, n)):
                        native = (references[library], family.value, *map(str, (field_id, m, k, n, seed_a, seed_b)),
                                  "--rect-config", config.value, "--warmup", "1", "--iters", "1")
                        plan.append(Cell(library, Operation.FGEMM, field, (m, k, n), seed_a,
                                         native, config, seed_b))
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


def csv_sample(output, cell):
    row, = csv.reader(output.splitlines())
    native_lib = cell.library.native_name
    native_op = DENSE_CSV_OP.get((cell.library, cell.op), cell.op.value)
    regime = "uniform"
    if cell.rectangle:
        regime = "uniform_rect_owned"
        if cell.field.family is FieldFamily.BINARY:
            native_op = "matmul"
    if len(row) != 10 or row[:7] != [native_lib, native_op, cell.field.label, *map(str, cell.shape), regime]:
        raise ValueError(f"unexpected timing row {row!r}")
    observed_seed = int(row[7])
    if not 0 <= observed_seed < 2**64 or observed_seed != cell.seed:
        raise ValueError(f"unexpected timing seed {observed_seed!r}")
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


def plan_dense(references, seed, budget, image, selected, *, gf2=None, grid=DEFAULT_GRID):
    plan = []
    for field, operations in grid.gf2_dense.items():
        for op in Operation:
            if op not in operations or not selected(Library.GF2, op, field):
                continue
            shape = (DENSE_ORDER,) * 3
            cell = Cell(Library.GF2, op, field, shape, seed, (), OWNED_ROUTE)
            if op is Operation.PLUQ:
                cell = replace(cell, note=DenseNote.PLE_WITHOUT_COLUMN_PERMUTATION)
            if not exclusion(cell):
                if not gf2:
                    raise ValueError("provide the Rust fieldmatrix_dense executable with --gf2-dense")
                cell = replace(cell, command=(gf2, "--dense-cell", op.value, dense_argument(field, grid),
                                              str(DENSE_ORDER), "--seed", str(seed)))
            plan.append(cell)
    for driver, fields in grid.dense.items():
        binary = references[driver]
        if not binary or not any(selected(driver, op, dense_field(driver, field, grid))
                                 for field, operations in fields.items() for op in operations):
            continue
        listed = {tuple(line.split(",")) for line in bounded_read([binary, "--dense-list"], budget, image)}
        for p, operations in fields.items():
            field = dense_field(driver, p, grid)
            for op in operations:
                if not selected(driver, op, field):
                    continue
                if (op.value, str(p), str(DENSE_ORDER)) not in listed:
                    raise ValueError(f"{driver.value} dense listing lacks cell {op.value}:{p}")
                command = (binary, "--dense-cell", op.value, str(p), str(DENSE_ORDER), "--seed", str(seed))
                plan.append(Cell(driver, op, field, (DENSE_ORDER,) * 3, seed, command, NATIVE_ROUTE))
    return plan


def advance_dense_seeds(plan, probe, budget, image, grid=DEFAULT_GRID):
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
        (seed := seed_for(dense_argument(cell.field, grid), cell.shape, cell.seed)) != cell.seed else cell
        for cell in plan
    ]


BUILD_RECORD = "/usr/local/share/gf2-reference-build.txt"
RECORD_ABSENT = 3


def containerfile():
    return Path(__file__).with_name("Containerfile").read_text().replace("\\\n", " ")


def default_build():
    """Build arguments of the pinned build: the Containerfile's ARG defaults."""
    return dict(re.findall(r"^ARG (\w+)=(.*)$", containerfile(), re.MULTILINE))


def resolve_build(image, budget):
    """The image's recorded build arguments over the defaults. An image without
    the record predates it and is a pinned build; any other read error fails."""
    build = default_build()
    code, output, error = capture_container(
        image, "/bin/sh", ["-c", f"test -f {BUILD_RECORD} || exit {RECORD_ABSENT}; cat {BUILD_RECORD}"],
        budget, time.monotonic() + budget, in_image=True,
    )
    if code == 0:
        build.update(line.split("=", 1) for line in output.splitlines() if "=" in line)
    elif code != RECORD_ABSENT:
        raise ValueError(f"cannot read the build record of image {image}: {error.strip() or code}")
    return build


def configure_stage(recipe, key, build):
    """The configure arguments of the stage built from ``${KEY_VERSION}``, with build
    arguments substituted, and whether the stage runs before the image sets CFLAGS."""
    stages = [
        stage for stage in re.finditer(rf"\$\{{{key}_VERSION\}}(?:/src)?\s+&&(.*?)&& make ", recipe)
        if "./configure " in stage.group(1)
    ]
    if key == "NTL":
        # the second NTL build serves the GF2X benchmark, not the matrix drivers
        stages = [stage for stage in stages if " PREFIX=/usr/local " in stage.group(1)]
    stage, = stages
    options = re.sub(r"\$\{(\w+)\}", lambda match: build.get(match.group(1), ""),
                     stage.group(1).split("./configure ", 1)[1].strip().rstrip('"'))
    before_flags = stage.start() < recipe.index('ENV CFLAGS="')
    return shlex.split(options), before_flags


def print_build(image, build=None):
    recipe = containerfile()
    defaults = default_build()
    build = defaults if build is None else build
    pinned = all(build.get(key, "") == value for key, value in defaults.items())
    flags = dict(re.findall(r'^ENV (CFLAGS|CXXFLAGS)="([^"]+)"$', recipe, re.MULTILINE))
    image_flags = f"CFLAGS={flags['CFLAGS']!r} CXXFLAGS={flags['CXXFLAGS']!r}"
    openblas, = re.findall(r"\blibopenblas-dev=(\S+)", recipe)
    rows, weaker = [], []
    for name, key, lib in [("givaro", "GIVARO", None), *((lib.native_name, lib.value.upper(), lib) for lib in DENSE)]:
        arguments, _ = configure_stage(recipe, key, build)
        blas = "none"
        if any(arg.startswith("--with-blas-libs=") for arg in arguments) or (
            lib is Library.FLINT and "--with-blas" in arguments
        ):
            source = build.get("OPENBLAS_SOURCE_VERSION")
            blas = build.get("REFERENCE_BLAS_PACKAGES") or (
                f"OpenBLAS {source} (source)" if source else f"OpenBLAS {openblas}")
            if lib is not Library.FLINT and build["FFLAS_BLAS_LIBS"] != defaults["FFLAS_BLAS_LIBS"]:
                blas += f" via {build['FFLAS_BLAS_LIBS']}"
        compile_flags = image_flags
        if lib is Library.NTL:
            ntl = next((arg.split("=", 1)[1] for arg in arguments if arg.startswith("CXXFLAGS=")), None)
            compile_flags = f"CXXFLAGS={ntl!r}" if ntl else "CXXFLAGS='NTL defaults'"
            if ntl is None:
                weaker.append("NTL (its configure receives no CXXFLAGS argument)")
        elif lib is Library.FLINT:
            if build.get("FLINT_OWN_FLAGS"):
                compile_flags = "CFLAGS='chosen by FLINT configure'"
            else:
                weaker.append("FLINT (the image's CFLAGS replace the flags its configure chooses)")
        rows.append(f"# {name} {build[f'{key}_VERSION']} {compile_flags} BLAS={blas!r} "
                    f"configure={shlex.join(arguments)!r}")
    if build.get("GMP_SOURCE_VERSION"):
        arguments, before_flags = configure_stage(recipe, "GMP_SOURCE", build)
        compile_flags = "CFLAGS='chosen by GMP configure'" if before_flags else image_flags
        rows.append(f"# gmp {build['GMP_SOURCE_VERSION']} {compile_flags} source configure={shlex.join(arguments)!r}")
    else:
        pins = re.findall(r"\blibgmp-dev=(\S+)", recipe)
        if len(pins) != 1:
            raise ValueError("the Containerfile pins no single libgmp-dev version")
        rows.append(f"# gmp {pins[0]} Debian package libgmp-dev")
        weaker.append(f"GMP (the Debian package libgmp-dev={pins[0]})")
    if pinned:
        label = f"# comparison against the pinned build (image {image}, Containerfile)"
    else:
        changed = " ".join(f"{key}={build[key]!r}" for key in sorted(build) if build[key] != defaults.get(key, ""))
        label = f"# comparison against a candidate build (image {image}, Containerfile, {changed})"
    if weaker:
        label += ", a weaker configuration for " + (
            weaker[0] if len(weaker) == 1 else ", ".join(weaker[:-1]) + " and " + weaker[-1])
    print("\n".join([label, *rows]), flush=True)


def print_plan(rectangles, dense, budget, image, build=None, *, include_expired=False):
    print_build(image, build)
    for cell in (*rectangles, *dense):
        excluded = None if cell.rectangle else exclusion(cell)
        if excluded:
            print(f"# {cell.identity} budget_s={budget} {excluded.status.value}: "
                  f"{excluded.description} denominator={denominator_build(cell)}")
            if include_expired and reference_expiry(excluded):
                print(f"{shlex.join(cell.command)} # excluded")
            continue
        note = f" note: {cell.note.value}" if cell.note else ""
        print(f"# {cell.identity} budget_s={budget}{note} denominator={denominator_build(cell)}")
        print(shlex.join(cell.command))


def exclusion(cell):
    return DENSE_EXCLUSIONS[cell.library].get((cell.op, cell.field.family, cell.field.id, cell.shape[0]))


def reference_expiry(excluded):
    return excluded.status is Status.EXCLUDED and excluded.reason in {
        DenseNote.REFERENCE_DENSE_EXPIRY, DenseNote.REFERENCE_DENSE_600S_EXPIRY,
    }


def qualify(rust, plan, grids, budget, image):
    def rust_invoke(binary, mode):
        lines = bounded_read([binary, mode], budget)
        if mode == FieldFamily.BINARY.value + "-smoke" and any(
            cell[:4] in BINARY_SQUARES for cell in grids[FieldFamily.BINARY]
        ):
            lines.extend(bounded_read([binary, mode, "square"], budget))
        return lines

    fixtures = {}
    for family, grid in grids.items():
        for full, fixture in check["fixtures"](rust, family, grid, rust_invoke):
            fixtures[(family, *full)] = fixture

    @cache
    def extra_fixture(case, family):
        return check["seeded_fixture"](case, family is FieldFamily.BINARY)

    failed = set()
    for cell in plan:
        if cell.benchmark_id:
            continue
        case, expected = fixtures[cell.fixture_key]
        checks = [(case, expected)]
        # The regular fixture covers tails; this one enters recursion.
        field, rows, inner, cols, seed_a, seed_b = case
        width = min(cell.shape[2], inner)
        if cell.config.winograd_depth is not None or cell.config.strassen_cutoff is not None:
            alternate = (field, width, inner, width, seed_a, seed_b)
            checks.append((alternate, extra_fixture(alternate, cell.field.family)))
        elif cell.library is Library.M4RIE and cell.config in M4RIE_EIGHT_TABLE:
            # The native eight-table entry falls back to naive when m < degree.
            degree = field.bit_length() - 1
            if rows < degree:
                alternate = (field, degree, inner, cols, seed_a, seed_b)
                checks.append((alternate, extra_fixture(alternate, cell.field.family)))

        for parameters, matrices in checks:
            command = (cell.command[0], cell.field.family.value + "-smoke", *map(str, parameters),
                       "--rect-config", cell.config.value)
            try:
                actual = tuple(integers(row) for row in bounded_read(command, budget, image))
                if actual != matrices:
                    raise ValueError(f"exact input or product mismatch: {parameters}")
            except (ValueError, OSError) as error:
                print(f"qualification failed for {cell.identity}: {error}", file=sys.stderr)
                failed.add(cell.fixture_key + (cell.library, cell.config))
                break
    return failed


def dense_oracle(cell):
    if cell.field.family is FieldFamily.PRIME:
        return Library.FLINT if cell.op in (Operation.MINPOLY, Operation.FGEMM) else Library.FFLAS
    operation = Operation.RREF if cell.op is Operation.PLUQ else cell.op
    return next(library for library in (Library.M4RI, Library.M4RIE, Library.NTL)
                if operation in dense_operations(library, cell.field))


def canonical_echelon(values, n, field):
    rows = [list(values[start:start + n]) for start in range(0, n * n, n)]
    pivots = [next((j for j, value in enumerate(row) if value), n) for row in rows]
    rank = pivots.index(n) if n in pivots else n
    if pivots != sorted(pivots) or len(set(pivots[:rank])) != rank:
        raise ValueError("result is not in row echelon form")
    binary = field.family is FieldFamily.BINARY
    modulus = field.id
    if binary:
        def multiply(a, b):
            return check["binary_product"](a, b, modulus)

        def inverse(value):
            exponent = (1 << (modulus.bit_length() - 1)) - 2
            result = 1
            while exponent:
                if exponent & 1:
                    result = multiply(result, value)
                value = multiply(value, value)
                exponent >>= 1
            return result

        def subtract(a, b):
            return a ^ b
    else:
        def multiply(a, b):
            return a * b % modulus

        def inverse(value):
            return pow(value, -1, modulus)

        def subtract(a, b):
            return (a - b) % modulus

    for i in reversed(range(rank)):
        pivot = pivots[i]
        scale = inverse(rows[i][pivot])
        rows[i][pivot:] = [multiply(value, scale) for value in rows[i][pivot:]]
        for row in rows[:i]:
            if factor := row[pivot]:
                row[pivot:] = [subtract(a, multiply(factor, b))
                               for a, b in zip(row[pivot:], rows[i][pivot:], strict=True)]
    return rows


def qualify_dense(cell, references, probe, budget, image, grid=DEFAULT_GRID):
    n = 65 if cell.field == PACKED_GF2 else DENSE_QUALIFICATION_ORDER
    oracle = dense_oracle(cell)
    try:
        if not references[oracle]:
            raise ValueError(f"provide the {oracle.value} driver for reduced qualification")
        seed = cell.seed
        if cell.op in FULL_RANK_OPS:
            seed_line, = bounded_read([probe, dense_argument(cell.field, grid), str(n), str(seed)], budget, image)
            seed = effective_seed(seed_line)
        reference_op = Operation.RREF if cell.op is Operation.PLUQ else cell.op
        reference_args = ["--dense-smoke", reference_op.value, str(cell.field.id), str(n), "--seed", str(seed)]
        actual_args = ["--dense-smoke", cell.op.value, dense_argument(cell.field, grid), str(n), "--seed", str(seed)]
        expected = tuple(map(integers, bounded_read([references[oracle], *reference_args], budget, image)))
        actual = tuple(map(integers, bounded_read([cell.command[0], *actual_args], budget)))
        if cell.op is Operation.PLUQ:
            if len(expected) != 2 or len(actual) != 2:
                raise ValueError("PLUQ qualification must return the input and PLE rank")
            if len(expected[0]) != n * n or len(expected[1]) != n * n or expected[0] != actual[0]:
                raise ValueError("seeded matrix differs or reference RREF has wrong dimensions")
            reference = canonical_echelon(expected[1], n, cell.field)
            reference_rank = sum(any(row) for row in reference)
            if len(actual[1]) != 1 or actual[1][0] != reference_rank:
                raise ValueError("PLE rank differs from the reference RREF rank")
            return True
        input_lengths = {Operation.SOLVE: (n * n, n), Operation.FGEMM: (n * n, n * n)}.get(cell.op, (n * n,))
        if tuple(map(len, expected[:-1])) != input_lengths or actual[:-1] != expected[:-1]:
            raise ValueError("seeded matrix or right-hand side differs")
        reference, observed = expected[-1], actual[-1]
        if cell.op is Operation.REF:
            if len(reference) != n * n or len(observed) != n * n:
                raise ValueError("wrong REF dimensions")
            reference = canonical_echelon(reference, n, cell.field)
            observed = canonical_echelon(observed, n, cell.field)
        elif cell.op is Operation.MINPOLY:
            if not 2 <= len(reference) <= n + 1 or reference[-1] != 1:
                raise ValueError("invalid reference minimal polynomial")
        else:
            size = {Operation.SOLVE: n, Operation.CHARPOLY: n + 1}.get(cell.op, n * n)
            if len(reference) != size:
                raise ValueError("wrong reference output dimensions")
        if observed != reference:
            raise ValueError("result differs")
        return True
    except (ValueError, IndexError, OSError, argparse.ArgumentTypeError) as error:
        print(f"qualification failed for {cell.identity} against {oracle.value}: {error}", file=sys.stderr)
        return False


def print_summary(counts):
    print("summary " + " ".join(f"{status.value}={counts[status]}" for status in Status),
          file=sys.stderr, flush=True)


def result_writer(image, build=None):
    print_build(image, build)
    writer = csv.writer(sys.stdout)
    writer.writerow(("host", "lib", "operation", "field", "m", "k", "n", "seed", "seed_b",
                     "config", "image", "executable_sha256", "budget_s", "status",
                     "wall_ns", "min_ns", "max_ns", "fastest_library", "fastest_reference",
                     "gf2_over_fastest_reference_against_pinned_build", "reason", "denominator_build"))
    return writer


@cache
def executable_digest(binary):
    with open(binary, "rb") as stream:
        return file_digest(stream, "sha256").hexdigest()


def write_result(writer, cell, budget, image, status, samples=(), library_winner=False, winner=False,
                 ratio=None, *, excluded: Exclusion | None = None):
    reason = excluded.description if excluded else cell.note.value if cell.note else None
    writer.writerow((socket.gethostname(), cell.library.value, cell.op.value, cell.field.label, *cell.shape, cell.seed,
                     cell.seed_b, cell.config.value, None if cell.library is Library.GF2 else image,
                     executable_digest(cell.command[0]) if cell.command else None,
                     budget, status.value, mean(samples) if samples else None,
                     min(samples) if len(samples) > 1 else None, max(samples) if len(samples) > 1 else None,
                     "yes" if library_winner else "", "yes" if winner else "", ratio,
                     reason, "" if cell.library is Library.GF2 else str(denominator_build(cell))))
    sys.stdout.flush()


def time_cell(cell, budget, image) -> tuple[Status, int | float | None]:
    if budget <= 0:
        return Status.TIMEOUT_PENDING, None
    with tempfile.TemporaryDirectory(prefix="gf2-criterion-") as output_dir:
        status, output = checked_run(
            cell.command, budget, dict(ENV, CRITERION_HOME=output_dir),
            image=None if cell.library is Library.GF2 else image,
            singular=cell.op in FULL_RANK_OPS,
        )
        if status is not Status.OK:
            return status, None
        try:
            if cell.benchmark_id:
                ns = criterion_ns(output_dir, cell.benchmark_id)
            else:
                ns, _ = csv_sample(output, cell)
            if not math.isfinite(ns) or ns <= 0:
                raise ValueError(f"invalid measured time {ns!r}")
            return Status.OK, ns
        except (ValueError, OSError, KeyError, IndexError, TypeError) as error:
            print(f"{cell.identity}: {error}", file=sys.stderr)
            return Status.FAILED, None


def fastest(indices, results):
    if indices and all(results[i][0] is Status.OK for i in indices):
        return min(indices, key=lambda i: mean(results[i][1]))
    return None


def execute_rectangles(plan, budget, image, failed, writer, counts):
    for _, group in groupby(plan, key=lambda cell: cell.fixture_key):
        cells = list(group)
        results = [(Status.OK, []) for _ in cells]
        remaining = [float(budget) for _ in cells]
        reference = defaultdict(list)
        for i, cell in enumerate(cells):
            if cell.benchmark_id:
                status, ns = time_cell(cell, budget, image)
                results[i] = (status, [ns] if status is Status.OK else [])
            else:
                reference[cell.library].append(i)
                if cell.fixture_key + (cell.library, cell.config) in failed:
                    results[i] = (Status.QUALIFICATION_FAILED, [])

        for _ in range(RECT_SAMPLES):
            for i, cell in enumerate(cells):
                if cell.benchmark_id or results[i][0] is not Status.OK:
                    continue
                start = time.monotonic()
                status, ns = time_cell(cell, remaining[i], image)
                remaining[i] -= time.monotonic() - start
                if status is Status.OK:
                    results[i][1].append(ns)
                else:
                    results[i] = (status, [])

        library_winners = {fastest(indices, results) for indices in reference.values()}
        winner = fastest([i for indices in reference.values() for i in indices], results)
        for i, (cell, (status, samples)) in enumerate(zip(cells, results, strict=True)):
            counts[status] += 1
            ratio = mean(samples) / mean(results[winner][1]) if (
                cell.benchmark_id and winner is not None and status is Status.OK
            ) else None
            write_result(writer, cell, budget, image, status, samples, i in library_winners, i == winner, ratio)


def execute_dense(plan, budget, image, writer, counts, failed):
    groups = defaultdict(list)
    for cell in plan:
        groups[(cell.op, cell.fixture_key)].append(cell)
    for cells in groups.values():
        results = []
        for cell in cells:
            if excluded := exclusion(cell):
                results.append((excluded.status, []))
            elif cell in failed:
                results.append((Status.QUALIFICATION_FAILED, []))
            else:
                status, ns = time_cell(cell, budget, image)
                results.append((status, [ns] if status is Status.OK else []))

        winner = fastest([i for i, cell in enumerate(cells) if cell.library is not Library.GF2], results)
        for i, (cell, (status, samples)) in enumerate(zip(cells, results, strict=True)):
            counts[status] += 1
            ratio = samples[0] / results[winner][1][0] if (
                cell.library is Library.GF2 and winner is not None and status is Status.OK
            ) else None
            excluded = exclusion(cell)
            write_result(writer, cell, budget, image, status, samples,
                         cell.library is not Library.GF2 and status is Status.OK,
                         i == winner, ratio, excluded=excluded)


def resolve_image(image, budget):
    if image is None:
        tag = os.environ.get("GF2_BENCH_TAG", "gf2-bench:ref")
        status, output = checked_run(
            ["podman", "image", "inspect", "--format", "{{.Id}}", tag], budget,
        )
        if status is not Status.OK:
            raise ValueError(f"cannot resolve the existing pinned image {tag}")
        return image_id(output.strip())
    if checked_run(["podman", "image", "exists", image], budget)[0] is not Status.OK:
        raise ValueError("the pinned image must exist locally")
    return image


def describe_worker(workers=1):
    cpus = sorted(os.sched_getaffinity(0))
    policies = set()
    for cpu in cpus:
        governor = Path(f"/sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_governor")
        try:
            policies.add(governor.read_text().strip())
        except OSError:
            policies.add("unavailable")
    print(f"host={socket.gethostname()} workers={workers} cpus={','.join(map(str, cpus))} "
          f"governor={','.join(sorted(policies))} gf2_caller=main", file=sys.stderr)


def print_prime_eligibility():
    print("prime,library,operations")
    for p, (_, _, rectangles) in PRIME.items():
        field = field_key(p, FieldFamily.PRIME)
        for library in DENSE:
            operations = [Operation.FGEMM] if library in rectangles else []
            operations.extend(op for op in dense_operations(library, field) if op not in operations)
            print(f"{p},{library.value},{' '.join(op.value for op in operations) or 'unsupported'}")


def argument_parser():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("rust", nargs="?", help="compiled fieldmatrix_gemm benchmark")
    parser.add_argument("--gf2-dense", help="compiled fieldmatrix_dense benchmark")
    for driver in DENSE:
        parser.add_argument(f"--{driver.value}", help="compiled native driver path")
    parser.add_argument("--staged", type=Path, help="directory of standard-named prebuilt executables")
    parser.add_argument("--rect-plan", type=Path, help="complete pinned rectangle listing for a legacy stage")
    parser.add_argument("--seed-probe", help="compiled independent dense_seed executable")
    modes = parser.add_mutually_exclusive_group(required=True)
    for mode, help_text in (
        (Mode.PRIME_ELIGIBILITY, "list prime-field operations supported by every reference"),
        (Mode.LIST, "validate and print paired product commands without timing"),
        (Mode.CHECK, "check every selected reduced exact paired product fixture"),
        (Mode.CHECK_FIXTURES, "check the Rust paired product grid and reduced fixtures without containers"),
        (Mode.WINDOW, "qualify and time selected paired product configurations"),
        (Mode.DENSE_LIST, "validate and print selected 4096 commands"),
        (Mode.DENSE_WINDOW, "time the selected 4096 cells"),
        (Mode.ALL_WINDOW, "time both selected grids under one lock"),
    ):
        modes.add_argument(mode.value, action="store_const", const=mode, dest="mode", help=help_text)
    parser.add_argument("--cell", action=SelectCells, default=[],
                        help="select LIB:OP:FIELD, with comma-separated alternatives or *")
    parser.add_argument("--budget", type=int, default=30, help="outer deadline in seconds per cell")
    parser.add_argument("--include-expired", action="store_true",
                        help="include commands for reference expiry exclusions in --dense-list")
    parser.add_argument("--seed", type=effective_seed, help="initial dense seed (default 0xC0FFEE)")
    parser.add_argument("--image", type=image_id, help="full local ID of the pinned image")
    return parser


MODE_ALIASES = {"--dense": Mode.DENSE_WINDOW, "--all": Mode.ALL_WINDOW}


def window_arguments(argv):
    """Resolve the wrapper's mode aliases; arguments without a mode time rectangles."""
    if argv and argv[0] in MODE_ALIASES:
        return [MODE_ALIASES[argv[0]].value, *argv[1:]]
    if not any(arg in {mode.value for mode in Mode} for arg in argv):
        return [Mode.WINDOW.value, *argv]
    return list(argv)


def main():
    parser = argument_parser()
    args = parser.parse_args(window_arguments(sys.argv[1:]))
    if args.include_expired and args.mode is not Mode.DENSE_LIST:
        parser.error("--include-expired requires --dense-list")
    if args.rect_plan and not args.staged:
        parser.error("--rect-plan requires --staged")
    if args.mode is Mode.PRIME_ELIGIBILITY:
        print_prime_eligibility()
        return
    selectors = set().union(*args.cell)
    if args.budget < 1:
        parser.error("--budget must be positive")

    grid = DEFAULT_GRID
    refs = {library: getattr(args, library.value) for library in DENSE}
    if args.staged:
        if args.rect_plan:
            grid = read_pinned_grid(args.rect_plan)
        else:
            prime_config = args.staged / "comparison-primes.inc"
            if not prime_config.is_file():
                parser.error("stage has no comparison-primes.inc; provide its pinned --rect-plan")
            grid = ComparisonGrid(prime_fields(check["load_primes"](prime_config)))
        for library in DENSE:
            candidate = args.staged / f"{library.value}_bench"
            if not refs[library] and candidate.is_file():
                refs[library] = str(candidate)
        args.rust = args.rust or str(args.staged / "fieldmatrix_gemm")
        candidate = args.staged / "fieldmatrix_dense"
        if not args.gf2_dense and candidate.is_file():
            args.gf2_dense = str(candidate)
        args.seed_probe = args.seed_probe or str(args.staged / "dense_seed")
    dense = args.mode in (Mode.DENSE_LIST, Mode.DENSE_WINDOW, Mode.ALL_WINDOW)
    rectangles = args.mode in (Mode.LIST, Mode.CHECK, Mode.WINDOW, Mode.ALL_WINDOW)
    if not dense and (args.seed is not None or args.seed_probe and not args.staged):
        parser.error("--seed and --seed-probe apply to dense cells")

    if args.mode is Mode.CHECK_FIXTURES:
        if not args.rust or selectors:
            parser.error("--check-fixtures requires the Rust benchmark and checks the full grid without --cell")
        grids = rectangle_grids(args.rust, args.budget, grid)
        qualify(args.rust, [], grids, args.budget, None)
        print(f"Checked {sum(map(len, grids.values()))} Rust paired product fixtures")
        return 0

    def selected(lib, op, field):
        return not selectors or selection_matches(selectors, lib, op, field)

    candidates = set()
    if dense:
        if not args.gf2_dense and not any(refs.values()):
            parser.error("provide --gf2-dense or a native dense driver")
        if args.mode is Mode.ALL_WINDOW and not selectors and not all(refs[lib] for lib in DENSE):
            parser.error("provide all six reference drivers for the combined window")
        candidates.update((lib, op, dense_field(lib, field_id, grid))
                          for lib, fields in grid.dense.items() if refs[lib]
                          for field_id, operations in fields.items() for op in operations)
        candidates.update((Library.GF2, op, field)
                          for field, operations in grid.gf2_dense.items() for op in operations)

    for signum in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(signum, shutdown)

    if rectangles:
        if not args.rust:
            parser.error("provide the Rust benchmark executable")
        for family, fields in grid.rectangles.items():
            for field_id, (_, _, libraries) in fields.items():
                key = field_key(field_id, family, grid)
                candidates.add((Library.GF2, Operation.FGEMM, key))
                for lib in libraries:
                    if selected(lib, Operation.FGEMM, key) and not refs[lib]:
                        parser.error(f"provide a {lib.value} rectangle driver")
                    if refs[lib]:
                        candidates.add((lib, Operation.FGEMM, key))
    for item in sorted(selectors, key=lambda selection: (
        selection.library.value, selection.op.value, selection.field.value,
    )):
        if not any(selection_matches((item,), *entry) for entry in candidates):
            parser.error(f"no requested cell matches {item.value}")

    image = resolve_image(args.image, args.budget)
    build = resolve_build(image, args.budget)
    dense_plan = []
    if dense:
        if args.gf2_dense and not os.access(args.gf2_dense, os.X_OK):
            parser.error(f"gf2 dense driver is not executable: {args.gf2_dense}")
        seed = DENSE_DEFAULT_SEED if args.seed is None else args.seed
        dense_plan = plan_dense(refs, seed, args.budget, image, selected, gf2=args.gf2_dense, grid=grid)
        def participates(cell):
            excluded = exclusion(cell)
            return not excluded or args.include_expired and reference_expiry(excluded)

        active = [cell for cell in dense_plan if participates(cell)]
        if args.mode is not Mode.DENSE_LIST and any(
                cell.library is Library.GF2 and cell.command for cell in active):
            try:
                print(accepted_builds.statement(args.gf2_dense), file=sys.stderr)
            except timed_build.RefusedBuild as refusal:
                parser.error(str(refusal))
        if any(cell.op in FULL_RANK_OPS for cell in active):
            driver = next((ref for ref in refs.values() if ref), active[0].command[0])
            args.seed_probe = args.seed_probe or str(Path(driver).resolve().with_name("dense_seed"))
            effective = iter(advance_dense_seeds(active, args.seed_probe, max(600, args.budget), image, grid))
            dense_plan = [next(effective) if participates(cell) else cell for cell in dense_plan]

    rect_plan = []
    if rectangles:
        rect_plan, grids = plan_rectangles(args.rust, refs, args.budget, image, selected, grid)
        verify_criterion(args.rust, rect_plan, args.budget)

    if args.mode in (Mode.LIST, Mode.DENSE_LIST):
        print_plan(rect_plan, dense_plan, args.budget, image, build, include_expired=args.include_expired)
        return 0

    if rectangles:
        failed = qualify(args.rust, rect_plan, grids, args.budget, image)
        if args.mode is Mode.CHECK:
            print_summary(Counter({Status.OK: len(rect_plan) - len(failed), Status.QUALIFICATION_FAILED: len(failed)}))
            return int(bool(failed))

    describe_worker()
    print(f"Paired native products use {RECT_SAMPLES} interleaved samples with one warmup per sample. "
          "Criterion supplies its sample mean. Dense rows time one call.", file=sys.stderr)
    writer = result_writer(image, build)
    counts = Counter()
    try:
        if rectangles:
            execute_rectangles(rect_plan, args.budget, image, failed, writer, counts)
        dense_failed = {
            cell for cell in dense_plan if cell.library is Library.GF2 and not exclusion(cell)
            and not qualify_dense(cell, refs, args.seed_probe, args.budget, image, grid)
        }
        execute_dense(dense_plan, args.budget, image, writer, counts, dense_failed)
    finally:
        print_summary(counts)
    return int(any(counts[status] for status in Status
                   if status not in (Status.OK, Status.UNSUPPORTED, Status.EXCLUDED)))


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, RuntimeError, ValueError, argparse.ArgumentTypeError, subprocess.SubprocessError) as error:
        print(error, file=sys.stderr)
        sys.exit(1)
    except KeyboardInterrupt:
        sys.exit(130)
