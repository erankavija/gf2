#!/usr/bin/env bash
set -euo pipefail
hostname
cargo bench --locked --profile release -p gf2-core --features simd --bench fp_specialized -- \
    medium_prime_matvec --sample-size 10 --warm-up-time 1 --measurement-time 1 --noplot "$@"
