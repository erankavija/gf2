#!/usr/bin/env python3
"""Render the result and series figures and a cell table from GF(p^n) execution logs."""

from __future__ import annotations

import argparse
import json
import math
import statistics
import sys
import textwrap
from pathlib import Path
from typing import Any

import matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt  # noqa: E402
import matplotlib.ticker  # noqa: E402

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
UNIT_FIELDS = {
    "cell", "budget", "identity", "checks", "samples", "medians_ns",
    "denominator_arm", "denominator_kind", "ratio", "failure", "complete",
}
DIGESTS = ("driver_sha256", "gf2_sha256", "fixture_sha256", "configuration_sha256")
BASELINE, NOW = "#f47230", "#257de0"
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


def select(units: list[dict[str, Any]]) -> tuple[str, str, dict[str, Any] | None]:
    """Return (status, detail, unit) for the unit records of one snapshot, cell and budget."""
    if not units:
        return "missing", "", None
    identities = sorted({canonical(unit["identity"]) for unit in units})
    if len(identities) > 1:
        digests = ["/".join(str(json.loads(i).get(key))[:12] for key in DIGESTS) for i in identities]
        return "identity-conflict", "driver/gf2/fixture/configuration " + "; ".join(digests), None
    unit = min(units, key=lambda unit: (not unit["complete"], canonical(unit)))
    if unit["failure"] is not None or not unit["complete"]:
        return "failed", unit["failure"] or "incomplete", unit
    if unit["denominator_kind"] == "none" or unit["ratio"] is None:
        return "no-reference", "", unit
    return ("fallback" if unit["denominator_kind"] == "fallback" else "measured"), "", unit


def host_model(run: dict[str, Any]) -> str:
    cpu = ((run["run"].get("identity") or {}).get("host") or {}).get("cpu") or {}
    model = cpu.get("model")
    if not model:
        return "host not recorded"
    return f"{model.removesuffix(' Processor')}" + (f" ({cpu['physical_cores']} cores, {cpu['logical_threads']} threads)" if "physical_cores" in cpu else "")


def load(path: Path, cells: dict[str, str], budgets: list[str]) -> tuple[str, str, dict[tuple[str, str], list[dict[str, Any]]]]:
    labels, hosts, groups = set(), set(), {}
    for record in read_log(path):
        event = record.get("event") if isinstance(record, dict) else None
        if event not in EVENT_FIELDS or set(record) != EVENT_FIELDS[event]:
            raise RenderError(f"{path}: unsupported record {canonical(record)[:160]}")
        if event == "run":
            labels.add(record["snapshot"])
            hosts.add(host_model(record))
            continue
        unit = record["unit"] if event == "unit" else record
        if event == "unit" and (set(unit) - {"pruning"} != UNIT_FIELDS or unit["denominator_kind"] not in {"native", "fallback", "none"}):
            raise RenderError(f"{path}: unsupported unit record {canonical(unit)[:160]}")
        key = (cells.get(canonical(unit["cell"])), unit["budget"])
        if key[0] is None or key[1] not in budgets:
            raise RenderError(f"{path}: record outside the grid: {canonical(unit['cell'])} {unit['budget']}")
        if event == "unit":
            groups.setdefault(key, []).append(unit)
    if len(labels) != 1 or not isinstance(next(iter(labels)), str):
        raise RenderError(f"{path} must contain one run snapshot label")
    if len(hosts) != 1:
        raise RenderError(f"{path} must contain one host")
    return labels.pop(), hosts.pop(), groups


def save(figure: Any, path: Path) -> None:
    figure.savefig(path, format="svg", metadata={"Date": None}, bbox_inches="tight")
    plt.close(figure)


def result_data(grid: list[dict[str, Any]], budget: str, rows: dict, last: int) -> dict[str, Any]:
    """Cells of one budget with a ratio in the first and last snapshot, ordered by baseline speed ascending.

    Speed is the reference median over the gf2 median of the same snapshot: 1 or above is ahead.
    """
    cells = []
    for position, cell in enumerate(grid):
        first, now = rows[(0, cell["id"], budget)], rows[(last, cell["id"], budget)]
        if all(r["ratio"] is not None and r["gf2_ns"] and r["ref_ns"] for r in (first, now)):
            cells.append({"id": cell["id"], "position": position, "baseline": first["ref_ns"] / first["gf2_ns"],
                          "now": now["ref_ns"] / now["gf2_ns"], "fallback": (first["kind"] == "fallback", now["kind"] == "fallback")})
    cells.sort(key=lambda c: (c["baseline"], c["position"]))
    stats = {}
    for key in ("baseline", "now"):
        speeds = [c[key] for c in cells]
        stats[key] = {"behind": sum(v < 1 for v in speeds), "median": statistics.median(speeds) if speeds else None,
                      "slowest": min(speeds) if speeds else None}
    return {"budget": budget, "cells": cells, "omitted": len(grid) - len(cells), "stats": stats,
            "fallback": [sum(c["fallback"][i] for c in cells) for i in (0, 1)]}


def speed_text(value: float) -> str:
    return f"{value:.0f}×" if value >= 100 else f"{value:.1f}×" if value >= 10 else f"{value:.2f}×" if value >= 0.1 else f"{value:.3f}×"


def result_figure(data: dict[str, Any], windows: list[tuple[str, str, str]], provisional: bool, path: Path) -> None:
    """One line chart per budget: gf2 speed relative to the fastest reference of its own window."""
    cells, stats, n = data["cells"], data["stats"], len(data["cells"])
    figure, ax = plt.subplots(figsize=(11.4, 6.2))
    figure.subplots_adjust(left=0.07, right=0.85, top=0.80, bottom=0.17)
    if not cells:
        figure.text(0.5, 0.5, f"No cell of budget {data['budget']} has a ratio in both snapshots.", ha="center")
        return save(figure, path)
    xs = range(1, n + 1)
    speeds = [[c[key] for c in cells] for key in ("baseline", "now")]
    low = 10 ** math.floor(math.log10(min(min(s) for s in speeds)) - 0.01)
    high = 10 ** math.ceil(math.log10(max(max(s) for s in speeds)) + 0.01)
    ax.set_yscale("log")
    ax.set_ylim(low, high)
    ax.set_xlim(1, n)
    ax.axhspan(low, 1, color=BASELINE, alpha=0.06, linewidth=0)
    ax.grid(axis="y", color="#dfe2e8", linewidth=0.6)
    ax.set_axisbelow(True)
    for side in ("top", "right"):
        ax.spines[side].set_visible(False)
    ax.axhline(1, color="#16181d", linewidth=1.5)
    ax.plot(xs, speeds[0], color=BASELINE, linewidth=1.6, solid_joinstyle="round")
    ax.plot(xs, speeds[1], color=NOW, linewidth=1.6, solid_joinstyle="round")
    ax.text(n, 1.04, "faster than the reference", ha="right", va="bottom", color="#5b616e")
    ax.text(n, 0.96, "slower than the reference", ha="right", va="top", color="#5b616e")
    behind = stats["baseline"]["behind"]
    if 0 < behind < n:
        edge = behind + 0.5
        ax.plot([edge, edge], [low, 1], color="#5b616e", linewidth=0.9, linestyle=(0, (3, 4)))
        ax.text(edge - 0.01 * n, low * 1.15, f"{behind} cells behind at baseline", ha="right", va="bottom", color="#5b616e")
        ax.text(edge + 0.01 * n, low * 1.15, f"{n - behind} already ahead", ha="left", va="bottom", color="#5b616e")
    ax.set_xticks(sorted({1, n, *(t for t in range(50, n, 50) if n - t > n // 20)}))
    ax.set_xlabel(f"{n} cells of budget {data['budget']}, ordered from the largest baseline gap to the largest baseline lead")
    ax.set_ylabel("gf2 speed relative to the fastest reference (log)")
    ax.set_yticks([t for t in (10.0 ** e for e in range(-6, 7)) if low <= t <= high], minor=False)
    ax.get_yaxis().set_major_formatter(matplotlib.ticker.FuncFormatter(lambda v, _: f"{v:g}×"))
    ax.yaxis.set_minor_formatter(matplotlib.ticker.NullFormatter())
    labels = sorted(((speeds[1][-1], "gf2 now", NOW, windows[1][1]), (speeds[0][-1], "gf2 baseline", BASELINE, windows[0][1]),
                     (1.0, "Fastest reference", "#16181d", "= 1× on every cell")), reverse=True)
    span, placed = math.log10(high / low), []
    for value, name, color, detail in labels:
        y = math.log10(value)
        y = min(y, placed[-1] - 0.09 * span) if placed else y
        placed.append(y)
        x = n + 0.015 * n
        ax.text(x, 10 ** y, name, va="center", color=color, fontweight="bold", clip_on=False)
        ax.text(x, 10 ** (y - 0.04 * span), detail, va="center", color="#5b616e", clip_on=False)
    head = [(f"{stats['baseline']['behind']} → {stats['now']['behind']}", f"cells behind the fastest reference, of {n}"),
            (f"{speed_text(stats['baseline']['median'])} → {speed_text(stats['now']['median'])}", "median speed relative to the reference"),
            (f"{speed_text(stats['baseline']['slowest'])} → {speed_text(stats['now']['slowest'])}", "slowest cell relative to the reference")]
    for i, (big, small) in enumerate(head):
        figure.text(0.07 + 0.30 * i, 0.93, big, fontsize=17, fontweight="bold", va="center")
        figure.text(0.07 + 0.30 * i, 0.885, small, fontsize=8, color="#5b616e", va="center")
    note = (window_note(windows, provisional) + f" Denominator is a fallback reference in {data['fallback'][0]} cells at baseline and {data['fallback'][1]} now"
            f"{'; ' + str(data['omitted']) + ' grid cells without a ratio in both snapshots are omitted' if data['omitted'] else ''}.")
    figure.text(0.07, 0.03, "\n".join(textwrap.fill(line, 175) for line in note.split("\n")), fontsize=7.5, color="#5b616e", va="bottom")
    save(figure, path)


def series_data(grid: list[dict[str, Any]], operation: str, regime: str, budget: str, rows: dict, last: int) -> dict[str, Any]:
    """Square cells of one operation and regime, per field in grid order, with their baseline and now speeds.

    A point needs a ratio in the first and last snapshot; cells lacking one are counted in `omitted`.
    """
    fields: dict[str, list[dict[str, Any]]] = {}
    omitted = 0
    for cell in grid:
        w = cell["workload"]
        if w["operation"] != operation or w["regime"] != regime or w["rows"] != w["cols"]:
            continue
        first, now = rows[(0, cell["id"], budget)], rows[(last, cell["id"], budget)]
        if not all(r["ratio"] is not None and r["gf2_ns"] and r["ref_ns"] for r in (first, now)):
            omitted += 1
            continue
        fields.setdefault(w["field"], []).append({
            "order": w["rows"], "cell": cell["id"], "baseline": first["ref_ns"] / first["gf2_ns"], "now": now["ref_ns"] / now["gf2_ns"],
            "reference": 1.0, "fallback": (first["kind"] == "fallback", now["kind"] == "fallback")})
    for points in fields.values():
        points.sort(key=lambda p: p["order"])
    points = [p for ps in fields.values() for p in ps]
    return {"operation": operation, "budget": budget, "fields": fields, "omitted": omitted,
            "orders": sorted({p["order"] for p in points}), "fallback": [sum(p["fallback"][i] for p in points) for i in (0, 1)]}


def window_note(windows: list[tuple[str, str, str]], provisional: bool) -> str:
    (base_label, base_date, host), (now_label, now_date, now_host) = windows
    now_state = f"snapshot {now_label}, window of {now_date}" + ("; current snapshot, the closure window has not run" if provisional else "")
    hosts = host if host == now_host else f"{host} (baseline), {now_host} (now)"
    return (f"Baseline: snapshot {base_label}, window of {base_date}. Now: {now_state}. Host: {hosts}.\n"
            "Each gf2 line is divided by its own window's fastest reference, so the reference build can differ between the lines.")


def series_figure(data: dict[str, Any], windows: list[tuple[str, str, str]], provisional: bool, path: Path) -> None:
    """A row of one panel per field on one shared log axis: speed relative to the fastest reference against matrix order."""
    fields, orders = data["fields"], data["orders"]
    if not fields:
        figure = plt.figure(figsize=(6, 1))
        figure.text(0.02, 0.5, f"No {data['operation']} cell of budget {data['budget']} has a ratio in both snapshots.")
        return save(figure, path)
    figure, axes = plt.subplots(1, len(fields), figsize=(11.4, 4.9), sharey=True, squeeze=False)
    figure.subplots_adjust(left=0.07, right=0.99, top=0.84, bottom=0.30, wspace=0.08)
    speeds = [p[k] for ps in fields.values() for p in ps for k in ("baseline", "now", "reference")]
    low = 10 ** math.floor(math.log10(min(speeds)) - 0.05)
    high = 10 ** math.ceil(math.log10(max(speeds)) + 0.05)
    position = {order: i for i, order in enumerate(orders)}
    for ax, (field, points) in zip(axes[0], fields.items()):
        ax.set_yscale("log")
        ax.set_ylim(low, high)
        ax.set_xlim(-0.4, len(orders) - 0.6)
        ax.set_xticks(range(len(orders)), [str(o) for o in orders])
        ax.set_title(field, fontsize=9, fontweight="bold", family="DejaVu Sans Mono")
        ax.grid(axis="y", color="#dfe2e8", linewidth=0.6)
        ax.set_axisbelow(True)
        ax.axhspan(low, 1, color=BASELINE, alpha=0.06, linewidth=0)
        xs = [position[p["order"]] for p in points]
        for key, color, width, size in (("reference", "#16181d", 1.5, 3), ("baseline", BASELINE, 1.6, 4), ("now", NOW, 1.6, 4)):
            ax.plot(xs, [p[key] for p in points], "-o", color=color, linewidth=width, markersize=size, markeredgecolor="white", markeredgewidth=0.6)
    axes[0, 0].yaxis.set_major_formatter(matplotlib.ticker.FuncFormatter(lambda v, _: f"{v:g}×"))
    axes[0, 0].yaxis.set_minor_formatter(matplotlib.ticker.NullFormatter())
    axes[0, 0].set_ylabel("speed relative to the fastest reference (log)")
    figure.text(0.53, 0.225, f"matrix order n ({data['operation']}, budget {data['budget']})", ha="center", fontsize=8)
    for i, (name, color) in enumerate((("gf2 now", NOW), ("gf2 baseline", BASELINE), ("Fastest reference", "#16181d"))):
        figure.text(0.07 + 0.16 * i, 0.93, "━ " + name, color=color, fontsize=9, fontweight="bold", va="center")
    note = (window_note(windows, provisional) + f"\nDenominator is a fallback reference at {data['fallback'][0]} points at baseline and {data['fallback'][1]} now"
            + (f"; {data['omitted']} cells without a ratio in both snapshots are omitted" if data["omitted"] else "")
            + ".\nRow echelon form is left out: its cells do not form a series over the matrix order.")
    figure.text(0.07, 0.03, "\n".join(textwrap.fill(line, 175) for line in note.split("\n")), fontsize=7.5, color="#5b616e", va="bottom")
    save(figure, path)


def table(grid: list[dict[str, Any]], budgets: list[str], rows: dict, labels: list[str]) -> str:
    lines = [
        "| Input | Snapshot | Cell | Budget | Status | gf2 median (ns) | Reference median (ns) | Ratio | Reference configuration | Denominator kind | Runtime / const | Detail |",
        "|---:|---|---|---|---|---:|---:|---:|---|---|---:|---|",
    ]
    fixed = lambda value, places: "—" if value is None else f"{value:.{places}f}"
    for (index, cell, budget), row in rows.items():
        values = (str(index + 1), labels[index], cell, budget, row["status"], fixed(row["gf2_ns"], 3), fixed(row["ref_ns"], 3),
                  fixed(row["ratio"], 4), row["ref_arm"] or "—", row["kind"] or "—",
                  fixed(row["runtime_over_const"], 4), row["detail"] or "—")
        lines.append("| " + " | ".join(v.replace("|", "\\|") for v in values) + " |")
    return "\n".join(lines) + "\n"


def render(grid_path: Path, log_paths: list[Path], output: Path, dates: tuple[str, str], provisional: bool = False) -> None:
    if len(log_paths) < 2:
        raise RenderError("at least two snapshot logs are required")
    grid_json = json.loads(grid_path.read_text(encoding="utf-8"))
    grid, budgets = grid_json["cells"], [b["budget"] for b in grid_json["budgets"]]
    by_workload = {canonical(cell["workload"]): cell["id"] for cell in grid}
    labels, hosts, rows = [], [], {}
    for index, path in enumerate(log_paths):
        label, host, groups = load(path, by_workload, budgets)
        labels.append(label)
        hosts.append(host)
        for cell in grid:
            for budget in budgets:
                status, detail, unit = select(groups.get((cell["id"], budget), []))
                medians = unit["medians_ns"] if unit else {}
                arm = unit["denominator_arm"] if unit else None
                gf2_ns = medians.get("gf2")
                runtime_ns = medians.get("gf2-runtime")
                details = [detail] if detail else []
                for check in unit["checks"] if unit else []:
                    outcome = check["outcome"]
                    if check["arm"] in {"gf2", "gf2-runtime"} and outcome["status"] == "ineligible":
                        details.append(f"{check['arm']} {outcome['reason']}")
                rows[(index, cell["id"], budget)] = {
                    "status": status, "detail": ", ".join(details), "gf2_ns": gf2_ns, "ref_ns": medians.get(arm),
                    "ref_arm": arm, "kind": unit["denominator_kind"] if unit else None,
                    "ratio": unit["ratio"] if status in {"measured", "fallback"} else None,
                    "runtime_over_const": runtime_ns / gf2_ns if runtime_ns is not None and gf2_ns else None,
                }
    output.mkdir(parents=True, exist_ok=True)
    windows = [(labels[0], dates[0], hosts[0]), (labels[-1], dates[1], hosts[-1])]
    for budget in budgets:
        for operation, regime in SERIES:
            series_figure(series_data(grid, operation, regime, budget, rows, len(labels) - 1), windows, provisional, output / f"series-{operation}-{budget}.svg")
        result_figure(result_data(grid, budget, rows, len(labels) - 1), windows, provisional, output / f"result-{budget}.svg")
    (output / "cells.md").write_text(table(grid, budgets, rows, labels), encoding="utf-8")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--grid", required=True, type=Path, help="frozen gfpn-fixture --list-json file")
    parser.add_argument("--out", required=True, type=Path, help="directory for the rendered outputs")
    parser.add_argument("--baseline-date", required=True, help="benchmark-window date of the first log")
    parser.add_argument("--now-date", required=True, help="benchmark-window date of the last log")
    parser.add_argument("--provisional", action="store_true", help="state that the last log is the current snapshot, not the closure window")
    parser.add_argument("logs", nargs="+", type=Path, help="execution.jsonl files in snapshot order")
    args = parser.parse_args(argv)
    try:
        render(args.grid, args.logs, args.out, (args.baseline_date, args.now_date), args.provisional)
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as exc:
        print(f"gfpn-compare render: {type(exc).__name__}: {exc}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
