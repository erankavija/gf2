#!/usr/bin/env bash
# Runs a cold and a warm `./scripts/cargo-ci.sh` at each given commit, in a
# fresh detached worktree per commit, and logs wall time, start load and exit
# status per run. A pair before and after a build-profile change measures the
# change's effect on the CI contract's wall time; in the benchmark window the
# host is otherwise idle.
#
#   cargo-ci-pair.sh <output-dir> <commit>...
#
# The output directory receives an append-only pair.log and a unique attempt
# directory containing each run's output and step logs. Each commit gets a
# fresh worktree with an empty target, reused for its warm run and then removed.
# Interrupted runs get up to CARGO_CI_PAIR_TERM_GRACE_SECONDS (default 10) to
# stop before every process group in their dedicated session is killed.
set -euo pipefail
[[ $# -ge 2 ]] || { echo "usage: cargo-ci-pair.sh <output-dir> <commit>..." >&2; exit 2; }
term_grace=${CARGO_CI_PAIR_TERM_GRACE_SECONDS:-10}
[[ "$term_grace" =~ ^[0-9]+([.][0-9]+)?$ ]] || { echo "invalid TERM grace: $term_grace" >&2; exit 2; }
out=$1
shift
mkdir -p "$out" || exit 1
out=$(cd "$out" && pwd)
repo=$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")
log="$out/pair.log"
attempt=$(mktemp -d "$out/attempt-XXXXXXXX")
attempt_id=${attempt##*/}
say() { printf '%s attempt=%s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$attempt_id" "$*" >> "$log"; }
status=0
wt= child= step_logs=

save_logs() {
    if [[ -n "$step_logs" && -d "$wt/target/cargo-ci-logs" ]]; then
        mkdir -p "$step_logs" && cp -r "$wt/target/cargo-ci-logs/." "$step_logs/"
    fi
}

remove_worktree() {
    [[ -n "$wt" ]] || return 0
    if ! git -C "$repo" worktree remove --force "$wt" >> "$log" 2>&1; then
        say "worktree remove failed $wt"
        wt=
        return 1
    fi
    wt=
}

finish() {
    local rc=$?
    trap - EXIT
    trap '' INT TERM
    if [[ -n "$child" ]]; then
        pkill -TERM -s "$child" 2>/dev/null || kill -TERM "$child" 2>/dev/null || true
        # The grace ends early once only zombies remain in the session; awk reads
        # all of ps's output, so ps never meets a closed pipe.
        local end
        end=$(LC_ALL=C awk -v now="${EPOCHREALTIME/,/.}" -v g="$term_grace" 'BEGIN { printf "%.6f", now + g }')
        while ps -o stat= -s "$child" 2>/dev/null | awk '$1 !~ /^Z/ { live = 1 } END { exit !live }' &&
            LC_ALL=C awk -v now="${EPOCHREALTIME/,/.}" -v end="$end" 'BEGIN { exit !(now < end) }'; do
            sleep 0.05
        done
        pkill -KILL -s "$child" 2>/dev/null || true
        wait "$child" 2>/dev/null || true
    fi
    save_logs || rc=1
    remove_worktree || rc=1
    [[ $rc -ne 0 ]] || rc=$status
    say "end status=$rc"
    exit "$rc"
}
trap finish EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
say "start host=$(hostname) nextest=$(cargo nextest --version 2>/dev/null | head -1 | tr ' ' '_')"
fingerprint() {
    local digest
    digest=$(sha256sum "$2" | cut -d' ' -f1)
    say "executable $1 sha256=$digest path=$2"
}
fingerprint harness "${BASH_SOURCE[0]}"
for tool in bash git cargo cargo-nextest rustc sccache; do
    if tool_path=$(command -v "$tool"); then fingerprint "$tool" "$tool_path"; fi
done
for tool in cargo rustc; do
    if tool_path=$(rustup which "$tool" 2>/dev/null); then fingerprint "toolchain-$tool" "$tool_path"; fi
done
say "host kernel=$(uname -srmo) cpus=$(nproc) affinity=$(awk '/Cpus_allowed_list:/ {print $2}' /proc/self/status)"
say "host cpu=$(awk -F ': ' '/model name/ {print $2; exit}' /proc/cpuinfo) memory_kb=$(awk '/MemTotal:/ {print $2}' /proc/meminfo)"
say "configuration command=./scripts/cargo-ci.sh seed=none window=${GF2_BENCH_WINDOW:-0} term_grace_s=$term_grace"
say "configuration CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-} CARGO_CI_STEPS=unset RUSTFLAGS=${RUSTFLAGS:-} RUSTC_WRAPPER=${RUSTC_WRAPPER:-}"
index=0
for commit in "$@"; do
    index=$((index + 1))
    sha=$(git -C "$repo" rev-parse --short "$commit^{commit}") || { say "unknown commit $commit"; status=1; continue; }
    wt="$repo/.agents/worktrees/cargo-ci-pair-$attempt_id-$index-$sha"
    git -C "$repo" worktree add -q --detach "$wt" "$sha" >> "$log" 2>&1 || { say "worktree add failed $sha"; wt=; status=1; continue; }
    run_dir="$attempt/$index-$sha"
    mkdir -p "$run_dir"
    say "arm index=$index commit=$(git -C "$wt" rev-parse HEAD) target=$wt/target"
    fingerprint "cargo-ci-$index" "$wt/scripts/cargo-ci.sh"
    for config in Cargo.toml Cargo.lock .cargo/config.toml .config/nextest.toml; do
        if [[ -f "$wt/$config" ]]; then
            say "configuration arm=$index path=$config sha256=$(sha256sum "$wt/$config" | cut -d' ' -f1)"
        fi
    done
    for pass in cold warm; do
        say "$sha $pass begin load=$(cut -d' ' -f1-3 /proc/loadavg | tr ' ' ,)"
        step_logs="$run_dir/$pass-steplogs"
        start=$SECONDS
        (cd "$wt" && unset CARGO_CI_STEPS &&
            CARGO_TARGET_DIR="$wt/target" exec setsid ./scripts/cargo-ci.sh) > "$run_dir/$pass.out" 2>&1 &
        child=$!
        rc=0
        wait "$child" || rc=$?
        child=
        say "$sha $pass end rc=$rc wall_s=$((SECONDS - start)) load=$(cut -d' ' -f1-3 /proc/loadavg | tr ' ' ,)"
        [[ $rc -eq 0 ]] || status=1
        save_logs || { say "step log copy failed $sha $pass"; status=1; }
        step_logs=
    done
    remove_worktree || status=1
done
exit "$status"
