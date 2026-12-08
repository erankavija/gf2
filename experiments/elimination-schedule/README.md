# GF(2) elimination schedule sweep

`elimination-schedule` times square RREF with left-to-right and right-to-left
pivots and inversion of one seeded matrix per order, at orders 64 to 4096,
under the default schedule and under every `TableSchedule` width from 1 to 10.
Each round times every arm for at least 200 ms, in alternating arm order over
six rounds. The sweep serves @/issue/6b6e0658.

Ascending elimination gives each stripe `TableSchedule::tables(suffix)` tables,
where `suffix` is the row length in words from the stripe's first word, so a
budget fixes a map from suffix to table count over the suffixes the matrix
presents. For left pivots and inversion, the arms are the smallest budget of
every distinct map at each width, computed with `TableSchedule::tables`, among
including budget 0. Two budgets are one arm exactly when their maps are equal.
The set is finite: past the largest budget at which a suffix's table count
changes, every suffix holds the fused maximum of tables and the map stays fixed. Right pivots use one full-width table per
width.

The arms form two parts. Part A is the default, the smallest budget for each
first-stripe table count and the right-pivot arms; part B is every other
distinct map. Every round of part A runs before any of part B. A unit is one
round of one part's arms for one shape and order.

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
one call per arm and prints the arm counts and full-run estimates per part,
shape and order.

`--budget-minutes N` bounds one invocation. Before each unit after the first,
the harness adds the unit's estimate, its arm count times the longer of 200 ms
and the slowest call logged for its shape and order, to the elapsed time, and
stops when the sum exceeds N minutes. It never cuts a unit short. On stopping
it appends a stop record with the elapsed time, the budget and the next pending
unit, publishes the partial summary and exits 0. A dry run counts its units'
estimates in place of the clock, so `--dry-run --budget-minutes N` shows which
units one chunk covers. A chunked queue line repeats the window command above
with `--budget-minutes 25` and the same `$OUT`, until the summary reports every
unit of both parts done.

`$OUT/execution.jsonl` is the append-only log of `experiments-common`: a start
record with the run identity, one record per part, shape, order and round, and
a stop record per budget stop. A rerun with the same output directory resumes
at the next pending unit when the executable, configuration, seed and host
match, and refuses otherwise. The budget is not part of the configuration.
`$OUT/summary.md` states how many units of each part are done and gives, per
shape and order, the default schedule against the best arm of both parts, the
median and range over rounds of every part-A arm, and the best part-B arm per
width.
