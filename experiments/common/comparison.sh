#!/usr/bin/env bash
# Source from a comparison entry point before building or measuring.
mode=indication
if [[ ${GF2_BENCH_WINDOW:-} == 1 && ${1:-} != indicate ]]; then
    mode=window
fi

# Full-host and group runs need a smaller affinity mask for indications.
# A self-pinned command already selects its measurement CPUs.
comparison_exec() {
    local root=$1 scope=$2 lookup wrapper cpus
    local -a options=()
    shift 2
    if [[ $mode == window ]]; then
        lookup=$(git -C "$root" ls-files -- ':(glob)**/repository_files.py')
        wrapper=$(python3 "$root/$lookup" file ccx1-bench-flock.sh)
        if [[ $scope == full ]]; then options+=(--full-host); fi
        exec "$root/$wrapper" "${options[@]}" "$@"
    elif [[ $scope == self ]]; then
        exec "$@"
    else
        cpus=$(python3 "$root/experiments/common/bench_topology.py" indication)
        exec taskset -c "$cpus" "$@"
    fi
}

# Keep the raw stream intact. The driver's grid determines which of the
# candidate files grows. Record the half-open byte range even on partial runs.
comparison_report() {
    local -a paths=() starts=()
    local path i end status=0 line command
    while [[ $1 != -- ]]; do
        paths+=("$1")
        starts+=("$(stat -c %s -- "$1" 2>/dev/null || echo 0)")
        shift
    done
    shift
    printf -v command '%q ' "$@"
    "$@" || status=$?
    for i in "${!paths[@]}"; do
        path=${paths[i]}
        [[ -f $path ]] || continue
        end=$(stat -c %s -- "$path")
        if ((end > starts[i])); then
            line="host $(hostname) $mode $path bytes ${starts[i]}..$end ${command}status $status"
            printf '%s\n' "$line" | tee -a "$path.report" >&2
        fi
    done
    return "$status"
}
