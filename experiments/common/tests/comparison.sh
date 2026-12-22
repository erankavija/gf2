#!/usr/bin/env bash
# Exercise the real entry points in a temporary checkout with inert stand-ins.
set -euo pipefail
root=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
git init -q
mkdir -p experiments/{common,gfpn-compare,permanent-benchmarks} target/release
cp "$root"/experiments/common/{comparison.sh,timed_build.py} experiments/common/
for name in gfpn-compare permanent-benchmarks; do
    cp "$root/experiments/$name/run.sh" "experiments/$name/"
done
echo 'print("bench-pin.sh")' >repository_files.py
git add repository_files.py
echo 'print("2,3")' >experiments/common/bench_topology.py
cat >bench-pin.sh <<'STUB'
#!/usr/bin/env bash
echo "group $1" >>trace
exec "$@"
STUB
cat >taskset <<'STUB'
#!/usr/bin/env bash
echo "pin $1 $2" >>trace
shift 2
exec "$@"
STUB
cat >cargo <<'STUB'
#!/usr/bin/env bash
if [[ $1 == build ]]; then
    [[ $* == *--message-format=* ]] &&
        echo '{"reason":"compiler-artifact","target":{"name":"gf2_core"},"features":[],"executable":null}'
    exit 0
fi
echo 'csv' >>'raw results.csv'
STUB
cat >target/release/gfpn-compare <<'STUB'
#!/usr/bin/env bash
dir="$GF2_GFPN_COMPARE_OUT/${2}"
[[ $1 == indicate ]] && dir="$GF2_GFPN_COMPARE_OUT/indication"
if [[ ${3:-} == --grid && $4 == offgrid ]]; then
    dir="$GF2_GFPN_COMPARE_OUT/offgrid/snapshots/$2"
fi
mkdir -p "$dir"
echo '{}' | tee -a "$dir/execution.jsonl"
exit "${STUB_STATUS:-0}"
STUB
touch target/release/{gfpn-fixture,gfpn-gf2-arm}
chmod +x taskset cargo bench-pin.sh target/release/*
export PATH="$tmp:$PATH" GF2_GFPN_COMPARE_OUT="$tmp/results"
unset GF2_GFPN_PINNED
encode=experiments/encode-compare
mkdir -p "$encode/external/target/release"
cp "$root/$encode/compare.sh" "$encode/"
cat >"$encode/external/target/release/encode-compare" <<'STUB'
#!/usr/bin/env bash
if [[ $1 == --digests ]]; then
    echo digest
else
    echo '# host: stub'
    echo "$1 row"
fi
STUB
chmod +x "$encode/external/target/release/encode-compare"
export GF2_SRSRAN_ROOT=$tmp GF2_AFF3CT_ROOT=$tmp GF2_BCHLIB_ROOT=$tmp
perm=experiments/permanent-benchmarks/run.sh
field=experiments/gfpn-compare/run.sh
if bash "$field" auto snapshot 2>err; then exit 1; fi
for mode in indication window; do
    snapshot=indication
    stage=(indicate cell)
    flag=()
    if [[ $mode == window ]]; then
        snapshot=snapshot
        stage=(window snapshot)
        flag=(--window)
    fi
    bash "$encode/compare.sh" nr "${flag[@]}" >out
    grep -Fxq "# host: stub $mode" out
    grep -Fxq "nr row" out
    cmp out target/encode-compare/nr-*.md
    mv target/encode-compare/nr-*.md "$mode.md"
    bash "$perm" "${flag[@]}" --output 'raw results.csv' --append 2>err
    grep -q "^host .* $mode " err
    grep -Fxq "$(grep '^host ' err)" 'raw results.csv.report'
    bash "$field" "${stage[@]}" >out 2>err
    [[ $(cat out) == '{}' ]]
    grep -q "^host .* $mode " err
    grep -Fxq "$(grep '^host ' err)" "$GF2_GFPN_COMPARE_OUT/$snapshot/execution.jsonl.report"
done
[[ $(cat 'raw results.csv') == $'csv\ncsv' ]]
grep -q 'bytes 0..4 ' 'raw results.csv.report'
grep -q 'bytes 4..8 ' 'raw results.csv.report'
[[ $(cat trace) == $'pin -c 2,3\npin -c 2,3\ngroup bash\ngroup bash' ]]
status=0
STUB_STATUS=42 bash "$field" window snapshot >out 2>err || status=$?
[[ $status == 42 ]]
grep -q 'bytes 3..6 .*status 42' "$GF2_GFPN_COMPARE_OUT/snapshot/execution.jsonl.report"
bash "$field" window snapshot --grid offgrid >out 2>err
grep -q 'bytes 0..3 ' "$GF2_GFPN_COMPARE_OUT/offgrid/snapshots/snapshot/execution.jsonl.report"
[[ $(wc -l <"$GF2_GFPN_COMPARE_OUT/snapshot/execution.jsonl.report") == 2 ]]
bash "$field" indicate cell >out 2>err
grep -q '^host .* indication .*bytes 3..6 ' err
