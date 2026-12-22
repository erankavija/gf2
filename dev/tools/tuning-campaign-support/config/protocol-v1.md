# Zen 3 benchmark protocol

Protocol `zen3-benchmark-protocol` version 1.

The `tuning-campaign-support` runner executes typed family addenda and A/B
plans. `protocol::FamilyAddendum` and `protocol::RunnerPlan` decode configuration
and check cell semantics. The current addendum identity is
`zen3-benchmark-addendum-v1`. The measurement contract states the research
requirements shared by these campaigns.

## Run records

A bounded run opens an append-only execution log before measurement and saves
completed cells in checkpoints. Resume reuses its stage configuration and
executable identities. Interrupted cells restart from their first pair and
abandoned samples remain in the journal. The stage snapshots the protocol,
contract and family addendum for that run; it captures live source digests for
reproducibility. Git metadata is informational.

`benchmark-ab-runner check PLAN` checks the typed plan and addendum without
executing an arm. `smoke PLAN` exercises the same child interface without timing.
`run STAGE PLAN` performs bounded timing on the quiet host its caller arranges, and
`finalize STAGE OUT` writes the fresh receipt and `run-summary.json`. The summary
projects the run's computed intervals and decisions. Records remain outside the
tracked tree under `target/` or `.agents/`.

The runner does not reopen prior receipts or compare committed measurements.
`benchmark-statistics --bootstrap` computes intervals from caller-supplied pairs;
`--next-attempt` reports the allocation available in a live family ledger.

## Sampling design

The resampling unit is the **paired execution**: one fresh baseline child and
one fresh candidate child, launched adjacently by the runner in a
seed-determined order. Each child performs `windows_per_execution` timing
windows of `window_target_ms` target length after its own calibration
(`timing::execution_windows_configured`); its per-execution value is the median
nanoseconds per call over its windows. Fresh processes remove carried-over
allocator, cache and frequency state between arms; adjacency and randomized
order cancel slow drift within pairs [HoeflerBelli2015] [KaliberaJones2013].

Pair orders are counterbalanced: every block of two consecutive pairs contains
one baseline-first and one candidate-first execution in an order drawn from the
cell seed (`abtest::pair_orders`). The cell seed is
`abtest::bootstrap_seed(campaign_seed, cell_key)`; it drives both the order and
the bootstrap so a repeated calculation reproduces both.

Cache-state policy is declared per cell and applied by the arm, which reports
`cache_state_applied`; a mismatch invalidates the cell (P-17):

- `cold`: no warm-up pass before the first window; fresh buffers per process.
- `warm`: one untimed pass over the working set before calibration.
- `streaming`: the working set rotates through the eight fixture banks of
  `timing::FIXTURE_BANKS`, so successive calls do not reuse cache-resident data.

Outlier policy: no sample is removed. A window slower than
`flagged_window_factor` times its cell's median is flagged and counted
(`abtest::flagged_windows`); a confirmatory cell whose flagged fraction exceeds
`max_flagged_fraction` is `unstable` and must be re-run. Medians and
whole-pair resampling make the estimator robust to the retained outliers.

## Estimator and interval

The estimator is the **speedup of medians**

$$
\hat{s} = \frac{\operatorname{median}_i\, b_i}{\operatorname{median}_i\, c_i},
$$

where $b_i$ and $c_i$ are the baseline and candidate per-execution values of
pair $i$. Values above 1 favour the candidate. The interval is the percentile
bootstrap [Efron1979] [EfronTibshirani1993]: draw $n$ pairs with replacement
$B$ times, recompute $\hat{s}$ on each draw, sort the replicates and take the
nearest-rank quantiles at $\alpha_c/2$ and $1 - \alpha_c/2$, where $\alpha_c$
is the per-comparison error rate below. Resampling whole pairs keeps the
pairing intact. The generator is xoshiro256** seeded through SplitMix64
[BlackmanVigna2021] [Steele2014], implemented in `dev/tools/tuning-campaign-support/src/abtest.rs` without an external
dependency, so the interval is bit-reproducible from the raw samples and the
seed (P-20).

## Decision rule

With margins $\theta_{\text{imp}} > 1$ (worthwhile speedup or material-gap
threshold) and $\theta_{\text{eq}} \ge 1$ (equivalence margin) and interval
$[\ell, u]$ (`abtest::decide`):

- `improved` when $\ell \ge \theta_{\text{imp}}$;
- `not-worse` when $\ell \ge 1/\theta_{\text{eq}}$ and not improved: the
  candidate is at most a factor $\theta_{\text{eq}}$ slower at the family
  confidence, an equivalence statement in the sense of two one-sided tests
  [Schuirmann1987], never the absence of a significant difference;
- `regressed` when $u < 1/\theta_{\text{eq}}$;
- `inconclusive` otherwise: the interval spans a margin and the cell needs more
  evidence under a new trial.

The cell outcome combines the decision with the cell objective: an improvement
cell passes on `improved` and records `not-material` on `not-worse`; a
non-regression cell passes on `improved` or `not-worse`; a comparator-gap cell
uses the material-gap threshold as $\theta_{\text{imp}}$ and its `improved`
means a material gap in the comparator's favour that needs attribution.
`regressed` is `fail`, `inconclusive` stays `inconclusive`. There is no blanket
15% or 1.5x threshold: every family declares its own margins with a rationale
tied to consumer benefit and to its pilot-measured resolution, and the schema
rejects a worthwhile speedup that lies inside that resolution (P-03).

## Frozen shared settings

These values are `SHARED_SETTINGS` in `src/protocol.rs`; the test
`protocol_document_pins_the_frozen_shared_settings` keeps this table equal to
the code.

| Setting | Value | Justification |
|---|---|---|
| `family_alpha` | `0.05` | Two-sided family-wise error rate; the conventional level, applied per family rather than per cell. |
| `bootstrap_resamples` | `10000` | Percentile intervals need at least about a thousand replicates [EfronTibshirani1993]; ten thousand keeps the Monte-Carlo error of the interval endpoints well below the declared resolutions at negligible cost. |
| `confirmatory_pairs` | `24` | Four counterbalanced blocks of six pairs; enough pairs for a non-degenerate percentile interval of a median-based statistic while bounding a confirmatory cell at 24 seconds of timed windows by construction (24 pairs, two arms, five windows of 100 ms) before calibration and process start-up. Fixed in advance so confirmation is never data-adaptive. |
| `pilot_min_pairs` | `6` | One counterbalanced block; the smallest pilot that still estimates a resolution. |
| `pilot_max_pairs` | `24` | Pilots never exceed a confirmatory sample so they cannot masquerade as confirmation. |
| `windows_per_execution` | `5` | The retained calibration protocol's window count (`timing::WINDOWS`); five windows give a per-execution median robust to one disturbed window. |
| `window_target_ms` | `100` | Long enough that timer and loop overhead are negligible for nanosecond kernels; short enough that whole-consumer executions stay bounded. |
| `flagged_window_factor` | `2` | A window at least twice the median is a disturbance, not variance of the workload. |
| `max_flagged_fraction` | `0.1` | More than a tenth of flagged windows means the host was not quiet; the cell is re-run rather than trimmed. |
| `max_pilot_trials_per_cell` | `8` | Bounds exploratory search per cell; a family declares a value up to this cap. |
| `max_confirmatory_attempts_per_candidate` | `1` | One confirmatory attempt per candidate identity and protocol version; the family ledger counts every attempt. |
| `child_timeout_seconds` | `120` | The retained campaign child timeout (`campaign::CHILD_TIMEOUT_SECONDS`). |
| `quality_confidence` | `0.95` | BER/FER intervals use the Wilson score interval at 95% [Wilson1927] [BrownCaiDasGupta2001]. |
