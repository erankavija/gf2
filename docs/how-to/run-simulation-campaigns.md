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

`snr` is an inclusive Eb/N0 range in dB. Each point stops at `min_errors`
frame errors or `max_frames` frames, whichever comes first. `type` selects the
code family, and the keys each family accepts, including the optional
`channel` table, are the fields of `CurveConfig` in
[`sim_runner.rs`](../../crates/gf2-coding/src/bin/sim_runner.rs). The
repository's own campaign files are in
[`dev/campaigns/`](https://github.com/erankavija/gf2/tree/d498b792f23eed5fd77b7ca65b94f325e2f0544b/dev/campaigns).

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
thread, with the same counts at the same seed.

For parallel product curves, `turbo.frames_per_worker_chunk` optionally sets a
positive number of frames per worker per batch. The default adapts each batch
to the outstanding frame-error target and worker count. Changing the batch size
or worker count preserves seeded results.

## Locate the output

`output_dir` resolves against the working directory. Per curve it holds:

| File | Content |
|---|---|
| `<name>.csv` | One row per finished point: `eb_n0_db`, `ber`, `bler`, bit and frame counts, `avg_iterations`, `avg_queries_per_bit`. Appended as each point finishes and rewritten in configured point order when the curve ends. |
| `<name>.json` | The same rows as a JSON array, written when the curve ends. |
| `<name>.progress.jsonl` | Progress and `point_complete` records, one JSON object per line. Absent for product-code curves run with `--parallel`. |

## Stop and resume

With the default `sim-observability` feature, SIGINT stops the campaign
after in-flight SNR points finish. The runner persists their rows and exits
with status 1. SIGTERM ends the process without requesting a flush.
The runner's SIGINT handler sets the `interrupt` token of each curve's
`SimulationConfig`. Library sweeps install no signal handler, so a program
that runs them handles SIGINT by setting that token, or the
`PipelineConfig::interrupt` token of a gf2-sim campaign.

The CSV is the default resume record. Rerunning the same command reuses
rows whose frame-error count reached `min_errors`. Parallel product curves
also reuse rows that reached `max_frames`. Other missing or incomplete
points start from their first frame.

For per-point JSON checkpoints, set `checkpoint_dir = "checkpoints"` in a
`[[curve]]` table. Like `output_dir`, this path resolves against the working
directory. The runner stores checkpoints beneath it in a subdirectory named
for the curve. A completed checkpoint takes precedence over its CSV row,
including when the point stopped at `max_frames`.

CSV rows are keyed by Eb/N0. Use fresh output and checkpoint directories
after changing the code, decoder, channel or execution mode. Parallel
runs derive each point's randomness from its original sweep index and
`--seed`, so resumed rows reproduce an uninterrupted run. Without checkpoints
or `--parallel`, points share one stream and resumed rows are statistically
equivalent.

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
A mismatch on resume leaves the saved checkpoint intact. Checkpoints whose
identity predates the fallback schedule also report a configuration-hash
mismatch. The output directory can be relocated. Starting a run without
`--resume` deletes existing checkpoints in that directory.
[Scheduler checkpoint identity](../../crates/gf2-sim/src/executor/drain.rs)

A recoverable GPU batch error retries the same prepared frames on the CPU.
With `--strict-gpu`, GPU out-of-memory errors end the run.
At a fixed seed and fallback schedule, the deterministic CSV columns match an
uninterrupted run byte for byte.
[Campaign resume tests](../../experiments/dvb-t2-awgn/tests/campaign_cli_flags.rs)

The output directory also holds `curve_<rate>_<modulation>.csv` with columns
`es_n0_db`, `fer`, `ber`, `frames`, `errors`, `mean_iters` and `wall_seconds`,
a `<campaign-dir>/tracing.jsonl` event log, and a `README.md` recording the invocation, seed
and host. `--help` lists the decoder, demapper, calibration and GPU options.
