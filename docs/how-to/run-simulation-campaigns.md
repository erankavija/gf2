# Run a simulation campaign

A campaign produces BER and BLER curves over an Eb/N0 or Es/N0 sweep. Two
runners cover it: `sim_runner` in `gf2-coding` executes a TOML campaign file of
LDPC, product-code and GLDPC curves. `dvb_t2_awgn_campaign` in
`experiments/dvb-t2-awgn` runs the DVB-T2 (`@/citation/Etsi2015`) BICM chain
with per-SNR checkpoints.

## Configure a campaign file

A campaign file holds one `[campaign]` table and one `[[curve]]` table per
curve:

```toml
[campaign]
name = "bg2_decoder_compare"
output_dir = "results/bg2"

[[curve]]
name = "bg2_nms"
type = "ldpc"
base_graph = 2
n = 1024
k = 441
algorithm = "nms"
scale = 0.75
snr = { start = 0.0, stop = 2.0, step = 1.0 }
min_errors = 20
max_frames = 2000

[[curve]]
name = "bg2_sp"
type = "ldpc"
base_graph = 2
n = 1024
k = 441
algorithm = "sum_product"
snr = { start = 0.0, stop = 2.0, step = 1.0 }
min_errors = 20
max_frames = 2000
```

`snr` is an inclusive Eb/N0 range in dB: the points `start + i * step` up to
`stop`, computed in decimal, so the third point of `start = 1.1`, `step = 0.1`
is 1.3. Each point stops at `min_errors`
frame errors or `max_frames` frames, whichever comes first. `type` selects the
code family, and the keys each family accepts, including the optional
`channel` table, are the fields of `CurveConfig` in
[`sim_runner.rs`](../../crates/gf2-coding/src/bin/sim_runner.rs). The types in
[`campaign.rs`](../../crates/gf2-coding/src/simulation/campaign.rs) list the
values that `type` and the keys for channel kind, algorithm, component and
variant accept. The repository's own campaign files are in
[`dev/campaigns/`](../../dev/campaigns).

## Run it

Check that the file parses and expands to the intended points:

```bash
cargo run -p gf2-coding --release --features parallel --bin sim_runner -- \
    campaign.toml --dry-run
```

Run every curve, or select curves with repeated `--curve <name>`:

```bash
cargo run -p gf2-coding --release --features parallel --bin sim_runner -- \
    campaign.toml --parallel --seed 7
```

`--seed` defaults to 42. `--parallel` simulates the SNR points of an LDPC or
GLDPC curve concurrently and the frames of a product-code curve concurrently.
A build without the `parallel` feature runs the same points and frames on one
thread. The counts at a seed are the same with and without the flag and the
feature.

For parallel product curves, `turbo.frames_per_worker_chunk` optionally sets a
positive number of frames per worker per batch. The default adapts each batch
to the outstanding frame-error target and worker count. Changing the batch size
or worker count preserves seeded results.

## Locate the output

`output_dir` resolves against the working directory. Per curve it holds:

| File | Content |
|---|---|
| `<name>.csv` | One row per finished point, appended as each point finishes and rewritten in configured point order when the curve ends. |
| `<name>.json` | The same rows as a JSON array, written when the curve ends. |
| `<name>.progress.jsonl` | Progress and `point_complete` records, one JSON object per line. Absent for product-code curves run with `--parallel`. |

For Chase–Pyndiah, replace `<name>` in these filenames and the checkpoint
subdirectory with `<name>.chase-p<p>-i<iterations>`. The search depth defaults
to the decoder's `p`. The iteration limit is `turbo.chase_pyndiah.max_iterations`
when present and `turbo.max_iterations` otherwise. The runner leaves unsuffixed files
alone. Each curve must have a distinct output stem.

`avg_queries_per_bit` is the number of decoder queries divided by the number
of decoded message bits. It is empty in CSV and null in JSON when there are
no decoded bits or any frame lacks a count. An explicit count of zero contributes
zero. Iterations per frame are reported separately as `avg_iterations_per_frame`
in CSV and `avg_iterations` in JSON.

## Stop and resume

With the default `sim-observability` feature, SIGINT stops the campaign
after in-flight SNR points finish. The runner persists their rows and exits
with status 1. SIGTERM ends the process without requesting a flush.
The runner's SIGINT handler sets the `interrupt` token of each curve's
`SimulationConfig`. Library sweeps install no signal handler, so a program
that runs them handles SIGINT by setting that token, or the
`PipelineConfig::interrupt` token of a gf2-sim campaign.

The CSV is the default resume record. Rerunning the same command reuses
rows whose counts reached `min_errors` frame errors or `max_frames` frames.
Other missing or incomplete points start from their first frame.

For per-point JSON checkpoints, set `checkpoint_dir = "checkpoints"` in a
`[[curve]]` table. Like `output_dir`, this path resolves against the working
directory. The runner stores checkpoints beneath it in a subdirectory named
for the curve using the same output stem. A completed checkpoint takes precedence over its CSV row,
including when the point stopped at `max_frames`.

A point's counts depend on the seed, the configuration and the point's Eb/N0
alone. Every frame draws its message and noise from a random stream of its own,
keyed by `--seed`, the point and the frame index. A point therefore has the
same counts in any point list, in any order, after a resume from the CSV or
from checkpoints, and with or without `--parallel`.

The point is identified by the exact IEEE 754 double-precision value of its
Eb/N0 in dB, with -0 taken as 0. 1.3 and 1.30 are one point, in a campaign file
and in a CSV, and two different values are never rounded to one point. CSV rows
are keyed by the same identity.

Every CSV row records the seed its frames were drawn with, in the column
`rng_seed`. The runner refuses to resume from a CSV whose rows record no seed
or another seed than `--seed`, and leaves the file unchanged. Its rows stay
valid as counts over their own frames. To continue the file, pass the seed it
records. To start a fresh file, choose another `output_dir` or move the CSV
away. In a library sweep, `rng_seed: None` continues with the seed recorded in
the CSV, and draws and records a fresh seed when there is no file.

Resume requires the CSV header identifying `avg_iterations_per_frame` and
the `decoder_queries` field in each point checkpoint. A JSON null in that
field records an unavailable count. A missing field or an incompatible header
leaves the query units ambiguous. Choose fresh output and checkpoint
directories in that case.

CSV rows, in the column `link`, and checkpoints record what the frames were
simulated with: the code, the channel with its modulation and demapping, the
decoder with every parameter, and the iteration cap. `sim_runner` writes the
values that the decoder runs with, including those the campaign file leaves to
the library's defaults. The runner refuses to resume results of another link,
or results that record none, names each difference and leaves the files
unchanged:

```text
cannot resume from <output_dir>/bg2_nms.csv: its results belong to another simulation.
  decoder:
    stored:    nms alpha=0.75 early_termination=true
    requested: nms alpha=0.5 early_termination=true
The file is unchanged. Resume with the configuration that produced it, or choose a fresh path.
```

A product curve with `engine = "gpu_bcjr"` uses one engine for the whole sweep.
Where the decoder falls back to the CPU before the first point, the sweep
decodes with `bcjr` and records `bcjr`, so results of one engine never resume on
the other. If a worker of a `--parallel` sweep falls back later, the runner
stops with an error that names the point and both engines. The finished points
stay on disk, the point in progress is not recorded, and the same command
resumes the sweep once the device is available.
[Select an acceleration path](select-acceleration.md#gpu-offload) states how
far the engines agree.

To keep both curves, choose another `output_dir` and `checkpoint_dir` or
another curve name.

A library sweep describes its code, channel and decoder in
`SimulationConfig::link`. The library's decoder configurations, and
`TurboDecoder` in place of its configuration, convert into their description,
and `LinkIdentity::uncoded` describes an uncoded sweep.
`SimulationRunner::run_uncoded_ber` supplies its own link. Any other sweep
without a link runs and writes its CSV.
It cannot continue a CSV that holds rows, and it cannot use a checkpoint
directory.

The CSV does not record the stopping rule: a stored row counts as finished when
it reaches the current `min_errors` or `max_frames`. A checkpoint directory
also records a hash of the link, the seed, the points, the stopping rule and
the stream scheme, and the runner refuses one whose hash differs. A CSV and a
checkpoint directory used together have the same seed and link.

The [runner](../../crates/gf2-coding/src/bin/sim_runner.rs) delegates point
completion to the [simulation library](../../crates/gf2-coding/src/simulation.rs).
The [CLI regression tests](../../crates/gf2-coding/tests/sim_runner_resume.rs)
exercise SIGINT during a point and resume a partially populated product-code CSV.

## Checkpointed DVB-T2 campaigns

`dvb_t2_awgn_campaign` takes its configuration on the command line:

```bash
cargo run -p dvb-t2-awgn --release --bin dvb_t2_awgn_campaign -- \
    --rate 1/2 --modulation 16qam --esn0-range 4.0:7.0:0.5 \
    --target-errors 100 --max-frames 10000000 \
    --output-dir dvb_r12_16qam --seed 42
```

It writes `checkpoints/snr_<index>.json` under `--output-dir` at each SNR
boundary and every `--heartbeat-frames` frames within a point. SIGINT lets
in-flight work reach a checkpoint boundary before the sweep stops. SIGTERM
ends the process without requesting a flush. Repeat the same command with
`--resume` to continue from the last checkpoint on disk. The checkpoint identity covers the run configuration, link and
effective CPU or hybrid decode route, including the injected fallback schedule.
A mismatch on resume names the differing part of the link, or both hashes when
the links agree, and leaves the saved checkpoint intact. A checkpoint of
another schema version is refused, because its frames may come from other
random streams: run the sweep from the start in a new output directory. The
output directory can be relocated. Starting a run without
`--resume` deletes existing checkpoints in that directory.
[Scheduler checkpoint identity](../../crates/gf2-sim/src/executor/drain.rs)

A point's counts depend on the seed, the configuration and the point's Es/N0
alone, by the same rule as above with Es/N0 in place of Eb/N0. The point keeps
its counts in any `--esn0-range` that holds its exact value.

A recoverable GPU batch error retries the same prepared frames on the CPU.
With `--strict-gpu`, GPU out-of-memory errors end the run.
At a fixed seed and fallback schedule, the deterministic CSV columns match an
uninterrupted run byte for byte.
[Campaign resume tests](../../experiments/dvb-t2-awgn/tests/campaign_cli_flags.rs)

A `gf2-sim` sweep of your own stages checkpoints through
`run_sweep_checkpointed`. Name its code, channel and decoder with
`Chain::with_link`, and pass the `pipeline_link` of the built pipeline to
`CheckpointWriter::new`. Name every parameter that affects the counts: two
sweeps with the same link and run configuration continue each other's
checkpoint. Without a link, `pipeline_link` returns an error and the sweep has
no checkpoints. The DVB-T2 and 5G NR presets describe themselves.
[Custom pipeline resume tests](../../crates/gf2-sim/tests/custom_pipeline_resume.rs)

The output directory also holds `curve_<rate>_<modulation>.csv` with columns
`es_n0_db`, `fer`, `ber`, `frames`, `errors`, `mean_iters` and `wall_seconds`,
the event log `<output-dir>/tracing.jsonl`, and a `README.md` recording the
invocation, seed and host. `--help` lists the decoder, demapper, calibration and GPU options.
