#!/usr/bin/env bash
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
mkdir -p "$scratch/bin" "$scratch/custom install/bin"
ln -s "$(command -v dirname)" "$scratch/bin/dirname"

cat >"$scratch/bin/cargo" <<'STUB'
#!/bin/sh
printf '%s\n' 'fixture reached first Cargo command'
exit 73
STUB
cat >"$scratch/custom install/bin/hipcc" <<'STUB'
#!/bin/sh
printf '%s\n' 'fixture unexpectedly invoked hipcc' >&2
exit 74
STUB
chmod +x "$scratch/bin/cargo" "$scratch/custom install/bin/hipcc"

check_preflight() {
    local scenario="$1" rocm_path="$2" skip_gpu="$3" expected="$4"
    local output status=0
    output="$(PATH="$scratch/bin" ROCM_PATH="$rocm_path" \
        GF2_PERMANENT_REPRO_SKIP_GPU="$skip_gpu" \
        "$BASH" "$script_dir/permanent-repro.sh" 2>&1)" || status=$?
    if [[ "$status" != 73 || "$output" != *'fixture reached first Cargo command'* ||
        "$output" == *'fixture unexpectedly invoked hipcc'* ]]; then
        printf 'FAIL: %s: expected to stop at the first Cargo command\n%s\n' "$scenario" "$output" >&2
        return 1
    fi
    if [[ -z "$expected" ]]; then
        if [[ "$output" == *'GPU steps S5 and S1g will be skipped'* ]]; then
            printf 'FAIL: %s: GPU steps should be enabled\n%s\n' "$scenario" "$output" >&2
            return 1
        fi
    elif [[ "$output" != *"$expected — GPU steps S5 and S1g will be skipped"* ]]; then
        printf 'FAIL: %s: missing GPU skip reason\n%s\n' "$scenario" "$output" >&2
        return 1
    fi
}

check_preflight 'hipcc only under ROCM_PATH' "$scratch/custom install" 0 ''
check_preflight 'absent hipcc' "$scratch/missing" 0 'hipcc not found'
check_preflight 'explicit CPU-only override' "$scratch/custom install" 1 'GF2_PERMANENT_REPRO_SKIP_GPU=1 set'
