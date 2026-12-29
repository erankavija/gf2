"""Behavioral contracts for configuration, build pins and resumable launchers."""

import importlib.util
import json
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


def test_quick_compare_table_states_routes_ratios_and_every_exclusion():
    cell = {"code": "c", "workers": 1, "batch": 8, "pinning": "pinned"}

    def run(side, kind, fps, settings, precision="f32"):
        return {"side": side, "run": {**cell, "kind": kind, "simd": "none", "precision": precision,
                                      "iteration_cap": 50, "frame_errors": 1, "quality_frames": 8,
                                      "frames_per_second": fps, "info_mbps": 1.0,
                                      "settings": settings}}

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
        {"side": "aff3ct", **cell, "configuration": "d", "failed": "no memory"},
        {"side": "aff3ct", **cell, "code": "other", "configuration": "e", "excluded": "elsewhere"},
    ]
    table = load("quick-compare-table").render(rows, "c")
    for line in ("  ratio 2.000", "  public default ratio 0.750", "  flooding ratio 1.500",
                 "  excluded aff3ct 2: too wide", "  failed aff3ct d: no memory"):
        assert line in table.splitlines()
    assert "  Qc(Avx2)*" in table and "  Layered(Avx2)\n" in table
    assert "flooding:ms:50 none i8q0.5 " in " ".join(table.split())
    assert "elsewhere" not in table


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
