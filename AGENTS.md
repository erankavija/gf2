# Engineering contract for gf2

This guidance applies recursively to all contributors under `@/inv/document-placement`. `CLAUDE.md` is a symlink to this file.

## Mission

Build a fast, ergonomic research toolkit for finite fields and coding theory:
composable APIs with sensible defaults, standards-backed correctness, throughput
competitive with the strongest reference implementations, and reproducible
results. Optimization never relaxes mathematical or standards conformance.

## Supported toolchain and commands

- `rust-toolchain.toml` names the default toolchain: run cargo with no `+toolchain` override, except where a tracked script or document pins one, as the `compile-fail-msrv` step of `scripts/cargo-ci.sh` does. The MSRV is `rust-version` in the crate manifests.
- Run the task-level CI contract with `./scripts/cargo-ci.sh`: fmt, the
  repository reference check, clippy over all targets, the workspace test
  build and the fast test tier. It is the `cargo-ci` gate of every task and
  landing.
- `./scripts/cargo-ci.sh --all` runs every step and is the epic-level
  `cargo-ci-all` gate. A change to an area only its steps check (docs, a
  feature matrix, the Lean extraction's cfg build, the scalar lane, tuning
  inventories, MSRV snapshots, script self-tests) runs those steps with
  `CARGO_CI_STEPS` before it lands. Both tiers run their steps in ascending
  cost: static checks and self-tests, check-only builds, clippy, test builds
  and tests, then the benchmark build and the compile-fail guard.
- Workspace commands take their features from `./scripts/cargo-features.sh`,
  as the CI contract does: `--all-features` where ROCm `hipcc` exists, a set
  without the `hip` features elsewhere.
- Build all ordinary workspace crates with `cargo build --workspace $(./scripts/cargo-features.sh)`.
- Run the fast test tier with `cargo nextest run --workspace $(./scripts/cargo-features.sh) --cargo-profile ci-test --profile ci`.
- For focused work, keep the `ci-test` profile and select a package or test
  expression, for example
  `cargo nextest run -p gf2-core --cargo-profile ci-test --profile ci`.
- `scripts/scalar-lane-tests.sh --list-selection` shows the dispatch unit modules and integration targets selected from source for the build without `simd`.
- Build benchmarks under `--release`; `ci-test` disables LTO to shorten test compile time.
- Check formatting with `cargo fmt --all -- --check` and lint with
  `CARGO_CI_STEPS='^clippy$' ./scripts/cargo-ci.sh`; its `--lib` pass denies print and `dbg!` macros.
- Build API documentation with `cargo doc --workspace $(./scripts/cargo-features.sh doc) --no-deps`;
  `doc` selects the one host-independent set both CI entry points document.
- Check Lean extraction with `./scripts/verify-lean.sh`, regenerate with `--regenerate`, and list
  its inputs, the extracted crates' sources and manifests without `tests/`, `benches/` and `examples/`,
  with `--inputs`. For tool and Lake package borrowing, see `dev/index.md`. Build proofs with `(cd proofs && lake build)`.
- Build the ROCm-only crate explicitly with
  `cargo build --manifest-path crates/gf2-kernels-hip/Cargo.toml` on a suitable
  host. It is intentionally outside the default Cargo workspace.

Tests, examples, simulations, and benchmarks that do substantial work must use release mode.

- The repository takes no host lock and manages no host resource. A command
  runs directly; admitting heavy work, serializing device use and keeping the
  host quiet belong to the host and its operator.
- An indication is a short run on a few pinned cores, allowed at any time and
  labelled as an indication. A stated result needs a quiet host, which the
  caller arranges.
- `CARGO_CI_STEPS=<pcre>` makes `./scripts/cargo-ci.sh` run the matching steps
  of the invoked tier only, no CI verdict; `^$` with `--all` lists every step.
- `RAYON_NUM_THREADS` in `.cargo/config.toml` pairs with `threads-required` in
  `.config/nextest.toml`; change one and change the other. A binary run directly
  from `target/` inherits neither.

## Architecture boundaries

- `gf2-core` owns low-level bit storage, dense and sparse linear algebra,
  finite-field abstractions and arithmetic, and safe runtime dispatch. Its only
  production dependency inside the workspace is `gf2-kernels-simd`.
- `gf2-coding` (on `gf2-core`) owns codes, modems, channels, domain composition.
- `gf2-algebra` owns packed $\mathbb{F}_3$, $\mathbb{F}_5$ and $\mathbb{F}_7$
  arithmetic and permanent algorithms; it may dispatch to isolated kernels
  without becoming a kernel layer itself.
- `gf2-sim` owns the generic CPU/GPU simulation pipeline and orchestration
  primitives. JIT item `@/issue/ec530af9` links its design source of truth.
  Experiment code stays outside it under `@/inv/library-first-generality`.
- `gf2-kernels-simd` and `gf2-kernels-hip` own the machine-specific kernels.
- `proofs/` owns Lean verification of selected arithmetic and algorithm paths.
- `experiments/<name>/` holds one experiment and `experiments/common` the
  mechanics several share. No `crates/*/Cargo.toml` depends on `experiments/`.
- High-level matrix operations and types take their Armadillo name where one
  exists. `identity`, `nullspace`, `rows()`, `cols()`, `nnz()` and the owned
  `transpose()` are the exceptions. Rust conventions and the invariants decide
  constructors, conversions, error types and the `_unchecked` suffix.

## Correctness and test policy

Work test-first: establish failing behavioral evidence, implement the smallest
coherent change, then add shared property or conformance coverage where the
contract is mathematical or implemented by several backends.

- Exercise word-boundary cases 0, 1, 63, 64, and 65 when bit-packed behavior is involved. Preserve zero tail padding and canonical little-endian bit indexing.
- Public APIs need rustdoc stating purpose, panics, safety conditions, and non-obvious complexity.

The ordinary fast tier reports a test past fifteen seconds as slow and does
not kill it. The quiet-host epic gate `test-budgets` uses the `budget` profile
with a default fifteen-second per-test kill and a sixty-second suite budget.
Every test under `crates/` runs in the fast tier, except one that needs data
absent from the repository: it uses `#[ignore = "host data: ..."]`, names the
data, fails when run without it, and sits in a `host_data` module, which the
`slow` profile excludes. Under `experiments/` and `dev/research/`, tests past the
budget use a descriptive `#[ignore = "slow: ..."]` or `#[ignore = "sim: ..."]`;
normal agent work never opts into ignored tests.
The slow tier uses
`cargo nextest run --workspace $(./scripts/cargo-features.sh) --release --profile slow --run-ignored ignored-only`
and has a 600-second budget. Tests too heavy for that tier must self-gate on
benchmark mode or use the configured `slow-serial` group.
Every nextest profile in the workspace and standalone `gf2-kernels-hip` crate
inherits the `gpu-serial` group, which runs the device-opening tests of one run in turn.
Device-opening workspace tests, ignored tests included, join that group; all standalone HIP crate tests join it.
Concurrent runs that open the device are the host's to serialize. A test asserts no real-clock duration and the runner's limits end a hang (`@/inv/no-clock-assertions`).

## Performance and research evidence

Profile and read the assembly before optimizing; check each change with an
indication and state results from a quiet host, under
`@/inv/benchmark-backed-performance`. Compare against the reference's fastest
configuration, under `@/inv/performance-deliverable`. Machine-dependent
assertions are benchmark gates, not ordinary tests; `GF2_BENCH=1` runs them.

Permanent documentation lives in `README.md`, crate-level rustdoc, or `docs/`.
Prose and Rustdoc reference a JIT issue as `@/issue/<short-id>`, the form the
mechanical documentation check resolves.

## Planning, proof, and change discipline

- Read `.jit/reference/content-standards.md` before authoring JIT content.
  Active criteria use `## Success Criteria` and zero-padded identifiers such as
  `[hard] REQ-01:` or `[aspirational] REQ-02:`. Correctness is always hard;
  aspirational is limited to explicitly provisional empirical targets.
- Work mentioning specific intrinsics or toolchain-sensitive behavior verifies
  the design at the MSRV before plan approval. Preserve a tested scalar fallback
  when the intended intrinsic is unavailable at the MSRV.
- Formal-proof or model-checking work needs an approved sketch before proof code:
  lemma statements, proof strategy, exact production path, and, for Kani,
  unwind bounds and dispatched paths.
- Commit subjects are `<type>(<scope>): <summary>`, with type one of `feat`,
  `fix`, `docs`, `test`, `refactor`, `perf`, `chore`; the list is closed. The
  whole subject line is at most 71 characters. A commit that implements or
  serves an issue carries `jit:<short-id>` as its scope. Work with no issue
  carries `jit:none`.
- This applies to every commit on `main`, including merge and salvage commits.
  Tracker snapshots stay in the tracker repository.
  Reword a private branch before it merges; the history of `main` is
  immutable.
- A pull request or handoff names the JIT item, behavior change, verification run,
  and evidence links. Contributors follow the
  [Rust Code of Conduct](https://www.rust-lang.org/policies/code-of-conduct).

<!-- jit:profile-sim-research-guidance:begin -->
## gf2 Engineering Invariants

<!-- jit:invariants:begin -->
- **canonical-bit-indexing** — Canonical bit index i maps to word i >> 6 and mask 1u64 << (i & 63); conversions preserve this little-endian numbering.
- **finite-field-laws** — Every finite-field implementation satisfies the shared field-law conformance suite for its supported domain.
- **standards-vector-conformance** — Standards-based coding and modem behavior is checked against the authoritative standard or a named, versioned vector source; generated fixtures do not replace external conformance evidence.
- **backend-behavioral-equivalence** — Scalar, SIMD, parallel CPU, and GPU implementations expose equivalent observable results within their declared numerical contract.
- **single-source-prose** — Every fact with a single source of truth reaches prose by projection or citation; volatile facts (counts, enumerations, registry contents) are stated structurally or derived, and a hand-maintained copy is a staleness defect.
- **shared-test-contracts** — Tests assert observable semantics; literal inventories live in one canonical suite per stable external contract. Every implementation of a shared field, codec, modem, pipeline, or kernel interface runs the same behavioral conformance suite.
- **accelerator-safe-fallback** — Unsupported SIMD or GPU capabilities and recoverable accelerator resource failures select a tested safe fallback; fatal kernel or driver failures remain explicit.
- **semantic-types** — Every identity, constrained token, closed vocabulary, and protocol sentinel has one canonical semantic type; raw strings exist only at parsing and serialization boundaries.
- **pre-1-0-api-evolution** — Before 1.0, public APIs may change incompatibly without individual owner approval. Prefer the best current design over source compatibility. Migrate all repository consumers, tests and documentation in the same change. Preserve mathematical correctness, standards conformance and explicitly promised behavior.
- **canonical-cutover** — Superseded aliases, fields, and representations are removed after cutover; compatibility code is allowed only in a named, versioned migration boundary with a tracked removal condition.
- **unsafe-kernel-isolation** — Production unsafe code is isolated to gf2-kernels-simd and gf2-kernels-hip, with explicit safety contracts at every unsafe boundary. The exceptions are `crates/gf2-core/src/gf2m/gf256_bytes.rs`, the byte views of `Gf256` slices, and `crates/gf2-coding/src/llr/f32_view.rs`, the `f32` views of `Llr` slices.
- **crate-dependency-direction** — Crate dependencies point from domain orchestration toward mathematical primitives and isolated kernels; mathematical, coding-domain, simulation, and kernel layers do not acquire reverse production dependencies.
- **deterministic-seeded-execution** — A fixed seed and configuration produce identical observable results across supported worker counts, scheduling paths, checkpoint/resume boundaries, and accelerator fallbacks.
- **benchmark-backed-performance** — Measurements have two tiers. An indication is a short run on a few pinned cores at any time; it guides the next change, is labelled an indication, and supports no stated result. A result comes from a run on a quiet host and names the harness, configuration and host that reproduce it. Estimates are identified as estimates.
- **performance-deliverable** — Throughput of field arithmetic, kernels and decoders is a deliverable beside correctness. A comparison against another implementation uses that implementation's fastest configuration at matched error rate; a result against a weaker configuration is labelled as such.
- **structural-performance-defaults** — Default routes, thresholds and block sizes derive from the code's structure and the selected backend's vector width and cache sizes. A host measurement motivates a default and is cited as an example; a default that names a host, a benchmark cell or a measured constant without its structural form is a defect. Every such default is caller-overridable.
- **test-tier-budgets** — Fast-tier task runs report slow tests without killing them; the quiet-host epic gate enforces their per-test and suite budgets through the budget profile. The crates hold no slow or simulation tests; those of experiments and research programs carry a descriptive ignore tier and respect the nightly budget or an explicitly serialized or host-gated execution path.
- **convention-convergence** — A shared convention or abstraction has one form: work that finds it harmful or ill-fitting changes it at its source, or reports the mismatch as a blocking concern before proceeding. A local parallel variant, a private helper duplicating a shared mechanism, or a bypass around an abstraction is a defect unless it is a named, cited exception with a tracked convergence condition.
- **present-tense-prose** — Permanent artifacts state the system's current behavior and limits. Change history lives in commit messages and issue history; plans, deferrals and non-goals live in JIT issues.
- **library-first-generality** — Generic behavior lands as a reusable API in the layer-appropriate library crate, and binaries, simulations, and orchestration stay thin consumers. An experiment's protocol, constants, records, validation and orchestration live with that experiment outside the library crates and consume library APIs.
- **committed-evidence-budget** — Measurements, receipts, execution logs, result tables, copied source and inputs, and third-party archives are never committed; the repository holds harnesses and their configuration, and a run writes outside the tracked tree. A decision record may state the measured values its pre-registered rule decides on, labelled with the host; receipts, logs and result tables stay outside the tree. `scripts/check-tracked-budget.py` enforces this and the file and commit limits, which only fall.
- **no-deferred-defects** — Quality defects surfaced while implementing a change are fixed in that change or filed as a tracked issue before completion; a TODO or FIXME marker without a tracked issue is a defect.
- **resolvable-references** — Tracked text names only what a fresh clone resolves, alone or with the tracker checkout mounted at `.jit/`: no host-local path and no repository path that does not exist. `scripts/check-references.py` enforces this.
- **falsification-preserved** — Data that contradicts a criterion, hypothesis, or cited claim is recorded together with the contradiction; silent rework of the falsified statement is a defect.
- **campaign-evidence** — A campaign is a measurement whose result a decision record or publication cites, or that spans several runs. It is a resumable sequence of bounded runs with one append-only execution log, and its record pins the executable digest, the configuration, the seed and the host facts the tool observes. Evidence is invalidated only by a change to those or to the tool's measurement behavior; a digest change that comes only from a comment-only or documentation-only source edit, Git commit IDs and clean/dirty status decide nothing. A ledger, schema, checker or protocol version beyond this is a defect unless a success criterion names it. Any other measurement carries a harness, a configuration and a host name.
- **caller-trusted-fast-paths** — API contracts trust the caller: validation exists to catch mistakes and to amortize cost, never to defend against an adversary. A path that skips validation for performance is a distinct method under the _unchecked naming convention with its precondition documented, and violating that precondition is caller error with unspecified mathematical results — never grounds for sealing types, policing evidence provenance, or other adversarial hardening in a library that does HPC, not security.
- **predictable-core-defaults** — gf2-core uses consistent APIs across runtime and compile-time fields, polynomials and matrices. Default dispatch selects the fastest justified conforming route from the field, input shape and backend, independent of call history, counters or warm-up. Explicit resource control is a fundamental API capability. A common policy lets callers request or prohibit precomputation across applicable representations and generic operations without separate workload justification per implementation. Independent algorithm tuning still requires workload evidence. Avoid redundant controls. Lazy initialization has a documented, bounded first-use cost and adds no recurring synchronization to arithmetic kernels. Assess each representation against the fastest applicable reference and explain and address material gaps.
- **ergonomic-defaults** — Constructing a standard's code and decoding with defaults selects the fastest conforming path the host supports. Defaults follow the field's standard conventions, deviations are optional parameters, and where the algorithm permits the library adapts to its input instead of asking the caller.
- **non-obvious-comments** — Comments and rustdoc carry only what the code leaves non-obvious, in the shortest form that conveys it. A rustdoc example shows a workflow a researcher would copy, including constructing a standard's code and its decoder; examples for accessors and direct field mappings are a defect.
- **researcher-audience** — Permanent documentation addresses researchers evaluating or adopting gf2: it assumes relevant technical competence and states capabilities and measured results in neutral technical terms.
- **document-placement** — Every permanent page under `docs/` other than `docs/index.md` lives in exactly one of `tutorials/`, `how-to/`, `concepts/`, or `reference/`. An issue's development documents live in its document directory under `.jit/docs/`, named by its short id and the slug given when the issue is created. Every `AGENTS.md` governs its directory subtree and stays at or below 200 lines.
- **no-dev-path-coupling** — Code that locates development artifacts at run time resolves them through one configured repository root or by content identity; a hard-coded `dev/` location, a historical-path allow-list, or a path that depends on the caller's directory depth is a defect. Paths a build system requires literally, such as Cargo manifest dependencies and workspace members, are outside this rule.
- **no-clock-assertions** — Tests assert observable events, states, exit statuses and orderings and never a real-clock duration: no upper or lower bound on elapsed time and no deadline whose expiry fails the test. The test runner's limits end a hang. Benchmark gates that run only under `GF2_BENCH=1` measure throughput and are outside this rule.
- **caller-owned-scratch** — The caller or the operation owns scratch storage. A per-thread or process-wide scratch buffer may remain only when a measurement shows the caller-owned alternative is slower. Cite that measurement at the buffer’s declaration.
<!-- jit:invariants:end -->

## JIT workflow

- `.jit/` is the checkout of the tracker repository; the code repository ignores it. A fresh clone mounts it with `scripts/tracker-bootstrap <path-or-url>`. On a host with a mounted tracker, its home is `git -C .jit remote get-url origin`; a fresh clone on that host mounts it with `scripts/tracker-bootstrap "$(git -C <primary-checkout>/.jit remote get-url origin)"`.
- Run jit from a linked worktree through `scripts/tracker-env jit ...`. The entry point sets `JIT_DATA_DIR` to the primary checkout's `.jit/`, where such a worktree finds the store's files, and `JIT_WORKTREE_ROOT` to the worktree. A gate run there records the caller's `JIT_AGENT_ID`, otherwise the holder of the issue's active lease, otherwise `agent:<worktree name>`. In the primary checkout jit records `JIT_AGENT_ID` when set, otherwise its configured agent; a change to an issue another agent leases is refused, naming the holder.
- jit limits each agent's indefinite leases by `[coordination] max_indefinite_leases_per_agent`, read from `.jit/config.toml`, which leaves it unset, so jit's default of two applies; `jit config show` prints the effective value. A lead holding more issues takes finite leases and extends each with `jit claim renew` before it expires; an indefinite lease needs a `jit claim heartbeat` within jit's claim stale threshold.
- Run skill scripts that require a local `.jit/` in the primary checkout. Read `.jit/reference/content-standards.md` before authoring issues or planning documents.
- Derive hierarchy, templates, gates, namespaces, and documentation paths from repository configuration.
- A label means what its `[namespaces.<ns>]` declaration in `.jit/config.toml` says it means; read that declaration before judging what a label on an issue claims.
- Use `jit issue status`, `jit query available`, and the dependency graph to select and sequence work.
- Save an issue's documents in the directory `jit doc dir <id>` prints, under `.jit/docs/`, and create every issue with a slug (`--slug`). `jit doc add` links only documents outside that directory; one that exists only on a branch is pinned to a branch commit (`--commit`) and re-linked unpinned when it lands.
- Rebase on `main` and follow the landing flow in `dev/index.md`. Code-producing issues use the `code-task` preset, including `landed`.
- Tracker changes are committed at will with `scripts/tracker-snapshot`. `scripts/tracker-snapshot --push` also pushes the store to its home; without `--push` it commits locally, and `git -C .jit push origin main` sends the commits. Before committing, the snapshot checks the store's references with `scripts/check-references.py --scope tracker` and refuses a fault in a file it would stage; `./scripts/cargo-ci.sh` and the hosted job check `--scope repository` only.
- Plan against the live graph. Create drafts with `jit issue batch-create --from-json <file> --after <planning-id>`. Pass `coverage-preview` and the automated `plan-review` before marking planning done.
- After verification and any required landing, run `jit issue update <id> --state done` to release eligible dependents. Gate evaluation leaves issue state unchanged. Review placeholders are advisory.
<!-- jit:profile-sim-research-guidance:end -->
