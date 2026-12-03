#!/usr/bin/env python3
"""Triples of candidate reference builds (@/issue/3d593744).

Each triple times one cell on the pinned build, the candidate and the pinned build again,
with five driver calls per build in one container, and compares the medians.

  build-triples.py selectors SPEC ROW              print the row's --cell selectors
  build-triples.py jobs SPEC ROW LISTING...        print the row's job list from harness listings
  build-triples.py run STAGE IMAGES CPU JOBS OUT STOP  run the jobs; STOP is a Unix time

SPEC is a TSV of row, candidate, library and field ID (decimal, as the harness lists it).
A row selects every dense cell of each library and field, and both rectangle shapes on the
library's auto route. A candidate label names the image whose ID the IMAGES file (label and
image ID per line) pins, and the staged driver directory STAGE/LABEL; the pinned build is the
label 'default'.
`run` writes one JSON line per triple attempt to OUT. Before each attempt it waits at most
CELL_WAIT for load1 below LOAD_MAX and no build process, then starts; an attempt started on a
loaded host is recorded with its load and void, also when a call exceeds the cell budget; a
call over the budget excludes the cell only when the host is quiet at its start and end. It
exits 3, listing the cells that remain, at STOP or when every attempt of a cell started on a
loaded host. Otherwise it exits 1 when a cell ended without a valid or excluded attempt (a
driver error, or every attempt void), listing those cells, and 0 when none did.
"""
import json
import os
import statistics
import subprocess
import sys
import time
import uuid
from pathlib import Path

PINNED = "default"
ROUNDS = 5
ATTEMPTS = 3
PINNED_GAP = 0.03
LOAD_MAX = 4.0
# Longest wait for a quiet host before an attempt; an attempt started past it is void.
CELL_WAIT = 600
# The reference harness's default cell budget; a cell beyond it is timed only at a larger
# budget in the window line of the result, and is excluded from the triples.
CALL_BUDGET = 30
EXCEEDED = 124
BUILD_PROCS = {"cc1", "cc1plus", "rustc", "ld", "ld.bfd", "ld.gold", "lto1", "make", "cargo", "buildah"}


def spec_rows(path, row):
    rows = [line.split("\t") for line in Path(path).read_text().splitlines()
            if line.strip() and not line.startswith("#")]
    selected = [tuple(fields[1:]) for fields in rows if fields[0] == row]
    if not selected:
        sys.exit(f"build-triples: no row {row} in {path}")
    return selected


def selector(library, field):
    binary = library == "m4rie" or int(field) >= 2**32  # GF(2^m) selectors are hexadecimal
    return f"{library}:*:{hex(int(field)) if binary else field}"


def selectors(path, row):
    for library, field in sorted({(library, field) for _, library, field in spec_rows(path, row)}):
        print("--cell", selector(library, field))


def jobs(path, row, listings):
    cells = {}
    for listing in listings:
        for line in Path(listing).read_text().splitlines():
            if line.startswith("#") or not line.strip():
                continue
            exe, *args = line.split()
            driver = exe.rsplit("/", 1)[1]
            library = driver.removesuffix("_bench")
            if args[0] in ("--rect", "--rect-binary"):
                if args[args.index("--rect-config") + 1] != "auto":
                    continue
                field, cell = args[1], f"{library}/fgemm {args[1]} {args[2]}x{args[3]}x{args[4]}"
            elif args[0] == "--dense-cell":
                field, cell = args[2], f"{library}/{args[1]} {args[2]} {args[3]}"
            else:
                continue
            cells.setdefault((library, field), []).append((cell, driver, " ".join(args)))
    spec = spec_rows(path, row)
    missing = sorted({f"{library}:{field}" for _, library, field in spec if not cells.get((library, field))})
    if missing:
        sys.exit(f"build-triples: no listed cells for {', '.join(missing)}")
    for candidate, library, field in spec:
        for cell, driver, args in cells[(library, field)]:
            print(candidate, library, cell, driver, args, sep="\t")


def utc():
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def quiet():
    names = subprocess.run(["ps", "-eo", "comm="], capture_output=True, text=True).stdout.split()
    return os.getloadavg()[0], sorted(BUILD_PROCS.intersection(names))


class Exceeded(Exception):
    pass


def calls(stage, images, label, cpu, driver, args):
    """Five driver calls in one container on CPU; returns the five reported times in ns."""
    loop = (f"for i in 1 2 3 4 5; do /usr/bin/timeout -k 1 {CALL_BUDGET} /usr/bin/taskset -c {cpu} "
            f"/qualified/{driver} \"$@\" || exit $?; done")
    command = [
        "podman", "run", "--rm", "--pull=never", "--network=none", "--read-only",
        "--name", f"gf2-triples-{uuid.uuid4().hex[:12]}", "--timeout", str(ROUNDS * CALL_BUDGET + 30),
        "--mount", f"type=bind,src={stage / label},target=/qualified,ro",
        "--env", "OPENBLAS_NUM_THREADS=1", "--env", "OMP_NUM_THREADS=1", "--env", "RAYON_NUM_THREADS=1",
        "--entrypoint", "/bin/sh", images[label], "-c", loop, "sh", *args,
    ]
    result = subprocess.run(command, capture_output=True, text=True, timeout=ROUNDS * CALL_BUDGET + 90)
    if result.returncode == EXCEEDED:
        raise Exceeded(f"{label} {driver}: a call exceeded the {CALL_BUDGET} s cell budget")
    if result.returncode != 0:
        raise RuntimeError(f"{label} {driver} rc={result.returncode}: {result.stderr.strip()[-300:]}")
    rows = [line.split(",") for line in result.stdout.splitlines() if line.count(",") == 9]
    if len(rows) != ROUNDS:
        raise RuntimeError(f"{label} {driver}: {len(rows)} rows, expected {ROUNDS}")
    return [int(row[8]) for row in rows]


def run(stage, images_path, cpu, jobs_path, out, stop):
    stage, cpu, stop = Path(stage), int(cpu), int(stop)
    images = dict(line.split() for line in Path(images_path).read_text().splitlines() if line.strip())
    rows = [line.split("\t") for line in Path(jobs_path).read_text().splitlines() if line.strip()]
    with open(out, "a") as log:
        def write(record):
            log.write(json.dumps(record) + "\n")
            log.flush()

        def remaining(index, reason):
            print(f"{utc()} STOP {reason}; {len(rows) - index} cells remain:", flush=True)
            for candidate, _, cell, _, _ in rows[index:]:
                print(f"{utc()} remaining {candidate} {cell}", flush=True)
            return 3

        unresolved = []
        for index, (candidate, library, cell, driver, args) in enumerate(rows):
            loaded_attempts = 0
            resolved = False
            for attempt in range(1, ATTEMPTS + 1):
                if time.time() > stop:
                    return remaining(index, "at the row deadline")
                load0, builds0 = quiet()
                waited_until = time.time() + CELL_WAIT
                while (load0 >= LOAD_MAX or builds0) and time.time() < min(waited_until, stop):
                    print(f"{utc()} wait load1={load0:.2f} builds={builds0}", flush=True)
                    time.sleep(30)
                    load0, builds0 = quiet()
                if time.time() > stop:
                    return remaining(index, "at the row deadline")
                record = {"candidate": candidate, "library": library, "cell": cell, "attempt": attempt,
                          "cpu": cpu, "start": utc(), "load1_start": load0}
                loaded_start = load0 >= LOAD_MAX or bool(builds0)
                if loaded_start:
                    # Past the wait bound the attempt runs and is void: its load is on record.
                    record["builds_start"] = builds0
                    loaded_attempts += 1
                try:
                    p1 = calls(stage, images, PINNED, cpu, driver, args.split())
                    c = calls(stage, images, candidate, cpu, driver, args.split())
                    p2 = calls(stage, images, PINNED, cpu, driver, args.split())
                except Exceeded as error:
                    if loaded_start:
                        record.update(end=utc(), exceeded=str(error), void="load or build at start")
                        write(record)
                        print(f"{record['end']} {candidate} {cell} VOID exceeded after a loaded start",
                              flush=True)
                        continue
                    load1, builds1 = quiet()
                    if load1 >= LOAD_MAX or builds1:
                        record.update(end=utc(), load1_end=load1, builds_end=builds1, exceeded=str(error),
                                      void="load or build at end")
                        write(record)
                        print(f"{record['end']} {candidate} {cell} VOID exceeded with load at end", flush=True)
                        continue
                    record.update(end=utc(), load1_end=load1, builds_end=builds1, excluded=str(error))
                    write(record)
                    print(f"{record['end']} {candidate} {cell} EXCLUDED {error}", flush=True)
                    resolved = True
                    break
                except (RuntimeError, subprocess.TimeoutExpired) as error:
                    record.update(end=utc(), error=str(error))
                    write(record)
                    print(f"{record['end']} {candidate} {cell} ERROR {error}", flush=True)
                    unresolved.append((candidate, cell, "driver error"))
                    break
                load1, builds1 = quiet()
                m1, mc, m2 = map(statistics.median, (p1, c, p2))
                gap = abs(m1 - m2) / min(m1, m2)
                record.update(end=utc(), load1_end=load1, builds_end=builds1, p1=p1, c=c, p2=p2,
                              median_p1=m1, median_c=mc, median_p2=m2, pinned_gap=round(gap, 5),
                              ratio=round(mc / ((m1 + m2) / 2), 5))
                if loaded_start:
                    record["void"] = "load or build at start"
                elif gap > PINNED_GAP or load1 >= LOAD_MAX or builds1:
                    record["void"] = "pinned gap" if gap > PINNED_GAP else "load or build at end"
                write(record)
                print(f"{record['end']} {candidate} {cell} ratio={record['ratio']} gap={record['pinned_gap']}"
                      f"{' VOID ' + record['void'] if 'void' in record else ''}", flush=True)
                if "void" not in record:
                    resolved = True
                    break
            if loaded_attempts == ATTEMPTS:
                return remaining(index, f"after {ATTEMPTS} attempts of {candidate} {cell} met a loaded host")
            if not resolved and not (unresolved and unresolved[-1][:2] == (candidate, cell)):
                unresolved.append((candidate, cell, f"all {ATTEMPTS} attempts void"))
        for candidate, cell, reason in unresolved:
            print(f"{utc()} unresolved {candidate} {cell}: {reason}", flush=True)
    return 1 if unresolved else 0


if __name__ == "__main__":
    command, *arguments = sys.argv[1:] or [""]
    if command == "selectors" and len(arguments) == 2:
        selectors(*arguments)
    elif command == "jobs" and len(arguments) >= 3:
        jobs(arguments[0], arguments[1], arguments[2:])
    elif command == "run" and len(arguments) == 6:
        sys.exit(run(*arguments))
    else:
        sys.exit(__doc__)
