#!/usr/bin/env python3
"""Refuses copied inputs, raw single-host output and oversized files in git.

Enforces `@/inv/committed-evidence-budget`. Limits and exceptions live in
`tracked-budget.toml`; limits may only fall. The configuration carries no
tree limit and is refused when it declares one. A merge that takes a parent's
configuration byte for byte is judged against the other parents only, and its
commit-added size excludes the paths it takes from them. A JSON, TOML or YAML document
the path rules admit under `record_documents` is also read, and refused when any member name
matches `record_members`, the vocabulary of an execution record, or, under
`workflow_documents`, `workflow_record_members`. A Markdown document under
`markdown_documents` is refused when its title declares a receipt, when a
`name: value` line records one of those members, or when a table has a
`measurement_columns` header over numeric body cells. A CSV or TSV
table under `table_documents` is refused when a header cell names one of
`measurement_columns`.

TOML uses `tomllib`. YAML's line grammar reads block mapping keys (word/dot/
hyphen names or unescaped quoted keys), including nested and sequence mappings, with scalar or
collection values; it skips block scalar contents. Flow mappings, complex
keys and alias expansion are outside the grammar. All three formats use the
same record-member, path and exception rules.

  check-tracked-budget.py                 check the tree at HEAD
  check-tracked-budget.py --staged        check the index and staged additions
  check-tracked-budget.py --range REVS    check each commit in a `git rev-list` range
  check-tracked-budget.py --self-test
"""

import argparse
import fnmatch
import json
import os
import re
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

CONFIG = "scripts/tracked-budget.toml"
EMPTY_TREE = "4b825dc642cb6eb9a060e54bf8d69288fbee4904"


def git(*args, cwd=None):
    return subprocess.run(
        ["git", *args], cwd=cwd, check=True, capture_output=True, text=True
    ).stdout


def read_config(ref, cwd):
    """Reads the budget files from `ref`, or from the index when `ref` is empty."""
    prefix = f"{ref}:" if ref else ":"
    config = tomllib.loads(git("show", f"{prefix}{CONFIG}", cwd=cwd))
    return config


def tree_sizes(treeish, cwd):
    sizes = {}
    for line in git("ls-tree", "-r", "-l", "-z", treeish, cwd=cwd).split("\0"):
        if not line:
            continue
        meta, path = line.split("\t", 1)
        size = meta.split()[3]
        if size != "-":
            sizes[path] = int(size)
    return sizes


def excepted(path, config):
    return any(fnmatch.fnmatch(path, e["path"]) for e in config.get("exception", []))


def path_faults(paths, config):
    forbidden = [re.compile(p) for p in config["forbidden_paths"]]
    return [
        f"forbidden path: {path}"
        for path in paths
        if any(p.search(path) for p in forbidden)
        and not excepted(path, config)
    ]


def record_faults(paths, config, read):
    """Admitted data documents that carry an execution record.

    `read(path)` returns the document's text at the revision being checked.
    """
    documents = re.compile(config.get("record_documents", "(?!)"))
    faults = []
    for path in paths:
        if not documents.search(path) or path_faults([path], config) or excepted(path, config):
            continue
        members = _record_members(path, config)
        try:
            text = read(path)
            if path.endswith((".yaml", ".yml")):
                names = set(_yaml_member_names(text))
            else:
                document = tomllib.loads(text) if path.endswith(".toml") else json.loads(text)
                names = set(_member_names(document))
        except (json.JSONDecodeError, tomllib.TOMLDecodeError):
            kind = "TOML" if path.endswith(".toml") else "JSON"
            faults.append(f"{path}: not {kind}, so its members cannot be checked")
            continue
        found = sorted(n for n in names if any(m.fullmatch(n) for m in members))
        if found:
            faults.append(f"{path}: execution record members {', '.join(found)}")
    return faults


NUMERIC_CELL = re.compile(
    r"[~≈<>±+-]?\s*\d[\d,._ ]*(?:[eE][+-]?\d+|\s*[×x]\s*10\^?\{?[+-−]?\d+\}?)?"
    r"(?:\s*/\s*\d[\d,._]*)?\s*(?:%|×|x|[A-Za-zµ/]{1,8}(?:/[A-Za-z]+)?)?"
)
RECORDED_VALUE = re.compile(r"[0-9a-f]{16,}|-?\d[\d,._:]*\s*[A-Za-zµ%]{0,4}|\d{4}-\d\d-\d\dT[\d:.]+Z?")
KEY_VALUE = re.compile(r"\s*(?:[-*]\s+)?`?([a-z][a-z0-9_]*)`?\s*:\s*`?([^`\s][^`]*?)`?\s*$")


def markdown_faults(paths, config, read):
    """Admitted Markdown documents that carry a receipt or a result table.

    A receipt declares itself in its first heading or its front matter
    `title`, or records a `record_members` member as a `name: value` line
    with a literal value. A result table has a header cell matching
    `measurement_columns` over a column whose body cells are mostly numeric.
    """
    documents = re.compile(config.get("markdown_documents", "(?!)"))
    title = re.compile(config.get("receipt_title", "(?!)"), re.IGNORECASE)
    columns = _columns(config)
    faults = []
    for path in paths:
        if not documents.search(path) or path_faults([path], config) or excepted(path, config):
            continue
        members = _record_members(path, config)
        lines = read(path).splitlines()
        found = _receipt_title(lines, title)
        for number, line in enumerate(lines, 1):
            pair = KEY_VALUE.fullmatch(line)
            if pair and any(m.fullmatch(pair[1]) for m in members) and RECORDED_VALUE.fullmatch(pair[2]):
                found.append(f"record line {number}")
        found += [f"result table line {n}" for n in _result_tables(lines, columns)]
        if found:
            faults.append(f"{path}: {', '.join(found)}")
    return faults


def table_faults(paths, config, read):
    """Admitted CSV and TSV tables whose header names a measurement column."""
    documents = re.compile(config.get("table_documents", "(?!)"))
    columns = _columns(config)
    faults = []
    for path in paths:
        if not documents.search(path) or path_faults([path], config) or excepted(path, config):
            continue
        header = next(iter(read(path).splitlines()), "")
        cells = [cell.strip().strip('"') for cell in re.split(r"[,\t]", header)]
        found = [cell for cell in cells if columns.search(cell)]
        if found:
            faults.append(f"{path}: result table columns {', '.join(found)}")
    return faults


def _record_members(path, config):
    """`record_members`, and under `workflow_documents` the workflow members too."""
    names = list(config.get("record_members", []))
    if re.search(config.get("workflow_documents", "(?!)"), path):
        names += config.get("workflow_record_members", [])
    return [re.compile(name) for name in names]


def _columns(config):
    return re.compile(
        r"(?<![\w])(?:" + "|".join(config.get("measurement_columns", ["(?!)"])) + r")(?![\w])",
        re.IGNORECASE,
    )


def _receipt_title(lines, title):
    if lines[:1] == ["---"]:
        for line in lines[1:]:
            if line == "---":
                break
            if line.startswith("title:") and title.search(line):
                return ["receipt title"]
    heading = next((line for line in lines if line.startswith("# ")), "")
    return ["receipt title"] if title.search(heading) else []


def _cells(line):
    return [cell.strip().strip("`*").strip() for cell in line.strip().strip("|").split("|")]


def _result_tables(lines, columns):
    """First lines of tables whose measurement columns hold numbers."""
    starts = []
    number = 0
    while number + 1 < len(lines):
        header, rule = lines[number], lines[number + 1]
        if not (header.lstrip().startswith("|") and re.fullmatch(r"\s*\|?[\s:|-]*-[\s:|-]*", rule)):
            number += 1
            continue
        body = []
        row = number + 2
        while row < len(lines) and lines[row].lstrip().startswith("|"):
            body.append(_cells(lines[row]))
            row += 1
        for index, name in enumerate(_cells(header)):
            values = [cells[index] for cells in body if index < len(cells) and cells[index]]
            numeric = sum(1 for value in values if NUMERIC_CELL.fullmatch(value))
            if columns.search(name) and values and 2 * numeric >= len(values) and numeric:
                starts.append(number + 1)
                break
        number = row
    return starts


def _member_names(value):
    if isinstance(value, dict):
        for name, member in value.items():
            yield name
            yield from _member_names(member)
    elif isinstance(value, list):
        for member in value:
            yield from _member_names(member)


YAML_KEY = re.compile(
    r'''^(\s*)(?:-\s+)?(?:"([^"\\]+)"|'([^']+)'|([\w.-]+))\s*:\s*(.*)$'''
)


def _yaml_member_names(text):
    """Block mapping keys, excluding text inside literal and folded scalars."""
    scalar_indent = None
    for line in text.splitlines():
        indent = len(line) - len(line.lstrip())
        if scalar_indent is not None:
            if not line.strip() or indent > scalar_indent:
                continue
            scalar_indent = None
        match = YAML_KEY.fullmatch(line)
        if match:
            yield next(key for key in match.group(2, 3, 4) if key is not None)
            if re.fullmatch(r"[|>][1-9+-]*\s*(?:#.*)?", match[5]):
                scalar_indent = indent + (2 if line.lstrip().startswith('- ') else 0)


def reader(revision, cwd):
    """Reads a path's blob at `revision`, or from the index when it is empty."""
    return lambda path: git("show", f"{revision}:{path}", cwd=cwd)


def size_faults(sizes, config):
    limit = config["max_file_bytes"]
    faults = []
    for path, size in sizes.items():
        if size > limit and not excepted(path, config):
            faults.append(f"{path}: {size} bytes exceeds {limit}")
    return faults


def tree_faults(sizes, config, read):
    faults = path_faults(sizes, config) + size_faults(sizes, config)
    faults += record_faults(sizes, config, read) + markdown_faults(sizes, config, read)
    faults += table_faults(sizes, config, read)
    return faults


REMOVED_KEYS = ("max_tree_bytes", "tree_headroom_bytes")


def config_faults(config):
    return [f"{CONFIG}: removed key {key}" for key in REMOVED_KEYS if key in config]


def added_bytes(old, new, cwd, skip=frozenset()):
    """Growth between two trees, and the new size of each added or modified path.

    `new` empty means the index. A modified file counts only its growth, so an
    append to a large log costs what it appends. Paths in `skip` are not counted.
    """
    args = ["diff", "--raw", "--no-abbrev", "--no-renames", "-z"]
    args += ["--cached", old] if not new else [old, new]
    fields = git(*args, cwd=cwd).split("\0")
    changes = [
        (fields[i].split()[2], fields[i].split()[3], fields[i + 1])
        for i in range(0, len(fields) - 1, 2)
        if fields[i].split()[4] != "D" and fields[i + 1] not in skip
    ]
    if not changes:
        return 0, {}
    objects = [blob for pair in changes for blob in pair[:2]]
    sizes = subprocess.run(
        ["git", "cat-file", "--batch-check=%(objectsize)"],
        cwd=cwd,
        input="\n".join(objects) + "\n",
        check=True,
        capture_output=True,
        text=True,
    ).stdout.splitlines()
    # An all-zero object id prints "<id> missing": a new file has no old size.
    sizes = [0 if s.endswith("missing") else int(s) for s in sizes]
    total = sum(max(0, sizes[i + 1] - sizes[i]) for i in range(0, len(sizes), 2))
    return total, {change[2]: sizes[2 * i + 1] for i, change in enumerate(changes)}


def change_faults(old, new, config, label, cwd, skip=frozenset()):
    total, _ = added_bytes(old, new, cwd, skip)
    limit = config["max_commit_added_bytes"]
    return [f"{label}: adds {total} bytes, limit {limit}"] if total > limit else []


def merge_heads(cwd):
    """Commits being merged into HEAD, empty outside a merge."""
    path = Path(cwd, git("rev-parse", "--git-path", "MERGE_HEAD", cwd=cwd).strip())
    return path.read_text().split() if path.exists() else []


def merged_paths(heads, cwd):
    """Staged paths that equal their blob in any of `heads`."""
    if not heads:
        return frozenset()
    differ = [set(git("diff", "--cached", "--name-only", "-z", head, cwd=cwd).split("\0")) for head in heads]
    staged = set(git("diff", "--cached", "--name-only", "-z", "HEAD", cwd=cwd).split("\0"))
    return frozenset(staged - set.intersection(*differ))


def ratchet_faults(config, cwd):
    """Limits may only fall against HEAD.

    A merge is also compared with each commit it merges. When its configuration
    equals one of them byte for byte it took that commit's limits, which that
    line already ratcheted, and the comparison with HEAD is skipped.
    """
    heads = merge_heads(cwd)
    keys = ("max_file_bytes", "max_commit_added_bytes")
    staged = git("rev-parse", f":{CONFIG}", cwd=cwd).strip()
    taken = False
    for head in heads:
        try:
            if git("rev-parse", f"{head}:{CONFIG}", cwd=cwd).strip() == staged:
                taken = True
                break
        except subprocess.CalledProcessError:
            continue
    faults = []
    for ref in (["HEAD"] if not taken else []) + heads:
        try:
            old_config = read_config(ref, cwd)
        except subprocess.CalledProcessError:
            continue
        for key in keys:
            if key in old_config and config.get(key, 0) > old_config[key]:
                faults.append(f"{CONFIG}: {key} rises above {ref[:9]}'s {old_config[key]}")
    return faults


def check_staged(cwd):
    config = read_config("", cwd)
    sizes = tree_sizes(git("write-tree", cwd=cwd).strip(), cwd)
    head = "HEAD" if has_head(cwd) else EMPTY_TREE
    skip = merged_paths(merge_heads(cwd), cwd)
    return (
        config_faults(config)
        + tree_faults(sizes, config, reader("", cwd))
        + change_faults(head, "", config, "staged change", cwd, skip)
        + ratchet_faults(config, cwd)
    )


def has_head(cwd):
    return (
        subprocess.run(
            ["git", "rev-parse", "-q", "--verify", "HEAD"],
            cwd=cwd,
            capture_output=True,
        ).returncode
        == 0
    )


def check_range(revisions, cwd):
    """Checks each commit against the budget of the range's newest commit.

    A merge counts only what its first parent lacks; a range whose newest
    commit predates the budget has nothing to check against.
    """
    faults = []
    commits = git("rev-list", "--reverse", "--no-merges", *revisions.split(), cwd=cwd).split()
    if not commits:
        return faults
    try:
        config = read_config(commits[-1], cwd)
    except subprocess.CalledProcessError:
        return faults
    faults += config_faults(config)
    for commit in commits:
        parents = git("rev-list", "--parents", "-n1", commit, cwd=cwd).split()[1:]
        parent = parents[0] if parents else EMPTY_TREE
        _, touched = added_bytes(parent, commit, cwd)
        label = commit[:9]
        faults += [f"{label}: {f}" for f in path_faults(touched, config)]
        faults += [f"{label}: {f}" for f in size_faults(touched, config)]
        faults += [f"{label}: {f}" for f in record_faults(touched, config, reader(commit, cwd))]
        faults += [f"{label}: {f}" for f in markdown_faults(touched, config, reader(commit, cwd))]
        faults += [f"{label}: {f}" for f in table_faults(touched, config, reader(commit, cwd))]
        faults += change_faults(parent, commit, config, label, cwd)
    return faults


def policy_faults(config):
    """The repository's own rules refuse each artifact kind and admit source."""
    refused = (
        "dev/active/x/oracle/gap.out", "experiments/a/run.stdout", "dev/x/receipt.yaml",
        "dev/active/x/receipt.toml", "dev/active/x/outcome.txt", "dev/active/x/config.json",
        "dev/active/x/campaign.toml",
        "dev/active/x/execution.log", "experiments/a/results/table.md", "dev/research/x/table.csv",
        "dev/studies/x/findings.md", "dev/archive/x/plan.md", "dev/bench_results/x.md",
        "dev/tools/x/trial-ledger.jsonl", "experiments/a/runs/r/shards/q3.jsonl", "experiments/a/runs.json",
        "experiments/a/summary.csv", "experiments/a/run.journal.jsonl",
    )
    admitted = (
        "crates/a/src/lib.rs", "dev/active/x/handoff.md", "dev/active/x/progress.json",
        "dev/active/x/tool/Cargo.toml", "crates/a/tests/compile_fail/b.stderr",
        "dev/research/x/hip/kernel.hip",
    )
    faults = [f"admits {path}" for path in refused if not path_faults([path], config)]
    faults += [f"refuses {path}" for path in admitted if path_faults([path], config)]
    record = '{"waves": [{"ran_at": "t", "wall_seconds": 1, "binary_sha256": "a", "receipts": []}]}'
    workflow = '{"started_at": "t", "completed_at": "t", "status": "done", "waves": []}'
    if len(record_faults(["dev/active/x/progress.json"], config, lambda _: record)) != 1:
        faults.append("admits an execution record in dev/active/x/progress.json")
    if record_faults(["dev/research/x/progress.json"], config, lambda _: workflow):
        faults.append("refuses workflow state in dev/research/x/progress.json")
    measured = '{"sections": {"a": {"measured_at": "t", "host": "h"}}}'
    if not record_faults(["experiments/a/config/profile.json"], config, lambda _: measured):
        faults.append("admits a measurement record in experiments/a/config/profile.json")
    pin = '{"envelope": {"path": "crates/a/data/p.json", "sha256": "ab"}}'
    if record_faults(["dev/tools/x/config/declaration.json"], config, lambda _: pin):
        faults.append("refuses a configuration pin in dev/tools/x/config/declaration.json")
    for where in ("dev/tools/x/curve.csv", "docs/curve.csv"):
        if not table_faults([where], config, lambda _: "snr,frames,errors,BER\n"):
            faults.append(f"admits a result table in {where}")
    if not record_faults(["scripts/profile.json"], config, lambda _: measured):
        faults.append("admits a measurement record in scripts/profile.json")
    receipts = {
        "receipt title": "# Device arithmetic receipt\n\nIt passed.\n",
        "record line": "# Compile evidence\n\nmeasured_at: 2026-08-10T12:00:00Z\n",
        "result table": "| Kernel | SGPRs | VGPRs |\n| --- | ---: | ---: |\n| `a` | 78 | 77 |\n",
    }
    receipts["results title"] = "# Decoder results\n"
    receipts["scientific table"] = "| SNR | BER |\n|---|---|\n| 1 | 1.2e-5 |\n| 2 | 3.4e-6 |\n"
    for kind, text in receipts.items():
        for where in ("dev/research/x/README.md", "crates/a/README.md", "docs/a.md", "README.md"):
            if not markdown_faults([where], config, lambda _, t=text: t):
                faults.append(f"admits a {kind} in {where}")
    digest = "# Compile evidence\n\nraw_log_sha256: db51eadb86102cc72339714a25684ff2a0f169ad\n"
    if not markdown_faults(["dev/research/x/README.md"], config, lambda _: digest):
        faults.append("admits a digest record line in dev/research/x/README.md")
    prose = (
        "# Design\n\nThe report names VGPRs and wall time per kernel.\n\n"
        "| Kernel | Shared bytes per block |\n|---|---:|\n| three-plane | 24n |\n| control | 576 |\n\n"
        "| Step | Time |\n|---|---|\n| build | before the window |\n\n- `binary_sha256`: the executable's digest\n"
    )
    if markdown_faults(["dev/active/x/plan.md"], config, lambda _: prose):
        faults.append("refuses design prose in dev/active/x/plan.md")
    return faults


def head_faults(cwd):
    config = read_config("HEAD", cwd)
    return (config_faults(config) + tree_faults(tree_sizes("HEAD", cwd), config, reader("HEAD", cwd))
            + policy_faults(config))


def self_test():
    policy = tomllib.loads(Path(CONFIG).read_text())
    for path, text in (
        ("scripts/config.toml", '[run]\nmeasured_at = "t"\n'),
        ("scripts/config.yaml", 'runs:\n  - measured_at: "t"\n'),
        ("scripts/config.yml", "measured_at:\n  nested: value\n"),
        ("scripts/config.yaml", 'runs:\n  - notes: |\n      prose\n    "measured_at": t\n'),
    ):
        assert_faults(record_faults([path], policy, lambda _: text),
                      ["execution record members measured_at"], path)
    for path, text in (
        ("scripts/config.toml", '[run]\nstarted_at = "t"\n'),
        ("scripts/config.yaml", "notes: |\n  measured_at: only prose\n"),
        ("scripts/config.yml", "# measured_at: comment\nnotes: measured_at\n"),
    ):
        assert_faults(record_faults([path], policy, lambda _: text), [], path)
    config = """
max_file_bytes = 1000
max_commit_added_bytes = 2500
forbidden_paths = ['(^|/)inputs/', '\\.log$', '(^|/)receipt\\.json$', '(^|/)(execution|journal)[^/]*\\.jsonl$', '^dev/(bench_results|benchmarks|simulation_results|archive)/', '^dev/active/(?!(.*/)?Cargo\\.toml$).*\\.toml$', '\\.jsonl$', '(^|/)runs\\.json$', '(^|/)summary\\.(csv|tsv)$']
record_documents = '.*\\.json$'
record_members = ['ran_at', 'wall_seconds', 'measured_at']
workflow_documents = '^dev/(active|research)/'
workflow_record_members = ['(\\w+_)?sha256']
markdown_documents = '.*\\.md$'
receipt_title = '\\b(receipts?|results)\\b'
measurement_columns = ['wall(_\\w+)?', 'VGPRs?', 'GB/s', 'BER', 'frames']
table_documents = '.*\\.(csv|tsv)$'

[[exception]]
path = "experiments/*/tests/fixtures/*"
reason = "test fixture"
[[exception]]
path = "big.lock"
reason = "fixture"
"""
    with tempfile.TemporaryDirectory() as raw:
        repo = raw
        run = lambda *a: git(*a, cwd=repo)
        run("init", "-q")
        run("config", "user.email", "t@example.invalid")
        run("config", "user.name", "t")

        def write(path, size, text=None):
            target = Path(repo, path)
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(text if text is not None else "x" * size)
            run("add", path)

        write(CONFIG, 0, config)
        assert_faults(check_staged(repo), [], "initial commit")
        write("old.bin", 900)
        write("big.lock", 4000)
        assert_faults(check_staged(repo), ["adds"], "initial commit size")
        run("commit", "-qm", "base", "--no-verify")
        at_head = lambda: tree_faults(tree_sizes("HEAD", repo), read_config("HEAD", repo), reader("HEAD", repo))
        assert_faults(at_head(), [], "tree")

        cases = [
            ("large new file", lambda: write("new.bin", 1001), "new.bin"),
            ("file growth", lambda: write("old.bin", 1001), "old.bin"),
            ("copied input", lambda: write("a/inputs/b.rs", 1), "forbidden path"),
            ("raw log", lambda: write("a/run.log", 1), "forbidden path"),
            ("receipt", lambda: write("a/receipt.json", 1), "forbidden path"),
            ("execution log", lambda: write("a/execution.log", 1), "forbidden path"),
            ("execution stream", lambda: write("a/execution.jsonl", 1), "forbidden path"),
            ("journal", lambda: write("a/journal.jsonl", 1), "forbidden path"),
            ("measurement directory", lambda: write("/".join(["dev", "benchmarks", "a.csv"]), 1), "forbidden path"),
            ("run record", lambda: write("dev/active/x/progress.json", 0, '{"waves": [{"run": {"ran_at": "t"}}]}'), "execution record"),
            ("run digest", lambda: write("dev/research/x/progress.json", 0, '{"binary_sha256": "ab"}'), "execution record"),
            ("unreadable document", lambda: write("dev/active/x/progress.json", 0, "{"), "not JSON"),
            ("receipt title", lambda: write("dev/active/x/run.md", 0, "---\ntitle: Run receipt\n---\n"), "receipt title"),
            ("record line", lambda: write("dev/research/x/README.md", 0, "- ran_at: 2026-08-10T12:00:00Z\n"), "record line"),
            ("result table", lambda: write("dev/active/x/notes.md", 0, "| Cell | GB/s |\n|---|---:|\n| a | 1.33 |\n| b | 0.98 |\n"), "result table"),
            ("scientific table", lambda: write("experiments/a/README.md", 0, "| SNR | BER |\n|---|---|\n| 1 | 1.2e-5 |\n| 2 | 3.4 × 10^-6 |\n"), "result table"),
            ("results title", lambda: write("crates/a/notes.md", 0, "# Decoder results\n"), "receipt title"),
            ("crate record", lambda: write("crates/a/data/profile.json", 0, '{"sections": {"a": {"measured_at": "t"}}}'), "execution record"),
            ("csv table", lambda: write("crates/a/data/curve.csv", 0, "snr,frames,errors\n1,100,3\n"), "result table columns frames"),
            ("tsv table", lambda: write("dev/tools/x/t.tsv", 0, "cell\twall_ns\na\t3\n"), "result table columns wall_ns"),
            ("ledger", lambda: write("dev/tools/x/trial-ledger.jsonl", 1), "forbidden path"),
            ("run shard", lambda: write("experiments/a/runs/r1/shards/q3.jsonl", 1), "forbidden path"),
            ("run journal", lambda: write("experiments/a/run.journal.jsonl", 1), "forbidden path"),
            ("run index", lambda: write("experiments/a/runs.json", 0, "{}"), "forbidden path"),
            ("pooled summary", lambda: write("experiments/a/summary.csv", 0, "q,n\n3,2\n"), "forbidden path"),
            ("record outside the roots", lambda: write("scripts/a.json", 0, '{"wall_seconds": 1}'), "execution record"),
            ("receipt outside the roots", lambda: write("docs/a.md", 0, "| Cell | GB/s |\n|---|---:|\n| a | 1.3 |\n"), "result table"),
            ("table outside the roots", lambda: write("table.tsv", 0, "cell\twall_ns\na\t3\n"), "result table columns"),
            ("frozen run configuration", lambda: write("dev/active/x/campaign.toml", 0, "seed = 1\n"), "forbidden path"),
            ("commit size", lambda: [write(f"f{i}", 900) for i in range(3)], "adds"),
            ("raised limit", lambda: write(CONFIG, 0, config.replace("max_file_bytes = 1000", "max_file_bytes = 2000")), "rises"),
            ("tree limit key", lambda: write(CONFIG, 0, "max_tree_bytes = 99999\n" + config), "removed key"),
            ("tree headroom key", lambda: write(CONFIG, 0, "tree_headroom_bytes = 1\n" + config), "removed key"),
        ]
        for name, change, expected in cases:
            change()
            assert_faults(check_staged(repo), [expected], name)
            run("reset", "-q", "--hard", "HEAD")

        merge_cases(repo, run, write, config)
        merge_edge_cases(repo, run, write, config)

        write("big.lock", 4100)
        assert_faults(check_staged(repo), [], "small append to an excepted large file")
        run("reset", "-q", "--hard", "HEAD")
        write("dev/active/x/progress.json", 0, '{"started_at": "t", "completed_at": "t", "status": "done", "notes": "ran_at"}')
        assert_faults(check_staged(repo), [], "workflow state")
        run("reset", "-q", "--hard", "HEAD")
        write("dev/active/x/plan.md", 0, "# Plan\n\n| Cell | GB/s |\n|---|---|\n| a | after tuning |\n\nran_at: when the run started\n")
        write("crates/a/data/pin.json", 0, '{"envelope": {"path": "a.json", "sha256": "ab"}}')
        write("crates/a/data/vectors.csv", 0, "index,codeword\n0,0101\n")
        write("dev/active/x/tool/Cargo.toml", 0, "[package]\n")
        write("experiments/demo/tests/fixtures/curve.csv", 0, "snr,BER\n1,0.1\n")
        assert_faults(check_staged(repo), [], "prose, a configuration pin, test data and a manifest")
        run("reset", "-q", "--hard", "HEAD")
        write("/".join(["experiments", "demo", "tests", "fixtures", "execution.jsonl"]), 1)
        write("/".join(["experiments", "demo", "tests", "fixtures", "receipt.json"]), 1)
        write("old.bin", 899)
        assert_faults(check_staged(repo), [], "test fixtures and shrink")
        run("commit", "-qm", "ok", "--no-verify")
        write("a/inputs/c.rs", 1)
        run("commit", "-qm", "bad", "--no-verify")
        assert_faults(check_range("HEAD~1..HEAD", repo), ["forbidden path"], "range")
        assert_faults(check_range("HEAD~2..HEAD~1", repo), [], "clean range")
        write("dev/active/x/progress.json", 0, '{"wall_seconds": 3}')
        run("commit", "-qm", "record", "--no-verify")
        assert_faults(check_range("HEAD~1..HEAD", repo), ["execution record"], "range record")
        write("dev/research/x/notes.md", 0, "# Receipt\n")
        run("commit", "-qm", "receipt", "--no-verify")
        assert_faults(check_range("HEAD~1..HEAD", repo), ["receipt"], "range receipt")
        run("reset", "-q", "--hard", "HEAD~1")
        run("rm", "-q", "dev/active/x/progress.json", "a/inputs/c.rs")
        run("commit", "-qm", "drop record", "--no-verify")
        assert_faults(at_head(), [], "tree after the record left")
        run("reset", "-q", "--hard", "HEAD~1")
        assert_faults(at_head(), ["execution record"], "tree record")
    print("check-tracked-budget: self-test passed")
    return 0


def merge_cases(repo, run, write, config):
    """A merge that takes a parent's limits or content is judged against the others."""
    def merge(other):
        subprocess.run(["git", "merge", "-q", "--no-commit", "--no-ff", other], cwd=repo, capture_output=True)

    def lowered(value):
        return config.replace("max_file_bytes = 1000", f"max_file_bytes = {value}")

    base = run("rev-parse", "HEAD").strip()
    main = run("rev-parse", "--abbrev-ref", "HEAD").strip()
    run("branch", "-q", "side")
    write(CONFIG, 0, lowered(950))
    for i in range(3):
        write(f"brought{i}", 900)
    run("commit", "-qm", "main lowers and adds", "--no-verify")
    run("checkout", "-q", "side")
    write(CONFIG, 0, lowered(920))
    run("commit", "-qm", "side lowers", "--no-verify")

    merge(main)
    run("checkout", "-q", main, "--", CONFIG)
    assert_faults(check_staged(repo), [], "a merge taking the other parent's limits and content")
    write(CONFIG, 0, lowered(940))
    assert_faults(check_staged(repo), ["rises above"], "a merge raising a limit above both parents")
    write(CONFIG, 0, lowered(920))
    assert_faults(check_staged(repo), [], "a merge keeping HEAD's lower limits")
    for i in range(3):
        write(f"new{i}", 900)
    assert_faults(check_staged(repo), ["adds"], "a merge adding content of its own")
    run("merge", "--abort")

    run("checkout", "-q", main)
    merge("side")
    run("checkout", "-q", "side", "--", CONFIG)
    assert_faults(check_staged(repo), [], "a merge taking the side's lower limits")
    run("checkout", "-q", main, "--", CONFIG)
    assert_faults(check_staged(repo), ["rises above"], "a merge keeping limits that rise above the merged parent")
    run("merge", "--abort")
    run("reset", "-q", "--hard", base)


def merge_edge_cases(repo, run, write, config):
    base = run("rev-parse", "HEAD").strip()
    main = run("rev-parse", "--abbrev-ref", "HEAD").strip()
    run("checkout", "-qb", "pre-budget")
    run("rm", "-q", CONFIG)
    run("commit", "-qm", "before budget", "--no-verify")
    run("branch", "legacy")
    write(CONFIG, 0, config)
    run("commit", "-qm", "add budget", "--no-verify")
    run("checkout", "-q", "legacy")
    write("legacy.bin", 900)
    run("commit", "-qm", "legacy change", "--no-verify")
    run("checkout", "-q", "pre-budget")
    run("merge", "-q", "--no-commit", "--no-ff", "legacy")
    assert_faults(check_staged(repo), [], "merge a parent without budget configuration")
    write(CONFIG, 0, config.replace("max_file_bytes = 1000", "max_file_bytes = 2000"))
    assert_faults(check_staged(repo), ["rises above"], "missing parent budget does not bypass HEAD's limits")
    run("merge", "--abort")

    for branch in ("octopus-a", "octopus-b"):
        run("checkout", "-qb", branch, base)
        for index in range(2):
            write(f"{branch}-{index}", 900)
        run("commit", "-qm", branch, "--no-verify")
    run("checkout", "-q", main)
    run("merge", "-q", "--no-commit", "--no-ff", "octopus-a", "octopus-b")
    assert len(merge_heads(repo)) == 2
    assert_faults(check_staged(repo), [], "octopus merge takes unchanged content from either parent")
    for index in range(3):
        write(f"merge-only-{index}", 900)
    assert_faults(check_staged(repo), ["adds"], "octopus merge still counts its own additions")
    run("merge", "--abort")


def assert_faults(faults, expected, name):
    if expected:
        ok = any(expected[0] in fault for fault in faults)
    else:
        ok = not faults
    if not ok:
        raise SystemExit(f"self-test {name}: expected {expected}, got {faults}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--staged", action="store_true")
    parser.add_argument("--range", dest="revisions")
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        return self_test()
    cwd = git("rev-parse", "--show-toplevel").strip()
    if args.staged:
        faults = check_staged(cwd)
    elif args.revisions:
        faults = check_range(args.revisions, cwd)
    else:
        faults = head_faults(cwd)
    for fault in faults:
        print(f"check-tracked-budget: {fault}", file=sys.stderr)
    if faults:
        print(
            "check-tracked-budget: see @/inv/committed-evidence-budget; "
            f"limits are in {CONFIG}",
            file=sys.stderr,
        )
        return 1
    print("check-tracked-budget: ok")
    return 0


if __name__ == "__main__":
    if "--self-test" in sys.argv:
        for name in ("GIT_DIR", "GIT_INDEX_FILE", "GIT_WORK_TREE"):
            os.environ.pop(name, None)
    sys.exit(main())
