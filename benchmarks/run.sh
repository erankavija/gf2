#!/usr/bin/env bash
# benchmarks/run.sh — drive the reference reproducibility run.
#
# Builds the pinned container (rootless podman by default; Docker
# tolerated), captures host hardware metadata into <out>/host.txt,
# launches the reference harnesses, and writes a single CSV file at
# <out>/results/<timestamp>.csv with the schema documented in
# benchmarks/README.md.
#
# Usage:
#   ./benchmarks/run.sh                  # full run, default seed
#   ./benchmarks/run.sh --seed 0xCAFE     # override the master seed
#   ./benchmarks/run.sh --skip-build      # reuse the existing image
#   ./benchmarks/run.sh --skip-fflas      # skip fflas-ffpack
#   ./benchmarks/run.sh --skip-m4ri       # skip M4RI
#   ./benchmarks/run.sh --skip-ntl        # skip NTL matrix operations
#   ./benchmarks/run.sh --skip-bitpoly    # skip paired gf2/NTL polynomial cells
#   ./benchmarks/run.sh --iters 5        # samples per bitpoly cell
#   ./benchmarks/run.sh --bitpoly-op is_irreducible --bitpoly-degree 1279
#                                         # select bitpoly operations and degrees
#   ./benchmarks/run.sh --bitpoly-timeout 1800  # per-call bound in seconds
#   ./benchmarks/run.sh --bitpoly-check   # qualify every bitpoly client, time nothing
#   ./benchmarks/run.sh --ntl-image LABEL=IMAGE:PREFIX  # NTL install in an image
#   ./benchmarks/run.sh --ntl-prefix LABEL=DIR    # NTL install on the host
#   ./benchmarks/run.sh --gf2x-prefix LABEL=DIR   # gf2x install for host NTL
#   ./benchmarks/run.sh --image-tag T     # use a non-default tag
#   ./benchmarks/run.sh --smoke-equality  # run matrix equality oracles before timing
#
# Environment overrides:
#   GF2_RUNTIME=podman|docker             # default: podman
#   GF2_BENCH_TAG=gf2-bench:ref           # built image tag
#   GF2_BENCH_OUT=<dir>                   # output directory
#                                         # (default: <repo>/target/reference-benchmarks)
#   GF2_BENCH_WARMUP=3                    # matrix harnesses
#   GF2_BENCH_ITERS=5                     # matrix iterations and bitpoly samples
#
# All output lands in <out> (outside the tracked tree): host.txt,
# results/ (CSVs and latest links) and image-id.txt, the per-host
# content-addressable id of the built image.

set -euo pipefail

# ---- locate ourselves ---------------------------------------------------
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(git -C "${HERE}" rev-parse --show-toplevel 2>/dev/null || dirname "${HERE}")"
OUT_DIR="${GF2_BENCH_OUT:-${REPO_ROOT}/target/reference-benchmarks}"
mkdir -p "${OUT_DIR}/results"
OUT_DIR="$(cd "${OUT_DIR}" && pwd)"
RESULTS_DIR="${OUT_DIR}/results"

# ---- argument parsing ---------------------------------------------------
RUNTIME="${GF2_RUNTIME:-podman}"
IMAGE_TAG="${GF2_BENCH_TAG:-gf2-bench:ref}"
WARMUP="${GF2_BENCH_WARMUP:-3}"
ITERS="${GF2_BENCH_ITERS:-5}"
SKIP_BUILD=0
RUN_FFLAS=1
RUN_M4RI=1
RUN_NTL=1
RUN_BITPOLY=1
RUN_SMOKE_EQUALITY=0
SEED_OVERRIDE=""
BITPOLY_OPS=()
BITPOLY_DEGREES=()
BITPOLY_TIMEOUT=1800
BITPOLY_CHECK=0
NTL_IMAGES=()
NTL_PREFIXES=()
GF2X_PREFIXES=()

while [[ $# -gt 0 ]]; do
    case "$1" in
        --seed)            SEED_OVERRIDE="$2"; shift 2 ;;
        --skip-build)      SKIP_BUILD=1; shift ;;
        --skip-fflas)      RUN_FFLAS=0; shift ;;
        --skip-m4ri)       RUN_M4RI=0; shift ;;
        --skip-ntl)        RUN_NTL=0; shift ;;
        --skip-bitpoly)    RUN_BITPOLY=0; shift ;;
        --image-tag)       IMAGE_TAG="$2"; shift 2 ;;
        --warmup)          WARMUP="$2"; shift 2 ;;
        --iters)           ITERS="$2"; shift 2 ;;
        --smoke-equality)  RUN_SMOKE_EQUALITY=1; shift ;;
        --bitpoly-op)      BITPOLY_OPS+=("$2"); shift 2 ;;
        --bitpoly-degree)  BITPOLY_DEGREES+=("$2"); shift 2 ;;
        --bitpoly-timeout) BITPOLY_TIMEOUT="$2"; shift 2 ;;
        --bitpoly-check)   BITPOLY_CHECK=1; shift ;;
        --ntl-image)       NTL_IMAGES+=("$2"); shift 2 ;;
        --ntl-prefix)      NTL_PREFIXES+=("$2"); shift 2 ;;
        --gf2x-prefix)     GF2X_PREFIXES+=("$2"); shift 2 ;;
        -h|--help)
            sed -n '2,/^$/p' "${BASH_SOURCE[0]}"
            exit 0
            ;;
        *)
            echo "run.sh: unknown argument $1" >&2
            exit 2
            ;;
    esac
done

# ---- read master seed ---------------------------------------------------
if [[ -n "${SEED_OVERRIDE}" ]]; then
    SEED="${SEED_OVERRIDE}"
else
    # First non-comment, non-empty line of seeds/seed.txt.
    SEED="$(grep -v '^[[:space:]]*#' "${HERE}/seeds/seed.txt" \
              | grep -v '^[[:space:]]*$' \
              | head -n 1 \
              | tr -d '[:space:]')"
fi
if [[ -z "${SEED}" ]]; then
    echo "run.sh: failed to determine master seed" >&2
    exit 1
fi
if [[ "${RUN_BITPOLY}" -eq 1 ]]; then
    if [[ ! "${ITERS}" =~ ^[1-9][0-9]*$ ]]; then
        echo "run.sh: bitpoly samples (--iters) must be a positive integer" >&2
        exit 2
    fi
    # Both single-cell clients take decimal uint64 seeds.
    if [[ ! "${SEED}" =~ ^(0[xX][[:xdigit:]]+|[0-9]+)$ ]] ||
        ! printf -v BITPOLY_SEED '%u' "${SEED}"; then
        echo "run.sh: bitpoly --seed must be an unsigned 64-bit integer" >&2
        exit 2
    fi
    if [[ ! "${BITPOLY_TIMEOUT}" =~ ^[1-9][0-9]*$ ]]; then
        echo "run.sh: --bitpoly-timeout must be a positive number of seconds" >&2
        exit 2
    fi
    (( ${#BITPOLY_OPS[@]} )) || BITPOLY_OPS=(gcd extended_gcd is_irreducible)
    for op in "${BITPOLY_OPS[@]}"; do
        case "${op}" in gcd|extended_gcd|is_irreducible) ;; *)
            echo "run.sh: unknown --bitpoly-op ${op}" >&2; exit 2 ;;
        esac
    done
    (( ${#NTL_IMAGES[@]} )) ||
        NTL_IMAGES=("image-gf2x=${IMAGE_TAG}:/opt/ntl-gf2x" "image-plain=${IMAGE_TAG}:/usr/local")
    for spec in "${NTL_IMAGES[@]}"; do
        if [[ ! "${spec}" =~ ^[[:alnum:]_.+-]+=[^:]+(:[^:]+)?:/[^:]*$ ]]; then
            echo "run.sh: --ntl-image takes LABEL=IMAGE:PREFIX, got ${spec}" >&2; exit 2
        fi
    done
    for spec in "${NTL_PREFIXES[@]}" "${GF2X_PREFIXES[@]}"; do
        if [[ ! "${spec}" =~ ^[[:alnum:]_.+-]+=/ ]]; then
            echo "run.sh: --ntl-prefix and --gf2x-prefix take LABEL=ABSOLUTE_DIR, got ${spec}" >&2
            exit 2
        fi
    done
fi
echo "[run.sh] runtime=${RUNTIME} image=${IMAGE_TAG} seed=${SEED}" >&2
echo "[run.sh] warmup=${WARMUP} iters=${ITERS}" >&2

# ---- runtime check ------------------------------------------------------
if ! command -v "${RUNTIME}" >/dev/null 2>&1; then
    echo "run.sh: ${RUNTIME} not found on PATH" >&2
    echo "        install rootless podman or pass GF2_RUNTIME=docker" >&2
    exit 127
fi

# ---- capture host info --------------------------------------------------
HOST_TXT="${OUT_DIR}/host.txt"
{
    echo "# host.txt — captured by run.sh"
    echo "# generated: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
    echo "# runtime: ${RUNTIME}"
    echo "# image:   ${IMAGE_TAG}"
    echo "# gf2 caller: main thread, outside every Rayon pool"
    echo
    echo "## uname"
    uname -a || true
    echo
    echo "## /etc/os-release"
    [[ -r /etc/os-release ]] && cat /etc/os-release || true
    echo
    echo "## CPU model"
    if command -v lscpu >/dev/null 2>&1; then
        lscpu
    else
        grep -m1 -E '^model name|^cpu MHz|^cache size|^flags' /proc/cpuinfo || true
    fi
    echo
    echo "## /proc/cpuinfo (first core only)"
    awk 'BEGIN{p=1} /^processor[[:space:]]*:[[:space:]]*1$/{p=0} p==1{print}' \
        /proc/cpuinfo 2>/dev/null || true
    echo
    echo "## meminfo (head)"
    head -n 5 /proc/meminfo 2>/dev/null || true
    echo
    echo "## ${RUNTIME} version"
    "${RUNTIME}" --version || true
} > "${HOST_TXT}"
echo "[run.sh] wrote ${HOST_TXT}" >&2

# ---- enforce image.lock as the single source of truth -------------------
# Containerfile carries `ARG <NAME>_SHA256=<hex>` lines for each upstream
# tarball; image.lock carries the same hashes under [libs.<name>]. Drift
# between the two would silently invalidate the lock file, so verify
# them before any build runs.
LOCK_FILE="${HERE}/image.lock"
CONTAINERFILE="${HERE}/Containerfile"
verify_sha() {
    local arg_name="$1"   # e.g. GIVARO_SHA256
    local lock_section="$2"  # e.g. libs.givaro
    local cf_value lock_value
    cf_value="$(grep -E "^ARG ${arg_name}=" "${CONTAINERFILE}" \
                  | head -1 | sed -E 's/^ARG [^=]+=([0-9a-f]+).*$/\1/')"
    lock_value="$(awk -v sec="[${lock_section}]" '
        $0==sec {in_sec=1; next}
        /^\[/ {in_sec=0}
        in_sec && /^sha256/ {gsub(/[\"[:space:]]/,""); sub(/^sha256=/,""); print; exit}
    ' "${LOCK_FILE}")"
    if [[ -z "${cf_value}" || -z "${lock_value}" ]]; then
        echo "[run.sh] error: missing sha for ${arg_name}/${lock_section}" >&2
        exit 1
    fi
    if [[ "${cf_value}" != "${lock_value}" ]]; then
        echo "[run.sh] error: sha drift between Containerfile and image.lock" >&2
        echo "  ARG ${arg_name}      = ${cf_value}" >&2
        echo "  [${lock_section}]    = ${lock_value}" >&2
        echo "Update one or the other so the lock file is authoritative." >&2
        exit 1
    fi
}
verify_sha GIVARO_SHA256 libs.givaro
verify_sha FFLAS_SHA256  libs.fflas-ffpack
verify_sha M4RI_SHA256   libs.m4ri
verify_sha LINBOX_SHA256 libs.linbox
verify_sha M4RIE_SHA256  libs.m4rie
verify_sha GF2X_SHA256   libs.gf2x
verify_sha NTL_SHA256    libs.ntl
verify_sha FLINT_SHA256  libs.flint

# Verify the base-image digest in [base].digest matches the Containerfile
# `FROM ...@sha256:...` line.
verify_base_digest() {
    local cf_digest lock_digest
    cf_digest="$(grep -E '^FROM .+@sha256:[0-9a-f]+' "${CONTAINERFILE}" \
                  | head -1 | sed -E 's/^.*@(sha256:[0-9a-f]+).*$/\1/')"
    lock_digest="$(awk '
        $0=="[base]" {in_sec=1; next}
        /^\[/ {in_sec=0}
        in_sec && /^digest/ {gsub(/[\"[:space:]]/,""); sub(/^digest=/,""); print; exit}
    ' "${LOCK_FILE}")"
    if [[ -z "${cf_digest}" || -z "${lock_digest}" ]]; then
        echo "[run.sh] error: missing base digest in Containerfile or image.lock" >&2
        exit 1
    fi
    if [[ "${cf_digest}" != "${lock_digest}" ]]; then
        echo "[run.sh] error: base-image digest drift" >&2
        echo "  Containerfile FROM = ${cf_digest}" >&2
        echo "  image.lock [base]  = ${lock_digest}" >&2
        exit 1
    fi
}
verify_base_digest

# Verify apt-pinned package versions in [libs.<name>] match the
# `<package>=<version>` pins in the Containerfile's apt-get install
# block. Six apt pins are tracked in image.lock today: gcc-12, g++-12,
# openblas, gmp, lapack, cmake.
verify_apt_pin() {
    local pkg_pattern="$1"   # apt-get install pattern, e.g. gcc-12
    local lock_section="$2"  # e.g. libs.gcc
    local cf_version lock_version
    cf_version="$(grep -E "^[[:space:]]+${pkg_pattern}=" "${CONTAINERFILE}" \
                    | head -1 | sed -E "s|^[[:space:]]+${pkg_pattern}=([^ \\\\]+).*\$|\1|")"
    # Strip apt epoch prefix (e.g. "2:6.2.1..." -> "6.2.1...") so the
    # lock file can store the upstream version unambiguously.
    cf_version_no_epoch="${cf_version#*:}"
    lock_version="$(awk -v sec="[${lock_section}]" '
        $0==sec {in_sec=1; next}
        /^\[/ {in_sec=0}
        in_sec && /^version/ {gsub(/[\"[:space:]]/,""); sub(/^version=/,""); print; exit}
    ' "${LOCK_FILE}")"
    if [[ -z "${cf_version}" || -z "${lock_version}" ]]; then
        echo "[run.sh] error: missing version for ${pkg_pattern}/${lock_section}" >&2
        exit 1
    fi
    if [[ "${cf_version_no_epoch}" != "${lock_version}" ]]; then
        echo "[run.sh] error: apt version drift for ${pkg_pattern}" >&2
        echo "  Containerfile = ${cf_version} (after stripping apt epoch: ${cf_version_no_epoch})" >&2
        echo "  [${lock_section}] = ${lock_version}" >&2
        exit 1
    fi
}
verify_apt_pin gcc-12           libs.gcc
verify_apt_pin 'g\+\+-12'       libs.gpp
verify_apt_pin libopenblas-dev  libs.openblas
verify_apt_pin libgmp-dev      libs.gmp
verify_apt_pin liblapack-dev   libs.lapack
verify_apt_pin cmake           libs.cmake
verify_apt_pin libmpfr-dev     libs.mpfr

echo "[run.sh] verified Containerfile pins (sha256 ARGs + base digest + apt versions) match image.lock" >&2

# ---- build the image ----------------------------------------------------
if [[ "${SKIP_BUILD}" -eq 0 ]]; then
    echo "[run.sh] ${RUNTIME} build -t ${IMAGE_TAG} -f benchmarks/Containerfile benchmarks/" >&2
    "${RUNTIME}" build \
        -t "${IMAGE_TAG}" \
        -f "${HERE}/Containerfile" \
        "${HERE}"
else
    echo "[run.sh] --skip-build set; reusing ${IMAGE_TAG}" >&2
fi

# Record the local image id (per-host under -march=native) in the output
# directory so a later run on the same host can compare against it.
LOCAL_ID="$("${RUNTIME}" image inspect "${IMAGE_TAG}" \
                --format '{{.Id}}' 2>/dev/null || true)"
if [[ -n "${LOCAL_ID}" ]]; then
    case "${LOCAL_ID}" in
        sha256:*) ;;
        *)        LOCAL_ID="sha256:${LOCAL_ID}" ;;
    esac
    ID_FILE="${OUT_DIR}/image-id.txt"
    if [[ "${SKIP_BUILD}" -eq 1 && -f "${ID_FILE}" \
          && "$(cat "${ID_FILE}")" != "${LOCAL_ID}" ]]; then
        echo "[run.sh] warning: ${IMAGE_TAG} id differs from recorded $(cat "${ID_FILE}")" >&2
    fi
    echo "${LOCAL_ID}" > "${ID_FILE}"
    echo "[run.sh] local image id: ${LOCAL_ID} (recorded in ${ID_FILE})" >&2
fi

# ---- run the harnesses --------------------------------------------------
TS="$(date -u +%Y%m%dT%H%M%SZ)"
# GF2_CSV_PREFIX (env-var, optional) namespaces the CSV file so that
# `smoke.sh` runs cannot be confused with real timing runs. Empty / unset
# means "real timing run" → results/<TS>.csv. Set means
# results/<prefix>-<TS>.csv plus a separate <prefix>-latest.csv symlink.
CSV_PREFIX="${GF2_CSV_PREFIX:-}"
if [[ "${BITPOLY_CHECK}" -eq 1 && -z "${CSV_PREFIX}" ]]; then
    CSV_PREFIX=bitpoly-check
fi
if [[ -n "${CSV_PREFIX}" ]]; then
    CSV_OUT="${RESULTS_DIR}/${CSV_PREFIX}-${TS}.csv"
    LATEST_LINK="${RESULTS_DIR}/${CSV_PREFIX}-latest.csv"
else
    CSV_OUT="${RESULTS_DIR}/${TS}.csv"
    LATEST_LINK="${RESULTS_DIR}/latest.csv"
fi

# Mount options:
#   :Z  — request a private SELinux relabel (rootless podman on
#         SELinux-enabled hosts, e.g. Fedora). Harmless on Debian/Ubuntu.
#   :U  — chown the mount to the container's mapped uid. Required on
#         rootless podman when the container writes back into the mount.
MOUNT_OPTS=":Z,U"
if [[ "${RUNTIME}" == "docker" ]]; then
    MOUNT_OPTS=""   # Docker doesn't accept :Z/:U.
fi

# Header row.
echo "lib,operation,field,m,k,n,rank_regime,seed,wall_ns,throughput_ops" \
    > "${CSV_OUT}"

# We always (re)compile the harnesses inside the container so the host's
# /work bind mount stays clean between runs.
# `make`'s compile-command echo goes to stderr so it cannot leak into
# the CSV stream that the harness binaries write to stdout. The previous
# run.sh let `make -B` emit on stdout, which silently corrupted any CSV
# produced after a forced rebuild (issue 5dea7457).
COMPILE_CMD='set -e; cd /work/reference && make -B 1>&2'

# Smoke mode checks seeded algebraic equality before measurements.
if [[ "${RUN_SMOKE_EQUALITY}" -eq 1 ]]; then
    if [[ "${RUN_FFLAS}" -eq 1 ]]; then
        echo "[run.sh] running fflas_bench --smoke inside ${IMAGE_TAG}" >&2
        "${RUNTIME}" run --rm \
            --security-opt label=disable \
            -v "${HERE}:/work${MOUNT_OPTS}" \
            "${IMAGE_TAG}" \
            bash -c "${COMPILE_CMD} && /work/reference/fflas_bench --seed ${SEED} --smoke"
    fi
    if [[ "${RUN_M4RI}" -eq 1 ]]; then
        echo "[run.sh] running m4ri_bench --smoke inside ${IMAGE_TAG}" >&2
        "${RUNTIME}" run --rm \
            --security-opt label=disable \
            -v "${HERE}:/work${MOUNT_OPTS}" \
            "${IMAGE_TAG}" \
            bash -c "${COMPILE_CMD} && /work/reference/m4ri_bench --seed ${SEED} --smoke"
    fi
    # Cross-library bitwise-equality oracles (issue c3e79272). Each runs
    # the comparable-semantics requirement (issue 1d6043e8) polynomial-coefficient equality between two refs that
    # both support the same (op, field, n) cell at n=16:
    #   * ntl_flint_smoke         — NTL ↔ FLINT for fgemm/inv/solve/charpoly
    #     (FLINT-only invariants for pluq/echelon/minpoly).
    #   * charpoly_minpoly_smoke  — LinBox ↔ FLINT for charpoly.
    # A non-zero exit on either is a hard semantics-mismatch FAIL.
    echo "[run.sh] running ntl_flint_smoke (NTL ↔ FLINT) inside ${IMAGE_TAG}" >&2
    "${RUNTIME}" run --rm \
        --security-opt label=disable \
        -v "${HERE}:/work${MOUNT_OPTS}" \
        "${IMAGE_TAG}" \
        bash -c "${COMPILE_CMD} && /work/reference/ntl_flint_smoke"
    echo "[run.sh] running charpoly_minpoly_smoke (LinBox ↔ FLINT) inside ${IMAGE_TAG}" >&2
    "${RUNTIME}" run --rm \
        --security-opt label=disable \
        -v "${HERE}:/work${MOUNT_OPTS}" \
        "${IMAGE_TAG}" \
        bash -c "${COMPILE_CMD} && /work/reference/charpoly_minpoly_smoke"
    # GF(2^32) direct smoke (issue b13799ac) — gf2-core ↔ NTL byte-equality
    # at n=16 via the gf2-core ground-truth file mechanism. The Cargo
    # example `gf2pow32_smoke_emit_expected` writes the gf2-core matmul
    # output bytes; `ntl_gf2pow32_smoke` loads them and compares against
    # NTL's `mat_GF2E` output. Direct `reference ↔ gf2-core` per the
    # the comparable-semantics requirement contract.
    if [[ "${RUN_NTL}" -eq 1 ]]; then
        echo "[run.sh] regenerating gf2pow32_smoke_n16.bin (gf2-core ground-truth)" >&2
        (cd "$(dirname "${HERE}")" && \
            cargo run --release -p gf2-coding --example gf2pow32_smoke_emit_expected \
                --features bench-csv -- \
                --output "${OUT_DIR}/gf2pow32_smoke_n16.bin")
        echo "[run.sh] running ntl_gf2pow32_smoke (gf2-core ↔ NTL) inside ${IMAGE_TAG}" >&2
        "${RUNTIME}" run --rm \
            --security-opt label=disable \
            -v "${HERE}:/work${MOUNT_OPTS}" \
            -v "${OUT_DIR}:/reference-benchmarks${MOUNT_OPTS}" \
            "${IMAGE_TAG}" \
            bash -c "${COMPILE_CMD} && /work/reference/ntl_gf2pow32_smoke --expected /reference-benchmarks/gf2pow32_smoke_n16.bin"
    fi
fi

if [[ "${RUN_FFLAS}" -eq 1 ]]; then
    echo "[run.sh] running fflas_bench inside ${IMAGE_TAG}" >&2
    "${RUNTIME}" run --rm \
        --security-opt label=disable \
        -v "${HERE}:/work${MOUNT_OPTS}" \
        "${IMAGE_TAG}" \
        bash -c "${COMPILE_CMD} && /work/reference/fflas_bench --seed ${SEED} --warmup ${WARMUP} --iters ${ITERS}" \
        >> "${CSV_OUT}"
fi

if [[ "${RUN_M4RI}" -eq 1 ]]; then
    echo "[run.sh] running m4ri_bench inside ${IMAGE_TAG}" >&2
    "${RUNTIME}" run --rm \
        --security-opt label=disable \
        -v "${HERE}:/work${MOUNT_OPTS}" \
        "${IMAGE_TAG}" \
        bash -c "${COMPILE_CMD} && /work/reference/m4ri_bench --seed ${SEED} --warmup ${WARMUP} --iters ${ITERS}" \
        >> "${CSV_OUT}"
fi

# NTL bench (issue b13799ac) — emits the GF(2^32) `matmul` row plus the
# GF(p) dense `fgemm`/`invert`/`solve`/`charpoly` rows that `analyze.py`
# treats as cross-checks against fflas-ffpack. The harness's GF(2^32)
# lane uses the Conway polynomial from
# `crates/gf2-core/src/primitive_polys.rs::standard(32)` via the shared
# C++ header `benchmarks/reference/gf2pow32_constants.h`; the drift
# check `crates/gf2-core/tests/gf2pow32_constant_drift.rs` keeps the
# header byte-equal to the Rust SSOT.
if [[ "${RUN_NTL}" -eq 1 ]]; then
    echo "[run.sh] running ntl_bench inside ${IMAGE_TAG}" >&2
    "${RUNTIME}" run --rm \
        --security-opt label=disable \
        -v "${HERE}:/work${MOUNT_OPTS}" \
        "${IMAGE_TAG}" \
        bash -c "${COMPILE_CMD} && /work/reference/ntl_bench --seed ${SEED} --warmup ${WARMUP} --iters ${ITERS}" \
        >> "${CSV_OUT}"
fi

# Each paired cell compares the gf2 client's input and output words, and for
# trinomials the verdict, with every NTL configuration before the samples and
# again outside the timer of each sample. The NTL client also checks its own
# Bézout identity. Rows of an NTL configuration name it as `ntl:<label>`;
# analyze.py takes the fastest as the cell's denominator.
if [[ "${RUN_BITPOLY}" -eq 1 ]]; then
    # timed_build.py refuses a gf2 client that carries `test-support`.
    echo "[run.sh] building the host gf2 bitpoly client" >&2
    bitpoly_exe="$(
        cd "${REPO_ROOT}"
        python3 -B experiments/common/timed_build.py -p bitpoly-ntl --bin bitpoly-ntl >&2
        cargo metadata --format-version 1 --no-deps \
            | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])'
    )/release/bitpoly-ntl"
    cpus="$(taskset -pc $$ | sed 's/.*: //')"
    clients="$(mktemp -d "${OUT_DIR}/bitpoly-clients.XXXXXX")"
    python3 -B "${REPO_ROOT}/experiments/common/accepted_builds.py" "${bitpoly_exe}" \
        | sed 's/^/## gf2: /' > "${clients}/configurations.txt"
    labels=()
    declare -A client_image=()

    # Records the client's digest and the NTL and gf2x libraries it loads.
    record_client() {
        local label="$1" origin="$2"
        shift 2
        {
            echo "## ${label}: ${origin}"
            sha256sum "${clients}/${label}/ntl_bitpoly_bench" | sed "s|${clients}/||"
            "$@" | grep -E 'lib(ntl|gf2x|gmp)' || true
        } >> "${clients}/configurations.txt"
    }

    for spec in "${NTL_IMAGES[@]}"; do
        label="${spec%%=*}"; rest="${spec#*=}"
        image="${rest%:*}"; prefix="${rest##*:}"
        echo "[run.sh] compiling ntl_bitpoly_bench for ${label} (${prefix} in ${image})" >&2
        mkdir "${clients}/${label}"
        "${RUNTIME}" run --rm \
            --security-opt label=disable \
            -v "${HERE}:/work${MOUNT_OPTS}" \
            -v "${clients}/${label}:/client${MOUNT_OPTS}" \
            "${image}" bash -c "set -e; cd /work/reference
                make -B ntl_bitpoly_bench NTL_BITPOLY_PREFIX=${prefix} 1>&2
                mv ntl_bitpoly_bench /client/"
        record_client "${label}" "${prefix} in ${image} ($("${RUNTIME}" image inspect --format '{{.Id}}' "${image}"))" \
            "${RUNTIME}" run --rm --security-opt label=disable \
            -v "${clients}/${label}:/client:ro" "${image}" ldd /client/ntl_bitpoly_bench
        labels+=("${label}")
        client_image["${label}"]="${image}"
    done

    # Builds a host client and fails unless the loader resolves its libraries
    # from the named installs.
    host_client() {
        local label="$1" prefix="$2" gf2x="$3" resolved
        echo "[run.sh] compiling ntl_bitpoly_bench for ${label} on the host" >&2
        mkdir "${clients}/${label}"
        make -s -C "${HERE}/reference" -B ntl_bitpoly_bench \
            "NTL_BITPOLY_PREFIX=${prefix}" "NTL_BITPOLY_GF2X=${gf2x:+${gf2x}/lib}" 1>&2
        mv "${HERE}/reference/ntl_bitpoly_bench" "${clients}/${label}/"
        resolved="$(ldd "${clients}/${label}/ntl_bitpoly_bench")"
        if ! grep -q "libntl[^ ]* => ${prefix}/lib/" <<< "${resolved}" ||
            { [[ -n "${gf2x}" ]] && ! grep -q "libgf2x[^ ]* => ${gf2x}/lib/" <<< "${resolved}"; }; then
            echo "run.sh: ${label} does not load NTL from ${prefix}${gf2x:+ and gf2x from ${gf2x}}" >&2
            exit 1
        fi
        record_client "${label}" "${prefix}${gf2x:+ with gf2x ${gf2x}}" \
            ldd "${clients}/${label}/ntl_bitpoly_bench"
        labels+=("${label}")
    }

    for spec in "${NTL_PREFIXES[@]}"; do
        ntl_label="${spec%%=*}"; prefix="${spec#*=}"
        host_client "${ntl_label}" "${prefix}" ""
        # NTL calls gf2x through its shared library only when built with it.
        if printf '#ifndef NTL_GF2X_LIB\n#error\n#endif\n' |
            c++ -include "${prefix}/include/NTL/config.h" -x c++ -fsyntax-only - 2>/dev/null; then
            for gf2x_spec in "${GF2X_PREFIXES[@]}"; do
                host_client "${ntl_label}+gf2x-${gf2x_spec%%=*}" "${prefix}" "${gf2x_spec#*=}"
            done
        fi
    done
    echo "[run.sh] NTL configurations recorded in ${clients}/configurations.txt" >&2

    selected_degree() {
        (( ${#BITPOLY_DEGREES[@]} == 0 )) || [[ " ${BITPOLY_DEGREES[*]} " == *" $1 "* ]]
    }
    # One line per cell: operation, degree, input flag, input value, verdict.
    cells=()
    for op in "${BITPOLY_OPS[@]}"; do
        if [[ "${op}" == is_irreducible ]]; then
            while IFS=$'\t' read -r degree middle irreducible; do
                [[ "${degree}" =~ ^[0-9]+$ ]] || continue
                if selected_degree "${degree}"; then
                    cells+=("${op} ${degree} --middle ${middle} ${irreducible}")
                fi
            done < "${HERE}/trinomials.tsv"
        else
            for degree in 10000 100000 1000000; do
                if selected_degree "${degree}"; then
                    cells+=("${op} ${degree} --seed ${BITPOLY_SEED} -")
                fi
            done
        fi
    done

    export RAYON_NUM_THREADS=1
    bounded=(timeout --kill-after=10s "${BITPOLY_TIMEOUT}s")
    expected_dir="$(mktemp -d "${OUT_DIR}/bitpoly-expected.XXXXXX")"
    # Runs one NTL configuration's client in its image or on the host.
    ntl_client() {
        local label="$1"
        shift
        if [[ -n "${client_image[${label}]:-}" ]]; then
            "${RUNTIME}" run --rm \
                --security-opt label=disable --network=none \
                -v "${clients}/${label}:/client:ro" \
                -v "${expected_dir}:/reference-benchmarks:ro" \
                "${client_image[${label}]}" "${bounded[@]}" taskset -c "${cpus}" \
                /client/ntl_bitpoly_bench "$@"
        else
            "${bounded[@]}" "${clients}/${label}/ntl_bitpoly_bench" "$@"
        fi
    }
    for line in "${cells[@]}"; do
        read -r op degree flag value claim <<< "${line}"
        cell=("${op}" "${degree}" "${flag}" "${value}")
        expected="${op}-${degree}-${value}.words"
        echo "[run.sh] ${op} at degree ${degree} (${flag#--} ${value})" >&2
        "${bounded[@]}" "${bitpoly_exe}" --bitpoly-smoke "${cell[@]}" > "${expected_dir}/${expected}"
        if [[ "${claim}" != - && "$(tail -n 1 "${expected_dir}/${expected}")" != "${claim}" ]]; then
            echo "run.sh: gf2 contradicts trinomials.tsv for ${op} ${degree} ${flag} ${value}" >&2
            exit 1
        fi
        for label in "${labels[@]}"; do
            if ! ntl_client "${label}" --bitpoly-smoke "${cell[@]}" |
                cmp -s - "${expected_dir}/${expected}"; then
                echo "run.sh: ntl:${label} and gf2 differ for ${op} ${degree} ${flag} ${value}" >&2
                exit 1
            fi
        done
        echo "[run.sh] gf2 and every NTL configuration agree" >&2
        (( BITPOLY_CHECK )) && continue
        echo "[run.sh] pairing ${ITERS} samples" >&2
        for ((sample = 0; sample < ITERS; ++sample)); do
            "${bounded[@]}" "${bitpoly_exe}" --bitpoly-cell "${cell[@]}" >> "${CSV_OUT}"
            for label in "${labels[@]}"; do
                if [[ -n "${client_image[${label}]:-}" ]]; then
                    reference="/reference-benchmarks/${expected}"
                else
                    reference="${expected_dir}/${expected}"
                fi
                row="$(ntl_client "${label}" --bitpoly-cell "${cell[@]}" --expected "${reference}")"
                printf '%s\n' "${row/#ntl,/ntl:${label},}" >> "${CSV_OUT}"
            done
        done
    done
fi

# Convenience symlink to the most recent run.
ln -sf "$(basename "${CSV_OUT}")" "${LATEST_LINK}"

echo "[run.sh] CSV written to ${CSV_OUT}" >&2
echo "[run.sh] symlink: ${LATEST_LINK} -> $(basename "${CSV_OUT}")" >&2
