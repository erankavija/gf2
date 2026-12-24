# Zen 3 benchmark protocol

Protocol `zen3-benchmark-protocol` version 4.

The `tuning-campaign-support` runner executes typed family addenda and A/B
plans. `protocol::FamilyAddendum` and `protocol::RunnerPlan` decode configuration
and check cell semantics. The current addendum identity is
`zen3-benchmark-addendum-v4`. The measurement contract states the research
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
projects each cell's interval, decision and outcome (`outcome::summarize_cell`)
and whether the run qualifies. Records remain outside the tracked tree under
`target/` or `.agents/`.

The runner does not reopen prior receipts or compare committed measurements.
`benchmark-statistics --bootstrap` computes intervals from caller-supplied pairs;
`--next-attempt` reports the allocation available in a live family ledger.

## Sampling design

The resampling unit is the **paired execution**: one fresh baseline child and
one fresh candidate child, launched adjacently by the runner in a
seed-determined order. Each child performs `windows_per_execution` timing
windows of `window_target_ms` target length with its declared call-count policy
(`timing::execution_windows_fixed_or_calibrated`); its per-execution value is the median
nanoseconds per call over its windows. Fresh processes establish separate allocator state; CPU caches and frequency
state persist across processes. Adjacency and randomized order mitigate slow
drift within pairs [HoeflerBelli2015] [KaliberaJones2013].

Pair orders are counterbalanced: every block of two consecutive pairs contains
one baseline-first and one candidate-first execution in an order drawn from the
cell seed (`abtest::pair_orders`). The cell seed is
`abtest::bootstrap_seed(campaign_seed, cell_key)`; it drives both the order and
the bootstrap so a repeated calculation reproduces both.

Cache-state policy is declared per cell and applied by the arm, which reports
`cache_state_applied`; a mismatch invalidates the cell (P-17):

- `cold`: **first-use workload**, with fresh buffers and no execution of the
  measured workload before its first timed window. Positive `cold_calls` is
  frozen in the addendum; a missing count, reported calibration, or window with
  another count invalidates the cell. Allocation and initialization touch memory.
  No L1, L2 or L3 invalidation, cache eviction, TLB reset or frequency reset is
  established. Later calls/windows can be warm. These are first-use series,
  not estimates of hardware cache-miss latency.
- `warm`: one untimed pass over the working set before calibration.
- `streaming`: the working set rotates through the eight fixture banks of
  `timing::FIXTURE_BANKS`. Rotation and the declared working-set size are
  established; rotation alone does not prove eviction from any cache level.

Outlier policy: no sample is removed. A window at or above
`flagged_window_factor` times its own execution's median is flagged and counted
(`abtest::flagged_windows`); a confirmatory cell whose flagged fraction exceeds
`max_flagged_fraction` is `unstable` and does not qualify. The attempt cap
  still applies; instability does not authorize an extra confirmation. Medians and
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
is the declared corrected per-comparison error rate below. The runner passes
that alpha directly to rank selection; it does not reconstruct it from a
displayed confidence. Resampling whole pairs keeps the
pairing intact. The generator is xoshiro256** [BlackmanVigna2021],
implemented in `dev/tools/tuning-campaign-support/src/abtest.rs` without an
external dependency and seeded through the SplitMix64 step of `gf2_core::rng`
[Vigna2015], so the interval is bit-reproducible from the raw samples and the
seed (P-20).

## Decision rule

With margins $\theta_{\text{imp}} > 1$ (worthwhile speedup or material-gap
threshold) and $\theta_{\text{eq}} \ge 1$ (equivalence margin) and interval
$[\ell, u]$ (`abtest::decide`):

- `improved` when $\ell \ge \theta_{\text{imp}}$;
- `not-worse` when $\ell \ge 1/\theta_{\text{eq}}$ and not improved: the
  candidate is at most a factor $\theta_{\text{eq}}$ slower at the family
  confidence: a one-sided non-inferiority decision. This is not two-sided
  equivalence; Schuirmann's two one-sided tests require both bounds
  [Schuirmann1987];
- `regressed` when $u < 1/\theta_{\text{eq}}$;
- `inconclusive` otherwise: the interval spans a margin and does not establish
  adoption. Additional evidence requires an attempt permitted by the frozen
  candidate/version policy; this outcome does not extend its budget.

The cell outcome combines the decision with the cell objective: an improvement
cell passes on `improved` and records `not-material` on `not-worse`; a
non-regression cell passes on `improved` or `not-worse`; a comparator-gap cell
uses the material-gap threshold as $\theta_{\text{imp}}$ and its `improved`
means a material gap in the comparator's favour that needs attribution.
`regressed` is `fail`, `inconclusive` stays `inconclusive`. There is no blanket
15% or 1.5x threshold: every family declares its own margins with a rationale
tied to consumer benefit and to its pilot-measured resolution. Every declared
worthwhile speedup, equivalence margin, and material-gap threshold strictly
exceeds one plus that resolution; equality rejects (P-03).

## Run outcomes

Every measured cell carries its interval, including a pilot whose margins are
unresolved. The runner refuses a timed execution whose applied cache state,
cold calibration or cold call count, observed workers, observed CPUs or missing
conversion costs contradict the declaration (P-17), a decoder arm whose quality
counts, points or intervals contradict its frame evidence (P-18), and a
matched-algorithm arm whose reported settings differ from the declaration
(P-19). The summary then classifies each cell, in this order:

- `unavailable` without samples, and `pilot` for an exploratory cell;
- `not-confirmatory` under a settings deviation, an unresolved setting, or
  bootstrap endpoints that fail the resolution check below;
- `unstable` above `max_flagged_fraction`;
- `quality-incompatible` for a fastest-quality-compatible decoder arm whose
  paired same-frame upper bound on FER(candidate) minus `fer_ratio_max` times
  FER(baseline), at the corrected alpha (`abtest::paired_fer_upper`), is
  positive;
- otherwise the decision outcome above.

An `unstable` or `quality-incompatible` cell reports no decision. A run
qualifies when it records every declared cell, holds a non-exploratory cell,
and every non-exploratory cell passes.

Ten thousand draws do not guarantee an arbitrary endpoint resolution. For each
non-exploratory cell a second bootstrap stream (the cell seed XOR
`outcome::ENDPOINT_CHECK_STREAM`) must move both endpoints by at most the
frozen measurement resolution relative to the estimate, and each tail must hold
at least `receipt::MIN_TAIL_DRAWS` expected draws at the corrected alpha. This
is a numerical stability diagnostic, not a bound on bootstrap coverage.

## Frozen shared settings

These values are `SHARED_SETTINGS` in `src/protocol.rs`; the test
`protocol_document_pins_the_frozen_shared_settings` keeps this table equal to
the code.

| Setting | Value | Justification |
|---|---|---|
| `family_alpha` | `0.05` | Two-sided family-wise error rate; the conventional level, applied per family rather than per cell. |
| `bootstrap_resamples` | `10000` | Fixed computational budget [EfronTibshirani1993], not a universal resolution guarantee. Run outcomes state the endpoint stability and tail support check. |
| `confirmatory_pairs` | `24` | Four counterbalanced blocks of six pairs, fixed before confirmation. Warm/streaming windows have a nominal total target of 24 seconds (24 pairs, two arms, five windows of 100 ms), excluding calibration and startup; calibration is approximate and this is not a duration cap. Fixed-call cold windows have workload-dependent duration. The child timeout bounds each child. |
| `pilot_min_pairs` | `6` | One counterbalanced block; the smallest pilot that still estimates a resolution. |
| `pilot_max_pairs` | `24` | Pilots never exceed a confirmatory sample so they cannot masquerade as confirmation. |
| `windows_per_execution` | `5` | The retained calibration protocol's window count (`timing::WINDOWS`); five windows give a per-execution median robust to one disturbed window. |
| `window_target_ms` | `100` | Long enough that timer and loop overhead are negligible for nanosecond kernels; short enough that whole-consumer executions stay bounded. |
| `flagged_window_factor` | `2` | A window at or above twice its own execution median is flagged; this does not identify its cause. |
| `max_flagged_fraction` | `0.1` | More than a tenth of flagged windows marks the cell unstable under this protocol; no cause is inferred and no samples are trimmed. |
| `max_pilot_trials_per_cell` | `8` | Bounds exploratory search per cell; a family declares a value up to this cap. |
| `max_confirmatory_attempts_per_candidate` | `1` | One confirmatory attempt per candidate identity and protocol version; the family ledger counts every attempt. |
| `child_timeout_seconds` | `120` | The retained campaign child timeout (`campaign::CHILD_TIMEOUT_SECONDS`). |
| `quality_confidence` | `0.95` | Marginal FER uses Wilson at 95% [Wilson1927] [BrownCaiDasGupta2001]; BER uses the frame-bounded interval below. |
