#!/bin/sh
# Reports the hosted GitHub Actions runs of one commit, by default the tip of
# `main` on `origin`: a line per run with its workflow, status and conclusion,
# then the failed jobs of each failed run.
#
# Usage: scripts/ci-status.sh [--wait] [<commit>]
#   --wait  first waits for the commit's unfinished runs to finish.
#
# Exit status: 0 when every run of the commit succeeded, 1 when one failed or
# was cancelled, 3 when none exists or one is unfinished. Needs `gh`.
set -eu

wait=0
if [ "${1:-}" = --wait ]; then
  wait=1
  shift
fi
if [ $# -gt 0 ]; then
  sha=$(git rev-parse --verify "$1^{commit}")
else
  git fetch --quiet origin main
  sha=$(git rev-parse --verify origin/main)
fi

runs() {
  gh run list --commit "$sha" --limit 50 \
    --json databaseId,workflowName,status,conclusion \
    --jq '.[] | "\(.databaseId)\t\(.workflowName)\t\(.status)\t\(.conclusion)"'
}

if [ "$wait" = 1 ]; then
  for id in $(runs | awk -F '\t' '$3 != "completed" { print $1 }'); do
    gh run watch "$id" --interval 60 >/dev/null || true
  done
fi

list=$(runs)
echo "hosted CI of $sha:"
if [ -z "$list" ]; then
  echo "  no runs"
  exit 3
fi
status=0
printf '%s\n' "$list" | while IFS="$(printf '\t')" read -r id workflow state conclusion; do
  echo "  $workflow: $state ${conclusion:-} (run $id)"
done
for id in $(printf '%s\n' "$list" | awk -F '\t' '$3 == "completed" && $4 != "success" && $4 != "skipped" { print $1 }'); do
  gh run view "$id" --json jobs \
    --jq '.jobs[] | select(.conclusion != "success" and .conclusion != "skipped") | "    failed job: \(.name) (\(.conclusion))"'
  status=1
done
if [ "$status" = 0 ] && printf '%s\n' "$list" | awk -F '\t' '$3 != "completed" { found = 1 } END { exit !found }'; then
  status=3
fi
exit "$status"
