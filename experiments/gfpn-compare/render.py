#!/usr/bin/env python3
"""Render deterministic figures and a cell table from paired GF(p^n) execution logs."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any

import matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt  # noqa: E402
from matplotlib import transforms  # noqa: E402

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
STATUSES = ("measured", "fallback", "no-reference", "failed", "identity-conflict", "missing")
DIGESTS = ("driver_sha256", "gf2_sha256", "fixture_sha256", "configuration_sha256")
LOW, HIGH = 0.25, 16.0
COLORS = ("#2878b5", "#d97706", "#7a5af8", "#039855", "#c11574", "#475467")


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


def load(path: Path, cells: dict[str, str], budgets: list[str]) -> tuple[str, dict[tuple[str, str], list[dict[str, Any]]]]:
    labels, groups = set(), {}
    for record in read_log(path):
        event = record.get("event") if isinstance(record, dict) else None
        if event not in EVENT_FIELDS or set(record) != EVENT_FIELDS[event]:
            raise RenderError(f"{path}: unsupported record {canonical(record)[:160]}")
        if event == "run":
            labels.add(record["snapshot"])
            continue
        unit = record["unit"] if event == "unit" else record
        if event == "unit" and (set(unit) != UNIT_FIELDS or unit["denominator_kind"] not in {"native", "fallback", "none"}):
            raise RenderError(f"{path}: unsupported unit record {canonical(unit)[:160]}")
        key = (cells.get(canonical(unit["cell"])), unit["budget"])
        if key[0] is None or key[1] not in budgets:
            raise RenderError(f"{path}: record outside the grid: {canonical(unit['cell'])} {unit['budget']}")
        if event == "unit":
            groups.setdefault(key, []).append(unit)
    if len(labels) != 1 or not isinstance(next(iter(labels)), str):
        raise RenderError(f"{path} must contain one run snapshot label")
    return labels.pop(), groups


def work(workload: dict[str, Any]) -> float | None:
    m, n, operation, regime = workload["rows"], workload["cols"], workload["operation"], workload["regime"]
    if operation == "gemm":
        return 2.0 * m * n * n
    if operation in {"ple", "charpoly"}:
        return float(max(m, n)) ** 3
    if operation == "rref":
        rank = regime.get("rank") if isinstance(regime, dict) else None
        return float(m * n * (rank if isinstance(rank, int) else min(m, n)))
    return None


def order(workload: dict[str, Any]) -> int:
    return workload["cols"] if workload["operation"] == "rref" else max(workload["rows"], workload["cols"])


def save(figure: Any, path: Path) -> None:
    figure.savefig(path, format="svg", metadata={"Date": None}, bbox_inches="tight")
    plt.close(figure)


def ratio_figure(grid: list[dict[str, Any]], budgets: list[str], rows: dict, labels: list[str], path: Path) -> None:
    operations = list(dict.fromkeys(cell["workload"]["operation"] for cell in grid))
    groups = {op: [(c, b) for c in grid if c["workload"]["operation"] == op for b in budgets] for op in operations}
    sizes = [len(groups[op]) for op in operations]
    figure, axes = plt.subplots(len(operations), 1, figsize=(9, 0.9 + 0.4 * sum(sizes) + 0.5 * len(operations)),
                                gridspec_kw={"height_ratios": sizes}, squeeze=False)
    last = len(labels) - 1
    for ax, op in zip(axes[:, 0], operations):
        ax.set_xscale("log")
        ax.set_xlim(LOW / 1.25, HIGH * 1.25)
        ax.set_xticks([0.25, 0.5, 1, 1.5, 2, 4, 8, 16], ["0.25", "0.5", "1", "1.5", "2", "4", "8", "16"])
        ax.axvline(1.0, color="#159447", linestyle="--", linewidth=1)
        ax.axvline(1.5, color="#c2410c", linestyle="--", linewidth=1)
        ax.set_ylim(len(groups[op]) - 0.5, -0.5)
        ax.set_yticks(range(len(groups[op])), [f"{c['id'].split('/', 2)[2]} · {c['workload']['field']} · {b}" for c, b in groups[op]])
        ax.set_title(op, loc="right", fontweight="bold")
        for y, (cell, budget) in enumerate(groups[op]):
            for index, dy in ((0, -0.18), (last, 0.18)):
                row = rows[(index, cell["id"], budget)]
                ratio = row["ratio"]
                if ratio is None:
                    text = row["status"] + (f": {row['detail'][:60]}" if row["status"] == "failed" else "")
                    ax.text(LOW / 1.2, y + dy, text, fontsize=6, va="center", color=COLORS[min(index, 1)])
                    continue
                shown = min(max(ratio, LOW), HIGH)
                marker = "<" if ratio < LOW else ">" if ratio > HIGH else "D" if row["status"] == "fallback" else "o"
                ax.plot([shown], [y + dy], marker=marker, color=COLORS[min(index, 1)], markersize=4)
                if shown != ratio:
                    ax.annotate(f"{ratio:.2f}" + (" fallback" if row["status"] == "fallback" else ""), (shown, y + dy), xytext=(-6 if ratio > HIGH else 6, 0),
                                textcoords="offset points", ha="right" if ratio > HIGH else "left", va="center", fontsize=6)
    top = axes[0, 0]
    for index, name in ((0, "baseline"), (last, "closure")):
        top.plot([], [], "o", color=COLORS[min(index, 1)], label=f"{name}: {index + 1} {labels[index]}")
    top.plot([], [], "D", color="grey", label="fallback denominator")
    top.plot([], [], ">", color="grey", label="outside 0.25–16, true value shown")
    top.legend(loc="lower left", bbox_to_anchor=(0, 1), ncol=4, frameon=False)
    top.annotate("GF(pⁿ) ratio of gf2 to the fastest correct reference (parity 1.0, contract 1.5)", (0, 1),
                 xycoords="axes fraction", xytext=(0, 24), textcoords="offset points", fontsize=9)
    save(figure, path)


def throughput_figure(grid: list[dict[str, Any]], budgets: list[str], rows: dict, labels: list[str], path: Path) -> None:
    panels = []
    for field in dict.fromkeys(cell["workload"]["field"] for cell in grid):
        for op in dict.fromkeys(cell["workload"]["operation"] for cell in grid):
            cells = [c for c in grid if c["workload"]["field"] == field and c["workload"]["operation"] == op]
            if cells and work(cells[0]["workload"]) is not None and len({order(c["workload"]) for c in cells}) > 1:
                panels += [(field, op, budget, cells) for budget in budgets]
    if not panels:
        figure = plt.figure(figsize=(6, 1))
        figure.text(0.02, 0.5, "No operation with a work model has several matrix orders in this grid.")
        return save(figure, path)
    columns = min(4, len(panels))
    count = -(-len(panels) // columns)
    figure, axes = plt.subplots(count, columns, figsize=(4 * columns, 3 * count), squeeze=False)
    for ax in axes.flat[len(panels):]:
        ax.set_visible(False)
    for ax, (field, op, budget, cells) in zip(axes.flat, panels):
        orders = sorted({order(c["workload"]) for c in cells})
        ax.set_xscale("log", base=2)
        ax.set_xticks(orders, [str(o) for o in orders])
        ax.set_xlim(orders[0] / 1.3, orders[-1] * 1.3)
        ax.set_title(f"{field} · {op} · {budget}", fontsize=7)
        ax.set_xlabel("columns n" if op == "rref" else "matrix order")
        notes: dict[int, list[str]] = {}
        plotted = False
        for index, label in enumerate(labels):
            envelope: dict[int, float] = {}
            for cell in cells:
                row = rows[(index, cell["id"], budget)]
                x, scale = order(cell["workload"]), work(cell["workload"]) * 1e9
                if row["gf2_ns"]:
                    ax.plot([x], [scale / row["gf2_ns"]], "D" if row["status"] == "fallback" else "o", color=COLORS[index % 6])
                    plotted = True
                if row["status"] not in {"measured", "fallback"}:
                    notes.setdefault(x, []).append(f"{index + 1}: {row['status']}")
                if row["ref_ns"]:
                    envelope[x] = max(envelope.get(x, 0.0), scale / row["ref_ns"])
            if envelope:
                xs = sorted(envelope)
                ax.plot(xs, [envelope[x] for x in xs], "--", marker=".", color=COLORS[index % 6], linewidth=1)
                plotted = True
        if plotted:
            ax.set_yscale("log")
        ax.set_ylabel("work model ops/s")
        blend = transforms.blended_transform_factory(ax.transData, ax.transAxes)
        for x, lines in notes.items():
            align = "left" if x == orders[0] else "right" if x == orders[-1] else "center"
            ax.text(x, 0.03, "\n".join(dict.fromkeys(lines)), transform=blend, fontsize=5, ha=align, va="bottom", color="#475467")
    handles = [plt.Line2D([], [], marker="o", color=COLORS[i % 6], label=f"gf2 {i + 1} {label}") for i, label in enumerate(labels)]
    handles.append(plt.Line2D([], [], linestyle="--", color="grey", label="same-snapshot reference envelope"))
    figure.legend(handles=handles, loc="upper left", ncol=len(handles), frameon=False)
    figure.tight_layout(rect=(0, 0, 1, 0.96))
    save(figure, path)


def progress_figure(grid: list[dict[str, Any]], budgets: list[str], rows: dict, labels: list[str], path: Path) -> None:
    total = len(grid) * len(budgets)
    figure, ax = plt.subplots(figsize=(max(5, 2.5 * len(labels)), 4))
    xs = range(len(labels))
    ratios = [[r["ratio"] for (i, _, _), r in rows.items() if i == index and r["ratio"] is not None] for index in xs]
    for limit, color in ((1.0, "#159447"), (1.5, "#2878b5")):
        ax.plot(xs, [sum(r <= limit for r in rs) for rs in ratios], "o-", color=color, label=f"≤ {limit}")
    for x, rs in zip(xs, ratios):
        ax.annotate(f"worst {max(rs):.2f}" if rs else "worst —", (x, total), xytext=(0, -12), textcoords="offset points", ha="center")
    ticks = []
    for index, label in enumerate(labels):
        counts = [sum(r["status"] == s for (i, _, _), r in rows.items() if i == index) for s in STATUSES]
        ticks.append(f"{index + 1} {label}\n" + "\n".join(f"{s} {c}" for s, c in zip(STATUSES, counts) if c))
    ax.set_xticks(list(xs), ticks, fontsize=6)
    ax.set_xlim(-0.5, len(labels) - 0.5)
    ax.set_ylim(0, total * 1.12)
    ax.set_ylabel(f"cells out of {total}")
    ax.legend(loc="lower right", frameon=False)
    ax.set_title("GF(pⁿ) comparison progress", loc="left")
    save(figure, path)


def table(grid: list[dict[str, Any]], budgets: list[str], rows: dict, labels: list[str]) -> str:
    lines = [
        "| Input | Snapshot | Cell | Budget | Status | gf2 median (ns) | Reference median (ns) | Ratio | Reference configuration | Denominator kind | Detail |",
        "|---:|---|---|---|---|---:|---:|---:|---|---|---|",
    ]
    fixed = lambda value, places: "—" if value is None else f"{value:.{places}f}"
    for (index, cell, budget), row in rows.items():
        values = (str(index + 1), labels[index], cell, budget, row["status"], fixed(row["gf2_ns"], 3), fixed(row["ref_ns"], 3),
                  fixed(row["ratio"], 4), row["ref_arm"] or "—", row["kind"] or "—", row["detail"] or "—")
        lines.append("| " + " | ".join(v.replace("|", "\\|") for v in values) + " |")
    return "\n".join(lines) + "\n"


def render(grid_path: Path, log_paths: list[Path], output: Path) -> None:
    if len(log_paths) < 2:
        raise RenderError("at least two snapshot logs are required")
    grid_json = json.loads(grid_path.read_text(encoding="utf-8"))
    grid, budgets = grid_json["cells"], [b["budget"] for b in grid_json["budgets"]]
    by_workload = {canonical(cell["workload"]): cell["id"] for cell in grid}
    labels, rows = [], {}
    for index, path in enumerate(log_paths):
        label, groups = load(path, by_workload, budgets)
        labels.append(label)
        for cell in grid:
            for budget in budgets:
                status, detail, unit = select(groups.get((cell["id"], budget), []))
                medians = unit["medians_ns"] if unit else {}
                arm = unit["denominator_arm"] if unit else None
                rows[(index, cell["id"], budget)] = {
                    "status": status, "detail": detail, "gf2_ns": medians.get("gf2"), "ref_ns": medians.get(arm),
                    "ref_arm": arm, "kind": unit["denominator_kind"] if unit else None,
                    "ratio": unit["ratio"] if status in {"measured", "fallback"} else None,
                }
    output.mkdir(parents=True, exist_ok=True)
    ratio_figure(grid, budgets, rows, labels, output / "ratio.svg")
    throughput_figure(grid, budgets, rows, labels, output / "throughput.svg")
    progress_figure(grid, budgets, rows, labels, output / "progress.svg")
    (output / "cells.md").write_text(table(grid, budgets, rows, labels), encoding="utf-8")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--grid", required=True, type=Path, help="frozen gfpn-fixture --list-json file")
    parser.add_argument("--out", required=True, type=Path, help="directory for the four rendered outputs")
    parser.add_argument("logs", nargs="+", type=Path, help="execution.jsonl files in snapshot order")
    args = parser.parse_args(argv)
    try:
        render(args.grid, args.logs, args.out)
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as exc:
        print(f"gfpn-compare render: {type(exc).__name__}: {exc}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
