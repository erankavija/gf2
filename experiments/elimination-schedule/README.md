# GF(2) elimination schedule sweep

`elimination-schedule` defaults to `--mode original`, the square RREF
(left and right pivots) and inversion sweep for @/issue/6b6e0658.
`--mode ple` and `--mode ordered` plan single-table sweeps for
@/issue/bdb6ade1. Each cell compares the library default with every table
width from 1 to 10. A sweep uses one seeded matrix per cell and six rounds
of at least 200 ms per arm, alternating arm order between rounds.

Ascending elimination gives each stripe `TableSchedule::tables(suffix)` tables,
where `suffix` is the row length in words from the stripe's first word. A
budget fixes a map from suffix to table count over the suffixes the matrix
presents. For left pivots and inversion, the arms are the smallest budget of
every distinct map at each width, computed with `TableSchedule::tables` and
including budget 0. Two budgets are one arm exactly when their maps are equal.
Past the largest budget at which a suffix's table count changes, every suffix
holds the fused maximum of tables and the map stays fixed. Right pivots use
one full-width table per width.

The arms form two parts. Part A contains the default, the smallest budget for
each first-stripe table count, and all arms of the single-table routes.
Part B contains every other distinct map. Every round of part A runs before
any of part B. A unit is one round of one part's arms for one route and size.

## PLE and ordered column elimination

Both modes cover the existing square orders from 64 to 4096 and four
rectangles. They share the input matrix for each size. Ordered elimination
visits the even-numbered columns followed by the odd-numbered columns.
Preference construction is outside the timing, while validation and building
and splitting the augmented matrix are inside it.

| Rows × columns | Comparison with the 1024 × 1024 square |
|---|---|
| 256 × 1024 | Varies row count at fixed PLE row bytes |
| 256 × 1792 | Varies row count at fixed augmented row bytes |
| 1024 × 4096 | Raises row bytes at fixed row count |
| 1024 × 8192 | Raises row bytes further at the same row count |

These comparisons separate the row-count term in the right-pivot rule from
the cache cap on one table. At width $b$ the maximum table holds $r2^b$ bytes,
which the rule compares with a quarter of per-core L2. For PLE, $r$ is
$8\lceil n/64\rceil$ and later stripes use shorter suffixes of that row.
Ordered elimination includes the word-aligned, $m$-column transform in
every table row, so $r = 8(\lceil n/64\rceil + \lceil m/64\rceil)$.

PLE factors in place, so each timed call clones the input; it sets the width
through `BitMatrix::ple_with_schedule(schedule)`. Ordered
elimination through `ordered_column_elimination_with_schedule(matrix,
preference, schedule)`; the schedule is `TableSchedule::new(bits, budget)`.

## Running the sweep

Build once and stage the executable outside the tracked tree.

```sh
cargo build --locked --release -p elimination-schedule
cp "${CARGO_TARGET_DIR:-target}/release/elimination-schedule" "$STAGE/"
```

Run it from the checkout, pinned to one CPU. The executable refuses a wider
affinity. In the benchmark window the host lock wrapper pins it.

```sh
GF2_CCX1_CPUS=8 "$(python3 "$(git ls-files -- ':(glob)**/repository_files.py')" file ccx1-bench-flock.sh)" \
    "$STAGE/elimination-schedule" --output "$OUT"
```

Outside the window, `taskset -c <cpu>` gives an indication. `--dry-run` times
one call per available arm and prints the arm counts and full-run estimates
per part, route and size. Add `--order 64` to select only the 64 × 64 square.
Use a separate output directory for each mode and for dry runs.

`--budget-minutes N` bounds one invocation at unit boundaries. Before starting
each unit after the first, the harness compares elapsed time plus the next
unit's estimated duration with the budget. The estimate uses the longer of
200 ms and the slowest call logged for that route and size, multiplied by the
number of arms, plus a warm-up call. At a budget stop it appends the elapsed
time, budget and next pending unit, publishes the partial summary and exits 0.
A dry run adds estimated unit durations in place of elapsed time.

A chunked queue line repeats the window command with `--budget-minutes 25`
and the same `$OUT` until the summary reports completion. Run one window line
per new mode with `--mode ple --budget-minutes 25` or
`--mode ordered --budget-minutes 25` after the ordered binding is available.

Each new mode has 11 sizes with 11 arms and six rounds, for 145.2 seconds
(2.42 minutes) of nominal arm time. For planning, allow about 3 minutes per
mode in one chunk. The @/issue/6b6e0658 reference sweep's slowest single-table
right-pivot call at order 4096 is about 166 ms. Doubling that for the ordered
route's doubled square stride gives a 0.34-second estimate for its slowest
large arm. Charging that duration to all 11 arms and the warm-up in each of
the six largest rounds adds less than 15 seconds to the nominal mode estimate.
Use the dry run to update the estimate on the sweep host.

`$OUT/execution.jsonl` is the append-only log of `experiments-common`. It
contains a start record with the run identity, one record per part, route,
size and round, and a stop record per budget stop. A rerun with the same
output directory resumes at the next pending unit when the executable,
configuration, seed and host match, and refuses otherwise. The budget is
independent of the run identity. `$OUT/summary.md` reports part completion,
the default versus the best arm, the median and range over rounds for each
part-A arm, and the best part-B arm per width.
