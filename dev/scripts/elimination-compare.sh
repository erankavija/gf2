#!/usr/bin/env bash
# Compare two revisions using the same fixed inputs and optimized harness.
# Usage: elimination-compare.sh [--check] BASE_REVISION [CANDIDATE_REVISION]
# --check builds both revisions and compares every result without timing.
set -euo pipefail
check=false
if [[ ${1:-} == --check ]]; then check=true; shift; fi
if (( $# < 1 || $# > 2 )); then
    echo "usage: $0 [--check] BASE_REVISION [CANDIDATE_REVISION]" >&2
    exit 2
fi
repo=$(git rev-parse --show-toplevel)
cd "$repo"
base=$(git rev-parse --verify "$1^{commit}")
candidate=$(git rev-parse --verify "${2:-HEAD}^{commit}")
mkdir -p target
work=$(mktemp -d "$repo/target/elimination-compare.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
example=crates/gf2-core/examples/compare_elimination.rs
git show "$candidate:$example" > "$work/harness.rs"
for arm in base candidate; do
    tree="$work/$arm"
    mkdir "$tree"
    git archive "${!arm}" | tar -x -C "$tree"
    cp "$work/harness.rs" "$tree/$example"
    (
        cd "$tree"
        CARGO_TARGET_DIR="$tree/target" cargo build --release --locked -p gf2-core \
            --example compare_elimination --features test-support --message-format=json
    ) > "$work/$arm-build.jsonl"
    executable=$(python3 - "$work/$arm-build.jsonl" <<'PY'
import json, sys
with open(sys.argv[1]) as messages:
    for line in messages:
        item = json.loads(line)
        if item.get("executable") and item["target"]["name"] == "compare_elimination":
            print(item["executable"])
PY
    )
    cp "$executable" "$work/$arm-bin"
    "$work/$arm-bin" check > "$work/$arm-check"
done
test -s "$work/base-check"
diff -u "$work/base-check" "$work/candidate-check"
printf 'host=%s base=%s candidate=%s checked_cells=%s\n' \
    "$(hostname)" "$base" "$candidate" "$(wc -l < "$work/base-check")"
if "$check"; then exit 0; fi

rounds=4
wrapper=$(git ls-files -- ':(glob)**/ccx1-bench-flock.sh')
"$wrapper" bash -eu -c '
    cd "$1"
    for ((round=0; round < $2; round++)); do
        arms=(base candidate)
        if (( round % 2 )); then arms=(candidate base); fi
        for arm in "${arms[@]}"; do
            "./$arm-bin" round > "$arm.$round.tsv"
        done
    done
' _ "$work" "$rounds"

python3 - "$work" "$rounds" <<'PY'
from collections import defaultdict
from pathlib import Path
from statistics import median
import math
import socket
import sys

work = Path(sys.argv[1])
expected = {tuple(line.split()[:2]) for line in (work / "base-check").read_text().splitlines()}
print("host\tdimension\troute\tbuild\tmedian_ns\tmin_ns\tmax_ns\tns_per_entry")
for arm in ("base", "candidate"):
    cells = defaultdict(list)
    for round_no in range(int(sys.argv[2])):
        path = work / f"{arm}.{round_no}.tsv"
        seen = set()
        for line in path.read_text().splitlines():
            dimension, route, elapsed = line.split()
            key = (dimension, route)
            ns = float(elapsed)
            if key in seen or not math.isfinite(ns) or ns <= 0:
                sys.exit(f"Invalid timing in {path}: {line}")
            seen.add(key)
            cells[key].append(ns)
        if seen != expected:
            sys.exit(f"Incomplete round in {path}")
    for (dimension, route), samples in sorted(cells.items()):
        mid = median(samples)
        print(socket.gethostname(), dimension, route, arm, f"{mid:.2f}",
              f"{min(samples):.2f}", f"{max(samples):.2f}",
              f"{mid / int(dimension)**2:.6f}", sep="\t")
PY
