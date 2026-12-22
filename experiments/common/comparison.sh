#!/usr/bin/env bash
# Source from a comparison entry point before building or measuring:
#   source comparison.sh window|indicate
# `window` labels the run a stated result, which needs a quiet host the caller
# arranges; `indicate` labels it an indication. An entry point takes the word
# from its own command line.
case ${1:-} in
    window) mode=window ;;
    indicate) mode=indication ;;
    *)
        echo "comparison.sh: expected window or indicate, got '${1:-}'" >&2
        exit 2
        ;;
esac

# Scope `full` uses the whole host in a window and `group` one L3 group; both
# take the indication CPUs otherwise. Scope `self` selects its measurement
# CPUs itself, inside one L3 group in a window.
comparison_exec() {
    local root=$1 scope=$2 lookup wrapper cpus
    shift 2
    if [[ $mode == window && $scope == full ]] || [[ $mode == indication && $scope == self ]]; then
        exec "$@"
    elif [[ $mode == window ]]; then
        lookup=$(git -C "$root" ls-files -- ':(glob)**/repository_files.py')
        wrapper=$(python3 "$root/$lookup" file bench-pin.sh)
        exec "$root/$wrapper" "$@"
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
