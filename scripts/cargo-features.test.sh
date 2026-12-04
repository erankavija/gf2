#!/bin/sh
set -eu

script_dir=$(dirname "$0")
features="$script_dir/cargo-features.sh"
resolver="$script_dir/../crates/gf2-kernels-hip/find-rocm.sh"
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
mkdir -p "$scratch/path install/bin" "$scratch/custom install/bin" \
  "$scratch/link/bin" "$scratch/empty" "$scratch/invalid/bin/hipcc"
for compiler in "$scratch/path install/bin/hipcc" "$scratch/custom install/bin/hipcc"; do
  printf '#!/bin/sh\nexit 0\n' >"$compiler"
  chmod +x "$compiler"
done
ln -s "$scratch/path install/bin/hipcc" "$scratch/link/bin/hipcc"

check() {
  scenario=$1
  expected=$2
  shift 2
  actual=$("$@")
  if [ "$actual" != "$expected" ]; then
    printf 'FAIL: %s: expected %s, got %s\n' "$scenario" "$expected" "$actual" >&2
    exit 1
  fi
}

check 'hipcc only under ROCM_PATH' --all-features \
  env PATH="$scratch/empty" ROCM_PATH="$scratch/custom install" "$features"
check 'hipcc only on PATH' --all-features \
  env PATH="$scratch/path install/bin" ROCM_PATH="$scratch/missing" "$features"
check 'symlink to hipcc on PATH' --all-features \
  env PATH="$scratch/link/bin" ROCM_PATH="$scratch/missing" "$features"
check 'directory in place of hipcc' '--features simd,parallel,visualization' \
  env PATH="$scratch/empty" ROCM_PATH="$scratch/invalid" "$features"
check 'no ROCm' '--features simd,parallel,visualization' \
  env PATH="$scratch/empty" ROCM_PATH="$scratch/missing" "$features"
check 'documentation features with ROCm' '--features simd,parallel,visualization,io,rand' \
  env PATH="$scratch/path install/bin" ROCM_PATH="$scratch/custom install" "$features" doc
check 'explicit non-HIP features' '--features parallel' \
  env PATH="$scratch/empty" ROCM_PATH="$scratch/missing" "$features" parallel

check_resolution() {
  scenario=$1
  prefix=$2
  shift 2
  printf '%s\000%s\000' "$prefix" "$prefix/bin/hipcc" >"$scratch/expected"
  "$@" /bin/sh "$resolver" >"$scratch/resolved"
  if ! cmp -s "$scratch/expected" "$scratch/resolved"; then
    printf 'FAIL: %s: resolver did not select %s/bin/hipcc\n' "$scenario" "$prefix" >&2
    exit 1
  fi
}

check_resolution 'configured prefix takes precedence' "$scratch/custom install" \
  env PATH="$scratch/path install/bin" ROCM_PATH="$scratch/custom install"
check_resolution 'PATH symlink selects the installed prefix' "$scratch/path install" \
  env PATH="$scratch/link/bin" ROCM_PATH="$scratch/missing"

# Exercise both relative lookups from the workspace root, where Cargo is run.
workspace="$scratch/workspace"
crate="$workspace/crates/gf2-kernels-hip"
mkdir -p "$workspace/scripts" "$crate"
cp "$features" "$workspace/scripts/"
cp "$resolver" "$crate/"
ln -s "$scratch/custom install" "$crate/prefix"
ln -s "$scratch/path install" "$crate/path-prefix"
ln -s "$scratch/custom install" "$workspace/workspace-only"
(
  cd "$workspace"
  features=./scripts/cargo-features.sh
  resolver=./crates/gf2-kernels-hip/find-rocm.sh
  check 'crate-relative ROCM_PATH from workspace' --all-features \
    env PATH="$scratch/empty" ROCM_PATH=prefix "$features"
  check 'crate-relative PATH from workspace' --all-features \
    env PATH=path-prefix/bin ROCM_PATH=missing "$features"
  check 'workspace-only relative prefix and PATH' '--features simd,parallel,visualization' \
    env PATH=workspace-only/bin ROCM_PATH=workspace-only "$features"
  check_resolution 'relative ROCM_PATH resolves an absolute compiler' "$crate/prefix" \
    env PATH="$scratch/empty" ROCM_PATH=prefix
  check_resolution 'relative PATH resolves the installed prefix' "$scratch/path install" \
    env PATH=path-prefix/bin ROCM_PATH=missing
)

python3 -B "$script_dir/scalar-lane-selection.test.py"
