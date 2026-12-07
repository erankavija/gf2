# GF(2) elimination schedule sweep

`elimination-schedule` times square RREF with left-to-right and right-to-left
pivots and inversion of one seeded matrix per order, at orders 64 to 4096,
under the default schedule and under every `TableSchedule` width from 1 to 10
with a range of table counts per stripe.
For each width the budgets are the smallest that give each distinct table count
up to the largest whose tables fit the per-core share of L3; to keep a full run
near 20 minutes only the counts that are powers of two or the largest fitting
L1d, L2 or that L3 share are timed. Each round times every arm for at least 200 ms, in
alternating arm order, over six rounds. It serves @/issue/6b6e0658.

Build once and stage the executable outside the tracked tree:

```sh
cargo build --locked --release -p elimination-schedule
cp target/release/elimination-schedule "$STAGE/"
```

Run it from the checkout, pinned to one CPU; the executable refuses a wider
affinity. In the benchmark window the host lock wrapper pins it:

```sh
GF2_CCX1_CPUS=8 "$(python3 "$(git ls-files -- ':(glob)**/repository_files.py')" file ccx1-bench-flock.sh)" \
    "$STAGE/elimination-schedule" --output "$OUT"
```

Outside the window, `taskset -c <cpu>` gives an indication. `--dry-run` times
one call per arm and prints an estimate of the full run's duration.

`$OUT/execution.jsonl` is the append-only log of `experiments-common`: a start
record with the run identity, then one record per shape, order and round. A
rerun with the same output directory resumes the missing rounds when the
executable, configuration, seed and host match, and refuses otherwise.
`$OUT/summary.md` gives, per shape and order, the default schedule against the
best arm, and the median and range over rounds of every arm.
