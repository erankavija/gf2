"""Behavioral contracts for configuration, build pins and resumable launchers."""

import hashlib
import importlib.util
import json
import math
import os
import shutil
from pathlib import Path
import subprocess
import sys

import pytest

from campaign import HERE, ROOT, digest, files, input_root, output_path, read, write


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), HERE / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


generator = load("make-family")
runner = load("run-family-campaign")
recorder = load("record-gf2-arms-build")


def test_generation_locates_shared_files_by_content_not_directory(tmp_path):
    """A relocated campaign library still generates a plan from a declaration."""
    listing = subprocess.check_output(
        ["git", "-C", str(ROOT), "ls-files", "-z", "--cached", "--others", "--exclude-standard"], text=True)
    support = ROOT / files.package_directory(ROOT, "tuning-campaign-support")
    wanted = [path for path in listing.split("\0") if path and (ROOT / path).is_file() and (
        Path(path).is_relative_to(support.relative_to(ROOT)) and "src" not in Path(path).parts
        and "tests" not in Path(path).parts
        or path.startswith(str(HERE.relative_to(ROOT)) + "/") and Path(path).parent.name in ("aff3ct-ldpc-gaps", "families", "plans")
        or Path(path).name in ("repository_files.py", "campaign_plan.py"))]
    checkout = tmp_path / "checkout"
    moved = str(support.relative_to(ROOT))
    for path in wanted:
        target = checkout / path.replace(moved, "libraries/renamed-support", 1)
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT / path, target)
    subprocess.run(["git", "init", "-q"], cwd=checkout, check=True)
    subprocess.run(["git", "add", "-A"], cwd=checkout, check=True)
    # A synthetic one-cell declaration whose arms install no tuning profile.
    synthetic = read(HERE / "families/55c3e433-check-variants.json")
    synthetic["cells"] = synthetic["cells"][:1]
    catalogue = read(HERE / "arms.json")["arms"]
    used = (synthetic["cell"]["baseline"], synthetic["cells"][0]["candidate"])
    assert not any(catalogue[name].get("tuning_profile") for name in used)
    declaration = tmp_path / "synthetic-family.json"
    write(declaration, synthetic)
    out = tmp_path / "out"
    result = subprocess.run(
        [sys.executable, str(checkout / HERE.relative_to(ROOT) / "make-family.py"),
         "--configuration", str(declaration), str(out)], capture_output=True, text=True, cwd=checkout)
    assert result.returncode == 0, result.stderr
    plan = json.loads((out / "plan.json").read_text())
    addendum = json.loads((out / "addendum.json").read_text())
    family = json.loads(declaration.read_text())
    assert plan["schema"] == "zen3-benchmark-plan-v1"
    assert plan["campaign_id"] == family["campaign"]["id"]
    assert addendum["family"]["issue"] == plan["issue"]


def test_input_root_is_explicit_and_independent_of_cwd(tmp_path, monkeypatch):
    monkeypatch.delenv("GF2_LDPC_INPUT_ROOT", raising=False)
    monkeypatch.chdir(tmp_path)
    with pytest.raises(ValueError, match="GF2_LDPC_INPUT_ROOT"):
        input_root()
    monkeypatch.setenv("GF2_LDPC_INPUT_ROOT", str(tmp_path))
    assert input_root() == tmp_path
    assert output_path(ROOT / "target/test") == ROOT / "target/test"
    with pytest.raises(ValueError, match="under.*target"):
        output_path(ROOT)


def materialized(tmp_path, monkeypatch):
    declaration = read(HERE / "families/55c3e433-check-variants.json")
    catalogue = read(HERE / "arms.json")
    declaration["cells"] = declaration["cells"][:1]
    code = declaration["codes"][declaration["cells"][0]["code"]]
    bundle = tmp_path / "bundles" / catalogue["codes"][declaration["cells"][0]["code"]]["bundle"]
    write(bundle / "manifest.json", {**code["bundle_contract"],
                                    "h_sha256": code["decoder_code"]["h_sha256"],
                                    "llrs_sha256": code["decoder_input"]["llr_sha256"]})
    write(tmp_path / "quality/gf2-nms-f32-dvb-t2-r12.json", {})
    records = []
    for name in (declaration["cell"]["baseline"], declaration["cells"][0]["candidate"]):
        executable = tmp_path / name
        executable.write_text(name)
        record = tmp_path / f"{name}.json"
        write(record, {"build_root": str(tmp_path), "rustflags": "-C target-cpu=native",
                       "arms": {name: {"executable": executable.name,
                                       "executable_sha256": digest(executable)}}})
        records.append(record)
    path = tmp_path / "family.json"
    write(path, declaration)
    monkeypatch.setenv("GF2_LDPC_INPUT_ROOT", str(tmp_path))
    return path, records


def test_materialization_uses_each_arms_own_build_root(tmp_path, monkeypatch):
    path, records = materialized(tmp_path, monkeypatch)
    monkeypatch.setattr(generator, "output_path", lambda path: path)
    out = ROOT / "target/aff3ct-ldpc-gaps/test-projection"
    # Capture writes so this test leaves no shared output behind.
    monkeypatch.setattr(generator, "write", lambda *args: None)
    plan, addendum = generator.generate(path, out, builds=records)
    assert not runner.unidentified(plan, [read(path) for path in records])
    assert all(Path(arm["executable"]).parent == tmp_path for arm in plan["arms"].values())
    Path(next(iter(plan["arms"].values()))["executable"]).write_text("other build")
    assert runner.unidentified(plan, [read(path) for path in records])
    assert addendum["family_wise"]["ledger_path"].startswith("target/")


def test_bundle_identity_and_missing_builds_are_refused(tmp_path, monkeypatch):
    path, records = materialized(tmp_path, monkeypatch)
    out = ROOT / "target/aff3ct-ldpc-gaps/test-projection"
    with pytest.raises(ValueError, match="no pinned executable"):
        generator.generate(path, out)
    manifest = next((tmp_path / "bundles").glob("*/manifest.json"))
    value = read(manifest)
    value["llrs_sha256"] = "0" * 64
    write(manifest, value)
    with pytest.raises(ValueError, match="differs from the frozen declaration"):
        generator.generate(path, out, builds=records)


def test_qc_configuration_cannot_dispatch_a_prototype(tmp_path, monkeypatch):
    monkeypatch.setenv("GF2_LDPC_INPUT_ROOT", str(tmp_path))
    with pytest.raises(ValueError, match="configuration only"):
        recorder.record("qc-decoder")


def test_missing_aff3ct_is_refused_before_cargo(monkeypatch):
    monkeypatch.delenv("GF2_AFF3CT_ROOT", raising=False)
    with pytest.raises(ValueError, match="GF2_AFF3CT_ROOT must contain"):
        recorder.record("aff3ct-flooding-nms-f32-iterations")


def test_resume_recognizes_only_a_complete_terminal_record(tmp_path):
    log = tmp_path / "events"
    assert not runner.stage_complete(log)
    for content in [b'{"event":"paused"}\n', b'{"event":"complete"}', b'partial']:
        log.write_bytes(content)
        assert not runner.stage_complete(log)
    log.write_text('{"event":"cell-complete"}\n{"event":"complete"}\n')
    assert runner.stage_complete(log)


@pytest.mark.parametrize("dropped_width,supplied,accepted", [(0.01, None, True), (0.3, 0.02, False)])
def test_freezer_uses_dropped_cells_in_its_resolution_floor(request, tmp_path, dropped_width, supplied, accepted):
    # All fixture data is synthesized; no campaign evidence is checked in.
    pilot = ROOT / "target" / f"freezer-pilot-{tmp_path.name}"
    pilot.mkdir(parents=True)
    request.addfinalizer(lambda: shutil.rmtree(pilot, ignore_errors=True))
    write(pilot / "receipt.json", {"family_id": "fixture"})
    summary = {"schema": "zen3-benchmark-run-summary-v1", "receipt_sha256": digest(pilot / "receipt.json"),
               "label": "pilot", "verdict": "complete", "campaign_id": "fixture-pilot",
               "family": {"family_id": "fixture", "comparisons": 2, "family_alpha": 0.05,
                          "attempt_alpha": 0.025, "corrected_alpha": 0.0125,
                          "per_comparison_confidence": 0.9875},
               "cells": [{"cell_id": name, "pairs": 12,
                          "interval": {"estimate": 1.0, "lower": 1.0 - width, "upper": 1.0 + width}}
                         for name, width in [("keep", 0.01), ("drop", dropped_width)]]}
    write(pilot / "run-summary.json", summary)
    addendum = {"family": {"id": "fixture"}, "frozen": {},
                "effect": {"worthwhile_speedup": 1.1, "equivalence_margin": 1.1, "material_gap_threshold": None},
                "cells": [{"cell_id": name, "role": "exploratory"} for name in ("keep", "drop")]}
    write(tmp_path / "addendum.json", addendum)
    import tempfile
    (ROOT / "target").mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as output:
        output = Path(output)
        command = [sys.executable, str(HERE / "freeze-confirmation.py"), "--pilot-addendum",
                   str(tmp_path / "addendum.json"), "--pilot", str(pilot), "--frozen-utc", "2026-11-03T00:00:00Z",
                   "--output", str(output / "addendum.json"), "--record", str(output / "derivation.txt"),
                   "--cell", "keep", "--selection-rationale", "bounded comparisons"]
        if supplied is not None:
            (tmp_path / "floor.txt").write_text("fixture floor")
            command += ["--resolution", str(supplied), "--resolution-derivation", str(tmp_path / "floor.txt")]
        result = subprocess.run(command, capture_output=True, text=True)
        assert (result.returncode == 0) == accepted, result.stderr
        if accepted:
            frozen = read(output / "addendum.json")
            assert [cell["cell_id"] for cell in frozen["cells"]] == ["keep"]
            assert frozen["cells"][0]["role"] == "confirmatory"
        else:
            assert "below the pilot-alpha floor" in result.stderr


def test_confirmation_plans_only_retained_cells_and_preserves_the_freeze(tmp_path):
    declaration = read(HERE / "families/55c3e433-check-variants.json")
    declaration["confirmation"] = {**declaration["campaign"], "id": "fixture-confirmation"}
    path = tmp_path / "declaration.json"
    write(path, declaration)
    _, frozen = generator.generate(path, tmp_path, configuration=True)
    frozen["cells"] = [{**frozen["cells"][1], "role": "confirmatory"}]
    frozen["effect"]["measurement_resolution"] = 0.02
    write(tmp_path / "addendum.json", frozen)
    before = (tmp_path / "addendum.json").read_bytes()
    plan, _ = generator.generate(path, tmp_path, configuration=True, confirmation=True)
    assert (tmp_path / "addendum.json").read_bytes() == before
    assert [cell["cell_id"] for cell in plan["cells"]] == [frozen["cells"][0]["cell_id"]]
    assert plan["label"] == "confirmation"
    assert all(cell["pilot_pairs"] is None for cell in plan["cells"])


def literal_relative(path):
    """The runner's rule for a repository path in an addendum."""
    parts = Path(path).parts
    return bool(path) and not Path(path).is_absolute() and all(
        part not in ("..", ".", "/") for part in parts) and not any(c in path for c in "*?[]")


def test_frozen_addendum_names_an_absolute_pilot_by_repository_relative_path():
    import tempfile
    (ROOT / "target").mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as scratch:
        scratch = Path(scratch)
        pilot = scratch / "pilot"
        pilot.mkdir()
        write(pilot / "receipt.json", {"family_id": "fixture"})
        write(pilot / "run-summary.json", {
            "schema": "zen3-benchmark-run-summary-v1", "receipt_sha256": digest(pilot / "receipt.json"),
            "label": "pilot", "verdict": "complete", "campaign_id": "fixture-pilot",
            "family": {"family_id": "fixture", "comparisons": 1, "family_alpha": 0.05,
                       "attempt_alpha": 0.05, "corrected_alpha": 0.05, "per_comparison_confidence": 0.95},
            "cells": [{"cell_id": "keep", "pairs": 12,
                       "interval": {"estimate": 1.0, "lower": 0.99, "upper": 1.01}}]})
        write(scratch / "pilot-addendum.json", {
            "family": {"id": "fixture"}, "frozen": {},
            "effect": {"worthwhile_speedup": 1.1, "equivalence_margin": 1.1, "material_gap_threshold": None},
            "cells": [{"cell_id": "keep", "role": "exploratory"}]})
        result = subprocess.run([sys.executable, str(HERE / "freeze-confirmation.py"),
                                 "--pilot-addendum", str(scratch / "pilot-addendum.json"),
                                 "--pilot", str(pilot.resolve()), "--frozen-utc", "2026-11-03T00:00:00Z",
                                 "--output", str(scratch / "addendum.json"),
                                 "--record", str(scratch / "derivation.txt")],
                                capture_output=True, text=True)
        assert result.returncode == 0, result.stderr
        evidence = read(scratch / "addendum.json")["effect"]["resolution_evidence"]
        assert literal_relative(evidence["receipt"]), evidence["receipt"]
        assert (ROOT / evidence["receipt"]).read_bytes() == (pilot / "receipt.json").read_bytes()
        assert len(evidence["sha256"]) == 64


def closing_pilot(tmp_path, name, ratio):
    declaration = read(HERE / "families/55c3e433-adopted-vs-aff3ct.json")
    quality_dir = tmp_path / "quality"
    quality = {"frames": 128, "frame_errors": 2,
               "fer_interval": [0.004295449710144082, 0.055180976679817195],
               "interval_method": "frame-hoeffding-95+fer-wilson-95"}
    receipt_cells, summary_cells = [], []
    for cell in declaration["cells"]:
        for prefix in ("gf2-nms-f32", "aff3ct-flooding-nms-f32"):
            write(quality_dir / f"{prefix}-{cell['code']}.json", quality)
        receipt_cells.append({"cell_id": cell["cell_id"],
                              "baseline_arm": f"gf2-batch-tuned-{cell['code']}",
                              "candidate_arm": f"aff3ct-flooding-nms-f32-{cell['code']}",
                              "pairs": [{side: {"quality": quality} for side in ("baseline", "candidate")}
                                        for _ in range(12)]})
        summary_cells.append({"cell_id": cell["cell_id"], "pairs": 12,
                              "interval": {"estimate": ratio, "lower": ratio * 0.99,
                                           "upper": ratio * 1.01, "confidence": 0.975},
                              "decision": "regressed" if ratio < 1 else "improved",
                              "outcome": "pilot"})
    pilot = tmp_path / name
    write(pilot / "receipt.json", {"family_id": declaration["family"]["id"],
                                   "campaign_id": name, "label": "pilot",
                                   "host": {"hostname": "fixture", "cpu_model": "fixture CPU"},
                                   "cells": receipt_cells})
    write(pilot / "run-summary.json", {
        "receipt_sha256": digest(pilot / "receipt.json"), "campaign_id": name,
        "family": {"family_id": declaration["family"]["id"]},
        "label": "pilot", "verdict": "complete",
        "cells": summary_cells})
    return pilot, quality_dir


def test_closing_table_keeps_pilots_separate_and_never_confirms_a_pilot(tmp_path):
    primary, quality = closing_pilot(tmp_path, "primary", 0.5)
    history, _ = closing_pilot(tmp_path, "history", 2.0)
    table = load("closing-table").render(primary, [history], quality)
    current, historical = table.split("## Historical pilots")
    assert current.count("preserved negative or inconclusive experiment") == 4
    assert "confirmed result" not in table
    assert current.count("gf2 exceeds AFF3CT") == 6
    assert current.count("lead preserved in pilot") == 2
    assert "gf2 does not meet AFF3CT" in historical
    assert "regressed / pilot" in current and "improved / pilot" in historical
    assert "Runner label: pilot; verdict: complete.\n\n| Cell |" in table
    assert "gf2 time / AFF3CT time" in table
    assert digest(primary / "receipt.json") in current
    assert digest(history / "receipt.json") in historical
    # Replayed timing pairs and worker cells do not increase the quality sample.
    assert table.count("2/128") == 4
    assert "[0.00429545, 0.05518098]" in table


def test_closing_table_checks_receipt_binding_and_quality_inputs(tmp_path):
    pilot, quality = closing_pilot(tmp_path, "primary", 0.5)
    closing = load("closing-table")
    summary = read(pilot / "run-summary.json")
    write(pilot / "run-summary.json", {**summary, "receipt_sha256": "0" * 64})
    with pytest.raises(ValueError, match="different receipt"):
        closing.render(pilot, [], quality)
    write(pilot / "run-summary.json", summary)
    path = quality / "gf2-nms-f32-dvb-t2-r12.json"
    write(path, {**read(path), "frame_errors": 3})
    with pytest.raises(ValueError, match="quality.*differs"):
        closing.render(pilot, [], quality)


def upper_median(values):
    return sorted(values)[len(values) // 2]


def reading(side, kind, times, *, simd="none", precision="f32", settings=None, **cell):
    """A raw timed run whose workers' calls take `times`, given per worker.

    Every call decodes a batch of its own unless `first_frames` says otherwise.
    """
    calls = [upper_median(worker) for worker in times]
    batch = cell.get("batch", 8)
    fps = len(times) * batch * 1e9 / sorted(calls)[len(calls) // 2]
    firsts = [[batch * (sum(map(len, times[:worker])) + call) for call in range(len(calls_))]
              for worker, calls_ in enumerate(times)]
    return {"side": side, "run": {
        "code": "c", "batch": batch, "pinning": "pinned", "kind": kind, "simd": simd,
        "precision": precision, "iteration_cap": 50, "llrs_sha256": "bundle",
        "frame_errors": 1 if side == "gf2" else None, "quality_frames": 8 if side == "gf2" else None,
        "frames_per_second": fps, "info_mbps": 1.0, "settings": settings or {},
        "first_frames": firsts, **cell, "workers": len(times), "call_ns": times}}


def count(kind, errors, *, simd="none", precision="f32", code="c", bundle="bundle"):
    return {"side": "aff3ct", "count": {
        "code": code, "kind": kind, "simd": simd, "precision": precision, "llrs_sha256": bundle,
        "frame_errors": errors, "quality_frames": 128}}


def test_quick_compare_table_states_routes_ratios_and_every_exclusion():
    cell = {"code": "c", "workers": 1, "batch": 8, "pinning": "pinned"}

    def run(side, kind, fps, settings, precision="f32"):
        return reading(side, kind, [[8e9 / fps] * 100], settings=settings, precision=precision)

    def workers(*routes):
        return [[{"route": route, "is_default_route": default}] for route, default in routes]

    rows = [
        run("gf2", "default", 30.0, {"is_default_configuration": True,
                                     "workers": workers(("Qc(Avx2)", True))}),
        run("gf2", "raw-layered", 80.0, {"is_default_configuration": False,
                                         "workers": workers(("Layered(Avx2)", False))}),
        run("aff3ct", "flooding:ms:50", 20.0, {}, "i8q0.5"),
        run("aff3ct", "legacy-layered:ms:50", 40.0, {}),
        *[{"side": "aff3ct", **cell, "configuration": name, "excluded": "too wide"}
          for name in ("a", "b")],
        {"side": "aff3ct", **cell, "configuration": "d none f32", "failed": "no memory",
         "llrs_sha256": "bundle"},
        count("d", 5),
        {"side": "aff3ct", **cell, "code": "other", "configuration": "e", "excluded": "elsewhere"},
    ]
    table = load("quick-compare-table").render(rows, "c")
    for line in ("  ratio 2.000", "  public default ratio 0.750", "  flooding ratio 1.500",
                 "  excluded aff3ct 2: too wide", "  failed aff3ct d none f32 (errors 5/128): no memory"):
        assert line in table.splitlines()
    assert "  Qc(Avx2)*" in table and "  Layered(Avx2)\n" in table
    assert "flooding:ms:50 none i8q0.5 " in " ".join(table.split())
    assert "elsewhere" not in table


def test_bounds_come_from_the_distinct_rounds():
    from comparison_readings import bounds

    def frames_per_second(workers, call_ns):
        return pytest.approx(workers * 8e9 / call_ns)

    ten = reading("gf2", "a", [[7, 3, 9, 4, 5, 6, 8, 11, 12, 10]])["run"]
    assert bounds(ten) == (None, frames_per_second(1, 3))
    hundred = list(range(100, 0, -1))
    assert bounds(reading("gf2", "a", [hundred])["run"]) == \
        (frames_per_second(1, 72), frames_per_second(1, 30))
    # A round takes the median of its workers.
    slower = [[time + offset for time in hundred] for offset in (0, 1000, 200)]
    assert bounds(reading("gf2", "a", slower)["run"]) == \
        (frames_per_second(3, 272), frames_per_second(3, 230))

    def cycling(rounds, calls):
        """Four workers whose calls cycle through `rounds` batches of their own."""
        firsts = [[8 * (rounds * worker + call % rounds) for call in range(calls)]
                  for worker in range(4)]
        return reading("gf2", "a", [[1 + call % rounds for call in range(calls)]] * 4,
                       first_frames=firsts)["run"]

    # 48 batches of four workers are 12 rounds: too few for a lower bound.
    assert bounds(cycling(12, 100)) == (None, frames_per_second(4, 1))
    assert bounds(cycling(17, 102)) == (frames_per_second(4, 17), frames_per_second(4, 1))
    assert bounds(cycling(17, 99))[0] is None


def test_a_round_counts_once_with_the_median_of_its_repetitions():
    from comparison_readings import round_times, sustained

    run = reading("gf2", "a", [[5, 1, 9], [7, 2, 8], [6, 3, 1]],
                  first_frames=[[0, 8, 0], [16, 24, 16], [32, 40, 32]])["run"]
    assert round_times(run) == [7, 2]
    assert sustained(run) == pytest.approx(24e9 * (1 / 15 + 1 / 17 + 1 / 10))


def test_a_table_states_how_neighbouring_rounds_correlate():
    from comparison_readings import neighbour_correlation

    render = load("quick-compare-table").render
    assert neighbour_correlation([1000]) is None and neighbour_correlation([7, 7, 7]) is None
    assert neighbour_correlation([1, 4, 1, 4]) == pytest.approx(-0.75)
    assert neighbour_correlation([1, 1, 4, 4]) == pytest.approx(0.25)
    rows = [reading("aff3ct", "a", [[1, 4, 1, 4]]), reading("aff3ct", "b", [[1, 1, 4, 4]]),
            reading("aff3ct", "c", [[5, 5, 5, 5]]), reading("gf2", "a", [[1, 1, 4, 4]], batch=16)]
    lines = render(rows, "c").splitlines()
    for place, value, runs in (("  aff3ct", "-0.25", 2), ("  gf2", "+0.25", 1),
                               ("c, all cells", "-0.08", 3)):
        assert f"{place}: neighbouring rounds correlate by {value} on average over {runs} runs" in lines
    assert "correlate" not in render([rows[2]], "c")


def test_a_table_says_when_total_time_names_another_leader():
    render = load("quick-compare-table").render
    skewed = reading("aff3ct", "skewed", [[900, 900, 5000]])
    steady = reading("aff3ct", "steady", [[1000, 1000, 1000]])
    line = "  aff3ct by total time: steady none f32 leads, not skewed none f32"
    assert line in render([skewed, steady], "c").splitlines()
    assert "by total time" not in render([steady], "c")


@pytest.mark.parametrize("odds", [40_000, 100_000])
@pytest.mark.parametrize("rounds", [15, 16, 17, 48, 100, 1_074, 1_075, 1_100, 20_000])
def test_a_bound_takes_the_largest_rank_of_its_probability(rounds, odds):
    from comparison_readings import bound_rank

    rank = bound_rank(rounds, odds)
    # Of 2**rounds equally likely outcomes, those with fewer than `rank`
    # rounds below the median miss it.
    missed = sum(math.comb(rounds, below) for below in range(rank))
    assert missed * odds <= 2**rounds < (missed + math.comb(rounds, rank)) * odds
    assert rounds != 48 or rank == 10
    assert (rounds, odds) != (16, 100_000) or rank == 0


def test_a_ratio_needs_a_hundred_calls_of_both_arms():
    render = load("quick-compare-table").render
    for calls, stated in ((99, False), (100, True)):
        table = render([reading("gf2", "a", [[1000] * 100]),
                        reading("aff3ct", "b", [[2000] * calls])], "c")
        assert ("  ratio 2.000" in table.splitlines()) == stated
        assert ("  no ratio: an arm has 99 timed calls" in table) != stated
        assert "do not hold jointly" in table


def test_every_cell_shows_the_one_count_of_its_configuration_or_that_it_is_missing():
    rows = [count("b", 3), count("b", 9, code="other"), count("b", 9, bundle="another"),
            count("c", 9, bundle="another"),
            {"side": "aff3ct", "code": "c", "configuration": "d none f32", "uncounted": "no memory"}]
    for batch in (8, 16):
        rows += [reading(side, kind, [[1000]], batch=batch)
                 for side, kind in (("gf2", "a"), ("aff3ct", "b"), ("aff3ct", "c"), ("aff3ct", "d"))]
    table = load("quick-compare-table").render(rows, "c")
    shown = [line.split()[1:6] for line in table.splitlines()
             if line.startswith(("  gf2 ", "  aff3ct "))]
    assert shown == 2 * [["a", "none", "f32", "50", "1/8"], ["b", "none", "f32", "50", "3/128"],
                         ["c", "none", "f32", "50", "missing"], ["d", "none", "f32", "50", "missing"]]
    assert "  no error count of aff3ct d none f32: no memory" in table.splitlines()


def test_a_scalar_configuration_is_skipped_only_below_the_qualified_incumbent():
    from comparison_readings import skipped_entry

    cell = ("c", 12, 8, "pinned")
    # 8 frames per 1000 ns at one worker: at most 24 times that with twelve.
    alone = reading("aff3ct", "slow", [[1000] * 10])["run"]

    def incumbent(call_ns, calls=100, **cell):
        return reading("aff3ct", "fast", [[call_ns] * calls] * 12, simd="INTER", **cell)["run"]

    def entry(readings, config="slow none f32", cell=cell, qualified=("c fast INTER f32",)):
        return skipped_entry(cell, config, readings, set(qualified))

    skipped = entry([alone, incumbent(499)])
    assert skipped["configuration"] == "slow none f32"
    assert skipped["skipped"] == {
        "one_worker_upper_frames_per_second": pytest.approx(8e6), "one_worker_batch": 8,
        "one_worker_llrs_sha256": "bundle", "workers": 12, "factor": 2,
        "incumbent": "fast INTER f32",
        "incumbent_lower_frames_per_second": pytest.approx(96e9 / 499),
        "incumbent_llrs_sha256": "bundle"}
    skipped["llrs_sha256"] = "bundle"
    render = load("quick-compare-table").render
    assert "slow none f32 (errors missing): " in render([skipped, count("slow", 9, bundle="another")], "c")
    line = render([skipped, count("slow", 3)], "c").splitlines()[-1]
    for part in ("slow none f32 (errors 3/128): ", "8000000.0 frames/s x 12 workers x 2", "fast INTER f32",
                 f"{96e9 / 499:.1f}"):
        assert part in line

    # The product reaches the bound, or a reading or the qualification is missing.
    assert entry([alone, incumbent(500)]) is None
    assert entry([alone, incumbent(499), incumbent(600)]) is None
    assert entry([alone, reading("aff3ct", "slow", [[900] * 10])["run"], incumbent(499)]) is None
    assert entry([incumbent(499)]) is None
    assert entry([alone, incumbent(100)], qualified=()) is None
    assert entry([alone, incumbent(100)], qualified=("other fast INTER f32",)) is None
    assert entry([alone, incumbent(100, calls=99)]) is None
    assert entry([alone, incumbent(100, pinning="unpinned")]) is None
    # Another batch at one worker states nothing about this cell.
    assert entry([{**alone, "batch": 16}, incumbent(100)]) is None
    # Inter-frame decoders and one-worker cells are always timed.
    assert entry([{**alone, "simd": "INTER"}, incumbent(100)], "slow INTER f32") is None
    assert entry([alone, incumbent(100)], cell=("c", 1, 8, "pinned")) is None

    # The reading at batch 8 stands for larger batches, with one worker too.
    large = incumbent(1990, batch=32)
    assert entry([alone, large], cell=("c", 12, 32, "pinned"))["skipped"]["one_worker_batch"] == 8
    assert entry([alone, incumbent(2000, batch=32)], cell=("c", 12, 32, "pinned")) is None
    single = reading("aff3ct", "fast", [[990] * 100], simd="INTER", batch=16)["run"]
    assert entry([alone, single], cell=("c", 1, 16, "pinned"))["skipped"]["workers"] == 1


QUICK_COMPARE_STUB = r"""#!/bin/bash
echo "$(basename "$0") $*" >> "$STUB_LOG"
case $1 in
--digests) exit ;;
--candidates)
    printf 'a none f32\t\nb none f32\t\nc none f32\ttoo wide\n'; exit ;;
--errors)
    [[ $4 == b ]] && { echo "no decoder" >&2; exit 1; }
    printf '{"code":"%s","kind":"%s","simd":"%s","precision":"%s",' "${@:3:4}"
    printf '"llrs_sha256":"%s","frame_errors":3,"quality_frames":128}\n' "$3"; exit ;;
--group) sed 's/.*/{"failed":"&"}/'; exit ;;
esac
[[ $3 == "${STUB_FAIL:-}" ]] && { echo "no run" >&2; exit 1; }
printf '{"code":"%s","kind":"%s","simd":"%s","precision":"%s","workers":%s,"batch":%s,' "${@:2:6}"
printf '"pinning":"%s","iteration_cap":1,"frame_errors":0,"quality_frames":1,' "$9"
printf '"llrs_sha256":"%s","call_ns":[[%s]],"first_frames":[[0]],' "$2" "$((1000 * $6))"
printf '"frames_per_second":1.0,"info_mbps":1.0,"settings":{}}\n'
"""


@pytest.fixture
def quick_compare(tmp_path):
    """Runs quick-compare.sh over stub executables; returns its raw file, rows, calls and table."""
    repository = tmp_path / "repository"
    shutil.copytree(ROOT / "experiments" / "common", repository / "experiments" / "common",
                    ignore=shutil.ignore_patterns("__pycache__"))
    harness = repository / "experiments" / "aff3ct-ldpc-gaps"
    harness.mkdir()
    for name in ("quick-compare.sh", "quick-compare-table.py", "comparison_readings.py", "speed_screen.py",
                 "arms.json"):
        shutil.copy(HERE / name, harness / name)
    subprocess.run(["git", "init", "-q", repository], check=True)
    for arm in json.loads((HERE / "arms.json").read_text())["codes"].values():
        bundle = tmp_path / "bundles" / arm["bundle"]
        bundle.mkdir(parents=True)
        (bundle / "manifest.json").write_text(json.dumps({"llrs_sha256": arm["code"]}))
    release, commands = tmp_path / "target" / "release", tmp_path / "commands"
    release.mkdir(parents=True)
    commands.mkdir()
    metadata = json.dumps({"target_directory": str(tmp_path / "target")})
    for path, text in [(release / "gf2-fast-bench", QUICK_COMPARE_STUB),
                       (release / "aff3ct-fast-bench", QUICK_COMPARE_STUB),
                       (commands / "cargo", f"#!/bin/bash\necho '{metadata}'\n")]:
        path.write_text(text)
        path.chmod(0o755)
    log, runs = tmp_path / "log", []

    def run(*arguments, **environment):
        log.write_text("")
        out = repository / "target" / "aff3ct-ldpc-gaps" / "quick-compare"
        shutil.rmtree(out, ignore_errors=True)
        table = subprocess.run(
            ["bash", harness / "quick-compare.sh", *arguments, "--measure"], check=True,
            capture_output=True, text=True,
            env={**os.environ, "PATH": f"{commands}:{os.environ['PATH']}", "STUB_LOG": str(log),
                 "GF2_AFF3CT_ROOT": str(tmp_path), "GF2_LDPC_BUNDLES": str(tmp_path / "bundles"),
                 **environment}).stdout
        (written,) = out.glob("*.jsonl")
        raw = tmp_path / f"run{len(runs)}.jsonl"
        shutil.copy(written, raw)
        runs.append(raw)
        rows = [json.loads(line) for line in raw.read_text().splitlines()]
        return raw, rows, log.read_text().splitlines(), table

    return run


def orders(rows):
    cells = {}
    for row in rows:
        if "run" in row:
            run = row["run"]
            key = run["code"], run["workers"], run["batch"], run["pinning"]
            cells.setdefault(key, []).append((row["order"], row["side"], run["kind"]))
    return cells


def test_quick_compare_orders_each_cell_by_its_own_digest(quick_compare):
    first = orders(quick_compare()[1])
    for runs in first.values():
        assert [order for order, *_ in runs] == [0, 1, 2, 3]
        assert {tuple(name) for _, *name in runs} == {
            (side, kind) for side in ("gf2", "aff3ct") for kind in "ab"}
    assert len({tuple(runs) for runs in first.values()}) > len(first) // 2
    for cell, runs in first.items():
        text = " ".join(map(str, cell))
        digests = [hashlib.sha256(f"{text} {side} {kind} none f32".encode()).hexdigest()
                   for _, side, kind in runs]
        assert digests == sorted(digests)
    assert not any(workers > 1 and batch == 1 for _, workers, batch, _ in first)
    assert orders(quick_compare()[1]) == first


def test_quick_compare_counts_each_configuration_once_outside_the_timed_runs(quick_compare):
    raw, rows, calls, _ = quick_compare("--errors")
    counted = [call.split()[3:] for call in calls if " --errors " in call]
    codes = ("dvb-t2-r12", "nr-bg1-r12")
    assert counted == [[code, kind, "none", "f32"] for code in codes for kind in "ab"]
    assert not any("run" in row for row in rows)
    assert [row["uncounted"] for row in rows if "uncounted" in row] == ["no decoder"] * 2

    _, rows, calls, table = quick_compare(QUICK_COMPARE_PRIOR=str(raw), QUICK_COMPARE_AFF3CT="^a ")
    assert not any(" --errors " in call for call in calls)
    assert [row["count"]["frame_errors"] for row in rows if "count" in row] == [3, 3]
    cells = len(orders(rows))
    assert table.count(" 3/128 ") == cells and "missing" not in table


def test_quick_compare_shows_the_count_of_a_configuration_whose_run_failed(quick_compare):
    _, rows, _, table = quick_compare(STUB_FAIL="a", QUICK_COMPARE_AFF3CT="^a ")
    failed = [row for row in rows if "failed" in row and row["side"] == "aff3ct"]
    assert failed and all(row["llrs_sha256"] == row["code"] for row in failed)
    assert table.count("  failed aff3ct a none f32 (errors 3/128): no run") == len(failed)


def test_quick_compare_skips_a_scalar_configuration_the_incumbent_dominates(quick_compare, tmp_path):
    cells = list(orders(quick_compare(QUICK_COMPARE_CELLS="^[0-9]+ 8 ")[1]))
    assert {batch for _, _, batch, _ in cells} == {8}
    workers = max(workers for _, workers, _, _ in cells)
    if workers == 1:
        pytest.skip("on one physical core no cell of several workers has batch 8")
    prior, qualified = tmp_path / "prior.jsonl", tmp_path / "qualified"
    single = reading("aff3ct", "a", [[1000]], code="nr-bg1-r12")
    fast = reading("aff3ct", "b", [[1] * 100] * workers, code="nr-bg1-r12")
    prior.write_text("".join(json.dumps(row) + "\n" for row in (single, fast)))
    qualified.write_text("nr-bg1-r12 b none f32\n")
    _, rows, calls, table = quick_compare(
        QUICK_COMPARE_CELLS=f"^{workers} 8 ", QUICK_COMPARE_PRIOR=str(prior),
        QUICK_COMPARE_QUALIFIED=str(qualified))
    (skipped,) = [row for row in rows if "skipped" in row]
    assert (skipped["code"], skipped["configuration"]) == ("nr-bg1-r12", "a none f32")
    assert skipped["llrs_sha256"] == "nr-bg1-r12"
    assert table.count("  skipped aff3ct a none f32 (errors 3/128): ") == 1
    timed = [call.split()[2:4] for call in calls
             if call.startswith("aff3ct-fast-bench ") and " --" not in call]
    assert sorted(timed) == [["dvb-t2-r12", "a"], ["dvb-t2-r12", "b"], ["nr-bg1-r12", "b"]]


FAST, SLOW, SCALAR = "fast INTER f32", "slow INTER f32", "one none f32"
GRID = [[1, 1, "pinned"], [1, 8, "pinned"], [1, 16, "pinned"], [12, 8, "pinned"]]


def screen_of(rows, *, grid=GRID, leading=(8, 16), again=None, clearance="decision", **arms):
    """The screen of one code whose leader candidate at the batches `leading` is FAST."""
    from speed_screen import Screen

    code = {"screen": "at-limit", "candidates": {str(batch): [FAST] for batch in leading},
            "aff3ct": {FAST: {"frozen": "fast-frozen"}, **arms}, "gf2": {}}
    if again:
        code["again"] = again
    inventory = {"aff3ct": lambda code, batch: [SCALAR] + [FAST, SLOW] * (batch >= 8),
                 "gf2": lambda code, batch: []}
    return Screen({"clearance": clearance, "cells": grid, "codes": {"c": code}}, inventory, rows)


def screened(use, config, call_ns, *, workers=1, batch=8, calls=13):
    kind, simd, precision = config.split()
    row = reading("aff3ct", kind, [[call_ns] * calls] * workers, simd=simd, precision=precision, batch=batch)
    return {**row, "use": use}


def states(screen):
    return {(cell[1:3], config): state for cell, config, state, _ in screen.dispositions()}


def test_window_one_reads_candidates_at_their_frozen_point_and_scalars_alone():
    plan = screen_of([]).plan(1)
    assert {(run["use"], run["configuration"], run["workers"], run["batch"], run["calls"], run["bundle"])
            for run in plan} == {
        ("first", SCALAR, 1, 1, "13x1", "at-limit"), ("first", SCALAR, 1, 8, "13x1", "at-limit"),
        ("first", SLOW, 1, 8, "13x1", "at-limit"), ("first", SLOW, 1, 16, "13x1", "at-limit"),
        ("first", SLOW, 12, 8, "13x1", "at-limit"), ("leader", FAST, 1, 8, "100x1", "fast-frozen"),
        ("leader", FAST, 1, 16, "100x1", "fast-frozen"), ("leader", FAST, 12, 8, "17x6", "fast-frozen")}
    unqualified = screen_of([])
    unqualified.codes["c"]["aff3ct"] = {}
    with pytest.raises(ValueError, match="candidate without qualification"):
        unqualified.plan(1)
    unqualified.codes["c"]["aff3ct"] = {FAST: {"failed": "no crossing"}}
    assert FAST not in {run["configuration"] for run in unqualified.plan(1)}


def window_one(slow, scalar):
    """Window 1 with FAST at 1000 ns a frame, and the others at the given ones."""
    return [screened("leader", FAST, 8000, calls=100), screened("leader", FAST, 16000, batch=16, calls=100),
            screened("leader", FAST, 8000, workers=12, calls=102),
            screened("first", SCALAR, scalar, batch=1), screened("first", SCALAR, 8 * scalar),
            screened("first", SLOW, 8 * slow), screened("first", SLOW, 16 * slow, batch=16),
            screened("first", SLOW, 8 * slow, workers=12)]


def test_the_first_screen_applies_the_guard_and_judges_scalars_at_batch_eight():
    kept = states(screen_of(window_one(1250, 2000)))
    assert kept == {
        ((1, 1), SCALAR): "open", ((1, 8), SCALAR): "left", ((1, 16), SCALAR): "uncalibrated",
        ((12, 8), SCALAR): "uncalibrated",
        **{(cell, FAST): "open" for cell in ((1, 8), (1, 16), (12, 8))},
        **{(cell, SLOW): "uncalibrated" for cell in ((1, 8), (1, 16), (12, 8))}}
    left = states(screen_of(window_one(1251, 2001)))
    assert {key for key, state in left.items() if state == "left"} == {
        (cell, config) for cell in ((1, 8), (1, 16), (12, 8)) for config in (SCALAR, SLOW)}


def test_the_second_screen_reads_at_the_limit_and_the_final_window_needs_qualification():
    rows = window_one(1200, 3000)
    with pytest.raises(ValueError, match="uncalibrated"):
        screen_of(rows, **{SLOW: {}}).plan(2)
    calibrated = {SLOW: {"limit": "slow-limit"}, SCALAR: {"frozen": "scalar-frozen"}}
    plan = screen_of(rows, **calibrated).plan(2)
    assert [(run["use"], run["configuration"], run["bundle"], run["calls"]) for run in plan] == [
        ("second", SLOW, "slow-limit", calls) for calls in ("100x1", "100x1", "16x1")]
    rows += [screened("second", SLOW, 8 * 1300, calls=100), screened("second", SLOW, 16 * 1200, batch=16, calls=100),
             screened("second", SLOW, 8 * 1300, workers=12, calls=16)]
    with pytest.raises(ValueError, match="open without qualification"):
        screen_of(rows, **calibrated).plan(3)
    calibrated[SLOW]["frozen"] = "slow-frozen"
    final = screen_of(rows, **calibrated).plan(3)
    assert {(run["configuration"], run["workers"], run["batch"], run["bundle"]) for run in final} == {
        (SCALAR, 1, 1, "scalar-frozen"), (SLOW, 1, 16, "slow-frozen"),
        *((FAST, workers, batch, "fast-frozen") for workers, batch in ((1, 8), (1, 16), (12, 8)))}
    calibrated[SLOW] = {"failed": "not qualified"}
    assert SLOW not in {run["configuration"] for run in screen_of(rows, **calibrated).plan(3)}


def test_the_campaign_stops_after_window_one_without_a_recorded_clearance():
    rows, arms = window_one(1200, 3000), {SLOW: {"limit": "slow-limit"}, SCALAR: {"frozen": "scalar-frozen"}}
    for clearance in (None, "", " ", True):
        stopped = screen_of(rows, clearance=clearance, **arms)
        assert stopped.plan(1)
        for window in (2, 3):
            with pytest.raises(ValueError, match="no recorded clearance"):
                stopped.plan(window)
    assert screen_of(rows, **arms).plan(2)


def test_a_result_states_the_limit_on_coupled_waves_and_every_unqualified_decoder():
    from speed_screen import COUPLED_WAVES_LIMIT, result

    # Bounds remove SLOW everywhere but in (12,8), and SCALAR everywhere but at batch 1.
    rows = window_one(1300, 3000)
    rows[-1] = screened("first", SLOW, 8 * 1200, workers=12)
    arms = {SLOW: {"failed": "no crossing", "wave": 8}, SCALAR: {"failed": "interval missed", "wave": 1}}
    screen = screen_of(rows, **arms)
    screen.codes["c"]["gf2"] = {"lanes avx2 f32": {"failed": "not calibrated", "wave": 8}}
    screen.inventory["gf2"] = lambda code, batch: ["lanes avx2 f32"] * (batch == 16)
    with pytest.raises(ValueError, match="fast INTER f32: unread"):
        result(screen, rows)
    final = [screened("final", FAST, 1000 * batch, workers=workers, batch=batch, calls=102)
             for workers, batch in ((1, 8), (1, 16), (12, 8))]
    text = result(screen, rows + final)
    table, stated = text.split(COUPLED_WAVES_LIMIT)
    assert table.count(FAST.rsplit(" ", 1)[0]) == 3
    assert stated.strip().splitlines() == [
        "Decoders that failed calibration or qualification:",
        "  c aff3ct wave 1: 1", "  c aff3ct wave 8: 1", "  c gf2 wave 8: 1", "",
        "Unqualified decoders that no bound had shown to be slower than the leader:",
        "  c gf2 lanes avx2 f32 (wave 8): not calibrated; in cells 1 16 pinned",
        f"  c aff3ct {SLOW} (wave 8): no crossing; in cells 12 8 pinned",
        f"  c aff3ct {SCALAR} (wave 1): interval missed; in cells 1 1 pinned"]
    assert screen_of(window_one(1200, 3000)).limits().endswith("slower than the leader:\n  none")
    del arms[SLOW]["wave"]
    with pytest.raises(ValueError, match="states its wave"):
        screen_of(rows, **arms).limits()


def test_the_stated_limit_is_the_registered_one():
    from speed_screen import COUPLED_WAVES_LIMIT

    # A changed word is a change of the registered rule.
    assert hashlib.sha256(COUPLED_WAVES_LIMIT.encode()).hexdigest() == "7aeec01bcf70c838dc37e7fddfe46efc6869419290e888f091fe6fc40b4fa8d0"


def test_a_code_with_a_second_reading_drops_only_what_both_remove():
    grid = [[1, 1, "pinned"]]

    def judged(*second, **arm):
        return screen_of([screened("leader", FAST, 1000, batch=1, calls=384),
                            screened("first", SCALAR, 2000, batch=1),
                            *(screened("again", SCALAR, time, batch=1) for time in second)],
                         grid=grid, leading=(1,), again="other-frames", **{SCALAR: arm})

    (run,) = judged().plan(2)
    assert (run["use"], run["bundle"], run["calls"]) == ("again", "other-frames", "13x1")
    assert states(judged(2000))[(1, 1), SCALAR] == "left"
    assert states(judged(1100))[(1, 1), SCALAR] == "open"
    # A calibration that failed for another cell stands.
    assert states(judged(1100, failed="no crossing"))[(1, 1), SCALAR] == "out"


def test_the_audit_names_a_later_reading_beyond_an_earlier_bound():
    rows = window_one(1200, 1200)
    assert not list(screen_of(rows).audit())
    rows += [screened("final", SLOW, 8 * 900, calls=100),
             screened("final", SCALAR, 8 * 500, workers=12, calls=102)]
    found = [(row["configuration"], row["against"]) for row in screen_of(rows).audit()]
    assert found == [(SLOW, "first"), (SCALAR, "one worker")]


def test_groups_load_a_bundle_once_and_rotate_and_final_readings_go_by_cell():
    from speed_screen import processes

    def planned(use, cell, config, bundle):
        workers, batch, pinning = cell
        return {"side": "aff3ct", "use": use, "code": "c", "workers": workers, "batch": batch,
                "pinning": pinning, "calls": "13x1", "bundle": bundle, "configuration": config}

    names = [f"{kind} INTER f32" for kind in "abc"]
    group, other = processes([*(planned("first", cell, name, "one") for cell in GRID[1:] for name in names),
                              planned("leader", GRID[1], FAST, "two")])
    assert [run["configuration"] for run in other] == [FAST]
    orders = [[run["configuration"] for run in group[start:start + 3]] for start in (0, 3, 6)]
    assert [run["batch"] for run in group] == [8] * 3 + [16] * 3 + [8] * 3
    assert orders[1] == orders[0][1:] + orders[0][:1] and orders[2] == orders[1][1:] + orders[1][:1]

    final = list(processes([planned("final", cell, name, name) for name in names for cell in GRID[1:]]))
    assert all(len(runs) == 1 for runs in final)
    assert [run["batch"] for (run,) in final] == [8] * 3 + [16] * 3 + [8] * 3
    for start in (0, 3, 6):
        digests = [hashlib.sha256(f"c {run['workers']} {run['batch']} pinned aff3ct {run['configuration']}"
                                  .encode()).hexdigest() for (run,) in final[start:start + 3]]
        assert digests == sorted(digests)


def test_quick_compare_times_the_plan_of_a_screen_and_nothing_else(quick_compare, tmp_path):
    plan = tmp_path / "plan"
    plan.write_text("".join(json.dumps({
        "side": side, "use": "first", "code": "nr-bg1-r12", "workers": 1, "batch": 8, "pinning": "pinned",
        "calls": "13x1", "bundle": "point", "configuration": "a none f32"}) + "\n" for side in ("gf2", "aff3ct")))
    _, rows, calls, _ = quick_compare(QUICK_COMPARE_SCREEN=str(plan))
    assert [(call.split()[0], *call.split()[1:]) for call in calls if "--digests" not in call] == [
        (f"{side}-fast-bench", "--group", str(tmp_path / "bundles" / "point"), "nr-bg1-r12")
        for side in ("gf2", "aff3ct")]
    assert [(row["side"], row["failed"]) for row in rows] == [
        (side, "a none f32 1 8 13x1 pinned") for side in ("gf2", "aff3ct")]
    _, rows, calls, _ = quick_compare("--errors", QUICK_COMPARE_SCREEN=str(plan))
    assert [call for call in calls if "--digests" not in call] == [
        f"gf2-fast-bench --errors {tmp_path / 'bundles' / 'point'} nr-bg1-r12 a none f32 1 8 13x1 pinned"]
    assert [(row["side"], row["count"]["frame_errors"]) for row in rows] == [("gf2", 3)]


def test_a_gf2_count_belongs_to_its_batch_and_worker_count():
    render = load("quick-compare-table").render
    run = reading("gf2", "lanes", [[1000] * 13])
    run["run"] |= {"frame_errors": None, "quality_frames": None}
    counted = count("lanes", 5)
    counted["count"] |= {"workers": 1, "batch": 8}
    assert " 5/128 " in render([run, {**counted, "side": "gf2"}], "c")
    counted["count"]["batch"] = 16
    assert " missing " in render([run, {**counted, "side": "gf2"}], "c")


def test_every_planned_run_leaves_a_raw_line_when_its_process_ends_early(tmp_path):
    from speed_screen import execute

    stub = tmp_path / "bench"
    stub.write_text("""#!/bin/bash
echo "$*" >> "$(dirname "$0")/log"
while read -r kind simd precision workers batch calls pinning; do
    case $kind in
    bad) echo '{"failed":"no decoder"}' ;;
    end) exit 1 ;;
    *) echo "{\\"kind\\":\\"$kind\\",\\"calls\\":\\"$calls\\"}" ;;
    esac
done
""")
    stub.chmod(0o755)
    plan = [{"side": "aff3ct", "use": "first", "code": "c", "workers": 1, "batch": batch, "pinning": "pinned",
             "calls": "13x1", "bundle": "b", "configuration": f"{kind} INTER f32"}
            for batch, kind in ((8, "good"), (16, "bad"), (32, "end"), (64, "late"))]
    execute(plan, tmp_path / "raw", {"aff3ct": str(stub)}, "bundles")
    rows = [json.loads(line) for line in (tmp_path / "raw").read_text().splitlines()]
    assert (tmp_path / "log").read_text() == "--group bundles/b c\n"
    assert [row["order"] for row in rows] == [0, 1, 2, 3]
    assert rows[0]["run"] == {"kind": "good", "calls": "13x1"}
    assert [(row["batch"], row["failed"]) for row in rows[1:]] == [
        (16, "no decoder"), *((batch, "the process ended before this run") for batch in (32, 64))]


def test_output_under_a_linked_target_is_accepted(tmp_path, monkeypatch):
    """A repository whose target/ is a symbolic link to another disk still owns its output."""
    import campaign

    repository, elsewhere = tmp_path / "repository", tmp_path / "elsewhere"
    repository.mkdir()
    elsewhere.mkdir()
    (repository / "target").symlink_to(elsewhere, target_is_directory=True)
    monkeypatch.setattr(campaign, "ROOT", repository)
    assert campaign.output_path(repository / "target" / "run") == repository / "target" / "run"
    assert campaign.output_path(elsewhere / "run") == repository / "target" / "run"
    assert campaign.repository_relative(elsewhere / "run") == "target/run"
    (elsewhere / "escape").symlink_to(tmp_path, target_is_directory=True)
    for outside in (tmp_path / "outside", repository / "target" / "escape" / "outside"):
        with pytest.raises(ValueError):
            campaign.output_path(outside)


def test_late_audit_withdraws_related_removals_and_replay_requires_recovery():
    from speed_screen import Screen, result

    peer = "horizontal-layered:ms:25 INTER i16q64"
    witness = "horizontal-layered:nms-0.75:50 INTER f32"
    other = "vertical-layered:ms:25 INTER i16q64"
    cell = ("c", 1, 16, "pinned")
    config = {"cells": [[1, 16, "pinned"]], "clearance": "decision", "codes": {"c": {
        "candidates": {"16": [FAST]}, "aff3ct": {
            FAST: {"frozen": "leader"}, witness: {"frozen": "witness"}}}}}
    arms = [FAST, witness, peer, other]
    inventory = {"gf2": lambda *_: [], "aff3ct": lambda *_: arms}

    def replay():
        return Screen(config, inventory, rows)

    def at(use, arm, ns):
        return screened(use, arm, 16 * ns, batch=16, calls=13 if use == "first" else 100)

    rows = [at("leader", FAST, 1000), at("first", witness, 1200),
            at("first", peer, 1400), at("first", other, 1400), at("final", FAST, 1000)]
    prior = replay()
    assert prior.judge(cell, peer)[0] == "left"
    rows.append(at("final", witness, 900))
    with pytest.raises(ValueError, match="qualification"):
        result(prior, rows)
    restored = replay()
    assert restored.judge(cell, peer)[0] == "open"
    assert restored.judge(cell, other)[0] == "left"
    config["codes"]["c"]["aff3ct"][peer] = {"frozen": "recovered"}
    assert [run["configuration"] for run in replay().plan(3)] == [peer]
    with pytest.raises(ValueError, match="unread"):
        result(replay(), rows)
    rows.append(at("final", peer, 1400))
    assert "horizontal-layered:ms:25" in result(replay(), rows)
    assert list(replay().audit()) == list(restored.audit())


def test_one_worker_contradiction_reopens_the_dependent_scalar_cells():
    rows = window_one(1500, 3000)
    rows.append(screened("final", SCALAR, 8 * 500, workers=12, calls=102))
    recovered = states(screen_of(rows))
    assert recovered[(1, 16), SCALAR] == recovered[(12, 8), SCALAR] == "open"
    assert recovered[(1, 8), SCALAR] == "left"
    assert recovered[(12, 8), SLOW] == "left"


def test_second_screen_contradiction_retains_the_other_cells_through_qualification():
    rows = window_one(1200, 3000)
    rows += [screened("second", SLOW, 8 * 1300, calls=100),
             screened("second", SLOW, 16 * 1200, batch=16, calls=100)]
    assert states(screen_of(rows))[(1, 8), SLOW] == "left"
    rows.append(screened("final", SLOW, 16 * 800, batch=16, calls=100))
    screen = screen_of(rows)
    assert states(screen)[(1, 8), SLOW] == "open"
    assert screen.judge(("c", 1, 8, "pinned"), SLOW)[1]["withdrawn"]["use"] == "second"
    assert states(screen)[(1, 16), SCALAR] == "left"
