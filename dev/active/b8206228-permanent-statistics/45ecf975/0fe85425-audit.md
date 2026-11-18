# Audit of 0fe85425 before its fresh implementation

Read-only audit of 2026-11-17 for `@/issue/0fe85425`, written by a Claude Sonnet 5.5 worker and reviewed by the lead. The steward rulings below decide its open questions.

## Rulings (steward gf2-29, 2026-11-17)

- The implementation starts from `main` after `@/issue/506f76d4` lands. The old branch `worktree-agent-0fe85425` serves as a map only.
- The file list of section 3 is approved, with `dev/active/ae03bcd0-general-bch/oracle/run.sh` included. The `scripts/` edits ride the issue branch. The `scripts/cargo-ci.sh` lines wait for `@/issue/a3e4caa2` to land.
- `experiments/aff3ct-ldpc-gaps/run-family-campaign.py` is edited on the issue branch. The four `plans/55c3e433-*/plan.json` are deleted by `@/issue/5f33fb28` (owner decision), so Q5 needs no edit.
- Lead decisions:
  - Depth inference (`../..`, `parents[N]`, `dirname/..`) is in scope.
  - A shell `--manifest-path dev/...` is fixed with `repository_files.py package-directory`; Cargo dependency and workspace paths and `include_str!` count as build-system paths.
  - `osd-ebch` uses `locate_live` from `tuning-campaign-support`.
  - Out of scope, and named in the REQ-02 evidence: CI workflow manifest enumeration, the provenance strings in the eBCH fixture and in `tuning-profile-compose`, the policy configurations, and the historical allow-list in `rewrite_paths.py`.
  - `crates/gf2-core` takes no new use of `tuning_campaign_support`. It resolves the root with `git rev-parse --show-toplevel` from `CARGO_MANIFEST_DIR`.

Base: `main` = b631f079d. Judged against `main` plus `worktree-agent-506f76d4` (branch 506, tip b7d864664, merge-base = main).
Line numbers are `main` unless prefixed `506:` (the same file as branch 506 leaves it).

## 0. Existing mechanisms (what "the one root / content identity" means today)

- Rust, experiments: `experiments_common::RepositoryRoot::containing(path)` (`experiments/common/src/repository.rs`). It has `resolve(&ArtifactPath)` and `revision()` but no accessor for the root path and no content lookup.
- Rust, dev tools: `tuning_campaign_support::repository::{repository_root() [cwd-based], listed_files, locate_live(root, name_glob, identifies)}` (`dev/tools/tuning-campaign-support/src/repository.rs`). `locate_live` is the content-identity lookup (name glob, optional content test, byte-identical copies are one file, frozen `configuration` copies excluded).
- Shell and Python: `dev/scripts/repository_files.py` with commands `file <name>`, `document <name> <opening>`, `package-directory <name>`, `shared-producing-manifest`. Shell idiom already used in `experiments/clmul-compare/compare.sh:19`, `experiments/encode-compare/compare.sh:21`, `experiments/encode-compare/cutover.sh:30`, `experiments/gf256-baselines/run.sh:25`:
  `flock="$repo/$(python3 "$repo/$(git -C "$repo" ls-files -- ':(glob)**/repository_files.py')" file ccx1-bench-flock.sh)"`
  with `repo=$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)`.
- Python: `experiments/aff3ct-ldpc-gaps/campaign.py:18-24` loads `dev/scripts/repository_files.py` by name and `experiments/aff3ct-ldpc-gaps/make-family.py` calls `files.live_file`.
- Dependencies that exist on `main` (relevant to "use what the crate already depends on"):
  - `crates/gf2-core` already has `tuning-campaign-support = { workspace = true }` under `[dev-dependencies]` (`crates/gf2-core/Cargo.toml:32`; used by `crates/gf2-core/benches/shifts.rs`). Using it adds no dependency. Branch 506 keeps it.
  - `crates/gf2-coding` and `crates/gf2-algebra` depend on neither `tuning-campaign-support` nor `experiments-common`.
  - `experiments/tuning-calibration` and `experiments/permanent-benchmarks` depend on `tuning-campaign-support`; `experiments/permanent-statistics` and `experiments/osd-ebch` depend on `experiments-common` only.
  - `dev/research/permanent_gpu_{crossover,speedup}` depend on neither; both are standalone crates (own `[workspace]`). Precedent for `dev/research -> experiments` path dependencies: `dev/research/permanent_wave_gpu/Cargo.toml:43` (optional `permanent-statistics`).

## 1. Background readers

| # | Reader (main file:line) | Reads | Removed by 506? | Proposed resolution |
|---|---|---|---|---|
| R1 | `dev/scripts/ppc-compare.sh:92` `MANIFEST="${MANIFEST:-dev/scripts/ppc-baselines.json}"` (cwd-relative literal). Stale text to fix with it: `:4`, `:16`, `:45`. | `dev/scripts/ppc-baselines.json` (unique name) | No | When `--manifest` is absent: `repo=$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)`, then the `dev/scripts/repository_files.py file` idiom on `dev/scripts/ppc-baselines.json`. Test-first: add a case to `dev/scripts/ppc-compare.test.sh` (it always passes `--manifest` today, so the default is untested) that runs the script from a foreign cwd with the default manifest. |
| R2 | `dev/active/ae03bcd0-general-bch/oracle/run.sh:43-45` (`sage_script`, `gap_script`, `script_rel` literals; `:33` usage comment is documentation). Already `cd "$root"` at `:39-40`. | `sage_oracle.py`, `gap_oracle.g`, itself (`script_rel`, also quoted in the receipt at `:160`, hashed at `:279-280`) | No | Derive from root plus own location: `script_dir=$(... pwd -P)`, `oracle_dir="${script_dir#"$root"/}"`, then `sage_script="$oracle_dir/sage_oracle.py"` etc. (the old branch's approach; the three files are co-located and the receipt records `script_rel`). Alternative: `repository_files.py file sage_oracle.py` (names are unique). Receipt links `../../$script_rel` (`:160, :202-204`) are relative to the fixed `target/oracle/` output, so they are out of scope. |
| R3 | `dev/scripts/gen_fig7_report.sh:6` (`REF="dev/reference_data/fig_gldpc_sogrand.csv"`), `:19`, `:25` (`dev/reference_data/scripts/compare_results.py`). `:5, :7-9` use cwd-relative `target/simulation_results/...`. | `fig_gldpc_sogrand.csv`, `compare_results.py` (both unique names) | No | `repo=$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)`; a `locate()` helper over the `repository_files.py file` idiom for both files; prefix the `target/` outputs with `$repo/` so the script no longer depends on the caller's cwd. |
| R4 | `dev/tools/tuning-campaign-support/src/bin/tuning-extent-campaign-driver.rs:681` defined `VALIDATOR` for the retired tuning campaign validator. It was used at `:695`, `:1243`, `:2794`, `:3321`; text at `:2143`; tests `:4719, :5296, :5429, :5555`; test `:4394` joins `dev/scripts/tuning-extent-campaign.sh`. | the validator, and the launcher in one test | Validator: YES. 506 deletes the validator and every `VALIDATOR` use (`grep` on the 506 tree finds none). Nothing to do for the validator. Remaining: `506:3925` `.join("dev/scripts/tuning-extent-campaign.sh")` in test `campaign_stage_policy_accepts_the_launcher_minted_id` (it survives; old branch's hunk at main `:4394` no longer applies). | `locate_live(&root, "tuning-extent-campaign.sh", \|_\| true)` (already imported crate). Same fix at `dev/tools/tuning-campaign-support/tests/driver_launcher.rs:40` (`install_launcher`). `506:` `driver.rs:76` `ancestors().find(execution.log)` is content-based (finds the stage by its log), not depth inference: no change. |
| R5 | `experiments/osd-ebch/src/bin/ebch_osd_awgn_campaign.rs:414` (`artifact_identity(&repository, dev/reference_data/osd_ebch_128_64_fossorier1994.md)`) | the published Fossorier (1994) reference record (unique name; opens with `# eBCH $(128,64)$ ordered-statistics decoding reference curve\n`) | No | Content identity: the file name of `dev/reference_data/osd_ebch_128_64_fossorier1994.md` plus the opening bytes. `osd-ebch` depends only on `experiments-common`, which has no locator. Options in Q4. Recommended: add `tuning-campaign-support` (normal dependency) and call `locate_live(repository.path()-equivalent, NAME, \|b\| b.starts_with(OPENING))`, plus one test with a temp git checkout (old branch's test; needs `tempfile` dev-dependency). This needs the root as a `Path`, so add `RepositoryRoot::path()` (old branch did; small accessor with rustdoc, used also by R6). |
| R6 | `dev/research/permanent_gpu_crossover/src/main.rs:141-149` and `dev/research/permanent_gpu_speedup/src/main.rs:260-267` (`manifest_dir.ancestors().nth(3)`; stale comments `:140, :143` and `:258-259`). | the repository root, for `target/benchmarks/gf2_algebra_permanent/*.csv` | No | Root mechanism: `experiments_common::RepositoryRoot::containing(Path::new(env!("CARGO_MANIFEST_DIR")))` plus `.path()`; add an `experiments-common` path dependency on `experiments/common` to both `Cargo.toml` (precedent: `permanent_wave_gpu`). Neither crate has another mechanism available; a helper in `permanent_gpu_common` would be a third root mechanism (convention-convergence defect). |

## 2. REQ-02 search

### 2.1 Commands run (all against `main` unless noted)

```
# dev/ literals, all non-doc files (Rust, shell, Python, YAML, extensionless scripts, hooks); documentation, Markdown, lock, TOML and JSON files excluded then covered separately
git grep -n -E '(^|[^A-Za-z0-9_.-])dev/' main -- . ':!*.md' ':!*.json' ':!*.lock' ':!*.toml' | grep -v -E '/dev/(null|zero|urandom|random|shm|tty|stdout|stderr|kfd|dri|fd|stdin)'
# same pattern over data and config
git grep -n -E '(^|[^A-Za-z0-9_.-])dev/' main -- '*.toml' '*.yml' '*.yaml' '*.json' '.config' '.cargo' '.github' '.agents' 'packages' 'contrib'
# dev/ built from parts, bare "dev", Makefiles, C++/Sage/GAP/Lean/CMake
git grep -n -E '"dev"|'"'dev'"'|join\(.dev' main -- '*.rs' '*.py' '*.sh' '*.yml' '*.toml' 'Makefile' '.githooks/*'
grep -rn -E '(/|"|'"'"')dev(["'"'"' )]|$)' --include='*.rs' --include='*.py' --include='*.sh' --include='*.yml' --include=Makefile <archive of main>
grep -rn 'dev/' --include='*.cpp' --include='*.hpp' --include='*.h' --include='*.cu' --include='*.hip' --include='*.sage' --include='*.g' --include='*.lean' --include='*.cmake' --include=CMakeLists.txt <archive of main>
# named dev subtrees
grep -rn -E 'dev/(campaigns|reference_data|studies|archive|bench_results|benchmarks|simulation_results)' --include='*.rs' --include='*.py' --include='*.sh' <archive of main>
# non-markdown files under dev/active
git grep -n -E 'dev/' main -- 'dev/active/*.py' 'dev/active/*.sh' 'dev/active/*.rs' 'dev/active/*.g'
# ancestors / parent chains / depth
git grep -n -E 'ancestors\(\)|\.parent\(\)\s*\.parent|parents\[[0-9]|\.parent\(\)\.and_then|\.nth\(' main -- '*.rs' '*.py' '*.sh'
git grep -n -E '\.\./\.\.' main -- '*.rs' '*.py' '*.sh' '*.yml' 'Makefile' '*.mk' '*.just'
git grep -n -E 'join\("\.\."\)|join\("\.\./|"\.\."|HERE\.parents|parents\[' main -- '*.rs' '*.py' '*.sh'
git grep -n -E 'workspace root|CARGO_MANIFEST_DIR' main -- experiments dev crates ':!*.md'
# multi-line scan (Python regex over the archive): .parent() chained with .and_then/.map/.unwrap/.parent(), ancestors().nth, parents[N], dirname..dirname, ../.. , (.join("..")){2,}
# shell depth idioms
grep -rn -E '/\.\.($|[/"} ])|\.\./|dirname|BASH_SOURCE|__file__' --include='*.sh' --include='*.py' --include='*.yml' <archive of main>
# branch 506 delta: hits on main vs 506 with the pattern 'dev/|"dev"|.ancestors()|../..' diffed (added/removed)
git grep -n -E '(^|[^A-Za-z0-9_.-])dev/|"dev"|\.ancestors\(\)|\.\./\.\.' worktree-agent-506f76d4 -- . ':!*.md' ':!*.lock' ':!.jit'
```
Markdown, `dev/active/**/*.md` and `docs/` were not searched for run-time use (documentation).
Of the 473 raw non-doc `dev/` lines (before device-node and classification filtering) every file group is classified below.

### 2.2 Classified hits

**A. Run-time instances to fix: Background readers.** R1 to R6 above (`dev/scripts/ppc-compare.sh:92`; `dev/active/ae03bcd0-general-bch/oracle/run.sh:43,44,45`; `dev/scripts/gen_fig7_report.sh:6,19,25`; driver, see below; `experiments/osd-ebch/src/bin/ebch_osd_awgn_campaign.rs:414`; `dev/research/permanent_gpu_crossover/src/main.rs:145`; `dev/research/permanent_gpu_speedup/src/main.rs:263`).

**B. Run-time instances to fix: literal `dev/` beyond the Background list (REQ-02 text).**

| File:line (main; `506:` where 506 changes it) | What | Note |
|---|---|---|
| `dev/scripts/tuning-extent-campaign.sh:136` (`506:132`) | `cargo ... --manifest-path dev/tools/tuning-profile-compose/Cargo.toml` | Standalone crate; resolve with `repository_files.py package-directory tuning-profile-compose`. See Q2. 506 edits this file (hunks near 9, 31, 77-85, 173); apply on the 506 base. |
| `dev/scripts/tuning-extent-campaign.sh:168` (`506:164`) | `GF2_BENCH=1 "$repo/dev/scripts/ccx1-bench-flock.sh" --full-host ...` | New miss: old branch left it. Use the `file ccx1-bench-flock.sh` idiom. |
| `dev/tools/tuning-campaign-support/src/bin/tuning-extent-campaign-driver.rs:4394` (`506:3925`) | test reads `dev/scripts/tuning-extent-campaign.sh` | R4 remainder. |
| `dev/tools/tuning-campaign-support/tests/driver_launcher.rs:40` | `install_launcher` joins `dev/scripts/tuning-extent-campaign.sh` | `locate_live`. Also doc line `:2` names the path (documentation). |
| `dev/tools/tuning-campaign-support/tests/protocol_contracts.rs:506:2591` | new in 506: `.join("dev/tools/tuning-campaign-support")` in `committed_version_one_addendum_cold_cells_pass_execution_validation` | Introduced by 506. Replace with `Path::new(env!("CARGO_MANIFEST_DIR")).join("config")` (the file is in the crate's own `config/`; verified present on 506). Must be fixed after 506 lands, else REQ-02 fails. |
| `experiments/permanent-benchmarks/scripts/permanent-repro.sh:153,157,357,358,361,363,365,367,380,381,385,387,389,391` | `--manifest-path dev/research/permanent_gpu_{crossover,speedup}/Cargo.toml` (build, run, and echoed commands); `:17,:19` comments | Standalone crates; `package-directory permanent-gpu-crossover` / `permanent-gpu-speedup` (old branch did this). See Q2. |
| `scripts/perm-uniformity-repro.sh:42`, `scripts/perm-uniformity-gpu-repro.sh:58` (`:15` usage comment) | `MANIFEST="dev/research/perm_uniformity{,_gpu}/Cargo.toml"`, cwd-relative | `package-directory perm-uniformity` / `perm-uniformity-gpu`; add `cd "$repo"`. |
| `scripts/criterion-1.5x.sh:47` (comments `:5,:9,:14,:83`) | `HARNESS="${PPC_COMPARE_SCRIPT:-./dev/scripts/ppc-compare.sh}"` | Resolve via `file ppc-compare.sh` when the env override is unset; reword the four comments. |
| `scripts/cargo-ci.sh:282` (`506:281`), `:293` (`506:292`), `:331` (`506:330`) | `python3 dev/scripts/repository_files_test.py`; `bash -n dev/scripts/tuning-extent-campaign.sh`; `cargo test --manifest-path dev/tools/tuning-profile-compose/Cargo.toml` | Waits for the other lead's landing; list only. `:280` (validator self-test) is deleted by 506. |
| `dev/scripts/ccx1-bench-flock.test.sh:45,49,63,145` | `"$ROOT/dev/scripts/ccx1-bench-flock.sh"` (subject under test) | Use `SUBJECT="$(dirname "$0")/ccx1-bench-flock.sh"` (co-located subject) or the locator idiom. With `:4` below. |
| `experiments/aff3ct-ldpc-gaps/plans/55c3e433-{adopted-vs-aff3ct,check-variants,integrated-adoption,nr-route-pilot}/plan.json:9` | `"wrapper": "dev/scripts/ccx1-bench-flock.sh --full-host"`, executed at run time by `experiments/aff3ct-ldpc-gaps/run-family-campaign.py:63-64` (`ROOT / wrapper`) | Data that run-time code executes. `make-family.py:156` already writes the wrapper from `files.live_file`, so the checked-in plans are stale snapshots of that output. Q5. |

**C. Run-time instances to fix: directory-depth inference (invariant text; REQ-02 literal text names only `ancestors().nth(`).** Q1.

Rust (`CARGO_MANIFEST_DIR` plus `../..` or parent chains):
- `crates/gf2-core/benches/selector_non_regression.rs:530` (`resolve_repository_path`) and `:2495` (test).
- `crates/gf2-core/tests/gf2pow32_constant_drift.rs:35-37` (`.join("..").join("..")` to `benchmarks/reference/gf2pow32_constants.h`).
- `experiments/tuning-calibration/benches/core.rs:855-856` (`resolve_repository_path`). (`:7247` is deleted by 506.)
- `experiments/permanent-benchmarks/benches/batched_f3_permanent.rs:215` and `:417` (self-check); `experiments/permanent-benchmarks/benches/determinant_companion.rs:138`.
- `experiments/permanent-benchmarks/benches/s1_n36_speedup.rs:157-166` (`.parent().and_then(|p| p.parent())` workspace root; a plain `rg ancestors` or `../..` misses it).
- `experiments/permanent-statistics/tests/rank_event_rates.rs:292` (`.join("../../")`).
- `experiments/permanent-statistics/tests/frozen_campaign.rs:70` removed by 506 (506 deletes `repository_file`).

Shell / Python:
- `crates/gf2-algebra/scripts/check-feature-matrix.sh:36`; `contrib/gates/tests/research-review-tier1-test.sh:4`; `dev/research/permanent_wave_gpu/scripts/compile_arch_evidence.sh:10`; `dev/scripts/ccx1-bench-flock.test.sh:4`; `dev/scripts/criterion-1.5x.test.sh:18`; `experiments/permanent-benchmarks/scripts/permanent-repro.sh:93`.
- `experiments/permanent-statistics/tests/fixtures/analysis/regenerate.py:26` (`HERE.parents[4]`); `tests/test_permanent_zero_fraction_analysis.py:16` (`parents[1]`, then reaches `experiments/...` fixtures).
- `scripts/` (other lead): `scripts/verify-lean.sh:7`, `scripts/lake-build-strict.sh:27`, `scripts/install-lean-tools.sh:6` (old branch missed), `scripts/install-hooks.sh:3`, `scripts/cargo-ci.sh:87` (log dir; waits), and the tests `scripts/tracker-lifecycle.test.sh:7`, `scripts/tracker-env.test.sh:7`, `scripts/check-landed.test.sh:16`, `scripts/cargo-ci-failure.test.sh:5`, `scripts/nextest-gpu-lock.test.sh:6` (old branch missed all five).
Fix form: Rust `repository_root()` / `RepositoryRoot::containing`; shell `git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel`; Python `git -C <here> rev-parse --show-toplevel` (as `dev/scripts/repository_files.py:repository_root`).

**D. Build-system paths (out of scope: the build requires a literal or relative path at compile or resolve time).**
- `Cargo.toml:9,10` workspace members; `crates/gf2-kernels-simd/Cargo.toml:34` (`f3-bipedal-prototype` path dependency); `experiments/permanent-benchmarks/Cargo.toml:13` path dependency; every `*/Cargo.toml` `path = "../.."` dependency; `Cargo.toml:16` comment.
- `include_str!` embeds (compile-time): `crates/gf2-algebra/tests/tuning_repository_envelopes.rs:12,20`, `dev/tools/tuning-profile-compose/src/main.rs:702,704,706`, `experiments/aff3ct-ldpc-gaps/src/tuned.rs:27`, `crates/gf2-core/src/tuning/baked.rs:59`, `crates/gf2-core/tests/support/measured_format2.rs:7`, `crates/gf2-coding/tests/support/fresh_tuning_process.rs:351`, `crates/gf2-algebra/src/permanent/bipedal3.rs:665`, `experiments/tuning-calibration/benches/{core.rs:10876,coding.rs:61,algebra.rs:55}` (`../../../Cargo.lock`), `experiments/permanent-statistics/{tests/common/mod.rs:11,src/campaign/validation.rs:498}`.
- `crates/gf2-kernels-hip/.config/nextest.toml:25` (`relative-to = "workspace-root"` wrapper path; nextest config).
- `.github/workflows/ci.yml:194`, `.github/workflows/ci-slow.yml:79`: `find crates dev/research -name Cargo.toml` enumerates standalone Cargo crates (CI manifest listing, analogous to workspace members). Q3.

**E. Documentation, comments, usage and message text (out of scope).** `dev/scripts/regen-asm.sh:8`, `dev/scripts/perf-stat-c1.sh:10`, `dev/scripts/ppc-compare.test.sh:9`, `dev/scripts/criterion-1.5x.test.sh:9`, `dev/scripts/bench-window/run-window.sh:8`, `dev/scripts/bench-window/run-window.test.sh:6`, `dev/scripts/ccx1-bench-flock.sh:5,6,29,49` (`:49` is an error message naming `dev/scripts/bench-window/queue.tsv`), `dev/scripts/migrate-link-labels.py:203` (text emitted into a generated header), `dev/reference_data/scripts/compare_results.py:15,214` (help text), `dev/research/{f5_packing,f7_packing,perm_uniformity,perm_uniformity_gpu,permanent_gpu_common,permanent_gpu_crossover,permanent_gpu_speedup,permanent_wave_gpu}/**` `--manifest-path` usage comments, `dev/active/ae03bcd0-general-bch/oracle/run.sh:33`, `experiments/aff3ct-ldpc-gaps/src/bin/qc-route-sweep.rs:4`, `experiments/tuning-calibration/benches/core.rs:1081`, `crates/gf2-core/benches/gf2m_mul_strategies.rs:677`, `scripts/cargo-ci.sh:27`, `.gitignore:5`, `dev/tools/tuning-campaign-support/tests/driver_launcher.rs:2`. When a fix above renames or removes a path, sweep the adjacent comment in the same change.

**F. Test fixture strings and recorded-identity strings (out of scope; a value is asserted or recorded, nothing is located).**
- `crates/gf2-coding/tests/ebch_128_64_reference.rs:132` and `crates/gf2-coding/tests/data/ebch_128_64_reference.json:23` (`published_identity_artifact` provenance literal asserted for equality; Q6).
- `dev/tools/tuning-profile-compose/src/main.rs:22` `TOOL_PATH = "dev/tools/tuning-profile-compose"` (written to the assembly provenance `tool` field via `RepoRelPath`, lines `:156,:749,:1012`; nothing reads it back to locate the tool; the string is baked into committed profile JSON: `dev/reference_data/tuning-profiles/*.json`, `crates/*/data/tuning-profiles/*.json`) and `dev/tools/tuning-profile-compose/tests/modes.rs:177,244`, `dev/tools/tuning-profile-compose/tests/golden/*.json`.
- `scripts/check-tracked-budget.py` (self-test fixtures `:392-444, :473-476, :519-580`), `scripts/check-references.py` (self-test fixtures `:1430-1982`), `contrib/gates/tests/docs-mechanical-test.py:46-260`.
- `dev/tools/tuning-campaign-support/tests/protocol_contracts.rs:522,838,1157` (`wrapper` fixture values; removed by 506).

**G. Policy and configuration vocabulary over repository-relative paths (out of scope; classifies tracked paths, locates no artifact; Q7).** `scripts/check-tracked-budget.py` (rule regexes from `scripts/tracked-budget.toml:16,17,24,86`), `scripts/check-references.py:125,164` (`ROOTS`, `DATA_PROSE`), `scripts/reference-exceptions.toml:25,29,50,65,104`, `contrib/gates/docs-mechanical.toml:1,3`, `packages/jit-default/manifest.toml:325-343`, `packages/sim-research/manifest.toml:354,369-371`, `packages/sim-research/assets/regions/agents-profile-guidance.md:18`.

**H. Frozen campaign data pins (out of scope; recorded path plus digest identity of a frozen campaign).** `dev/tools/tuning-campaign-support/config/{a83583e0,dbd8787d}/{campaign-declaration.json,producing-build-inputs.json}`, `dev/tools/tuning-campaign-support/config/producing-inputs.json`, `dev/scripts/ppc-baselines.json`. 506 edits several of these.

**I. History-rewrite tooling (out of scope; the literal paths are the historical git paths it filters).** `dev/active/b8206228-permanent-statistics/45ecf975/rewrite_paths.py:2,5` (`EX` tuple is a historical-path allow-list by purpose) and `rewrite_tools_test.py:18-35`. One-shot tool for `@/issue/45ecf975`'s runbook. Q8.

**J. Removed by @/issue/506f76d4 (no work).** The retired tuning campaign validator at lines 117, 3958 and 4922 of the audit base; `dev/tools/tuning-campaign-support/src/bin/tuning-extent-campaign-driver.rs:681,2143,4719,5209,5296,5429,5555` (and `VALIDATOR` uses at `:695,:1243,:2794,:3321`); `dev/tools/tuning-campaign-support/tests/protocol_contracts.rs:522,838,1157`; `experiments/tuning-calibration/benches/core.rs:7247` (the whole test `:7216-7260`); `experiments/permanent-statistics/tests/frozen_campaign.rs:70`; `scripts/cargo-ci.sh:280`; entries for the retired validator and addendum schema module in `dev/tools/tuning-campaign-support/config/*/producing-build-inputs.json` and `dev/tools/tuning-campaign-support/config/producing-inputs.json`.
Added by 506: only `dev/tools/tuning-campaign-support/tests/protocol_contracts.rs:506:2591` (listed in B).

**K. Not instances.** `ancestors()` without `nth`: `dev/tools/tuning-campaign-support/src/bin/tuning-extent-campaign-driver.rs:78` (finds the stage by `execution.log`), `experiments/common/build.rs:67` (finds the workspace manifest by its `[workspace]` table), `experiments/common/src/publish.rs:133,182` (fsyncs each ancestor). `Path::parent()` for output-file directories (`create_dir_all(parent)`). `scripts/tests/test_verify_lean.py:11`, `scripts/tests/test_fix_aeneas_gf2algebra.py:8`, `contrib/gates/tests/docs-mechanical-test.py:16` (`parents[1]`: the subject script is the test's sibling in its parent directory, no other tree location reached). `experiments/common/src/build_profile.rs:42,121` ("dev" is a Cargo profile name).

## 3. Implementation file list

### scripts/ (other lead's area)
- `scripts/cargo-ci.sh`: WAITS for the other lead. Edits: `:87` depth; `:282`, `:293`, `:331` literals (506 numbers `:281`, `:292`, `:330`). Do not edit the validator step `:280` (506 deletes it).
- `scripts/criterion-1.5x.sh` (`:47` plus comments). Old branch touched it; keep.
- `scripts/perm-uniformity-repro.sh`, `scripts/perm-uniformity-gpu-repro.sh`. Old branch touched; keep.
- `scripts/verify-lean.sh`, `scripts/lake-build-strict.sh`, `scripts/install-hooks.sh`. Old branch touched; keep (class C).
- NEW (old branch missed): `scripts/install-lean-tools.sh:6`; `scripts/tracker-lifecycle.test.sh:7`, `scripts/tracker-env.test.sh:7`, `scripts/check-landed.test.sh:16`, `scripts/cargo-ci-failure.test.sh:5`, `scripts/nextest-gpu-lock.test.sh:6`.

### crates/
- `crates/gf2-core/benches/selector_non_regression.rs` (`:530`, `:2495`) via the existing dev-dependency `tuning_campaign_support::repository::repository_root()`. 506 changes only a doc comment at `:524`; no overlap.
- `crates/gf2-core/tests/gf2pow32_constant_drift.rs` (`:35-37`), same mechanism.
- `crates/gf2-algebra/scripts/check-feature-matrix.sh:36`.
- UNNECESSARY from the old branch: `crates/gf2-coding/Cargo.toml` (adds a `tuning-campaign-support` dev-dependency: forbidden), `crates/gf2-coding/tests/grand_phase1_smoke.rs` (the `repo_path` and `dev/campaigns` test no longer exists on `main`; brief says drop), the `gf2-coding` entry of `Cargo.lock`.

### dev/
- `dev/scripts/ppc-compare.sh`; NEW test case in `dev/scripts/ppc-compare.test.sh` (old branch missed).
- `dev/scripts/gen_fig7_report.sh`.
- `dev/scripts/tuning-extent-campaign.sh` (`506:132` composer manifest; NEW `506:164` flock wrapper). Apply on the 506 base.
- `dev/scripts/ccx1-bench-flock.test.sh` (`:4` plus `:45,49,63,145`); `dev/scripts/criterion-1.5x.test.sh:18`.
- `dev/active/ae03bcd0-general-bch/oracle/run.sh`.
- `dev/research/permanent_gpu_crossover/{Cargo.toml,src/main.rs}`, `dev/research/permanent_gpu_speedup/{Cargo.toml,src/main.rs}`.
- `dev/research/permanent_wave_gpu/scripts/compile_arch_evidence.sh:10`.
- `dev/tools/tuning-campaign-support/tests/driver_launcher.rs:40`.
- `dev/tools/tuning-campaign-support/src/bin/tuning-extent-campaign-driver.rs` (only the test at `506:3925`). UNNECESSARY from the old branch: every validator-related hunk (`VALIDATOR`, `locate_validator`, `render_evidence_index`, `validator()`, `publish_campaign`, `the_validator_is_located_by_name...` test). @/issue/506f76d4 also removes the validator script.
- NEW (old branch missed; only on the 506 base): `dev/tools/tuning-campaign-support/tests/protocol_contracts.rs` (`506:2591`).

### experiments/
- `experiments/common/src/repository.rs` (+ `RepositoryRoot::path()` with rustdoc) and `experiments/common/tests/common_contracts.rs` (assertion). Old branch touched; keep, needed by R5/R6 and the permanent-statistics tests.
- `experiments/osd-ebch/Cargo.toml` (add `tuning-campaign-support`; dev-dependency `tempfile`), `experiments/osd-ebch/src/bin/ebch_osd_awgn_campaign.rs`, root `Cargo.lock` (osd-ebch entry only).
- `experiments/permanent-benchmarks/benches/batched_f3_permanent.rs`, `experiments/permanent-benchmarks/benches/determinant_companion.rs`, `experiments/permanent-benchmarks/benches/s1_n36_speedup.rs`, `experiments/permanent-benchmarks/scripts/permanent-repro.sh` (506 changes `experiments/permanent-benchmarks/scripts/permanent-repro.sh` only near `:516`; no overlap).
- `experiments/permanent-statistics/tests/rank_event_rates.rs`, `experiments/permanent-statistics/tests/fixtures/analysis/regenerate.py`.
- `experiments/tuning-calibration/benches/core.rs:856` only (506 removes the `:7247` test; old branch's hunk there is moot).
- `experiments/aff3ct-ldpc-gaps/run-family-campaign.py` and the four `experiments/aff3ct-ldpc-gaps/plans/55c3e433-*/plan.json`, if Q5 is accepted.
- UNNECESSARY from the old branch: `experiments/permanent-statistics/tests/frozen_campaign.rs` (506 deletes `repository_file`; any hunk is moot and conflicts).

### other
- `contrib/gates/tests/research-review-tier1-test.sh:4`; `tests/test_permanent_zero_fraction_analysis.py:16`.
- Not to edit: `Cargo.toml` files except the three above (`osd-ebch`, the two `dev/research` crates).

## 4. Open questions

Q1. Scope of class C (`../..`, `parents[N]`, `dirname/..`). REQ-02's literal text names `dev/` and `ancestors().nth(` only; REQ-01 and the invariant also forbid depth inference. Recommendation: include all of class C outside compile-time paths, because each fix is one line in an existing idiom and the old branch already did most; keep `scripts/` ones in the other lead's batch. Exclude the sibling-subject Python tests (K).

Q2. Is `--manifest-path dev/...` in shell a "build-system path"? Cargo needs a manifest path for standalone crates (`tuning-profile-compose`, `permanent_gpu_*`, `perm_uniformity*`), but nothing requires the literal in the script. Recommendation: fix (resolve with `repository_files.py package-directory <name>`, which exists for this purpose); treat Cargo `[dependencies]`/`[workspace]` paths and `include_str!` as the build-system exemption.

Q3. `.github/workflows/ci.yml:194` and `ci-slow.yml:79` (`find crates dev/research -name Cargo.toml`). Recommendation: leave (CI manifest enumeration, same kind as workspace members); note that it hard-codes the standalone-crate location. Alternative `git ls-files ':(glob)**/Cargo.toml'` if the dispatcher wants zero literals.

Q4. R5 mechanism for `osd-ebch` (depends only on `experiments-common`). Options: (a) add `tuning-campaign-support` and use `locate_live` (old branch; matches the precedent of `permanent-benchmarks` and `tuning-calibration`, adds no second locator); (b) add a locator to `experiments-common` (a duplicate of `locate_live`; convergence is `@/issue/95077f84`). Recommendation: (a), with `RepositoryRoot::path()` from `experiments-common`.

Q5. The four checked-in `experiments/aff3ct-ldpc-gaps/plans/*/plan.json` hold `"wrapper": "dev/scripts/ccx1-bench-flock.sh --full-host"` that `run-family-campaign.py:63-64` executes. Recommendation: change the four values to the bare name `ccx1-bench-flock.sh --full-host` and make `session_command` resolve the first token with `files.live_file(ROOT, name)` (update `make-family.py:156` to write the bare name, keep `test_campaign.py:157` passing). Confirm nothing digest-pins the plan files (no reference found outside the experiment). If the dispatcher treats checked-in plans as frozen evidence, record that and skip.

Q6. `crates/gf2-coding/tests/data/ebch_128_64_reference.json:23` and `ebch_128_64_reference.rs:132` assert the literal `dev/reference_data/osd_ebch_128_64_fossorier1994.md`. This is a recorded provenance value, not a lookup. Recommendation: leave; REQ-02's search then reports it as a fixture string. Moving the record would need both changed together.

Q7. Policy vocabulary (G): `scripts/tracked-budget.toml`, `scripts/check-references.py` `ROOTS`/`DATA_PROSE`, `contrib/gates/docs-mechanical.toml`, `packages/*/manifest.toml`. Recommendation: out of scope; they classify the tree's own top-level layout (document-placement) and are config, not artifact lookups. Name them in the REQ-02 note so the search result is explained.

Q8. `rewrite_paths.py` `EX` is literally a "historical-path allow-list". Recommendation: out of scope (one-shot history rewrite of `@/issue/45ecf975`, filters historical git paths, locates no artifact); state it in the closing evidence so a reviewer's grep does not read it as a missed instance.

Q9. `tuning-profile-compose` `TOOL_PATH` is a provenance value baked into committed profiles. Recommendation: leave (changing it rewrites committed profile bytes and digests).

Q10. Root resolution for `crates/gf2-core` code uses `tuning_campaign_support::repository::repository_root()`, which resolves from the process cwd, not from `CARGO_MANIFEST_DIR`. `cargo test`/`cargo bench`/nextest run in the package directory, so it works; running a built binary from outside the checkout fails with a clear error. Recommendation: accept (convention is one mechanism per crate; adding a manifest-dir variant is a library change for `@/issue/95077f84`). Note also that `crates/gf2-core` already carries a dev-dependency on `dev/tools/tuning-campaign-support` (pre-existing; this issue adds none).

Q11. Ordering: the 506 base changes `dev/scripts/tuning-extent-campaign.sh`, `scripts/cargo-ci.sh`, `experiments/permanent-benchmarks/scripts/permanent-repro.sh`, `crates/gf2-core/benches/selector_non_regression.rs` and `experiments/tuning-calibration/benches/core.rs`. Recommendation: start the implementation branch from `main` after 506 lands (or from 506's tip) so line numbers `506:` apply and the new `protocol_contracts.rs:2591` literal is fixed in the same change.
