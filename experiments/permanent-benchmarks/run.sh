#!/usr/bin/env bash
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(git -C "$here" rev-parse --show-toplevel)
cd "$root"
kind=indicate window=()
if [[ "${1:-}" == --window ]]; then
    kind=window window=(--window)
    shift
fi
source "$root/experiments/common/comparison.sh" "$kind"
if [[ ${1:-} != --measure ]]; then
    comparison_exec "$root" group bash "$here/run.sh" "${window[@]}" --measure "$@"
fi
shift
args=("$@")
output=batched-f3-avx2.csv
while (($#)); do
    case $1 in
        --output) output=${2:?missing output path}; shift ;;
        --execution|--repetitions|--target-ms) shift ;;
    esac
    shift
done
comparison_report "$output" -- cargo bench -p permanent-benchmarks \
    --bench batched_f3_permanent --features simd,test-support -- "${args[@]}"
echo "gf2 called from the main thread, outside every Rayon pool" | tee -a "$output.report" >&2
