#!/usr/bin/env bash
# Run from the repository root during the benchmark window.
set -euo pipefail
wrapper=$(git ls-files -- ':(glob)**/ccx1-bench-flock.sh')
estimates=$(mktemp -d)
trap 'rm -rf -- "$estimates"' EXIT
export CRITERION_HOME="$estimates"
bench=(cargo bench -p gf2-core --bench matmul_parallel --features parallel,test-support --)
"${bench[@]}" --list > "$estimates/cases"
"$wrapper" --full-host "${bench[@]}" --noplot
python3 - "$estimates" <<'PY'
import json
import math
from pathlib import Path
import re
import socket
import sys

home = Path(sys.argv[1])
root = home / "matmul_parallel"
cases = set()
for line in (home / "cases").read_text().splitlines():
    if line.startswith("matmul_parallel/"):
        match = re.fullmatch(r"matmul_parallel/((serial|rayon)-(1|12)/([1-9][0-9]*)): benchmark", line)
        if not match:
            sys.exit(f"Unrecognized Criterion case: {line}")
        cases.add(match[1])
dimensions = {case.split("/")[1] for case in cases}
if not dimensions or any(f"{route}-{workers}/{n}" not in cases
                         for n in dimensions for route in ("serial", "rayon") for workers in (1, 12)):
    sys.exit("Incomplete matmul benchmark case inventory")
results = {path.parent.parent.relative_to(root).as_posix(): path
           for path in root.glob("*/*/new/estimates.json")}
if cases != results.keys():
    sys.exit(f"Criterion estimate inventory mismatch: {cases ^ results.keys()}")
print("host dimension workers route ns_per_product ns_per_output_cell")
for case, path in sorted(results.items()):
    family, size = case.split("/")
    route, workers = family.split("-")
    ns = json.loads(path.read_text())["median"]["point_estimate"]
    if isinstance(ns, bool) or not isinstance(ns, (int, float)) or not math.isfinite(ns) or ns <= 0:
        sys.exit(f"Invalid median for {case}: {ns!r}")
    print(socket.gethostname(), size, workers, route, f"{ns:.3f}", f"{ns / int(size)**2:.6f}")
PY
