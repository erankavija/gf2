#!/bin/sh
# Emit the ROCm root and hipcc path as two NUL-terminated fields.
rocm_path=${ROCM_PATH-/opt/rocm}
hipcc="$rocm_path/bin/hipcc"

if [ ! -f "$hipcc" ] || [ ! -x "$hipcc" ]; then
  hipcc=$(command -v hipcc) || exit 1
  [ -f "$hipcc" ] && [ -x "$hipcc" ] || exit 1
  # PATH may contain a symlink to the installed compiler.
  hipcc=$(command -p realpath -- "$hipcc") || exit 1
  bin_dir=${hipcc%/*}
  rocm_path=${bin_dir%/*}
fi

printf '%s\000%s\000' "$rocm_path" "$hipcc"
