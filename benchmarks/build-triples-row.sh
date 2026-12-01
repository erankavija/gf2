#!/usr/bin/env bash
# One window row of indication triples for candidate reference builds (@/issue/3d593744).
#
# Usage: build-triples-row.sh ROW        (ROW names rows of build-triples.tsv)
#
# Inputs live in "$GF2_EXT_ROOT/3d593744": the staged driver directories stage/LABEL, the
# image IDs in images.txt, the rectangle listing plan/rect-list.txt, and SHA256SUMS over them.
# The row checks them, then runs under the window's lock wrapper:
#   1. reference-window.py --check on the pinned image and each candidate of the row (a failing
#      candidate is excluded; LinBox has no rectangular cells and is left out of the selection);
#   2. the dense seed probes, through --dense-list limited to the row's cells;
#   3. the job list, then build-triples.py run on CPU 10 with this launcher on CPU 11.
# Output goes to "$GF2_EXT_ROOT/3d593744/rows/ROW-UTC". GF2_TRIPLES_ROW_MAX_MIN (default 115)
# stops the triples before a new attempt once that many minutes have passed since the row began.
# Each attempt waits at most 10 min for a quiet host; one started on a loaded host is void, and a
# cell whose every attempt met a loaded host ends the row. A stopped row exits 3 and lists the
# cells that remain.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(git -C "$here" rev-parse --show-toplevel)
lookup() { python3 "$root/$(git -C "$root" ls-files -- ':(glob)**/repository_files.py')" file "$1"; }
inputs="$GF2_EXT_ROOT/3d593744"
spec="$here/build-triples.tsv"
triples="$here/build-triples.py"

if [[ ${1:-} != --measure ]]; then
  row=${1:?usage: build-triples-row.sh ROW}
  python3 -I "$triples" selectors "$spec" "$row" > /dev/null
  (cd "$inputs" && sha256sum --quiet -c SHA256SUMS)
  labels=" default $(awk -F'\t' -v r="$row" '$1 == r {print $2}' "$spec" | sort -u | tr '\n' ' ')"
  while read -r label id; do
    [[ $labels == *" $label "* ]] || continue
    got=$(podman image inspect --format '{{.Id}}' "gf2-bench:cand-$label")
    [[ $got == "$id" ]] || { echo "build-triples-row: gf2-bench:cand-$label is $got, pinned $id" >&2; exit 2; }
  done < "$inputs/images.txt"
  exec "$root/$(lookup ccx1-bench-flock.sh)" bash "${BASH_SOURCE[0]}" --measure "$row"
fi

row=${2:?row}
harness="$root/$(lookup reference-window.py)"
out="$inputs/rows/$row-$(date -u +%Y%m%dT%H%M%SZ)"
mkdir -p "$out"
stop=$(( $(date +%s) + ${GF2_TRIPLES_ROW_MAX_MIN:-115} * 60 ))
log() { echo "$(date -u +%FT%TZ) $* load=$(cut -d' ' -f1-3 /proc/loadavg)" | tee -a "$out/row.log"; }
read -r -a sel <<<"$(python3 -I "$triples" selectors "$spec" "$row" | tr '\n' ' ')"
check=()
for ((i = 0; i < ${#sel[@]}; i += 2)); do
  [[ ${sel[i+1]} == linbox:* ]] || check+=("${sel[i]}" "${sel[i+1]}")
done
log "row $row start cpus=$(taskset -pc $$ | sed 's/.*: //') selectors=${sel[*]}"
excluded=" "
for label in default $(awk -F'\t' -v r="$row" '$1 == r {print $2}' "$spec" | sort -u); do
  image=$(podman image inspect --format '{{.Id}}' "gf2-bench:cand-$label")
  log "check $label start"
  set +e
  timeout 1800 python3 "$harness" --staged "$inputs/stage/$label" --image "$image" --check "${check[@]}" \
    > "$out/check-$label.txt" 2> "$out/check-$label.err"
  rc=$?
  set -e
  log "check $label rc=$rc"
  if (( rc != 0 )); then
    [[ $label == default ]] && exit 1
    excluded+="$label "
    log "check $label failed, excluded"
  fi
done
image=$(podman image inspect --format '{{.Id}}' gf2-bench:cand-default)
log "dense-list start"
timeout 2400 python3 "$harness" --staged "$inputs/stage/default" --image "$image" --dense-list "${sel[@]}" \
  > "$out/dense.txt" 2> "$out/dense.err"
log "dense-list done"
python3 -I "$triples" jobs "$spec" "$row" "$inputs/plan/rect-list.txt" "$out/dense.txt" \
  | awk -F'\t' -v x="$excluded" 'index(x, " " $1 " ") == 0' > "$out/jobs.tsv"
log "jobs $(wc -l < "$out/jobs.tsv")"
log "triples start cpu=10 launcher=11"
set +e
taskset -c 11 python3 -I "$triples" run "$inputs/stage" 10 "$out/jobs.tsv" "$out/triples.jsonl" "$stop" 2>&1 \
  | tee -a "$out/row.log"
rc=${PIPESTATUS[0]}
set -e
log "triples exit $rc"
exit "$rc"
