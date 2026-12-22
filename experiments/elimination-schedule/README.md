# GF(2) elimination schedule sweep

`elimination-schedule` defaults to `--mode original`, the square RREF
(left and right pivots) and inversion sweep for @/issue/6b6e0658. The other
modes serve @/issue/bdb6ade1:

| Mode | Route | Arms per cell |
|---|---|---|
| `ple` | PLE | the default and one budget `r·2^b` per width |
| `ordered` | ordered column elimination | the default and one table per width |
| `ple-fused` | PLE | the default and every distinct fused-table schedule per width |
| `ordered-layout` | ordered column elimination | the default and widths 7 to 9 (`--widths`), each at two heap placements |

Each cell compares the library default with explicit schedules. A sweep uses
one seeded matrix per cell and six rounds of at least 200 ms per arm,
alternating arm order between rounds.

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

The `ple`, `ordered` and `ple-fused` modes cover the existing square orders
from 64 to 4096 and four rectangles. All modes share the input matrix for
each size. Ordered elimination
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
through `BitMatrix::ple_with_schedule(schedule)`. Ordered elimination uses
`ordered_column_elimination_with_schedule(matrix, preference, schedule)`. The
schedule is `TableSchedule::new(bits, budget)`.

PLE fuses tables like ascending elimination. A stripe starting in word `w`
has a suffix of `s = stride − w` words and covers
`b·TableSchedule::tables(s)` columns, capped by the rest of its 64-column
window and by the columns left. A `--mode ple` arm with budget `r·2^b`
therefore has one table on the first stripe and `⌊stride/s⌋`, up to the fused
maximum, on later ones. Ordered elimination uses `table_bits` alone and
builds one table per stripe.

### Fused PLE schedules

`--mode ple-fused` treats PLE as the ascending routes are treated above: an
arm is the smallest budget of a distinct map from suffix to table count. Part
A holds the default and, per width, the smallest budget of every
first-stripe table count up to the fused maximum. Part B holds every other
distinct map.
`--last-part a` stops before part B; a later invocation with the same output
directory and without it continues there.

`summary.md` adds a fit table per size for this mode. Each row gives an arm's
width, its table counts on the full and on a one-word suffix, its budget
against L1d and L2, the full-width table against L2, its time and its ratio
to the fastest arm. The size header gives the row count $m$, the row bytes
$r$ and $mr$ against L2.

### Ordered elimination in matched layouts

`--mode ordered-layout` times ordered elimination at 1024 × 1024,
1024 × 4096, 2048 × 2048 and 4096 × 4096, with the library default and widths
7, 8 and 9. `--sizes ROWSxCOLS[,ROWSxCOLS...]` (multiples of 64) and
`--widths FIRST-LAST` (within 1 to 10) replace those sets; the output
directory records the run's sizes and widths, so a different selection takes
its own directory. Every arm runs at two heap placements in each round, so all arms
of a placement see the same row-storage placement:

- **default:** the system allocator, as a caller gets it;
- **aligned:** every block of at least 4096 bytes the timed calls allocate,
  including the augmented work matrix and the combination table, starts on a
  64-byte boundary. The augmented row strides at these sizes are multiples of
  eight words, so every row and table row is aligned too.

The executable's global allocator places the blocks: it forwards to the
system allocator and, inside an aligned section on the timing thread,
allocates large blocks at 64-byte alignment. A run stops with an error if a
block could not be placed. Each timing records the start addresses mod 64 of
the large blocks its calls allocated, and the summary lists them per arm and
placement beside the medians, the aligned/default ratio, and each arm's ratio
to the fastest arm of its placement with disjoint ranges marked.

## Running the sweep

Build once and stage the executable outside the tracked tree.

```sh
cargo build --locked --release -p elimination-schedule
cp "${CARGO_TARGET_DIR:-target}/release/elimination-schedule" "$STAGE/"
```

Run it from the checkout, pinned to one CPU. The executable refuses a wider
affinity. `--window` labels the summary a benchmark-window result, which
needs a quiet host the caller arranges.

```sh
GF2_CCX1_CPUS=8 "$(python3 "$(git ls-files -- ':(glob)**/repository_files.py')" file bench-pin.sh)" \
    "$STAGE/elimination-schedule" --window --output "$OUT"
```

Without `--window`, the same pinned command gives an indication. `--dry-run` times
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

A chunked run repeats the window command with `--budget-minutes 25`
and the same `$OUT` until the summary reports completion. The `ple` and
`ordered` modes each fit one chunk, as do part A of `ple-fused` and the whole
of `ordered-layout`. Part B of `ple-fused` takes many chunks.

The dry run gives the arm counts and estimates. Each timing takes the longer
of 200 ms and one call. A dry run's estimate for a unit it did not time, such
as part B under `--last-part a`, uses the slowest call timed in the same cell
and is marked `~`.

`$OUT/execution.jsonl` is the append-only log of `experiments-common`. It
contains a start record with the run identity, one record per part, route,
size and round, and a stop record per budget stop. A rerun with the same
output directory resumes at the next pending unit when the executable,
configuration, seed and host match, and refuses otherwise. The budget is
independent of the run identity. `$OUT/summary.md` reports part completion,
the default versus the best arm, the median and range over rounds for each
part-A arm, and the best part-B arm per width. The fused PLE and
matched-layout modes add the tables described above.
