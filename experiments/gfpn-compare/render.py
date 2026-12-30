#!/usr/bin/env python3
"""Render the result and series figures and a cell table from GF(p^n) execution logs."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any, NamedTuple

from timing_kind import FIRST_USE, INCLUDING_FIRST_CALL, STEADY_STATE

import matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt  # noqa: E402
from matplotlib.lines import Line2D  # noqa: E402

matplotlib.rcParams.update(
    {"svg.hashsalt": "gfpn-compare", "svg.fonttype": "none", "font.family": "DejaVu Sans", "font.size": 7}
)

EVENT_FIELDS = {
    "run": {"event", "snapshot", "mode", "budgets", "deadline_s", "run", "identity", "configuration"},
    "check": {"event", "cell", "budget", "check"},
    "sample": {"event", "cell", "budget", "sample"},
    "unit": {"event", "unit"},
    "reuse": {"event", "cell", "budget", "identity"},
}
OPTIONAL_FIELDS = {"run": {"units_sha256", "gf2_core_features"}}
SUMMARY_FIELDS = {"medians_ns", "denominator_arm", "denominator_kind", "ratio"}
UNIT_FIELDS = SUMMARY_FIELDS | {"cell", "budget", "identity", "checks", "samples", "failure", "complete"}
DENOMINATOR_KINDS = {"native", "fallback", "none"}
LEGACY_SPARSE = "gf2 first call excluded, reference first call included"
SPARSE_PRODUCT_ONLY = "first-use-product-only"
SPARSE_FROM_CSR = "first-use-from-csr"
SPARSE_FIRST_USE = {SPARSE_PRODUCT_ONLY, SPARSE_FROM_CSR}
DIGESTS = ("driver_sha256", "gf2_sha256", "fixture_sha256", "configuration_sha256")
BANDS = {"pass": "#167352", "above gate": "#b07500", "above parity": "#a83834"}
GATE = 0.95
SERIES = (("gemm", "dense-random"), ("ple", "full-rank"), ("charpoly", "dense-random"))


class RenderError(ValueError):
    """An input log or grid does not satisfy the renderer contract."""


def canonical(value: Any) -> str:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def read_log(path: Path) -> list[Any]:
    """Read ExecutionLog framing: blank lines and torn (truncated) JSON appends are skipped."""
    records = []
    for number, line in enumerate(path.read_bytes().split(b"\n"), start=1):
        if not line:
            continue
        try:
            text = line.decode("utf-8")
            records.append(json.loads(text))
        except UnicodeDecodeError as exc:
            if exc.reason != "unexpected end of data":
                raise RenderError(f"{path}:{number}: {exc}") from exc
        except json.JSONDecodeError as exc:
            rest = text[exc.pos :]
            if not (rest == "" or exc.msg.startswith("Unterminated string") or any(w.startswith(rest) for w in ("true", "false", "null"))):
                raise RenderError(f"{path}:{number}: {exc}") from exc
    return records


def forward_sparse(workload):
    return workload["operation"] in {"sparse-matvec", "sparse-matmat"}


def first_use_kind(unit, arm):
    scopes = {sample.get("cold_scope") for sample in unit["samples"] if sample["arm"] == arm}
    if not scopes or scopes == {None}:
        return SPARSE_PRODUCT_ONLY
    if scopes == {"compressed-rows"}:
        return SPARSE_FROM_CSR
    raise RenderError(f"{arm} has incompatible first-use timing scopes on {canonical(unit['cell'])}")


def select(units: list[dict[str, Any]]) -> tuple[str, str, dict[str, Any] | None]:
    """Return (status, detail, unit) for the unit records of one snapshot, cell and budget."""
    if not units:
        return "missing", "", None
    # A resumed log can contain historical forward sparse units alongside new ones.
    units = [unit for unit in units if "first_use" in unit] or units
    identities = sorted({canonical(unit["identity"]) for unit in units})
    if len(identities) > 1:
        digests = ["/".join(str(json.loads(i).get(key))[:12] for key in DIGESTS) for i in identities]
        return "identity-conflict", "driver/gf2/fixture/configuration " + "; ".join(digests), None
    unit = min(units, key=lambda unit: (not unit["complete"], canonical(unit)))
    if unit["failure"] is not None or not unit["complete"]:
        return "failed", unit["failure"] or "incomplete", unit
    return "measured", "", unit


def host_model(run: dict[str, Any]) -> str:
    cpu = ((run["run"].get("identity") or {}).get("host") or {}).get("cpu") or {}
    model = cpu.get("model")
    if not model:
        return "host not recorded"
    return f"{model.removesuffix(' Processor')}" + (f" ({cpu['physical_cores']} cores, {cpu['logical_threads']} threads)" if "physical_cores" in cpu else "")


def load(path: Path, cells: dict[str, str], budgets: list[str], reference_kinds=None):
    labels, hosts, campaigns, both_threads, groups = set(), set(), set(), set(), {}
    for record in read_log(path):
        event = record.get("event") if isinstance(record, dict) else None
        if event not in EVENT_FIELDS or set(record) - OPTIONAL_FIELDS.get(event, set()) != EVENT_FIELDS[event]:
            raise RenderError(f"{path}: unsupported record {canonical(record)[:160]}")
        if event == "run":
            labels.add(record["snapshot"])
            hosts.add(host_model(record))
            config = record["configuration"]
            if reference_kinds is not None:
                reference_kinds.update((arm["name"], arm["denominator"]) for arm in config.get("arms", []))
            tower = config.get("held_out_tower")
            campaign = "held-out" if tower else "working" if "offgrid_sha256" in config else "frozen"
            if tower and record["budgets"] != ["one-core"]:
                raise RenderError(f"{path}: held-out runs require one-core")
            campaigns.add((campaign, tower))
            both_threads.update(config.get("both_threads", []))
            continue
        unit = record["unit"] if event == "unit" else record
        if event == "unit":
            first_use = unit.get("first_use")
            if (set(unit) - {"pruning", "first_use"} != UNIT_FIELDS
                    or unit["denominator_kind"] not in DENOMINATOR_KINDS
                    or ("first_use" in unit and (not forward_sparse(unit["cell"])
                        or not isinstance(first_use, dict) or set(first_use) != SUMMARY_FIELDS
                        or first_use["denominator_kind"] not in DENOMINATOR_KINDS))):
                raise RenderError(f"{path}: unsupported unit record {canonical(unit)[:160]}")
            if first_use is not None:
                for arm in first_use["medians_ns"]:
                    first_use_kind(unit, arm)
        key = (cells.get(canonical(unit["cell"])), unit["budget"])
        if key[0] is None or key[1] not in budgets:
            raise RenderError(f"{path}: record outside the grid: {canonical(unit['cell'])} {unit['budget']}")
        if event == "unit":
            unit["samples"] = sorted(unit["samples"], key=canonical)
            groups.setdefault(key, []).append(unit)
    if len(labels) != 1 or not isinstance(next(iter(labels)), str):
        raise RenderError(f"{path} must contain one run snapshot label")
    if len(hosts) != 1:
        raise RenderError(f"{path} must contain one host")
    if len(campaigns) != 1:
        raise RenderError(f"{path} mixes campaigns")
    return labels.pop(), hosts.pop(), campaigns.pop(), both_threads, groups


def save(figure: Any, path: Path) -> None:
    figure.savefig(path, format="svg", metadata={"Date": None}, bbox_inches="tight")
    plt.close(figure)


def ratio_band(ratio: float) -> str:
    if ratio <= GATE:
        return "pass"
    return "above gate" if ratio <= 1 else "above parity"


def whiskers(ax, points, color):
    spans = [(x, *bounds) for x, bounds in points if bounds is not None]
    if spans:
        xs, lows, highs = zip(*spans)
        ax.errorbar(xs, lows, yerr=([0] * len(xs), [hi - lo for lo, hi in zip(lows, highs)]),
                    fmt="none", ecolor=color, elinewidth=0.65, capsize=2, zorder=1.5)


def result_figure(cells, budgets, rows, windows, title, path):
    figure, axes = plt.subplots(len(budgets) * len(windows), 1, squeeze=False, sharex=True, sharey=True,
                                figsize=(12, 2.8 * len(budgets) * len(windows) + 1), layout="constrained")
    called_from_pool = False
    first_use_markers = {SPARSE_FROM_CSR: "s", SPARSE_PRODUCT_ONLY: "P"}
    plotted_first_use = set()
    for ax, (budget, (index, window)) in zip(axes.flat, ((b, w) for b in budgets for w in enumerate(windows))):
        ax.set_title(f"{budget}    {window}", loc="left")
        ax.set_yscale("log")
        ax.set_ylabel("gf2 / reference time")
        ax.axhline(1, color="#333333", lw=1, label="parity 1.0")
        ax.axhline(GATE, color="#176b54", ls="--", lw=1, label="gate 0.95")
        by_status = {}
        cell_rows = [rows[index, cell["id"], budget] for cell in cells]
        for x, row in enumerate(cell_rows, 1):
            ratio = row["ratio"]
            key = (ratio_band(ratio), row["status"]) if ratio is not None else (None, row["status"])
            by_status.setdefault(key, []).append((x, ratio))
            absent = [(row, 0.18)] if row["both"] != "—" and row["pool_ratio"] is None else []
            # A forward sparse cell without a first-use summary takes the status of its unit.
            first_use = row.get("first_use", row if row["timing"] == STEADY_STATE else None)
            if first_use:
                if first_use is row or first_use["ratio"] is None:
                    absent.append((first_use, -0.18))
                if first_use["both"] != "—" and (first_use is row or first_use["pool_ratio"] is None):
                    absent.append((first_use, 0.36))
            for reading, offset in absent:
                status = "missing" if reading["status"] in {"measured", "fallback"} else reading["status"]
                by_status.setdefault((None, status), []).append((x + offset, None))
        for (band, status), points in by_status.items():
            xs, ratios = zip(*points)
            if band:
                ax.scatter(xs, ratios, s=12, c=BANDS[band], marker="D" if status == "fallback" else "o")
            else:
                marker = {"missing": "x", "failed": "+", "no-reference": "^", "identity-conflict": "s", "historical": "v"}[status]
                ax.scatter(xs, [0.03] * len(xs), transform=ax.get_xaxis_transform(), c="#30343d",
                           marker=marker, s=14, label=status)
        whiskers(ax, ((x, row["ratio_bounds"]) for x, row in enumerate(cell_rows, 1)), "#555555")
        second = [(x + 0.18, row["pool_ratio"]) for x, row in enumerate(cell_rows, 1) if row["pool_ratio"] is not None]
        if second:
            whiskers(ax, ((x + 0.18, row["pool_ratio_bounds"]) for x, row in enumerate(cell_rows, 1)), "#555555")
            ax.scatter(*zip(*second), s=26, facecolors="none", marker="o", linewidths=0.8,
                       edgecolors=[BANDS[ratio_band(ratio)] for _, ratio in second])
            called_from_pool = True
        first = [(x, row["first_use"]) for x, row in enumerate(cell_rows, 1) if "first_use" in row]
        for timing, marker in first_use_markers.items():
            reading = [(x, row) for x, row in first if row["timing"] == timing]
            for column, offset, filled in (("ratio", -0.18, True), ("pool_ratio", 0.36, False)):
                points = [(x + offset, row[column]) for x, row in reading if row[column] is not None]
                if points:
                    whiskers(ax, ((x + offset, row[column + "_bounds"]) for x, row in reading), "#555555")
                    colors = [BANDS[ratio_band(ratio)] for _, ratio in points]
                    ax.scatter(*zip(*points), s=24, marker=marker, facecolors=colors if filled else "none",
                               edgecolors=colors, linewidths=0.8)
                    plotted_first_use.add(timing)
        ax.set_xlim(0, len(cells) + 1)
        ax.grid(axis="x", alpha=0.2)
        ax.legend(loc="upper left", bbox_to_anchor=(1, 1))
    axes[-1, 0].set_xlabel("Cell number in grid order (cells.md)")
    legend = [Line2D([], [], linestyle="", marker="o", color=color, label=band) for band, color in BANDS.items()]
    legend.append(Line2D([], [], linestyle="", marker="D", color="#30343d", label="fallback reference"))
    if called_from_pool:
        legend.append(Line2D([], [], linestyle="", marker="o", markerfacecolor="none", color="#30343d",
                             label="gf2 called from a pool worker"))
    for timing, marker in first_use_markers.items():
        if timing in plotted_first_use:
            legend.append(Line2D([], [], linestyle="", marker=marker, color="#30343d", label=timing))
    figure.legend(handles=legend, loc="outside lower center", ncols=4)
    figure.suptitle(f"{title}\nWhiskers span complete-round ratios using the same-round reference "
                    "or fixed cross-window minimum.")
    save(figure, path)


def calling_thread(unit, arm):
    """The thread that an arm's timed calls came from; records that lack it read unrecorded."""
    threads = {s.get("calling_thread") for s in unit["samples"] if s["arm"] == arm}
    if len(threads) > 1:
        raise RenderError(f"{arm} mixes calling threads on {canonical(unit['cell'])}")
    return (threads.pop() if threads else None) or "unrecorded"


def series_data(grid, operation, regime, budget, rows, count):
    fields = {}
    for cell in grid:
        w = cell["workload"]
        if w["operation"] != operation or w["regime"] != regime or w["rows"] != w["cols"]:
            continue
        point = {"order": w["rows"], "gf2": [], "reference": [], "gf2_bounds": [], "reference_bounds": []}
        for index in range(count):
            row = rows[index, cell["id"], budget]
            for arm, timing in (("gf2", "gf2_ns"), ("reference", "ref_ns")):
                # A missing gf2 median leaves the reference reading valid, and a
                # cross-window minimum is valid whatever the status of this unit.
                shown = row["status"] in {"measured", "fallback", "no-reference"} or (
                    arm == "reference" and (row["status"] == "missing" or row["fixed_reference"]))
                ns = row[timing] if shown else None
                point[arm].append(1e9 / ns if ns else None)
                span = row[timing + "_bounds"] if ns else None
                point[arm + "_bounds"].append((1e9 / span[1], 1e9 / span[0]) if span else None)
        fields.setdefault(w["field"], []).append(point)
    for points in fields.values():
        points.sort(key=lambda point: point["order"])
    return fields


def series_figure(fields, operation, budget, windows, path):
    figure, axes = plt.subplots(1, max(1, len(fields)), squeeze=False, sharey=True,
                                figsize=(max(8, 1.8 * len(fields)), 4.1), layout="constrained")
    for ax, (field, points) in zip(axes.flat, fields.items()):
        orders = [p["order"] for p in points]
        ax.set_xticks(range(len(orders)), orders, rotation=45)
        ax.set_yscale("log")
        ax.set_title(field)
        ax.set_xlabel("Matrix order")
        for i, window in enumerate(windows):
            line, = ax.plot([p["gf2"][i] for p in points], "-o", ms=3, label=window)
            ax.plot([p["reference"][i] for p in points], "--+", ms=4, color=line.get_color())
            for arm in ("gf2", "reference"):
                whiskers(ax, ((x, p[arm + "_bounds"][i]) for x, p in enumerate(points)), line.get_color())
    if fields:
        figure.legend(*axes[0, 0].get_legend_handles_labels(), loc="outside lower center", ncols=1)
    else:
        axes[0, 0].text(0.5, 0.5, "No square series", ha="center")
    axes[0, 0].set_ylabel("Matrix operations per second")
    figure.suptitle(f"{operation} · {budget}    gf2 (solid) and fastest reference (dashed)\n"
                    "Whiskers span complete-round rates in each arm's source window.")
    save(figure, path)


def table(grid: list[dict[str, Any]], budgets: list[str], rows: dict, labels: list[str]) -> str:
    lines = [
        "| Input | Snapshot | Cell | Budget | Status | gf2 median (ns) | Reference median (ns) | Ratio | Reference configuration | Denominator kind | Runtime / const | Calling thread | Pool-worker median (ns) | Pool-worker ratio | Both readings | Timing | First-use arms | Detail | Cell number | Ratio min | Ratio max |",
        "|---:|---|---|---|---|---:|---:|---:|---|---|---:|---|---:|---:|---|---|---|---|---:|---:|---:|",
    ]
    fixed = lambda value, places: "—" if value is None else f"{value:.{places}f}"
    numbers = {cell["id"]: str(i) for i, cell in enumerate(grid, 1)}
    for (index, cell, budget), primary in rows.items():
        for row in (primary, primary.get("first_use")):
            if row is None:
                continue
            low, high = row["ratio_bounds"] or (None, None)
            details = [row["detail"]] if row["detail"] else []
            if row["pool_ratio_bounds"] is not None:
                pool_low, pool_high = row["pool_ratio_bounds"]
                details.append(f"pool-worker ratio range {pool_low:.4f}–{pool_high:.4f}")
            values = (str(index + 1), labels[index], cell, budget, row["status"], fixed(row["gf2_ns"], 3), fixed(row["ref_ns"], 3),
                      fixed(row["ratio"], 4), row["ref_arm"] or "—", row["kind"] or "—",
                      fixed(row["runtime_over_const"], 4), row["thread"], fixed(row["pool_ns"], 3),
                      fixed(row["pool_ratio"], 4), row["both"], row["timing"], row["first_use_arms"] or "—",
                      ", ".join(details) or "—", numbers[cell], fixed(low, 4), fixed(high, 4))
            lines.append("| " + " | ".join(v.replace("|", "\\|") for v in values) + " |")
    return "\n".join(lines) + "\n"


def single_reference_variants(unit, medians, timing):
    """Count eligible worker variants when one configuration supplies them all."""
    references = unit["identity"].get("references", {})
    eligible = [arm.split("/", 1)[0] for arm in medians
                if timing not in SPARSE_FIRST_USE or first_use_kind(unit, arm) == timing]
    names = [name for name in eligible if name in references]
    return len(names) if len(set(names)) == 1 else 0


class Minimum(NamedTuple):
    arm: str
    ns: float
    kind: str
    single_call: bool
    bounds: tuple[float, float] | None
    single_reference_variants: int = 0


def minimum_readings(path, cells, budgets):
    # The minimum command selects the build-matched winner. Recover its exact
    # nanoseconds and denominator kind from the source named in its TSV.
    sources, readings = {}, {}
    for line in path.read_text().splitlines():
        cell, budget, third, rest = line.split("\t", 3)
        if third in {INCLUDING_FIRST_CALL, FIRST_USE, STEADY_STATE} | SPARSE_FIRST_USE:
            timing = SPARSE_PRODUCT_ONLY if third == FIRST_USE else third
            _, arm, source = rest.split("\t", 2)
        else:
            timing = INCLUDING_FIRST_CALL
            arm, source = rest.split("\t", 1)
        if source not in sources:
            kinds = {}
            sources[source] = load(Path(source), cells, budgets, kinds)[-1], kinds
        groups, kinds = sources[source]
        units = groups.get((cell, budget), [])
        if timing == INCLUDING_FIRST_CALL and units and forward_sparse(units[0]["cell"]):
            continue
        summaries = [(u["first_use"] if timing in SPARSE_FIRST_USE else u, u)
                     for u in units if u["complete"] and u["failure"] is None
                     and (timing == INCLUDING_FIRST_CALL or "first_use" in u)
                     and (timing not in SPARSE_FIRST_USE or first_use_kind(u, arm) == timing)
                     and (timing != STEADY_STATE or not any(
                         sample.get("timing_kind") == FIRST_USE for sample in u["samples"]))]
        winners = [pair for pair in summaries if arm in pair[0]["medians_ns"]]
        if not winners:
            raise RenderError(f"{source} has no {timing} minimum for {cell} {budget} {arm}")
        winner, unit = min(winners, key=lambda pair: (pair[0]["medians_ns"][arm], canonical(pair[1])))
        readings.setdefault((cell, budget), {})[timing] = Minimum(
            arm, winner["medians_ns"][arm], kinds.get(arm.split("/")[0], winner["denominator_kind"]),
            arm in first_use_arms(unit),
            arm_bounds(round_times(unit, timing), arm),
            single_reference_variants(unit, winner["medians_ns"], timing))
    return readings


def presentations(grid, campaign, tower):
    if campaign == "working":
        config = json.loads(Path(__file__).with_name("offgrid.json").read_text())
        working_towers = {f'{f["p"]}^{len(f["modulus"]) - 1}' for f in config if f.get("tower")}
    cells = []
    for cell in grid:
        field = cell["workload"]["field"]
        if campaign != "held-out" or field != tower:
            cells.append({**cell, "source": cell["id"], "arm": "gf2"})
        if (campaign == "held-out" and field == tower) or (campaign == "working" and field in working_towers):
            cells.append({**cell, "id": cell["id"] + " (tower)", "source": cell["id"], "arm": "gf2-tower"})
    if campaign == "held-out" and not any(c["arm"] == "gf2-tower" for c in cells):
        raise RenderError(f"designated tower field {tower} absent from grid")
    return cells


def first_use_arms(unit):
    arms = {}
    for sample in unit["samples"]:
        arm = sample["arm"]
        arms[arm] = arms.get(arm, True) and sample.get("calls") == 1
    return {arm for arm, single in arms.items() if single}


def round_times(unit, timing):
    """Return the available times from rounds containing all summarized arms."""
    rounds = {}
    for sample in unit["samples"]:
        if "round" in sample:
            rounds.setdefault(sample["round"], {})[sample["arm"]] = sample
    arms = unit["medians_ns"].keys()
    field = "cold_ns" if timing in SPARSE_FIRST_USE else "ns_per_call"
    return [{arm: sample[field] for arm, sample in samples.items() if (sample.get(field) or 0) > 0}
            for samples in rounds.values() if arms <= samples.keys()]


def bounds(values):
    return (min(values), max(values)) if values else None


def arm_bounds(rounds, arm):
    return bounds([times[arm] for times in rounds if arm in times])


def ratio_bounds(rounds, gf2_arm, ref_arm, fixed_ref_ns):
    ratios = []
    for times in rounds:
        denominator = fixed_ref_ns if fixed_ref_ns is not None else times.get(ref_arm)
        if gf2_arm in times and denominator is not None:
            ratios.append(times[gf2_arm] / denominator)
    return bounds(ratios)


def cell_row(status, detail, unit, summary, gf2_arm, timing, minimum, both_threads):
    medians = summary["medians_ns"] if summary else {}
    arm = summary["denominator_arm"] if summary else None
    kind = summary["denominator_kind"] if summary else None
    if timing == FIRST_USE:
        timing = first_use_kind(unit, gf2_arm)
        if arm is not None and first_use_kind(unit, arm) != timing:
            arm, kind = None, "none"
        medians = {arm: ns for arm, ns in medians.items() if first_use_kind(unit, arm) == timing}
    ref_ns = medians.get(arm)
    gf2_ns = medians.get(gf2_arm)
    runtime_ns = medians.get("gf2-runtime")
    single_call = first_use_arms(unit) if timing == INCLUDING_FIRST_CALL and unit else set()
    fixed_ref_ns = reference_bounds = None
    if timing == LEGACY_SPARSE:
        status = "historical" if status == "measured" else status
    elif minimum is not None and (timing in minimum or (status == "measured" and kind != "none"
                                                        and timing == INCLUDING_FIRST_CALL)):
        winner = minimum[timing]
        arm, ref_ns, kind, reference_bounds = winner.arm, winner.ns, winner.kind, winner.bounds
        fixed_ref_ns = ref_ns
        # Only gf2 is read from this window.
        single_call = {name for name in single_call if name.split("-")[0] == "gf2"}
        if timing == INCLUDING_FIRST_CALL and winner.single_call:
            single_call.add(arm)
    if status == "measured":
        if gf2_ns is None:
            status, detail = "missing", f"{gf2_arm} median missing"
        else:
            status = {"fallback": "fallback", "none": "no-reference"}.get(kind, "measured")
    details = [detail] if detail else []
    paired = status in {"measured", "fallback"}
    if minimum is not None and (paired or fixed_ref_ns is not None):
        details.append("fixed cross-window minimum" if fixed_ref_ns is not None else "same-window reference")
    if paired:
        variants = (minimum[timing].single_reference_variants if fixed_ref_ns is not None
                    else single_reference_variants(unit, medians, timing))
        if variants:
            suffix = f" ({variants} worker variants)" if variants > 1 else ""
            details.append("single eligible reference" + suffix)
    if paired and unit["cell"]["operation"] == "sparse-matmul" and arm.startswith("linbox-sparse-"):
        details.append("weaker output contract (canonicalization after timing)")
    ratio = gf2_ns / ref_ns if paired else None
    pool_arm = gf2_arm + "-pool-worker"
    pool_ns = medians.get(pool_arm)
    pool_ratio = pool_ns / ref_ns if paired and pool_ns is not None else None
    rounds = round_times(unit, timing) if unit and status in {"measured", "fallback", "no-reference", "missing"} else []
    if fixed_ref_ns is None:
        reference_bounds = arm_bounds(rounds, arm)
    if pool_ratio is not None and ratio_band(pool_ratio) != ratio_band(ratio):
        details.append(f"calling threads disagree: {ratio_band(ratio)} from "
                       f"{calling_thread(unit, gf2_arm)}, {ratio_band(pool_ratio)} from pool-worker")
    if not both_threads or timing == LEGACY_SPARSE:
        both = "—"
    elif ratio is None or pool_ratio is None:
        both = "missing"
    else:
        both = "pass" if max(ratio, pool_ratio) <= GATE else "fail"
    for check in unit["checks"] if unit else []:
        outcome = check["outcome"]
        if check["arm"] in {gf2_arm, "gf2-runtime"} and outcome["status"] == "ineligible":
            details.append(f"{check['arm']} {outcome['reason']}")
    return {
        "timing": timing, "first_use_arms": ", ".join(sorted(single_call)),
        "status": status, "detail": ", ".join(details), "gf2_ns": gf2_ns, "ref_ns": ref_ns,
        "ref_arm": arm, "kind": kind, "ratio": ratio, "fixed_reference": fixed_ref_ns is not None,
        "gf2_ns_bounds": arm_bounds(rounds, gf2_arm),
        "ref_ns_bounds": reference_bounds,
        "ratio_bounds": ratio_bounds(rounds, gf2_arm, arm, fixed_ref_ns) if paired else None,
        "thread": calling_thread(unit, gf2_arm) if gf2_ns is not None else "—",
        "pool_ns": pool_ns, "pool_ratio": pool_ratio, "both": both,
        "pool_ratio_bounds": ratio_bounds(rounds, pool_arm, arm, fixed_ref_ns) if pool_ratio is not None else None,
        "runtime_over_const": runtime_ns / gf2_ns if timing != LEGACY_SPARSE and gf2_arm == "gf2" and runtime_ns is not None and gf2_ns else None,
    }


def render(grid_path: Path, log_paths: list[Path], output: Path, dates: tuple[str, str],
           provisional: bool = False, minimum: Path | None = None) -> None:
    grid_json = json.loads(grid_path.read_text(encoding="utf-8"))
    grid, budgets = grid_json["cells"], [b["budget"] for b in grid_json["budgets"]]
    by_workload = {canonical(cell["workload"]): cell["id"] for cell in grid}
    snapshots = [load(path, by_workload, budgets) for path in log_paths]
    campaigns = {s[2] for s in snapshots}
    if len(campaigns) != 1:
        raise RenderError("supply one campaign per render")
    campaign, tower = campaigns.pop()
    cells = presentations(grid, campaign, tower)
    if campaign == "held-out":
        budgets = ["one-core"]
    minima = minimum_readings(minimum, by_workload, budgets) if minimum else None
    labels, windows, rows = [], [], {}
    for index, (label, host, _, both_threads, groups) in enumerate(snapshots):
        labels.append(label)
        last = index == len(snapshots) - 1
        date = dates[1] if last else dates[0] if index == 0 else None
        window = f"{label} · {host}" + (f" · {date}" if date else "")
        use_minimum = minima is not None and (index == 0 or last)
        window += " · cross-window minimum" if use_minimum else " · same-window reference"
        if last and provisional:
            window += " · closure window has not run"
        windows.append(window)
        for cell in cells:
            for budget in budgets:
                key = (cell["source"], budget)
                units = groups.get(key, [])
                status, detail, unit = select(units)
                timing = INCLUDING_FIRST_CALL
                if forward_sparse(cell["workload"]):
                    timing = LEGACY_SPARSE if units and not any("first_use" in u for u in units) else STEADY_STATE
                both = budget == "core-set" and cell["source"] in both_threads
                replacement = minima.get(key, {}) if use_minimum else None
                row = cell_row(status, detail, unit, unit, cell["arm"], timing, replacement, both)
                if unit and "first_use" in unit:
                    row["first_use"] = cell_row(status, detail, unit, unit["first_use"], cell["arm"],
                                                FIRST_USE, replacement, both)
                rows[index, cell["id"], budget] = row
    output.mkdir(parents=True, exist_ok=True)
    if campaign == "frozen":
        for budget in budgets:
            for operation, regime in SERIES:
                fields = series_data(cells, operation, regime, budget, rows, len(labels))
                series_figure(fields, operation, budget, windows, output / f"series-{operation}-{budget}.svg")
            result_figure(cells, [budget], rows, windows, "Frozen grid", output / f"result-{budget}.svg")
    else:
        result_figure(cells, budgets, rows, windows, campaign.capitalize() + " fields", output / f"{campaign}.svg")
    (output / "cells.md").write_text(table(cells, budgets, rows, labels), encoding="utf-8")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--grid", required=True, type=Path, help="matching gfpn-fixture --list-json file")
    parser.add_argument("--reference-minimum", type=Path, help="TSV from gfpn-compare minimum for the baseline and final snapshot")
    parser.add_argument("--out", required=True, type=Path, help="directory for the rendered outputs")
    parser.add_argument("--baseline-date", help="benchmark-window date of the first log")
    parser.add_argument("--now-date", help="benchmark-window date of the last log")
    parser.add_argument("--provisional", action="store_true", help="state that the last log is the current snapshot, not the closure window")
    parser.add_argument("logs", nargs="+", type=Path, help="execution.jsonl files in snapshot order")
    args = parser.parse_args(argv)
    try:
        render(args.grid, args.logs, args.out, (args.baseline_date, args.now_date), args.provisional, args.reference_minimum)
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as exc:
        print(f"gfpn-compare render: {type(exc).__name__}: {exc}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
