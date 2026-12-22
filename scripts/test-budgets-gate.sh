#!/usr/bin/env bash
# The `test-budgets` epic gate: the fast tier's nextest steps under the
# `budget` profile (15 s per-test kill, 60 s suite budget per run).
#
#   scripts/test-budgets-gate.sh
#
# The budgets assume a quiet host, which the caller arranges; load from other
# work can fail the gate.
set -euo pipefail
CARGO_CI_BUDGET=1 CARGO_CI_STEPS='^(test|test-build)$|-(build|nextest)$' \
  exec "$(dirname "$0")/cargo-ci.sh" --all
