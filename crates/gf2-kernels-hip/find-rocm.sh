#!/bin/sh
# Emit the ROCm root and hipcc path as two NUL-terminated fields.
# Cargo runs build scripts from the package root; use that base for both callers.
CDPATH= cd -P -- "$(command -p dirname -- "$0")" || exit 1
rocm_path=${ROCM_PATH-/opt/rocm}
case "$rocm_path" in
  '') rocm_path=/ ;;
  /*) ;;
  *) rocm_path="$PWD/$rocm_path" ;;
esac
hipcc="${rocm_path%/}/bin/hipcc"

if [ ! -f "$hipcc" ] || [ ! -x "$hipcc" ]; then
  hipcc=$(command -v hipcc) || exit 1
  [ -f "$hipcc" ] && [ -x "$hipcc" ] || exit 1
  # PATH may contain a symlink to the installed compiler.
  hipcc=$(command -p realpath -- "$hipcc") || exit 1
  bin_dir=${hipcc%/*}
  rocm_path=${bin_dir%/*}
  rocm_path=${rocm_path:-/}
fi

printf '%s\000%s\000' "$rocm_path" "$hipcc"
