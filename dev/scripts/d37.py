"""Common D-37 witness and run records.

Self-test: python3 dev/scripts/d37_test.py, from the repository root.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
import tempfile
from typing import NamedTuple

import repository_files

ROOT = repository_files.repository_root(Path(__file__).resolve())
sys.path.insert(0, str(ROOT / "experiments/common"))
import timed_build  # noqa: E402

SIDES = ("base", "tip")
# Equal-length directory names: the witness's per-call count depends on the
# byte lengths of its argument strings (allocator state), so both arms run
# under argument vectors of equal length.
SIDE_DIRS = dict(base="arm-b", tip="arm-t")
# The second layout reruns both arms with every path this many bytes longer, which
# moves each argument string into the next 16-byte allocation size.
LAYOUT_PAD = 16
COUNT_RULE = "D-61"
ALIGNMENTS = (6, 7)
ARM = "gfpn-gf2-arm"
FIXTURE = "gfpn-fixture"
DEFAULT_DRIVER = "gfpn-compare"
# Where a witness makes its timed calls: its main thread or a Rayon pool worker.
CALLING_THREADS = ("main", "pool-worker")


def thread_record(unit):
    """The calling thread of a unit's measured calls, with the reason where its driver has no other."""
    reason = getattr(unit, "thread_reason", None)
    return dict(calling_thread=unit.calling_thread,
                **(dict(calling_thread_reason=reason) if reason else {}))


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def external(path):
    """Allow a path outside every Git work tree or ignored inside one."""
    path = Path(path).resolve()
    anchor = next(p for p in (path, *path.parents) if p.is_dir())
    top = subprocess.run(["git", "-C", anchor, "rev-parse", "--show-toplevel"],
                         capture_output=True, text=True)
    if top.returncode:
        return path
    tree = Path(top.stdout.strip())
    if path == tree:
        raise ValueError(f"{path} is a checkout")
    if subprocess.run(["git", "-C", tree, "check-ignore", "-q", "--",
                       str(path.relative_to(tree)) + "/"]).returncode:
        raise ValueError(f"{path} must be outside the tracked tree")
    return path


def worker_lane(one_core, args):
    if one_core:
        return str(args.cpu), 1
    cores = set()
    for item in args.core_set.split(","):
        first, _, last = item.partition("-")
        cores.update(range(int(first), int(last or first) + 1))
    if len(cores) < 2:
        raise ValueError("core-set needs at least two CPUs")
    return args.core_set, len(cores)


def called_from(unit, sample):
    """Whether the calling thread that a witness reports, if it does, is the unit's.

    A gfpn-compare source without the field follows `--workers`: a count makes
    its calls inside a pool of that size and its absence makes them from main.
    A dense witness without it knows no `--from-pool`.
    """
    return sample.get("calling_thread", unit.calling_thread) == unit.calling_thread


class GfpnCompare(NamedTuple):
    cell: str
    budget: str
    calling_thread: str = "pool-worker"

    carriers = ("tower", "runtime")
    cargo = ("-p", "gfpn-compare", "--bins")
    binaries = (ARM, FIXTURE, "gfpn-compare")
    release_dir = Path(".")
    windows = [[200, 1000], [1, 4000], [1, 15000], [1, 60000]]
    dump_before = "*6runner4call*"
    sample_ms = 500
    count_config = dict(windows_ms=windows)
    timed_config = dict(sample_ms=sample_ms)

    @classmethod
    def parse(cls, line):
        cell, budget = line.split()
        unit = cls(cell, budget)
        if unit.twin.budget not in ("one-core", *(f"one-core-{c}" for c in cls.carriers)):
            raise ValueError(f"invalid budget: {budget}")
        return unit

    @property
    def key(self):
        return f"{self.cell} {self.budget}"

    @property
    def twin(self):
        return self._replace(budget=self.budget.replace("core-set", "one-core"))

    @property
    def fixture_cell(self):
        return self.cell.replace("/rref-transform/", "/rref/")

    def lane(self, args):
        return worker_lane(self == self.twin, args)

    def fixture(self, args):
        fx = Path(tempfile.mkdtemp(dir=args.out, prefix="fixture-"))
        exe = arm_path(args.arms, "base", 6) / FIXTURE
        subprocess.run(["taskset", "-c", str(args.cpu), exe, "--cell", self.cell,
                        "--out", fx], check=True, stdout=subprocess.DEVNULL)
        return fx

    def command(self, arm, fx, out, workers, ms):
        # Without a worker count the calls use the global pool, whose size
        # RAYON_NUM_THREADS sets.
        pool = ["--workers", str(workers)] if self.calling_thread == "pool-worker" else []
        cmd = [arm / ARM, "--cell", self.cell, "--fixture", fx, "--out", out,
               *pool, "--min-sample-ms", str(ms)]
        carrier = self.budget.rpartition("-")[2]
        if carrier in self.carriers:
            cmd.extend(["--carrier", carrier])
        return cmd

    def sample(self, text, workers, size):
        line, = [line for line in text.splitlines() if line.startswith("{")]
        sample = json.loads(line)
        if (sample["cell"] != self.fixture_cell or sample["workers"] != workers
                or sample["calls"] < 1 or not called_from(self, sample)):
            raise ValueError(f"unexpected witness output for {self.key}: {sample}")
        return sample

    def timed(self, run, out):
        return run(self.sample_ms, [])["ns_per_call"]

    def profile_size(self, pairs):
        return 100_000_000


class EliminationPerfstat(NamedTuple):
    mode: str
    order: int
    calls: int
    schedule: tuple[int, ...]
    calling_thread: str = "main"

    thread_reason = "built without `parallel`, so it has no pool"
    cargo = ("-p", "gf2-core", "--example", "elimination_perfstat")
    binaries = ("elimination_perfstat",)
    release_dir = Path("examples")
    count_config = dict(short_calls=1)
    timed_config = dict(count_config, event="task-clock")
    # The closure runs once for warm-up and once per measured call.
    dump_before = "*20elimination_perfstat4mains_*"

    @classmethod
    def parse(cls, line):
        mode, order, calls, *schedule = line.split()
        if schedule and len(schedule) != 2:
            raise ValueError(f"invalid table schedule: {line}")
        unit = cls(mode, int(order), int(calls), tuple(map(int, schedule)))
        if unit.order < 0 or unit.calls < 2 or any(x < 0 for x in unit.schedule):
            raise ValueError(f"need nonnegative dimensions and at least two calls: {line}")
        return unit

    @staticmethod
    def check_modes(arms, units):
        probes = dict.fromkeys(unit._replace(order=1, calls=1) for unit in units)
        missing = {}
        for side in SIDES:
            for alignment in ALIGNMENTS:
                arm = arm_path(arms, side, alignment)
                for probe in probes:
                    cmd = probe.command(arm, None, None, 1, probe.calls)
                    try:
                        subprocess.check_output(cmd, text=True, stderr=subprocess.STDOUT)
                    except subprocess.CalledProcessError:
                        mode = " ".join((probe.mode, *map(str, probe.schedule)))
                        missing.setdefault((side, alignment), []).append(mode)
        if missing:
            details = "\n".join(f"{side} alignment {alignment}: {', '.join(modes)}"
                                for (side, alignment), modes in missing.items())
            raise ValueError("elimination_perfstat rejected requested modes. "
                             "Check witness support or supply a harness --patch to d37_build.py.\n"
                             + details)

    @property
    def key(self):
        return " ".join(map(str, (self.mode, self.order, self.calls, *self.schedule)))

    @property
    def twin(self):
        return self

    @property
    def windows(self):
        return ((self.count_config["short_calls"], self.calls),)

    def lane(self, args):
        return str(args.cpu), 1

    def fixture(self, args):
        return None  # The example generates its own seeded square matrix.

    def command(self, arm, fx, out, workers, calls):
        return [arm / self.binaries[0], self.mode, str(self.order), str(calls),
                *map(str, self.schedule)]

    def sample(self, text, workers, size):
        line, = [s for s in text.splitlines() if s.startswith(self.mode + ",")]
        _, n, seed, calls, mean, fastest, *extra = line.split(",")
        if (int(n) != self.order or int(calls) != size or not mean.endswith(" ms/call mean")
                or not fastest.endswith(" ms/call min") or len(extra) > 1
                or (extra and not re.fullmatch("checksum=[0-9a-f]{16}", extra[0]))):
            raise ValueError(f"unexpected witness output for {self.key}: {line}")
        inputs = dict(seed=int(seed))
        if extra:
            inputs["checksum"] = extra[0].split("=")[1]
        return dict(calls=size, inputs=inputs)

    def timed(self, run, out):
        # The example rounds wall time to 0.0001 ms. Subtract the short
        # task-clock reading to cancel startup, warm-up and checksum.
        stats = out / "clock.csv"
        event = self.timed_config["event"]

        def clock(calls):
            run(calls, ["perf", "stat", "--no-big-num", "-x,", "-e", event,
                        "-o", stats, "--"])
            return task_clock_ns(stats.read_text(), event)

        low, high = self.windows[0]
        short = clock(low)
        return (clock(high) - short) / (high - low)

    def profile_size(self, pairs):
        return pairs + 2


class Dense(NamedTuple):
    """Frozen benchmark selection. Seed pins and timing lengths leave its key unchanged."""

    harness: str
    arguments: str
    carrier: str
    seed_a: int
    seed_b: int | None
    budget: str
    fixture_name: str
    pin: int | None = None
    timed_calls: int | None = None
    calling_thread: str = "main"

    header = "harness\targuments\tcarrier\tseed_a\tseed_b\tbudget\tfixture"
    binaries = ("fieldmatrix_dense", "fieldmatrix_gemm", "linear_codes")
    cargo = ("-p", "gf2-core", "-p", "gf2-coding", "--features", "parallel",
             "--bench", binaries[0], "--bench", binaries[1], "--bench", binaries[2])
    windows = ((1, 3),)
    sample_ms = 500
    count_config = dict(setup_calls=0, short_calls=windows[0][0], long_calls=windows[0][1],
                        count_scope="process slopes include in-place operand clone and result drop",
                        sample_ms=sample_ms)
    # Each sample records the scope of its timer, which the witness states.
    timed_config = dict(sample_ms=sample_ms)

    @classmethod
    def parse(cls, line):
        harness, arguments, carrier, a, b, budget, fixture = line.split("\t")
        unit = cls(harness, arguments, carrier, int(a), None if b == "-" else int(b),
                   budget, fixture)
        if (unit.key != line or budget not in ("one-core", "core-set") or not carrier
                or any(not 0 <= seed < 2**64 for seed in (unit.seed_a, unit.seed_b or 0))):
            raise ValueError(f"invalid dense selection: {line}")
        if harness in (cls.binaries[0], cls.binaries[2]):
            # The witness refuses an operation it does not offer over the field,
            # and `sample` compares the carrier and the seeds.
            match = re.fullmatch(r"--dense-cell [a-z-]+ (?:[a-z0-9-]*0x[0-9a-f]+[a-z-]*|(?:(?:quotient|runtime)-)?[1-9][0-9]*) "
                                 r"([1-9][0-9]*(?:x[1-9][0-9]*x[1-9][0-9]*)?) --seed ([0-9]+)", arguments)
            if not match or match[2] != a or max(map(int, match[1].split("x"))) > 4096:
                raise ValueError(f"invalid dense cell: {line}")
        elif harness == cls.binaries[1]:
            if unit.seed_b is None or not re.fullmatch(
                    r"--test \^gemm(_rect)?/(\w+)/\2/[1-9][0-9]*(x[1-9][0-9]*x[1-9][0-9]*)?\$",
                    arguments):
                raise ValueError(f"need one anchored GEMM id: {line}")
        else:
            raise ValueError(f"unknown dense harness: {harness}")
        return unit

    @property
    def key(self):
        return "\t".join("-" if x is None else str(x) for x in self[:7])

    @property
    def twin(self):
        return self._replace(budget="one-core")

    @property
    def selection(self):
        return self.harness, self.arguments.partition(" --seed ")[0]

    @property
    def inputs(self):
        _, selector, *args = self.arguments.split()
        size = args[1] if args else selector.rsplit("/", 1)[1].removesuffix("$")
        dims = list(map(int, size.split("x")))
        return dict(selector=selector, carrier=self.carrier, shape=dims * 3 if len(dims) == 1 else dims,
                    seed_a=self.seed_a if self.pin is None else self.pin, seed_b=self.seed_b)

    def lane(self, args):
        return worker_lane(self == self.twin, args)

    def fixture(self, args):
        return None

    def command(self, arm, fx, out, workers, size):
        arguments = self.arguments.split()
        if self.pin is not None:
            arguments[-1] = str(self.pin)
        pool = ["--from-pool"] if self.calling_thread == "pool-worker" else []
        return [arm / self.harness, "--d37", str(size), *pool, *arguments]

    def sample(self, text, workers, size):
        line, = [line for line in text.splitlines() if line.startswith("{")]
        sample = json.loads(line)
        calls = 0 if size == "describe" else size
        if (sample["inputs"] != self.inputs or not sample["timed_scope"] or sample["workers"] != workers
                or sample["calls"] != calls or not called_from(self, sample)
                or not isinstance(sample["elapsed_ns"], int)
                or (sample["elapsed_ns"] <= 0 if calls else sample["elapsed_ns"] != 0)
                or not isinstance(sample["after_first_ns"], int)
                or (not 0 < sample["after_first_ns"] <= sample["elapsed_ns"] if calls > 1
                    else sample["after_first_ns"] != 0)):
            raise ValueError(f"unexpected witness output for {self.key}: {sample}")
        return sample

    def timed(self, run, out):
        return run(self.timed_calls, [])["elapsed_ns"] / self.timed_calls

    def profile_size(self, pairs):
        # The final entry closes the last measured call's dump.
        return pairs + 3


DRIVERS = {DEFAULT_DRIVER: GfpnCompare, "elimination_perfstat": EliminationPerfstat,
           "dense": Dense}


def task_clock_ns(text, event):
    rows = [fields for fields in (line.split(",") for line in text.splitlines())
            if len(fields) > 2 and fields[2] in (event, f"{event}:u")]
    row, = rows
    value, unit, _, running, percent = row[:5]
    if unit not in ("msec", "ms") or int(running) <= 0 or float(percent) != 100:
        raise ValueError(f"incomplete task-clock: {row}")
    return float(value) * 1_000_000


def add_driver(cli):
    cli.add_argument("--driver", choices=DRIVERS, default=DEFAULT_DRIVER,
                     help="unit lines: gfpn-compare CELL BUDGET (default), or "
                          "elimination_perfstat MODE ORDER CALLS [TABLE_BITS TABLE_BYTES], "
                          "or dense TSV with columns " + Dense.header.replace("\t", ", ") + ". "
                          "Omit the driver name from each line. Dense solve cells: seed 1 is "
                          "checked nonsingular over byte-0x11d at orders 64 and 256.")


def units(path, driver=DEFAULT_DRIVER, *, allow_empty=False):
    result = []
    selections = {}
    for index, line in enumerate(Path(path).read_text().splitlines()):
        if driver == "dense" and index == 0 and line == Dense.header:
            continue
        if line.strip():
            unit = DRIVERS[driver].parse(line)
            if isinstance(unit, Dense):
                previous = selections.setdefault(unit.selection, {})
                if unit.budget in previous or any(other.twin != unit.twin for other in previous.values()):
                    raise ValueError(f"duplicate or inconsistent dense selection: {line}")
                previous[unit.budget] = unit
            if unit in result:
                raise ValueError(f"duplicate unit: {line}")
            result.append(unit)
    if not result and not allow_empty:
        raise ValueError("empty unit list")
    return result


def default_thread(driver):
    return DRIVERS[driver]._field_defaults["calling_thread"]


def choose_thread(args):
    """Give every unit the run's calling thread, by default the driver's."""
    args.calling_thread = args.calling_thread or default_thread(args.driver)
    if DRIVERS[args.driver] is EliminationPerfstat and args.calling_thread != "main":
        raise ValueError("elimination_perfstat links no thread pool")
    args.units = [unit._replace(calling_thread=args.calling_thread) for unit in args.units]


def parser(doc):
    cli = argparse.ArgumentParser(description=doc, formatter_class=argparse.RawDescriptionHelpFormatter)
    cli.add_argument("arms", type=Path, help="directory produced by d37_build.py")
    add_driver(cli)
    cli.add_argument("units", type=Path, help="one unit per line, tab or space separated")
    cli.add_argument("out", type=external)
    cli.add_argument("--calling-thread", choices=CALLING_THREADS,
                     help="thread that makes the measured calls; by default main for dense and "
                          "elimination_perfstat, which offers no other, and pool-worker for "
                          "gfpn-compare")
    cli.add_argument("--core-set", default=os.environ.get("GF2_CCX1_CPUS", "6-11"),
                     help="comma-separated CPUs or ranges, one worker per CPU")
    return cli


def arm_name(side, alignment):
    return f"{SIDE_DIRS[side]}/a{alignment}"


def arm_path(arms, side, alignment):
    return arms / arm_name(side, alignment)


class Views:
    """Fixed-length views of the run's directories under /tmp.

    Each keyword names a three-letter symlink to a directory, present in
    `roots[0]` and in `roots[LAYOUT_PAD]`, whose name is LAYOUT_PAD bytes
    longer. Every witness argument path goes through a view, so its length is
    the same for both arms and independent of the caller's directories.
    """

    def __init__(self, **targets):
        if any(len(name) != 3 for name in targets):
            raise ValueError("view names have three letters")
        self.targets = targets
        # /tmp rather than $TMPDIR keeps the length independent of the caller.
        root = Path(tempfile.mkdtemp(prefix="d37-", dir="/tmp"))
        self.roots = {0: root, LAYOUT_PAD: Path(f"{root}{'-' * LAYOUT_PAD}")}
        self.roots[LAYOUT_PAD].mkdir()
        for base in self.roots.values():
            for name, target in targets.items():
                (base / name).symlink_to(target)

    def __call__(self, path, pad=0):
        path = Path(path)
        for name, target in self.targets.items():
            if path.is_relative_to(target):
                return self.roots[pad] / name / path.relative_to(target)
        raise ValueError(f"{path} lies outside the viewed directories")

    def close(self):
        for base in self.roots.values():
            for link in base.iterdir():
                link.unlink()
            base.rmdir()


def exec_record(cmd, env):
    """What the kernel copies for the witness, and where it starts.

    Argument and environment bytes include each string's terminator; the
    environment is identified by digest.
    """
    entries = sorted(f"{k}={v}" for k, v in env.items())
    return dict(argv_bytes=sum(len(os.fsencode(str(a))) + 1 for a in cmd),
                path_bytes=[len(os.fsencode(a)) for a in cmd if isinstance(a, Path)],
                env_bytes=sum(len(os.fsencode(e)) + 1 for e in entries),
                env_sha256=hashlib.sha256("\0".join(entries).encode()).hexdigest(),
                cwd=os.getcwd())


def fingerprints(arms, driver=DEFAULT_DRIVER):
    return {str(binary.relative_to(arms)): digest(binary)
            for side in SIDES for alignment in ALIGNMENTS for name in DRIVERS[driver].binaries
            for binary in [arm_path(arms, side, alignment) / name]}


def fixture_record(unit, fx):
    manifest = json.loads((fx / "fixture.json").read_text())
    if manifest["cell"] != unit.fixture_cell:
        raise ValueError(f"wrong fixture for {unit.key}")
    return dict(seed=manifest["master_seed"],
                files={p.name: digest(p) for p in fx.iterdir() if p.is_file()})


def host():
    model = next((line.split(":", 1)[1].strip() for line in Path("/proc/cpuinfo").read_text().splitlines()
                  if line.startswith("model name")), platform.machine())
    return dict(host=platform.node(), kernel=platform.release(), machine=platform.machine(),
                model=model, python=platform.python_version(), cpus=sorted(os.sched_getaffinity(0)))


def append(path, **record):
    with path.open("a") as out:
        print(json.dumps(record, allow_nan=False, default=float), file=out)


def check_features(arms):
    """Refuse arms whose build record does not show the checked crates without `test-support`."""
    build = json.loads((arms / "build.json").read_text())
    for side in SIDES:
        for alignment in ALIGNMENTS:
            name = arm_name(side, alignment)
            try:
                timed_build.check({field: build.get(field, {}).get(name)
                                   for field in timed_build.FEATURE_FIELDS.values()})
            except timed_build.RefusedBuild as refusal:
                raise timed_build.RefusedBuild(
                    f"{arms}: {name}: {refusal}; build the arms with d37_build.py") from None


def start(args, *, log_name="run.jsonl", resume=None, **configuration):
    """Open a run log. A new one needs checked arms; an existing one stays readable."""
    args.arms = args.arms.resolve()
    build = json.loads((args.arms / "build.json").read_text())
    if build["driver"] != args.driver:
        raise ValueError("driver differs from build")
    if "comparison_status" not in build:
        raise ValueError(f"{args.arms}: build.json records no assembly comparison: "
                         "the build did not complete")
    arms = fingerprints(args.arms, args.driver)
    if arms != build["sha256"]:
        raise ValueError("witness digests differ from build")
    header = dict(driver=args.driver, sha256=arms, host=host(), units=[u.key for u in args.units],
                  cpu=args.cpu, core_set=args.core_set, arms=str(args.arms), side_dirs=SIDE_DIRS,
                  calling_thread=args.calling_thread, **configuration)
    header.update({field: build[field] for field in timed_build.FEATURE_FIELDS.values()
                   if field in build})
    log = args.out / log_name
    if log.exists():
        first, *rows = map(json.loads, log.read_text().splitlines())
        # A log without the field comes from the driver's default thread.
        first.setdefault("calling_thread", default_thread(args.driver))
        matches = first == header if resume is None else resume(first, header, rows)
        if not matches:
            raise ValueError(f"{log}: configuration, host or binaries changed")
        return log, rows
    check_features(args.arms)
    if DRIVERS[args.driver] is EliminationPerfstat:
        EliminationPerfstat.check_modes(args.arms, args.units)
    args.out.mkdir(parents=True, exist_ok=True)
    append(log, **header)
    return log, []
