#!/bin/sh
# Prints the Cargo feature flags of a workspace command on this host:
# `--all-features` where the HIP build can find `hipcc`,
# otherwise `--features FEATURES` (default: the workspace set below), since the
# `hip` features build `gf2-kernels-hip`, whose build script runs hipcc.
#
# Usage, output expanded unquoted:
#   cargo build --workspace $(./scripts/cargo-features.sh [FEATURES])
#   cargo doc --workspace $(./scripts/cargo-features.sh doc)
# Doc mode fixes one feature set for both CI entry points.
if [ "${1:-}" = doc ]; then
  echo "--features simd,parallel,visualization,io,gf2-core/rand"
  exit 0
fi

script_dir=$(command -p dirname "$0")
if /bin/sh "$script_dir/../crates/gf2-kernels-hip/find-rocm.sh" >/dev/null; then
  echo "--all-features"
else
  echo "--features ${1:-simd,parallel,visualization}"
fi
