#!/usr/bin/env python3
"""Render deterministic SVG summaries of paired GF(p^n) execution logs."""

from __future__ import annotations

import argparse
import html
import json
import math
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Any


class RenderError(ValueError):
    """An input log or frozen grid does not satisfy the renderer contract."""


STATUSES = (
    "measured",
    "fallback",
    "no-reference",
    "failed (wrong-output)",
    "failed (timeout)",
    "failed (other)",
    "interrupted",
    "identity-conflict",
    "missing",
)
_TIMEOUT_TOKENS = ("timeout", "timed out", "deadline")


@dataclass(frozen=True)
class Entry:
    status: str
    ratio: float | None
    unit: dict[str, Any] | None
    identities: tuple[dict[str, Any], ...] = ()


@dataclass(frozen=True, eq=False)
class Snapshot:
    label: str
    entries: dict[tuple[str, str], Entry]


def _read_json(path: Path) -> Any:
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except OSError as exc:
        raise RenderError(f"cannot read {path}: {exc}") from exc
    except json.JSONDecodeError as exc:
        raise RenderError(f"invalid JSON in {path}: {exc}") from exc


class _IncompleteJson(Exception):
    pass


class _InvalidJson(Exception):
    pass


class _JsonPrefix:
    """Recognize JSON prefixes so torn appends match serde_json's EOF handling."""

    def __init__(self, text: str) -> None:
        self.text = text
        self.index = 0

    def _space(self) -> None:
        while self.index < len(self.text) and self.text[self.index] in " \t\r\n":
            self.index += 1

    def _string(self) -> None:
        self.index += 1
        while self.index < len(self.text):
            char = self.text[self.index]
            self.index += 1
            if char == '"':
                return
            if ord(char) < 0x20:
                raise _InvalidJson
            if char != "\\":
                continue
            if self.index == len(self.text):
                raise _IncompleteJson
            escape = self.text[self.index]
            self.index += 1
            if escape == "u":
                for _ in range(4):
                    if self.index == len(self.text):
                        raise _IncompleteJson
                    if self.text[self.index] not in "0123456789abcdefABCDEF":
                        raise _InvalidJson
                    self.index += 1
            elif escape not in '"\\/bfnrt':
                raise _InvalidJson
        raise _IncompleteJson

    def _number(self) -> None:
        if self.text[self.index] == "-":
            self.index += 1
            if self.index == len(self.text):
                raise _IncompleteJson
            if not self.text[self.index].isdigit() or self.text[self.index] not in "0123456789":
                raise _InvalidJson
        if self.text[self.index] == "0":
            self.index += 1
        else:
            if self.text[self.index] not in "123456789":
                raise _InvalidJson
            while self.index < len(self.text) and self.text[self.index] in "0123456789":
                self.index += 1
        if self.index < len(self.text) and self.text[self.index] == ".":
            self.index += 1
            if self.index == len(self.text):
                raise _IncompleteJson
            if self.text[self.index] not in "0123456789":
                raise _InvalidJson
            while self.index < len(self.text) and self.text[self.index] in "0123456789":
                self.index += 1
        if self.index < len(self.text) and self.text[self.index] in "eE":
            self.index += 1
            if self.index < len(self.text) and self.text[self.index] in "+-":
                self.index += 1
            if self.index == len(self.text):
                raise _IncompleteJson
            if self.text[self.index] not in "0123456789":
                raise _InvalidJson
            while self.index < len(self.text) and self.text[self.index] in "0123456789":
                self.index += 1

    def _literal(self, literal: str) -> None:
        for char in literal:
            if self.index == len(self.text):
                raise _IncompleteJson
            if self.text[self.index] != char:
                raise _InvalidJson
            self.index += 1

    def _value(self, depth: int = 0) -> None:
        if depth > 256:
            raise _InvalidJson
        self._space()
        if self.index == len(self.text):
            raise _IncompleteJson
        char = self.text[self.index]
        if char == '"':
            self._string()
        elif char == "{":
            self.index += 1
            self._space()
            if self.index == len(self.text):
                raise _IncompleteJson
            if self.text[self.index] == "}":
                self.index += 1
                return
            while True:
                if self.text[self.index] != '"':
                    raise _InvalidJson
                self._string()
                self._space()
                if self.index == len(self.text):
                    raise _IncompleteJson
                if self.text[self.index] != ":":
                    raise _InvalidJson
                self.index += 1
                self._value(depth + 1)
                self._space()
                if self.index == len(self.text):
                    raise _IncompleteJson
                delimiter = self.text[self.index]
                self.index += 1
                if delimiter == "}":
                    return
                if delimiter != ",":
                    raise _InvalidJson
                self._space()
                if self.index == len(self.text):
                    raise _IncompleteJson
        elif char == "[":
            self.index += 1
            self._space()
            if self.index == len(self.text):
                raise _IncompleteJson
            if self.text[self.index] == "]":
                self.index += 1
                return
            while True:
                self._value(depth + 1)
                self._space()
                if self.index == len(self.text):
                    raise _IncompleteJson
                delimiter = self.text[self.index]
                self.index += 1
                if delimiter == "]":
                    return
                if delimiter != ",":
                    raise _InvalidJson
                self._space()
                if self.index == len(self.text):
                    raise _IncompleteJson
        elif char == "t":
            self._literal("true")
        elif char == "f":
            self._literal("false")
        elif char == "n":
            self._literal("null")
        elif char == "-" or char in "0123456789":
            self._number()
        else:
            raise _InvalidJson

    def incomplete(self) -> bool:
        try:
            self._value()
            self._space()
            if self.index != len(self.text):
                raise _InvalidJson
        except _IncompleteJson:
            return True
        except _InvalidJson:
            return False
        return False


def _reject_constant(token: str) -> None:
    raise ValueError(f"non-standard JSON constant {token}")


def _read_log(path: Path) -> list[dict[str, Any]]:
    try:
        raw = path.read_bytes()
    except OSError as exc:
        raise RenderError(f"cannot read {path}: {exc}") from exc
    records: list[dict[str, Any]] = []
    for index, line in enumerate(raw.split(b"\n"), start=1):
        if not line:
            continue
        try:
            text = line.decode("utf-8")
        except UnicodeDecodeError as exc:
            if exc.reason == "unexpected end of data" and exc.end == len(line):
                prefix = line[: exc.start].decode("utf-8")
                if _JsonPrefix(prefix + "x").incomplete():
                    continue
            raise RenderError(f"invalid JSON record in {path} on line {index}: {exc}") from exc
        try:
            value = json.loads(text, parse_constant=_reject_constant)
        except json.JSONDecodeError as exc:
            if _JsonPrefix(text).incomplete():
                continue
            raise RenderError(f"invalid JSON record in {path} on line {index}: {exc}") from exc
        except ValueError as exc:
            raise RenderError(f"invalid JSON record in {path} on line {index}: {exc}") from exc
        if not isinstance(value, dict):
            raise RenderError(f"record in {path} on line {index} must be an object")
        records.append(value)
    return records


def _require_fields(value: Any, fields: tuple[str, ...], context: str) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise RenderError(f"{context} must be an object")
    missing = [field for field in fields if field not in value]
    if missing:
        raise RenderError(f"{context} lacks {', '.join(missing)}")
    return value


def _validate_event(record: dict[str, Any], path: Path) -> None:
    event = record.get("event")
    context = f"{event!r} record in {path}"
    if event == "run":
        _require_fields(record, ("snapshot", "mode", "budgets", "deadline_s", "run", "identity", "configuration"), context)
        if (
            not isinstance(record["snapshot"], str)
            or not isinstance(record["mode"], str)
            or record["mode"] not in {"indication", "window"}
            or not isinstance(record["budgets"], list)
            or isinstance(record["deadline_s"], bool)
            or not isinstance(record["deadline_s"], int)
            or not isinstance(record["run"], dict)
            or not isinstance(record["identity"], dict)
        ):
            raise RenderError(f"{context} has an invalid snapshot or run header")
    elif event == "check":
        _require_fields(record, ("cell", "budget", "check"), context)
        check = _require_fields(record["check"], ("arm", "outcome"), f"check in {path}")
        outcome = _require_fields(check["outcome"], ("status",), f"check outcome in {path}")
        if not isinstance(outcome["status"], str) or outcome["status"] not in {"eligible", "ineligible", "failed", "mismatch"}:
            raise RenderError(f"{context} has an unknown check status")
        required = {"ineligible": "reason", "failed": "reason", "mismatch": "location"}.get(outcome["status"])
        if required is not None and not isinstance(outcome.get(required), str):
            raise RenderError(f"{context} check outcome lacks {required}")
        if not isinstance(check["arm"], str):
            raise RenderError(f"{context} check arm must be a string")
    elif event == "sample":
        _require_fields(record, ("cell", "budget", "sample"), context)
        sample = _require_fields(
            record["sample"],
            ("round", "position", "arm", "calls", "total_ns", "ns_per_call"),
            f"sample in {path}",
        )
        if not isinstance(sample["arm"], str):
            raise RenderError(f"{context} sample arm must be a string")
    elif event == "unit":
        _require_fields(record, ("unit",), context)
        unit = _require_fields(
            record["unit"],
            ("cell", "budget", "identity", "checks", "samples", "medians_ns", "denominator_arm", "denominator_kind", "ratio", "failure", "complete"),
            f"unit in {path}",
        )
        if (
            not isinstance(unit["identity"], dict)
            or not isinstance(unit["checks"], list)
            or not isinstance(unit["samples"], list)
            or not isinstance(unit["medians_ns"], dict)
            or not isinstance(unit["denominator_kind"], str)
            or unit["denominator_kind"] not in {"native", "fallback", "none"}
            or (unit["denominator_arm"] is not None and not isinstance(unit["denominator_arm"], str))
            or (unit["failure"] is not None and not isinstance(unit["failure"], str))
            or not isinstance(unit["complete"], bool)
        ):
            raise RenderError(f"{context} has invalid unit fields")
    elif event == "reuse":
        reuse = _require_fields(record, ("cell", "budget", "identity"), context)
        if not isinstance(reuse["identity"], dict):
            raise RenderError(f"{context} identity must be an object")
    else:
        raise RenderError(f"{path} contains unknown execution event {event!r}")


def _cell_budget(cell: Any, budget: Any, cell_ids: set[str], budgets: set[str], path: Path) -> tuple[str, str]:
    cell_id = _cell_id(cell)
    if cell_id not in cell_ids:
        raise RenderError(f"{path} contains cell outside the supplied grid: {cell_id}")
    if not isinstance(budget, str) or budget not in budgets:
        raise RenderError(f"{path} contains budget outside the supplied grid: {budget}")
    return cell_id, budget


def _regime_suffix(regime: Any) -> str:
    if regime == "dense-random":
        return ""
    if regime == "full-rank":
        return "-full-rank"
    if isinstance(regime, dict) and len(regime) == 1:
        name, value = next(iter(regime.items()))
        if name == "rank" and isinstance(value, int):
            return f"-r{value}"
        if name == "row-weight" and isinstance(value, int):
            return f"-w{value}"
    if regime == "degree8":
        return "-degree8"
    raise RenderError(f"unsupported cell regime {regime!r}")


def _cell_id(cell: Any) -> str:
    if not isinstance(cell, dict):
        raise RenderError("event cell must be an object")
    field = cell.get("field")
    operation = cell.get("operation")
    rows = cell.get("rows")
    cols = cell.get("cols")
    if not isinstance(field, str) or not isinstance(operation, str):
        raise RenderError("event cell needs string field and operation")
    if not isinstance(rows, int) or not isinstance(cols, int):
        raise RenderError("event cell needs integer rows and cols")
    shape = f"n{rows}" if rows == cols else f"m{rows}-n{cols}"
    return f"{field}/{operation}/{shape}{_regime_suffix(cell.get('regime'))}"


def _grid(path: Path) -> tuple[list[dict[str, Any]], list[str]]:
    value = _read_json(path)
    if not isinstance(value, dict) or not isinstance(value.get("cells"), list):
        raise RenderError("grid must be --list-json output with a cells array")
    raw_budgets = value.get("budgets")
    if not isinstance(raw_budgets, list):
        raise RenderError("grid must contain a budgets array")
    budgets: list[str] = []
    for item in raw_budgets:
        if not isinstance(item, dict) or not isinstance(item.get("budget"), str):
            raise RenderError("each grid budget needs a string budget member")
        budget = item["budget"]
        if budget in budgets:
            raise RenderError(f"duplicate grid budget {budget}")
        budgets.append(budget)
    cells = value["cells"]
    ids: set[str] = set()
    for cell in cells:
        if not isinstance(cell, dict) or not isinstance(cell.get("id"), str):
            raise RenderError("each grid cell needs an id")
        workload = cell.get("workload")
        if not isinstance(workload, dict):
            raise RenderError(f"grid cell {cell['id']} needs a workload")
        for key in ("field", "operation", "rows", "cols", "regime"):
            if key not in workload:
                raise RenderError(f"grid cell {cell['id']} workload lacks {key}")
        if _cell_id(workload) != cell["id"]:
            raise RenderError(f"grid cell id does not match its workload: {cell['id']}")
        if cell["id"] in ids:
            raise RenderError(f"duplicate grid cell {cell['id']}")
        ids.add(cell["id"])
    if not cells or not budgets:
        raise RenderError("grid cells and budgets must be non-empty")
    return cells, budgets


def _canonical(value: Any) -> str:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def _finite_number(value: Any) -> float | None:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    number = float(value)
    return number if math.isfinite(number) else None


def _failure_status(failure: str, checks: list[Any], default: str) -> str:
    gf2 = [
        check["outcome"]
        for check in checks
        if isinstance(check, dict) and check.get("arm") == "gf2" and isinstance(check.get("outcome"), dict)
    ]
    failure_text = failure.lower()
    gf2_text = " ".join(str(outcome.get(key, "")) for outcome in gf2 for key in ("reason", "location")).lower()
    if any(token in failure_text or token in gf2_text for token in _TIMEOUT_TOKENS):
        return "failed (timeout)"
    if (
        any(token in failure_text for token in ("mismatch", "wrong output", "disagree", "gf2 failed its check"))
        or any(outcome.get("status") in {"failed", "mismatch"} for outcome in gf2)
    ):
        return "failed (wrong-output)"
    return default


def _unit_entry(unit: dict[str, Any]) -> Entry:
    failure = unit["failure"]
    if failure is not None or not unit["complete"]:
        return Entry(_failure_status(failure or "", unit["checks"], "failed (other)"), None, unit)
    ratio = _finite_number(unit.get("ratio"))
    if ratio is not None and ratio <= 0:
        return Entry("failed (other)", None, unit)
    if unit["denominator_kind"] == "none" or ratio is None:
        return Entry("no-reference", None, unit)
    if unit["denominator_kind"] == "fallback":
        return Entry("fallback", ratio, unit)
    return Entry("measured", ratio, unit)


def _select(units: list[dict[str, Any]], checks: list[Any], sampled: bool) -> Entry:
    """Choose one cell's entry independently of record order.

    Complete units under several identities are a conflict, never a
    precedence; any remaining tie resolves on canonical JSON.
    """
    complete = [unit for unit in units if unit["complete"]]
    identities = {_canonical(unit["identity"]): unit["identity"] for unit in complete}
    if len(identities) > 1:
        return Entry("identity-conflict", None, None, tuple(identities[key] for key in sorted(identities)))
    for candidates in (complete, units):
        if candidates:
            return _unit_entry(min(candidates, key=_canonical))
    if checks or sampled:
        return Entry(_failure_status("", checks, "interrupted"), None, None)
    return Entry("missing", None, None)


def _snapshot(path: Path, cells: list[dict[str, Any]], budgets: list[str]) -> Snapshot:
    records = _read_log(path)
    for record in records:
        _validate_event(record, path)
    labels = {record["snapshot"] for record in records if record["event"] == "run"}
    if len(labels) != 1:
        raise RenderError(f"{path} must contain one run snapshot label")
    label = next(iter(labels))
    cell_ids = {cell["id"] for cell in cells}
    budget_set = set(budgets)
    units: dict[tuple[str, str], list[dict[str, Any]]] = {}
    checks: dict[tuple[str, str], list[Any]] = {}
    sampled: set[tuple[str, str]] = set()
    for record in records:
        event = record["event"]
        if event == "unit":
            unit = record["unit"]
            key = _cell_budget(unit["cell"], unit["budget"], cell_ids, budget_set, path)
            units.setdefault(key, []).append(unit)
        elif event == "reuse":
            # A reuse event repeats a complete unit already in this log and selects nothing.
            _cell_budget(record["cell"], record["budget"], cell_ids, budget_set, path)
        elif event == "check":
            key = _cell_budget(record["cell"], record["budget"], cell_ids, budget_set, path)
            checks.setdefault(key, []).append(record["check"])
        elif event == "sample":
            sampled.add(_cell_budget(record["cell"], record["budget"], cell_ids, budget_set, path))
    entries = {
        (cell["id"], budget): _select(
            units.get((cell["id"], budget), []),
            checks.get((cell["id"], budget), []),
            (cell["id"], budget) in sampled,
        )
        for cell in cells
        for budget in budgets
    }
    return Snapshot(label, entries)


def _medians(unit: dict[str, Any] | None) -> dict[str, float]:
    if unit is None or not isinstance(unit.get("medians_ns"), dict):
        return {}
    result: dict[str, float] = {}
    for arm, value in unit["medians_ns"].items():
        number = _finite_number(value)
        if number is not None and number > 0:
            result[str(arm)] = number
    return result


def _fixed(value: float | int | None, places: int = 3) -> str:
    if value is None:
        return "—"
    return f"{value:.{places}f}"


def _xml(value: Any) -> str:
    return html.escape(str(value), quote=True)


def _number(value: float | int) -> str:
    return f"{value:.2f}"


def _svg_start(width: int, height: int, title: str, description: str) -> list[str]:
    return [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}">',
        f"<title>{_xml(title)}</title>",
        f"<desc>{_xml(description)}</desc>",
        '<style>text{font-family:Arial,sans-serif;fill:#182230}.small{font-size:10px}.label{font-size:11px}.title{font-size:16px;font-weight:bold}.facet{font-size:13px;font-weight:bold}.axis{stroke:#667085;stroke-width:1}.grid{stroke:#e4e7ec;stroke-width:1}.muted{fill:#667085}.baseline{fill:#2878b5;stroke:#174b73}.closure{fill:#d97706;stroke:#8a4b05}.ref{fill:#344054;stroke:#182230}</style>',
    ]


def _work(cell: dict[str, Any]) -> float | None:
    workload = cell["workload"]
    operation = workload["operation"]
    rows = workload["rows"]
    cols = workload["cols"]
    regime = workload["regime"]
    if operation == "gemm":
        return float(2 * rows * cols * cols)
    if operation in {"ple", "charpoly"}:
        return float(max(rows, cols) ** 3)
    if operation == "rref":
        rank = regime.get("rank") if isinstance(regime, dict) else None
        return float(rows * cols * (rank if isinstance(rank, int) else min(rows, cols)))
    if operation == "minpoly":
        return float(max(rows, cols) ** 4)
    if operation == "sparse-matvec":
        weight = regime.get("row-weight") if isinstance(regime, dict) else None
        return float(rows * weight) if isinstance(weight, int) else None
    if operation == "sparse-matmat":
        weight = regime.get("row-weight") if isinstance(regime, dict) else None
        return float(16 * rows * weight) if isinstance(weight, int) else None
    return None


def _shape_regime(cell: dict[str, Any]) -> str:
    workload = cell["workload"]
    rows, cols = workload["rows"], workload["cols"]
    shape = f"n{rows}" if rows == cols else f"m{rows}-n{cols}"
    regime = workload["regime"]
    if regime == "dense-random":
        label = "dense-random"
    elif regime == "full-rank":
        label = "full-rank"
    elif regime == "degree8":
        label = "degree8"
    elif isinstance(regime, dict) and "rank" in regime:
        label = f"r{regime['rank']}"
    elif isinstance(regime, dict) and "row-weight" in regime:
        label = f"w{regime['row-weight']}"
    else:
        label = str(regime)
    return f"{shape} · {label}"


def _ratio_svg(
    cells: list[dict[str, Any]], budgets: list[str], snapshots: list[Snapshot]
) -> bytes:
    baseline, closure = snapshots[0], snapshots[-1]
    operations: list[str] = []
    for cell in cells:
        operation = cell["workload"]["operation"]
        if operation not in operations:
            operations.append(operation)
    grouped: dict[str, list[tuple[dict[str, Any], str]]] = {op: [] for op in operations}
    for cell in cells:
        operation = cell["workload"]["operation"]
        for budget in budgets:
            grouped[operation].append((cell, budget))
    rows = sum(len(group) for group in grouped.values())
    width, left, right, row_height, facet_gap, top = 1160, 350, 1128, 26, 23, 66
    height = top + rows * row_height + len(operations) * facet_gap + 40
    output = _svg_start(
        width,
        height,
        "GF(p^n) comparison ratios",
        f"Ratios for all {len(cells) * len(budgets)} frozen workload and budget pairs at baseline and closure. The axis is logarithmic.",
    )
    output.append('<text x="32" y="30" class="title">GF(pⁿ) ratio to fastest correct reference</text>')
    output.append(f'<text x="32" y="49" class="small muted">baseline: {_xml(baseline.label)} · closure: {_xml(closure.label)} · each row is field, shape/regime, budget</text>')
    ticks = [0.25, 0.5, 1.0, 1.5, 2.0, 4.0, 8.0, 16.0]
    min_ratio, max_ratio = 0.25, 16.0
    x_for = lambda ratio: left + (math.log(ratio / min_ratio) / math.log(max_ratio / min_ratio)) * (right - left)
    for tick in ticks:
        x = x_for(tick)
        output.append(f'<line x1="{_number(x)}" y1="54" x2="{_number(x)}" y2="{height - 22}" class="grid"/>')
        output.append(f'<text x="{_number(x)}" y="61" text-anchor="middle" class="small muted">{tick:g}</text>')
    for ratio, color, label in ((1.0, "#159447", "parity"), (1.5, "#c2410c", "contract")):
        x = x_for(ratio)
        output.append(f'<line x1="{_number(x)}" y1="54" x2="{_number(x)}" y2="{height - 22}" stroke="{color}" stroke-width="1.5" stroke-dasharray="4 3"/>')
        output.append(f'<text x="{_number(x + 3)}" y="75" class="small" fill="{color}">{label} {ratio:.1f}</text>')
    cursor = top
    for operation in operations:
        output.append(f'<text x="32" y="{cursor + 12}" class="facet">{_xml(operation)}</text>')
        cursor += facet_gap
        for cell, budget in grouped[operation]:
            workload = cell["workload"]
            label = f"{workload['field']} · {_shape_regime(cell)} · {budget}"
            output.append(f'<text x="32" y="{cursor + 15}" class="small">{_xml(label)}</text>')
            for snapshot, klass, dy in ((baseline, "baseline", -6), (closure, "closure", 6)):
                entry = snapshot.entries[(cell["id"], budget)]
                ratio = entry.ratio
                y = cursor + 12 + dy
                if ratio is None:
                    output.append(f'<text x="{left + 8}" y="{y + 3}" class="small muted">{_xml(entry.status)}</text>')
                    continue
                label = _fixed(ratio, 2)
                if ratio < min_ratio or ratio > max_ratio:
                    # Clamped to the axis end; the outward triangle marks the overflow.
                    x = left if ratio < min_ratio else right
                    tip = -5 if ratio < min_ratio else 5
                    output.append(f'<polygon points="{_number(x + tip)},{_number(y)} {_number(x - tip)},{_number(y - 4)} {_number(x - tip)},{_number(y + 4)}" class="{klass}"/>')
                    if entry.status == "fallback":
                        label += " fallback"
                else:
                    x = x_for(ratio)
                    if entry.status == "fallback":
                        output.append(f'<polygon points="{_number(x)},{_number(y - 4)} {_number(x + 4)},{_number(y)} {_number(x)},{_number(y + 4)} {_number(x - 4)},{_number(y)}" class="{klass}"/>')
                    else:
                        output.append(f'<circle cx="{_number(x)}" cy="{_number(y)}" r="3.2" class="{klass}"/>')
                if x > right - 60:
                    output.append(f'<text x="{_number(x - 8)}" y="{y + 3}" text-anchor="end" class="small">{label}</text>')
                else:
                    output.append(f'<text x="{_number(x + 8)}" y="{y + 3}" class="small">{label}</text>')
            cursor += row_height
        cursor += 3
    output.append('<circle cx="760" cy="32" r="4" class="baseline"/><text x="770" y="36" class="small">baseline</text>')
    output.append('<circle cx="848" cy="32" r="4" class="closure"/><text x="858" y="36" class="small">closure</text>')
    output.append('<polygon points="944,28 948,32 944,36 940,32" fill="#667085" stroke="#344054"/><text x="954" y="36" class="small">fallback denominator</text>')
    output.append('<polygon points="949,46 941,42 941,50" fill="#667085" stroke="#344054"/><text x="954" y="49" class="small">outside 0.25–16, true value labelled</text>')
    output.append("</svg>")
    return ("\n".join(output) + "\n").encode("utf-8")


def _order(cell: dict[str, Any]) -> int:
    workload = cell["workload"]
    if workload["operation"] == "rref":
        return workload["cols"]
    return max(workload["rows"], workload["cols"])


def _wrap(prefix: str, items: list[str], limit: int = 170) -> list[str]:
    lines: list[str] = []
    current, fresh = prefix, True
    for item in items:
        if not fresh and len(current) + 2 + len(item) > limit:
            lines.append(current)
            current, fresh = "    ", True
        current += item if fresh else "; " + item
        fresh = False
    lines.append(current)
    return lines


def _throughput_svg(cells: list[dict[str, Any]], budgets: list[str], snapshots: list[Snapshot]) -> bytes:
    field_order: list[str] = []
    operation_order: list[str] = []
    for cell in cells:
        workload = cell["workload"]
        if workload["field"] not in field_order:
            field_order.append(workload["field"])
        if workload["operation"] not in operation_order:
            operation_order.append(workload["operation"])
    panels: list[tuple[str, str, str, list[dict[str, Any]]]] = []
    for field in field_order:
        for operation in operation_order:
            matching = [cell for cell in cells if cell["workload"]["field"] == field and cell["workload"]["operation"] == operation]
            orders = {_order(cell) for cell in matching}
            if len(orders) < 2 or _work(matching[0]) is None:
                continue
            for budget in budgets:
                panels.append((field, operation, budget, matching))
    if not panels:
        output = _svg_start(720, 140, "GF(p^n) throughput", "No operation with a work model has several matrix orders in the supplied grid.")
        output.append('<text x="32" y="40" class="title">GF(pⁿ) throughput</text>')
        output.append('<text x="32" y="72" class="label muted">No operation with a work model has several matrix orders in this grid.</text>')
        output.append("</svg>")
        return ("\n".join(output) + "\n").encode("utf-8")
    width, left, right, top, line_height = 1160, 92, 1132, 76, 13
    # The per-snapshot colors are stable and distinct for the frozen three-snapshot campaign.
    palette = ["#2878b5", "#7a5af8", "#d97706", "#039855", "#c11574", "#475467"]
    names = [f"{index + 1} {snapshot.label}" for index, snapshot in enumerate(snapshots)]
    body: list[str] = []
    for index, name in enumerate(names):
        color = palette[index % len(palette)]
        x = 32 + (index % 6) * 180
        y = 52 + (index // 6) * 14
        body.append(f'<circle cx="{x + 4}" cy="{y - 4}" r="4" fill="{color}" stroke="{color}"/>')
        body.append(f'<text x="{x + 14}" y="{y}" class="small">GF2 {_xml(name)}</text>')
    legend_bottom = 52 + ((len(names) - 1) // 6) * 14
    body.append(f'<line x1="720" y1="32" x2="744" y2="32" stroke="#344054" stroke-width="2" stroke-dasharray="4 3"/><text x="750" y="36" class="small">dashed: same-snapshot reference envelope</text>')
    status_counts = {status: 0 for status in STATUSES}
    panel_top = max(top, legend_bottom + 18)
    for field, operation, budget, matching in panels:
        plot_top, plot_bottom = panel_top + 34, panel_top + 138
        body.append(f'<text x="32" y="{panel_top + 15}" class="facet">{_xml(field)} · {_xml(operation)} · {_xml(budget)}</text>')
        values: list[float] = []
        references: list[dict[int, float]] = [{} for _ in snapshots]
        points: list[tuple[int, int, Entry, float | None]] = []
        orders = sorted({_order(cell) for cell in matching})
        for cell_index, cell in enumerate(matching):
            work = _work(cell)
            for snapshot_index, snapshot in enumerate(snapshots):
                entry = snapshot.entries[(cell["id"], budget)]
                medians = _medians(entry.unit)
                gf2_ns = medians.get("gf2")
                reference_arm = entry.unit.get("denominator_arm") if entry.unit else None
                ref_ns = medians.get(reference_arm) if isinstance(reference_arm, str) else None
                gf2_ops = work * 1_000_000_000.0 / gf2_ns if gf2_ns is not None and work is not None else None
                if gf2_ops is not None:
                    values.append(gf2_ops)
                if ref_ns is not None and work is not None:
                    ref_ops = work * 1_000_000_000.0 / ref_ns
                    values.append(ref_ops)
                    refs = references[snapshot_index]
                    refs[_order(cell)] = max(refs.get(_order(cell), 0.0), ref_ops)
                points.append((cell_index, snapshot_index, entry, gf2_ops))
                status_counts[entry.status] += 1
        if values:
            min_value, max_value = min(values), max(values)
            y_min = 10 ** math.floor(math.log10(min_value / 2.0))
            y_max = 10 ** math.ceil(math.log10(max_value * 2.0))
            if y_min == y_max:
                y_max *= 10
        else:
            y_min, y_max = 1.0, 10.0
        x_min, x_max = min(orders), max(orders)
        x_for = lambda order: left + (order - x_min) / max(1, x_max - x_min) * (right - left)
        y_for = lambda value: plot_bottom - (math.log10(value / y_min) / math.log10(y_max / y_min)) * (plot_bottom - plot_top)
        for decade in range(math.floor(math.log10(y_min)), math.ceil(math.log10(y_max)) + 1):
            value = 10.0**decade
            if y_min <= value <= y_max:
                y = y_for(value)
                body.append(f'<line x1="{left}" y1="{_number(y)}" x2="{right}" y2="{_number(y)}" class="grid"/>')
                body.append(f'<text x="{left - 8}" y="{_number(y + 3)}" text-anchor="end" class="small muted">10^{decade}</text>')
        for order in orders:
            x = x_for(order)
            body.append(f'<line x1="{_number(x)}" y1="{plot_top}" x2="{_number(x)}" y2="{plot_bottom}" class="grid"/>')
            body.append(f'<text x="{_number(x)}" y="{plot_bottom + 15}" text-anchor="middle" class="small muted">{order}</text>')
        body.append(f'<line x1="{left}" y1="{plot_bottom}" x2="{right}" y2="{plot_bottom}" class="axis"/>')
        for snapshot_index, refs in enumerate(references):
            color = palette[snapshot_index % len(palette)]
            ref_points = sorted(refs.items())
            if len(ref_points) > 1:
                line = " ".join(f"{_number(x_for(order))},{_number(y_for(value))}" for order, value in ref_points)
                body.append(f'<polyline points="{line}" fill="none" stroke="{color}" stroke-width="1.5" stroke-dasharray="4 3"/>')
            for order, value in ref_points:
                body.append(f'<circle cx="{_number(x_for(order))}" cy="{_number(y_for(value))}" r="4" fill="white" stroke="{color}" stroke-width="1.5"/>')
        siblings: dict[int, list[int]] = {}
        for cell_index, cell in enumerate(matching):
            siblings.setdefault(_order(cell), []).append(cell_index)
        for cell_index, snapshot_index, entry, gf2_ops in points:
            order = _order(matching[cell_index])
            group = siblings[order]
            x = x_for(order) + (group.index(cell_index) - (len(group) - 1) / 2.0) * 7.0
            color = palette[snapshot_index % len(palette)]
            if gf2_ops is not None:
                y = y_for(gf2_ops)
                if entry.status == "fallback":
                    body.append(f'<polygon points="{_number(x)},{_number(y - 4)} {_number(x + 4)},{_number(y)} {_number(x)},{_number(y + 4)} {_number(x - 4)},{_number(y)}" fill="{color}" stroke="{color}"/>')
                else:
                    body.append(f'<circle cx="{_number(x)}" cy="{_number(y)}" r="3.5" fill="{color}" stroke="{color}"/>')
            else:
                # Stacked by snapshot so markers at one order stay distinct; the status text is listed below.
                y = plot_bottom - 6 - (snapshot_index % 10) * 9
                body.append(f'<path d="M {_number(x - 4)} {_number(y - 4)} L {_number(x + 4)} {_number(y + 4)} M {_number(x + 4)} {_number(y - 4)} L {_number(x - 4)} {_number(y + 4)}" stroke="{color}" stroke-width="1.5"/>')
        body.append(f'<text x="{right}" y="{plot_bottom + 29}" text-anchor="end" class="small muted">{"columns n" if operation == "rref" else "matrix order"} · GF2 work model throughput (ops/s)</text>')
        cursor = plot_bottom + 43
        for cell in sorted(matching, key=_order):
            items = [
                f"{names[index]} {snapshot.entries[(cell['id'], budget)].status}"
                for index, snapshot in enumerate(snapshots)
                if snapshot.entries[(cell["id"], budget)].status != "measured"
            ]
            if not items:
                continue
            for line in _wrap(f"{cell['id']}: ", items):
                body.append(f'<text x="32" y="{cursor}" class="small muted">{_xml(line)}</text>')
                cursor += line_height
        panel_top = cursor + 12
    height = panel_top + 10
    summary = "status counts across rendered orders: " + ", ".join(f"{status} {status_counts[status]}" for status in STATUSES)
    body.append(f'<text x="32" y="{height - 10}" class="small muted">{_xml(summary)}</text>')
    output = _svg_start(width, height, "GF(p^n) throughput", "GF2 throughput by matrix order for operations with multiple orders; reference points show the fastest eligible correct reference.")
    output.append('<text x="32" y="30" class="title">GF(pⁿ) throughput by matrix order</text>')
    output.extend(body)
    output.append("</svg>")
    return ("\n".join(output) + "\n").encode("utf-8")


def _progress_svg(cells: list[dict[str, Any]], budgets: list[str], snapshots: list[Snapshot]) -> bytes:
    total = len(cells) * len(budgets)
    width, height, left, right, top, bottom = 980, 360, 88, 840, 70, 265
    output = _svg_start(width, height, "GF(p^n) comparison progress", "Per-snapshot counts below ratio thresholds, worst observed ratio, and status totals.")
    output.append('<text x="32" y="30" class="title">GF(pⁿ) comparison progress</text>')
    output.append(f'<text x="32" y="50" class="small muted">Counts use all {total} frozen workload/budget pairs; ratios include fallback denominators.</text>')
    x_positions = [left + (right - left) * i / max(1, len(snapshots) - 1) for i in range(len(snapshots))]
    max_count = max(1, total)
    for count in sorted({0, max_count // 2, max_count}):
        y = bottom - count / max_count * (bottom - top)
        output.append(f'<line x1="{left}" y1="{_number(y)}" x2="{right}" y2="{_number(y)}" class="grid"/>')
        output.append(f'<text x="{left - 10}" y="{_number(y + 3)}" text-anchor="end" class="small muted">{count}</text>')
    output.append(f'<line x1="{left}" y1="{top}" x2="{left}" y2="{bottom}" class="axis"/>')
    output.append(f'<line x1="{left}" y1="{bottom}" x2="{right}" y2="{bottom}" class="axis"/>')
    series: dict[str, list[int]] = {"≤ 1.0": [], "≤ 1.5": []}
    worst: list[float | None] = []
    status_rows: list[dict[str, int]] = []
    for snapshot in snapshots:
        ratios: list[float] = []
        counts = {status: 0 for status in STATUSES}
        for entry in snapshot.entries.values():
            counts[entry.status] += 1
            if entry.ratio is not None:
                ratios.append(entry.ratio)
        series["≤ 1.0"].append(sum(ratio <= 1.0 for ratio in ratios))
        series["≤ 1.5"].append(sum(ratio <= 1.5 for ratio in ratios))
        worst.append(max(ratios) if ratios else None)
        status_rows.append(counts)
    colors = {"≤ 1.0": "#159447", "≤ 1.5": "#2878b5"}
    for label, counts in series.items():
        points = " ".join(f"{_number(x)},{_number(bottom - count / max_count * (bottom - top))}" for x, count in zip(x_positions, counts))
        output.append(f'<polyline points="{points}" fill="none" stroke="{colors[label]}" stroke-width="2"/>')
        for x, count in zip(x_positions, counts):
            y = bottom - count / max_count * (bottom - top)
            output.append(f'<circle cx="{_number(x)}" cy="{_number(y)}" r="4" fill="{colors[label]}" stroke="{colors[label]}"/>')
    for x, ratio in zip(x_positions, worst):
        if ratio is not None:
            output.append(f'<text x="{_number(x)}" y="{top - 10}" text-anchor="middle" class="small muted">worst {_fixed(ratio, 2)}×</text>')
        else:
            output.append(f'<text x="{_number(x)}" y="{top - 10}" text-anchor="middle" class="small muted">worst —</text>')
    output.append('<line x1="95" y1="312" x2="119" y2="312" stroke="#159447" stroke-width="2"/><text x="125" y="316" class="small">≤ 1.0</text>')
    output.append('<line x1="190" y1="312" x2="214" y2="312" stroke="#2878b5" stroke-width="2"/><text x="220" y="316" class="small">≤ 1.5</text>')
    for index, (snapshot, x) in enumerate(zip(snapshots, x_positions)):
        counts = status_rows[index]
        output.append(f'<text x="{_number(x)}" y="{bottom + 17}" text-anchor="middle" class="small">{index + 1} {_xml(snapshot.label)} · {series["≤ 1.0"][index]}/{total} · {series["≤ 1.5"][index]}/{total}</text>')
        detail = f"M{counts['measured']} F{counts['fallback']} N{counts['no-reference']} W{counts['failed (wrong-output)']} T{counts['failed (timeout)']} E{counts['failed (other)']} I{counts['interrupted']} C{counts['identity-conflict']} ?{counts['missing']}"
        output.append(f'<text x="{_number(x)}" y="{bottom + 31}" text-anchor="middle" class="small muted">{detail}</text>')
    output.append('<text x="95" y="334" class="small muted">Status key: M measured · F fallback · N no reference · W wrong output · T timeout · E other failure · I interrupted · C identity conflict · ? missing</text>')
    output.append("</svg>")
    return ("\n".join(output) + "\n").encode("utf-8")


def _table(cells: list[dict[str, Any]], budgets: list[str], snapshots: list[Snapshot]) -> bytes:
    lines = [
        "| Input | Snapshot | Cell | Budget | Status | gf2 median (ns) | Reference median (ns) | Ratio | Reference configuration | Denominator kind |",
        "|---:|---|---|---|---|---:|---:|---:|---|---|",
    ]
    for index, snapshot in enumerate(snapshots):
        for cell in cells:
            for budget in budgets:
                entry = snapshot.entries[(cell["id"], budget)]
                unit = entry.unit
                medians = _medians(unit)
                ref_arm = unit.get("denominator_arm") if unit else None
                ref_ns = medians.get(ref_arm) if isinstance(ref_arm, str) else None
                gf2_ns = medians.get("gf2")
                kind = unit.get("denominator_kind", "—") if unit else "—"
                lines.append(
                    "| "
                    + " | ".join(
                        (
                            str(index + 1),
                            snapshot.label,
                            cell["id"],
                            budget,
                            entry.status,
                            _fixed(gf2_ns, 3),
                            _fixed(ref_ns, 3),
                            _fixed(entry.ratio, 4),
                            str(ref_arm) if ref_arm is not None else "—",
                            str(kind),
                        )
                    )
                    + " |"
                )
    conflicts = [
        f"| {index + 1} | {snapshot.label} | {cell['id']} | {budget} | "
        + " | ".join(_digest(identity.get(key)) for key in _IDENTITY_DIGESTS)
        + " |"
        for index, snapshot in enumerate(snapshots)
        for cell in cells
        for budget in budgets
        for identity in snapshot.entries[(cell["id"], budget)].identities
    ]
    if conflicts:
        lines += [
            "",
            "Conflicting identities among complete units (SHA-256 prefixes):",
            "",
            "| Input | Snapshot | Cell | Budget | Driver | gf2 | Fixture | Configuration |",
            "|---:|---|---|---|---|---|---|---|",
            *conflicts,
        ]
    return ("\n".join(lines) + "\n").encode("utf-8")


_IDENTITY_DIGESTS = ("driver_sha256", "gf2_sha256", "fixture_sha256", "configuration_sha256")


def _digest(value: Any) -> str:
    return value[:12] if isinstance(value, str) else "—"


def render(grid_path: Path, log_paths: list[Path], output_dir: Path) -> None:
    cells, budgets = _grid(grid_path)
    if len(log_paths) < 2:
        raise RenderError("at least two snapshot logs are required")
    snapshots = [_snapshot(path, cells, budgets) for path in log_paths]
    output_dir.mkdir(parents=True, exist_ok=True)
    (output_dir / "ratio.svg").write_bytes(_ratio_svg(cells, budgets, snapshots))
    (output_dir / "throughput.svg").write_bytes(_throughput_svg(cells, budgets, snapshots))
    (output_dir / "progress.svg").write_bytes(_progress_svg(cells, budgets, snapshots))
    (output_dir / "cells.md").write_bytes(_table(cells, budgets, snapshots))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--grid", required=True, type=Path, help="frozen gfpn-fixture --list-json file")
    parser.add_argument("--out", required=True, type=Path, help="directory for the four rendered outputs")
    parser.add_argument("logs", nargs="+", type=Path, help="execution.jsonl files in snapshot order")
    args = parser.parse_args(argv)
    try:
        render(args.grid, args.logs, args.out)
    except (OSError, RenderError) as exc:
        print(f"gfpn-compare render: {exc}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
