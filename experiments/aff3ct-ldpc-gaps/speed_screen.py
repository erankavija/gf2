#!/usr/bin/env python3
"""Plans, runs and judges the speed screen of the AFF3CT comparison in three windows.

`speed_screen.py plan 1|2|3 STATE GF2 AFF3CT RAW...` prints the runs of a window.
`speed_screen.py run PLAN OUT GF2 AFF3CT BUNDLES` times them and appends to OUT.
`speed_screen.py count PLAN OUT GF2 AFF3CT BUNDLES` counts, untimed, the frame
errors of the plan's gf2 runs on the frames they use.
`speed_screen.py bundles PLAN` prints the bundles they read.
`speed_screen.py judge STATE GF2 AFF3CT RAW...` prints the disposition of every
AFF3CT configuration in every cell, and `audit` the later readings that
contradict an earlier bound.
`speed_screen.py result STATE GF2 AFF3CT RAW...` prints the tables of window 3,
the limit on coupled waves and the decoders without qualification.

GF2 and AFF3CT are the two fast-bench executables, RAW the files of earlier
windows, and BUNDLES the directory of the bundle directories. STATE is a JSON
file with

- `clearance`: the steward's decision after the price check, as the README describes;
- `cells`: `[WORKERS, BATCH, PINNING]` in the order of the grid;
- `codes`: per code
  - `screen`, the bundle of the first screen, and `again`, that of the second
    reading at one worker and batch 1, for a code that needs one;
  - `candidates`: per batch, the leader candidates named in advance;
  - `aff3ct`, `gf2`: per configuration `KIND SIMD PRECISION`, `frozen` with the
    bundle at the Eb/N0 of a qualified one, `limit` with the bundle at the limit
    of an unfinished calibration, or `failed` with a reason beside `wave`, the
    number of frames it decodes together. `portable` marks a gf2 arm that window 1
    reads.
"""

import importlib.util
import json
import subprocess
import sys
import tempfile
from collections import Counter
from pathlib import Path

from comparison_readings import (SCALAR_BATCH, SCALAR_FACTOR, bounds, configuration, incumbent_of, is_scalar, place,
                                 read_rows, reads_alone, skipped_entry)

# An upper bound times GUARD must stay below the incumbent's lower bound.
GUARD = 1.25
# What a run is for. The passes and readings of each follow from its bound.
LEADER, FIRST, AGAIN, SECOND, FINAL = "leader", "first", "again", "second", "final"
# Printed word for word with every result, as the registered rule requires.
COUPLED_WAVES_LIMIT = (
    "By simulation, with waves whose frames always fail together, only 87 to 91 percent of the calibrated"
    " decoders at wave 8 and 55 to 65 percent at wave 32 have a true frame error rate between 0.008 and "
    "0.012. No repeat repairs that. If the frames of a wave fail together, a decoder can fail this "
    "calibration or its qualification for that reason alone. The truly fastest decoder can then be "
    "missing from the comparison. The result states how many decoders failed calibration or "
    "qualification, by library and wave width, and names every unqualified decoder that no bound had "
    "shown to be slower than the leader.")


def schedule(use, workers, batch):
    """`READINGSxPASSES` of a run."""
    if use in (FIRST, AGAIN):
        return "13x1"
    if workers > 1:
        return "16x1" if use == SECOND else "17x6"
    if batch == 1:
        return "384x1"
    if batch <= 16:
        return "100x1"
    return "51x1" if use == SECOND else "51x2"


def family(config):
    """A timing assumption covers the schedule and execution across rules and precisions."""
    kind, execution, _ = config.split()
    return kind.split(":")[0], execution


def final_key(side, entry, config):
    return side, *(entry[name] for name in ("code", "workers", "batch", "pinning")), config


class Screen:
    """The state of every AFF3CT configuration, from STATE and the timed runs."""

    def __init__(self, state, inventory, rows):
        """`inventory[side](code, batch)` gives the configurations a cell of the batch may run."""
        self.state = state
        self.codes = state["codes"]
        self.clearance = state.get("clearance")
        self.cells = [(code, *cell) for code in self.codes for cell in state["cells"]]
        self.inventory = inventory
        self.runs = {}
        self.ended = set()
        for row in rows:
            if row.get("use") == FINAL and ("run" in row or "failed" in row):
                self.ended.add(final_key(row["side"], row.get("run", row),
                                         row.get("configuration") or configuration(row["run"])))
            if "use" in row and "run" in row and row["side"] == "aff3ct":
                run = row["run"]
                cell = run["code"], run["workers"], run["batch"], run["pinning"]
                self.runs.setdefault((row["use"], cell, configuration(run)), []).append(run)
        self.incumbents = {}
        for cell in self.cells:
            leaders = [run for config in self.candidates(cell) for run in self.of(LEADER, cell, config)]
            qualified = {f"{cell[0]} {config}" for config in self.candidates(cell)
                         if "frozen" in self.arm(cell[0], config)}
            self.incumbents[cell] = incumbent_of(cell, leaders, qualified), leaders, qualified

        self.withdrawn = set()
        for conflict in self.audit():
            group = family(conflict["configuration"])
            against = conflict["against"]
            self.withdrawn.add((group, against))
            # The NR repeat needs both bounds. Scalar skips reuse the first reading.
            if against == FIRST:
                self.withdrawn.update(((group, AGAIN), (group, "one worker")))

    def arm(self, code, config, side="aff3ct"):
        return self.codes[code].get(side, {}).get(config, {})

    def candidates(self, cell):
        return self.codes[cell[0]]["candidates"].get(str(cell[2]), [])

    def of(self, use, cell, config):
        return self.runs.get((use, cell, config), [])

    def upper(self, use, cell, config):
        """The highest upper bound of the configuration's readings, or None."""
        return max((bounds(run)[1] for run in self.of(use, cell, config)), default=None)

    def removes(self, upper, cell):
        incumbent, *_ = self.incumbents[cell]
        return incumbent is not None and upper * GUARD < incumbent[0]

    def reads_first(self, cell, config):
        """Whether the first screen times the configuration in the cell."""
        named = config in self.candidates(cell)
        return not reads_alone(cell, config) and (not named or is_scalar(config))

    def alone(self, cell):
        """The one-worker cell whose reading judges a scalar configuration in `cell`."""
        code, _, batch, _ = cell
        return next((c for c in self.cells if c[:2] == (code, 1) and c[2] == min(batch, SCALAR_BATCH)), None)

    def judge(self, cell, config):
        """`(state, detail)` of an AFF3CT configuration in a cell.

        `open` configurations are read in window 3, and a bound removed the `left`
        ones. `out` ones do not qualify, and no bound removed them. `unread`, `again` and `second` name the
        reading that is missing, `uncalibrated` the missing limit.
        """
        arm = self.arm(cell[0], config)
        state, detail = self.judge_speed(cell, config, arm)
        if state in ("left", AGAIN):
            against = detail.get("use", "one worker")
            if (family(config), against) in self.withdrawn:
                state, detail = "open", {"withdrawn": detail}
        if "failed" in arm and state != "left":
            return "out", arm["failed"]
        return state, detail

    def judge_speed(self, cell, config, arm):
        """The state by the readings alone, whether the configuration qualifies or not."""
        if config in self.candidates(cell):
            return "open", "leader candidate"
        incumbent, leaders, qualified = self.incumbents[cell]
        if incumbent is None:
            # No reading can remove it, so none is planned before window 3.
            return "open", "the cell has no qualified candidate"
        returned = False
        if reads_alone(cell, config):
            single = self.of(FIRST, self.alone(cell), config)
            if not single:
                return "unread", "no one-worker reading"
            if entry := skipped_entry(cell, config, single + leaders, qualified):
                return "left", entry["skipped"]
        else:
            upper = self.upper(FIRST, cell, config)
            if upper is None:
                return "unread", "no first reading"
            if self.removes(upper, cell):
                if cell[1:3] != (1, 1) or "again" not in self.codes[cell[0]]:
                    return "left", self.reason(FIRST, upper, incumbent)
                second = self.upper(AGAIN, cell, config)
                if second is None:
                    return "again", self.reason(FIRST, upper, incumbent)
                if self.removes(second, cell):
                    return "left", self.reason(AGAIN, second, incumbent)
                returned = True
        if returned:
            return "open", "kept by the second reading"
        upper = self.upper(SECOND, cell, config)
        if upper is not None:
            if self.removes(upper, cell):
                return "left", self.reason(SECOND, upper, incumbent)
            return "open", "kept by the second screen"
        if "frozen" in arm:
            return "open", "kept by the first screen"
        return ("second", "at its limit") if "limit" in arm else ("uncalibrated", "no limit")

    @staticmethod
    def reason(use, upper, incumbent):
        return {"use": use, "upper_frames_per_second": upper, "factor": GUARD,
                "incumbent": incumbent[1], "incumbent_lower_frames_per_second": incumbent[0]}

    def dispositions(self):
        for cell in self.cells:
            for config in self.inventory["aff3ct"](cell[0], cell[2]):
                yield cell, config, *self.judge(cell, config)

    def plan(self, window):
        """The runs of a window, or an error naming what an earlier step left undone."""
        if window > 1 and not (isinstance(self.clearance, str) and self.clearance.strip()):
            raise ValueError("the price check after window 1 has no recorded clearance; "
                             "the campaign stops and returns to the steward")
        runs, missing = [], []

        def add(side, use, cell, config, bundle):
            if use == FINAL and (side, *cell, config) in self.ended:
                return
            code, workers, batch, pinning = cell
            runs.append({"side": side, "use": use, "code": code, "workers": workers, "batch": batch,
                         "pinning": pinning, "calls": schedule(use, workers, batch), "bundle": bundle,
                         "configuration": config})

        if window == 1:
            for cell in self.cells:
                screen = self.codes[cell[0]]["screen"]
                for config in self.inventory["aff3ct"](cell[0], cell[2]):
                    arm = self.arm(cell[0], config)
                    if "failed" in arm:
                        continue
                    if config in self.candidates(cell):
                        if "frozen" in arm:
                            add("aff3ct", LEADER, cell, config, arm["frozen"])
                        else:
                            missing.append((cell, config, "a candidate without qualification"))
                    if self.reads_first(cell, config):
                        add("aff3ct", FIRST, cell, config, screen)
                for config in self.inventory["gf2"](cell[0], cell[2]):
                    if self.arm(cell[0], config, "gf2").get("portable"):
                        add("gf2", FIRST, cell, config, screen)
        else:
            for cell, config, state, detail in self.dispositions():
                arm = self.arm(cell[0], config)
                if window == 2 and state == AGAIN:
                    add("aff3ct", AGAIN, cell, config, self.codes[cell[0]]["again"])
                elif window == 2 and state == SECOND:
                    add("aff3ct", SECOND, cell, config, arm["limit"])
                elif window == 3 and state == "open" and "frozen" in arm:
                    add("aff3ct", FINAL, cell, config, arm["frozen"])
                elif state not in ("left", "out", "open"):
                    missing.append((cell, config, state))
                elif window == 3 and state == "open":
                    missing.append((cell, config, "open without qualification"))
        if window == 3:
            for cell in self.cells:
                for config in self.inventory["gf2"](cell[0], cell[2]):
                    arm = self.arm(cell[0], config, "gf2")
                    if "frozen" in arm:
                        add("gf2", FINAL, cell, config, arm["frozen"])
                    elif "failed" not in arm and not arm.get("portable"):
                        missing.append((cell, config, "a gf2 arm without qualification"))
        if missing:
            raise ValueError("\n".join(f"{' '.join(map(str, cell))} {config}: {what}"
                                       for cell, config, what in missing))
        return runs

    def unqualified(self):
        """`(side, code, configuration, arm, cells)` of every configuration that does not qualify.

        `cells` are those where no bound showed it to be slower than the leader. No
        bound judges a gf2 arm, so those of a gf2 arm are all it can run.
        """
        for side in ("gf2", "aff3ct"):
            for code in self.codes:
                for config, arm in self.codes[code].get(side, {}).items():
                    if "failed" not in arm:
                        continue
                    if "wave" not in arm:
                        raise ValueError(f"{side} {code} {config}: a failed configuration states its wave")
                    cells = [cell for cell in self.cells if cell[0] == code
                             and config in self.inventory[side](code, cell[2])
                             and (side == "gf2" or self.judge(cell, config)[0] != "left")]
                    yield side, code, config, arm, cells

    def limits(self):
        """What a result states about decoders that failed calibration or qualification."""
        failed = list(self.unqualified())
        lines = [COUPLED_WAVES_LIMIT, "", "Decoders that failed calibration or qualification:"]
        counted = Counter((code, side, arm["wave"]) for side, code, _, arm, _ in failed)
        lines += [f"  {code} {side} wave {wave}: {number}"
                  for (code, side, wave), number in sorted(counted.items())] or ["  none"]
        lines += ["", "Unqualified decoders that no bound had shown to be slower than the leader:"]
        lines += [f"  {code} {side} {config} (wave {arm['wave']}): {arm['failed']}; in cells "
                  + ", ".join(" ".join(map(str, cell[1:])) for cell in cells)
                  for side, code, config, arm, cells in failed if cells] or ["  none"]
        return "\n".join(lines)

    def audit(self):
        """Later readings that contradict an earlier upper bound, which was taken at a higher Eb/N0.

        Eliminated configurations have no later reading, a gain at equal Eb/N0 stays
        hidden, and so does one that comes from a slower leader alone.
        """
        for (use, cell, config), runs in self.runs.items():
            if use not in (LEADER, SECOND, FINAL):
                continue
            fastest = max(run["frames_per_second"] for run in runs)
            for earlier in (FIRST, AGAIN, SECOND):
                upper = None if earlier == use else self.upper(earlier, cell, config)
                if upper is not None and fastest > GUARD * upper:
                    yield {"cell": cell, "configuration": config, "use": use, "against": earlier,
                           "frames_per_second": fastest, "limit": GUARD * upper}
            if reads_alone(cell, config):
                upper = self.upper(FIRST, self.alone(cell), config)
                # The bound is that of another cell: one worker at batch SCALAR_BATCH.
                if upper is not None and fastest > SCALAR_FACTOR * cell[1] * upper:
                    yield {"cell": cell, "configuration": config, "use": use, "against": "one worker",
                           "frames_per_second": fastest, "limit": SCALAR_FACTOR * cell[1] * upper}


def processes(plan):
    """The runs of each process in order. Every process loads one bundle once.

    Runs of the first two windows are grouped by side, code and bundle; the order
    of a group's configurations moves on by one place from cell to cell. The final
    readings run cell by cell in the digest order of `place`, one run a process.
    """
    def cell(run):
        return run["code"], run["workers"], run["batch"], run["pinning"]

    groups, final = {}, {}
    for run in plan:
        if run["use"] == FINAL:
            final.setdefault(cell(run), []).append(run)
        else:
            groups.setdefault((run["side"], run["code"], run["bundle"]), []).append(run)
    for (side, code, _), runs in groups.items():
        names = sorted({run["configuration"] for run in runs}, key=lambda name: place((code,), f"{side} {name}"))
        cells = list(dict.fromkeys(map(cell, runs)))

        def rank(run):
            index = cells.index(cell(run))
            return index, (names.index(run["configuration"]) - index) % len(names)

        yield sorted(runs, key=rank)
    for key, runs in final.items():
        for run in sorted(runs, key=lambda run: place(key, f"{run['side']} {run['configuration']}")):
            yield [run]


def execute(plan, out, executables, bundles):
    """Times the plan and appends a raw line per run as soon as it ends."""
    order = 0
    with open(out, "a") as raw:
        for runs in processes(plan):
            first = runs[0]
            command = [executables[first["side"]], "--group", str(Path(bundles) / first["bundle"]), first["code"]]
            with tempfile.TemporaryFile("w+") as cells:
                cells.writelines(f"{run['configuration']} {run['workers']} {run['batch']} {run['calls']} "
                                 f"{run['pinning']}\n" for run in runs)
                cells.seek(0)
                process = subprocess.Popen(command, stdin=cells, stdout=subprocess.PIPE, text=True)
            with process:
                for run in runs:
                    line = process.stdout.readline()
                    row = {"side": run["side"], "use": run["use"], "bundle": run["bundle"], "order": order}
                    order += 1
                    result = json.loads(line) if line else {"failed": "the process ended before this run"}
                    if "failed" in result:
                        cell = {key: run[key] for key in ("code", "workers", "batch", "pinning", "configuration")}
                        row |= cell | result
                    else:
                        row["run"] = result
                    raw.write(json.dumps(row) + "\n")
                    raw.flush()


def count(plan, out, executable, bundles):
    """Appends the error count of every gf2 configuration, bundle, worker count and batch of the plan."""
    counted = set()
    with open(out, "a") as raw:
        for run in plan:
            key = tuple(run[name] for name in ("code", "bundle", "configuration", "workers", "batch"))
            if run["side"] != "gf2" or key in counted:
                continue
            counted.add(key)
            result = subprocess.run(
                [executable, "--errors", str(Path(bundles) / run["bundle"]), run["code"],
                 *run["configuration"].split(), str(run["workers"]), str(run["batch"]), run["calls"],
                 run["pinning"]], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            row = {"side": "gf2", "use": run["use"], "bundle": run["bundle"]}
            if result.returncode == 0:
                row["count"] = json.loads(result.stdout)
            else:
                reason = (result.stderr.splitlines() or [f"exit status {result.returncode}"])[-1]
                row |= {"code": run["code"], "configuration": run["configuration"],
                        "workers": run["workers"], "batch": run["batch"], "uncounted": reason}
            raw.write(json.dumps(row) + "\n")
            raw.flush()


def result(screen, rows):
    """The tables of window 3 with the limits, or an error naming a missing reading."""
    # A final reading can itself invalidate the plan that requested it.
    screen = Screen(screen.state, screen.inventory, rows)
    final = [row for row in rows if row.get("use") == FINAL]
    if missing := screen.plan(3):
        raise ValueError("\n".join(" ".join(map(str, final_key(run["side"], run, run["configuration"])))
                                   + ": unread" for run in missing))
    spec = importlib.util.spec_from_file_location("table", Path(__file__).with_name("quick-compare-table.py"))
    table = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(table)
    return "\n".join([*(table.render(final, code) for code in screen.codes), "", screen.limits()])


def inventory_of(executable):
    """The configurations `--candidates` lists without a reason, per code and batch."""
    listed = {}

    def configurations(code, batch):
        if (code, batch) not in listed:
            lines = subprocess.run([executable, "--candidates", code, str(batch)], check=True,
                                   capture_output=True, text=True).stdout.splitlines()
            listed[code, batch] = [config for config, reason in (line.split("\t") for line in lines) if not reason]
        return listed[code, batch]

    return configurations


def main(command, *arguments):
    if command in ("run", "count"):
        plan, out, gf2, aff3ct, bundles = arguments
        if command == "count":
            return count(read_rows([plan]), out, gf2, bundles)
        return execute(read_rows([plan]), out, {"gf2": gf2, "aff3ct": aff3ct}, bundles)
    if command == "bundles":
        plan, = arguments
        return print("\n".join(dict.fromkeys(run["bundle"] for run in read_rows([plan]))))
    if command == "plan":
        window, *arguments = arguments
    elif command not in ("judge", "audit", "result"):
        sys.exit(f"unknown command {command}")
    state, gf2, aff3ct, *raw = arguments
    readings = read_rows(raw)
    screen = Screen(json.loads(Path(state).read_text()),
                    {"gf2": inventory_of(gf2), "aff3ct": inventory_of(aff3ct)}, readings)
    if command == "result":
        try:
            return print(result(screen, readings))
        except ValueError as missing:
            sys.exit(f"no result:\n{missing}")
    if command == "plan":
        try:
            rows = screen.plan(int(window))
        except ValueError as missing:
            sys.exit(f"window {window} is not ready:\n{missing}")
    elif command == "judge":
        rows = ({"cell": cell, "configuration": config, "state": state, "detail": detail}
                for cell, config, state, detail in screen.dispositions())
    else:
        rows = screen.audit()
    for row in rows:
        print(json.dumps(row))


if __name__ == "__main__":
    main(*sys.argv[1:])
