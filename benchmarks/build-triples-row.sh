#!/usr/bin/env bash
# One window row of triples of candidate reference builds (@/issue/3d593744).
#
# Usage: build-triples-row.sh [--check] ROW   (ROW names rows of build-triples.tsv)
#
# Inputs live in "$GF2_EXT_ROOT/3d593744": the staged driver directories stage/LABEL, the
# image IDs in images.txt, the rectangle listing plan/rect-list.txt, and SHA256SUMS over them.
# A dry check validates the pinned inputs and Rust fixtures without containers.
# Inside the window the row runs under the lock wrapper:
#   1. reference-window.py --check on the pinned image and each candidate of the row (a failing
#      candidate is excluded; LinBox has no rectangular cells and is left out of the selection);
#   2. the dense seed probes, through --dense-list limited to the row's cells;
#   3. the job list, then build-triples.py run on CPU 10 with this launcher on CPU 11.
# Each row keeps one campaign folder, "$GF2_EXT_ROOT/3d593744/rows/ROW": a rerun of the row
# resumes its remaining cells there and refuses changed inputs. GF2_TRIPLES_ROW_MAX_MIN (default 115)
# stops the triples before a new attempt once that many minutes have passed since the row began.
# Each attempt waits at most 10 min for a quiet host; one started on a loaded host is void, and a
# cell whose every attempt met a loaded host ends the row. A stopped row exits 3 and lists the
# cells that remain.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(git -C "$here" rev-parse --show-toplevel)
lookup() { python3 "$root/$(git -C "$root" ls-files -- ':(glob)**/repository_files.py')" file "$1"; }
inputs="$GF2_EXT_ROOT/3d593744"
rect_plan="$inputs/plan/rect-list.txt"
spec="$here/build-triples.tsv"
triples="$here/build-triples.py"
harness="$root/$(lookup reference-window.py)"

case ${1:-} in
  --measure|--check) row=${2:?row} ;;
  *) row=${1:?usage: build-triples-row.sh [--check] ROW} ;;
esac
mode=$(python3 -I "$triples" mode "$spec" "$row")
labels=(default)
while read -r label; do
  labels+=("$label")
done < <(awk -F'\t' -v r="$row" '$1 == r && $2 != "default" {print $2}' "$spec" | sort -u)
image_for() { awk -v l="$1" '$1 == l {print $2}' "$inputs/images.txt"; }

if [[ ${1:-} != --measure ]]; then
  (cd "$inputs" && sha256sum --quiet -c SHA256SUMS)
  if [[ ${1:-} == --check || ${GF2_BENCH_WINDOW:-} != 1 ]]; then
    for label in "${labels[@]}"; do
      echo "Checking staged grid and fixtures for $row/$label"
      python3 "$harness" --check-fixtures --staged "$inputs/stage/$label" --rect-plan "$rect_plan"
    done
    exit 0
  fi
  for label in "${labels[@]}"; do
    id=$(image_for "$label")
    if [[ -z $id ]] || ! podman image exists "$id"; then
      echo "build-triples-row: pinned image for $label is unavailable: $id" >&2
      exit 2
    fi
  done
  exec "$root/$(lookup ccx1-bench-flock.sh)" bash "${BASH_SOURCE[0]}" --measure "$row"
fi

if [[ ${GF2_BENCH_WINDOW:-} != 1 ]]; then
  echo "build-triples-row: measurements require the benchmark window" >&2
  exit 3
fi

stop=$(( $(date +%s) + ${GF2_TRIPLES_ROW_MAX_MIN:-115} * 60 ))
listing_options=()
out="$inputs/rows/$row"
mkdir -p "$out"
{
  hostname
  (cd "$inputs" && sha256sum SHA256SUMS images.txt)
  (cd "$here" && sha256sum build-triples.py build-triples-row.sh reference-window.py)
  awk -F'\t' -v r="$row" '$1 == r' "$spec"
} > "$out/inputs.tmp"
if [[ -f $out/inputs.txt ]]; then
  if ! cmp -s "$out/inputs.tmp" "$out/inputs.txt"; then
    echo "build-triples-row: $row campaign inputs changed" >&2
    exit 2
  fi
  rm "$out/inputs.tmp"
else
  mv "$out/inputs.tmp" "$out/inputs.txt"
fi
if [[ $mode == extended ]]; then
  listing_options=(--include-expired --budget 600)
fi
log() { echo "$(date -u +%FT%TZ) $* load=$(cut -d' ' -f1-3 /proc/loadavg)" | tee -a "$out/row.log"; }
log "row $row start cpus=$(taskset -pc $$ | sed 's/.*: //')"
if [[ ! -f $out/jobs.tsv ]]; then
  read -r -a sel <<<"$(python3 -I "$triples" selectors "$spec" "$row" | tr '\n' ' ')"
  check=()
  for ((i = 0; i < ${#sel[@]}; i += 2)); do
    [[ ${sel[i+1]} == linbox:* ]] || check+=("${sel[i]}" "${sel[i+1]}")
  done
  log "qualification selectors=${sel[*]}"
  excluded=" "
  for label in "${labels[@]}"; do
    image=$(image_for "$label")
    log "check $label start image=$image"
    rc=0
    timeout 1800 python3 "$harness" --staged "$inputs/stage/$label" --rect-plan "$rect_plan" \
      --image "$image" --check "${check[@]}" \
      > "$out/check-$label.txt" 2> "$out/check-$label.err" || rc=$?
    log "check $label rc=$rc"
    if (( rc != 0 )); then
      [[ $label == default || $mode == extended ]] && exit 1
      excluded+="$label "
      log "check $label failed, excluded"
    fi
  done
  read -r -a sel <<<"$(python3 -I "$triples" selectors "$spec" "$row" --dense | tr '\n' ' ')"
  log "dense-list start selectors=${sel[*]}"
  timeout 2400 python3 "$harness" --staged "$inputs/stage/default" --rect-plan "$rect_plan" \
    --image "$(image_for default)" --dense-list "${listing_options[@]}" "${sel[@]}" \
    > "$out/dense.txt" 2> "$out/dense.err"
  log "dense-list done"
  python3 -I "$triples" jobs "$spec" "$row" "$rect_plan" "$out/dense.txt" \
    | awk -F'\t' -v x="$excluded" 'index(x, " " $1 " ") == 0' > "$out/jobs.tmp"
  mv "$out/jobs.tmp" "$out/jobs.tsv"
fi
log "jobs $(wc -l < "$out/jobs.tsv")"
log "triples start cpu=10 launcher=11"
set +e
taskset -c 11 python3 -I "$triples" run "$inputs/stage" "$inputs/images.txt" 10 "$out/jobs.tsv" "$out/triples.jsonl" "$stop" 2>&1 \
  | tee -a "$out/row.log"
rc=${PIPESTATUS[0]}
set -e
log "triples exit $rc"
exit "$rc"
