#!/usr/bin/env bash
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(git -C "$here" rev-parse --show-toplevel)
cd "$root"
source "$root/experiments/common/comparison.sh" auto
if [[ ${1:-} != --measure ]]; then
    comparison_exec "$root" group bash "$here/run.sh" --measure "$@"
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
