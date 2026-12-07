# Bit-backend SIMD threshold

Routed bit operations of `gf2_core::kernels::ops` (`xor_inplace`,
`and_inplace`, `or_inplace`, `not_inplace`, `popcount`, `and_popcount` and the
`resolve_xor_sources` function) at 3 to 8 words, with the SIMD threshold 4
against the default 8 (@/issue/06ed1a14). [`compare.sh`](compare.sh) builds
the two arms, checks each arm's threshold through
`select_backend_for_size`, and times the 42 cells on one pinned core with the
arms alternating over eight rounds in ABBA order. Inside a benchmark window it runs under
`dev/scripts/ccx1-bench-flock.sh`; `--dry-run` is a two-round harness check. It writes
a CSV of cells and a Markdown summary, with harness, configuration, fixture seeds, host, per-cell routes and commit,
outside the tracked tree.
