# Inventory of tracked tuning profiles and their readers

REQ-01 inventory of 2026-11-17 for `@/issue/5f33fb28`, written by a Claude Opus 5.5 worker and reviewed by the lead. Section 6 holds the open questions; the rulings below decide them, and the issue record repeats them.

## Rulings and owner decisions (2026-11-17)

- `crates/gf2-core/src/tuning/baked.rs`, option 1. The constants stay, the doc citation names `@/issue/63bad95d`, and the five drift tests go. Option 2 is `@/issue/06ed1a14`.
- Q1: ten driver tests go, not the nine of the owner ruling. All ten depend on the retired declaration. The owner was told and did not object.
- Q2: the 8 unit tests in `experiments/aff3ct-ldpc-gaps/src/tuned.rs` stay, on the owner's tuned-arm reason.
- Q3 (owner): all 55c3e433 data is deleted, namely:
  - the integrated-adoption family;
  - the four `plans/55c3e433-*/plan.json`;
  - the pre-change-arm profile `gf2-0a77ecfc`;
  - the CI pytest that regenerates the plan.

  `experiments/aff3ct-ldpc-gaps/tuning-profiles/qc-route-candidate.json` stays with the tuned arm on the same reason, with its label corrected to say its values are measured.
- Q4: the whole `dev/tools/tuning-campaign-support/config/dbd8787d/` directory goes, with its two entries in `scripts/reference-exceptions.toml`.
- Q5: filed as `@/issue/63400260`.
- Q6 (owner): the tuned arm's coding profile moves to `experiments/aff3ct-ldpc-gaps/tuning-profiles/`, so no library crate holds a measured profile.
- Q7: the edits to `scripts/tracked-budget.toml`, `scripts/cargo-ci.sh` and `scripts/reference-exceptions.toml` ride the issue branch. The `scripts/tracked-budget.toml` edits merge after the D-15 change that removes the tree limit. The deletion of `crates/gf2-coding/tests/tuning_profile_committed.rs` and the edit of `crates/gf2-coding/tests/support/fresh_tuning_process.rs` are made on the issue branch.
- Sequencing: one branch after `@/issue/506f76d4` lands.

Tree: `main` at b631f079d (worktree `worktree-agent-5f33fb28`). Branch state of
506f76d4 read from `worktree-agent-506f76d4` (merge-base b631f079d). Read-only;
no cargo was run.

"Measured" test: a section whose `measurement.kind` is `calibrated` carries
`measured_at`, `host` (`fraktaali`), `cpu_model`, `harness`, `binary_sha256`.
`inherited` sections carry none of these. I ran the budget checker's
`record_faults` in-process against the working tree with the three
`tuning-profiles` exceptions dropped: exactly the nine calibrated files fault
(`execution record members host, measured_at`), and every inherited file
passes. So the inherited files need no exception. Without the exceptions, the
checker already refuses any calibrated profile that is re-added (REQ-03).

## 1. Profiles

| Path | Measured? Evidence | Bytes | `scripts/tracked-budget.toml` exception |
|---|---|---|---|
| `crates/gf2-core/data/tuning-profiles/conservative.json` | No. `inherited`; tool `dev/tools/tuning-profile-compose`; `crates/gf2-core/tests/tuning_profile_committed.rs` asserts section == `CoreTuning::CONSERVATIVE` and byte-identical re-encoding | 1697 | l.138-140 `crates/*/data/tuning-profiles/*.json` (not needed) |
| `crates/gf2-core/data/tuning-profiles/gf2-389aa4de-20260901-040229-2742533.json` | Yes. `calibrated`, host `fraktaali`, measured 2026-09-01, harness `experiments/tuning-calibration/benches/core.rs` | 1697 | l.138-140 |
| `crates/gf2-core/data/tuning-profiles/gf2-eaae1b56-20260904-215231-898522.json` | Yes. `calibrated`, `fraktaali`, 2026-09-04, core.rs | 1988 | l.138-140 |
| `crates/gf2-core/data/tuning-profiles/gf2-a83583e0-20260930t230000z-2728298.json` | Yes. `calibrated`, `fraktaali;cpus=[0..23]`, 2026-10-01, core.rs | 3836 | l.138-140 |
| `crates/gf2-core/data/tuning-profiles/gf2-dbd8787d-20261001t230000z-2601601.json` | Yes. `calibrated`, `fraktaali;cpus=[0..23]`, 2026-10-02, core.rs | 3908 | l.138-140 |
| `crates/gf2-core/data/tuning-profiles/gf2-63bad95d-20261006t230547z-2073085.json` | Yes. `calibrated`, `fraktaali;cpus=[0..23]`, 2026-10-07, core.rs | 3933 | l.138-140 |
| `crates/gf2-algebra/data/tuning-profiles/conservative.json` | No. `inherited`; asserted equal to `AlgebraTuning::CONSERVATIVE` re-encoding | 563 | l.138-140 (not needed) |
| `crates/gf2-algebra/data/tuning-profiles/gf2-a83583e0-20260930t230000z-2728298.json` | Yes. `calibrated`, `fraktaali;cpus=[0..23]`, 2026-10-01, harness `experiments/tuning-calibration/benches/algebra.rs` | 3067 | l.138-140 |
| `crates/gf2-coding/data/tuning-profiles/gf2-c62356d2-20261109t233411z-3067230.json` | Yes. `calibrated`, `fraktaali;cpus=[0..23]`, measured 2026-10-13, harness `experiments/tuning-calibration/benches/coding.rs`; reassembled 2026-11-09 by the composer (`source_dirty: true`) | 3056 | l.138-140 |
| `dev/reference_data/tuning-profiles/conservative.json` | No. `inherited` core + algebra; the mechanical composition of the two conservative owners (asserted by `crates/gf2-algebra/tests/tuning_repository_envelopes.rs`) | 1832 | l.142-144 `dev/reference_data/tuning-profiles/*.json` (not needed) |
| `dev/reference_data/tuning-profiles/gf2-63bad95d-20261006t230547z-2073085.json` | Yes. Both sections `calibrated` (core 2026-10-07, algebra 2026-10-01), `fraktaali` | 6515 | l.142-144 |
| `experiments/aff3ct-ldpc-gaps/tuning-profiles/gf2-0a77ecfc-20261013t011147z-815998.json` | Yes. `calibrated`, `fraktaali;cpus=[0..23]`, 2026-10-13, coding.rs | 3072 | l.146-148 `experiments/*/tuning-profiles/*.json` |
| `experiments/aff3ct-ldpc-gaps/tuning-profiles/qc-route-candidate.json` | Labelled not measured: `inherited`, tool `experiments/aff3ct-ldpc-gaps/src/tuned.rs`. Its selectors (`lane_max_edges` 226799, `lane_min_frames` 2) are the measured values of c62356d2. Its own doc says "the selectors of ENVELOPE under an inherited measurement". The values are measured; the provenance label is not. | 592 | l.146-148 (not needed by the checker) |
| `crates/gf2-coding/tests/data/tuning_profile_encode_family.json` | No. `inherited`, hand-written fixture (tool `crates/gf2-coding/src/tuning.rs`, assembled 2026-10-06T00:00:00Z). It sits outside any `tuning-profiles/` directory; its reader is `crates/gf2-coding/tests/bch_encode_dispatch_profile.rs` | 665 | none |
| `dev/tools/tuning-profile-compose/tests/golden/{core-owner,algebra-owner,complete}.json` | No. `inherited`, profile_id `campaign`; golden composer outputs | 1694 / 560 / 1829 | none |

## 2. Readers

Kinds: T test, Tool, L library, B build/CI. "506f76d4" says whether the reader survives on `worktree-agent-506f76d4`.

| Reader path :: item | Kind | Profile(s) read | 506f76d4 | Proposed decision | Hold |
|---|---|---|---|---|---|
| `crates/gf2-core/tests/tuning_profile_committed.rs` :: `committed_core_owner_envelope_is_strict_canonical_and_complete` | T | core conservative | yes | keep (not measured) | - |
| same :: `committed_measured_owner_is_canonical_and_states_the_declared_campaign` | T | core 63bad95d | yes | remove test | - |
| same :: `committed_owners_resolve_the_converged_selectors_to_their_conservative_values` (`COMMITTED_OWNERS`) | T | core conservative, 389aa4de, eaae1b56, a83583e0, dbd8787d, 63bad95d | yes | remove test. Its conservative half is covered (see §3) | - |
| `crates/gf2-core/tests/support/measured_format2.rs` :: `measured_section` | T support | core 63bad95d | yes | delete file | - |
| `crates/gf2-core/tests/backend_selection_baked.rs` :: `baked_build_routes_by_current_calibrated_value`, `install_does_not_govern_bit_backend_selection` (baked cfg only) | T | core 63bad95d via support | yes | remove tests (delete file) | - |
| `crates/gf2-core/tests/backend_selection_profile.rs` :: `install_does_not_govern_bit_backend_selection` (reads only in its `cfg(gf2_tuning_baked)` arm) | T | core 63bad95d via support | yes | change: drop the baked arm and its `mod measured_format2`. Gate the test to `not(gf2_tuning_baked)` or compare against a literal baked threshold | - |
| `crates/gf2-core/tests/backend_selection_tunable.rs` :: `installed_section_does_not_move_backend_boundary_below_conservative_default` (baked arm only) | T | core 63bad95d via support | yes | change, as the row above | - |
| `crates/gf2-core/tests/field_vec_baked.rs` :: `baked_build_walks_the_dot_product_by_the_measured_chunk_length` | T | core 63bad95d via support | yes | remove test (delete file) | - |
| `crates/gf2-core/tests/gemm_tiles_baked.rs` :: `baked_tiles_reach_all_seven_blocked_loops` | T | core 63bad95d via support | yes | remove test (delete file) | - |
| `crates/gf2-core/tests/prime_route_baked.rs` :: `baked_build_routes_gf251_by_the_measured_default_column_bound`, `baked_build_brackets_the_measured_default_prime_bound`, `baked_build_routes_medium_primes_by_the_measured_default_column_bound`, `install_does_not_govern_prime_route_selection` | T | core 63bad95d via support (as an omission witness) | yes | remove tests (delete file) | - |
| `crates/gf2-core/src/tuning/baked.rs` :: `#[cfg(test)] MEASURED_FORMAT2` `include_bytes!` and tests `current_measured_owner_has_the_pinned_content_hash`, `baked_simd_threshold_matches_the_strict_measured_owner`, `baked_gemm_tile_pair_matches_the_strict_measured_owner`, `baked_dot_chunk_matches_the_strict_measured_owner`, `baked_matvec_threshold_matches_the_strict_measured_owner` | T (unit) | core 63bad95d | yes | remove these 5 tests. Rewrite the doc citation at l.13-14 (see §4). Steward rules on the constants | steward |
| `crates/gf2-core/src/tuning/baked.rs` :: constants `SIMD_MIN_WORDS` etc. | L (opt-in cfg) | none at build or run time. They are hand-copied values that cite 63bad95d | yes | steward decides (§4) | steward |
| `crates/gf2-algebra/tests/tuning_repository_envelopes.rs` :: `committed_owner_and_complete_envelopes_reopen_strictly`, `complete_envelope_is_mechanical_composition_with_identical_wrappers`, `committed_algebra_owner_is_the_complete_programmatic_conservative_section` | T | conservative core, algebra, dev complete | yes | keep (not measured) | - |
| same :: `committed_measured_algebra_owner_is_canonical_and_cites_the_campaign` | T | algebra a83583e0 | yes | remove test | - |
| same :: `measured_complete_envelope_preserves_both_owner_wrappers_exactly` | T | core 63bad95d, algebra a83583e0, dev 63bad95d | yes | remove test | - |
| `crates/gf2-coding/tests/tuning_profile_committed.rs` :: `a_selector_the_measured_owner_omits_keeps_its_conservative_value`, `the_installed_envelope_routes_each_side_of_each_stated_selector`, `a_decode_under_the_installed_envelope_equals_the_single_frame_decoder`, `each_committed_owner_decodes_under_the_codec_harness_schema` (reads the `data/tuning-profiles` directory), `committed_lane_domain_rejects_multicore_loss_configurations`, `the_committed_envelope_leaves_the_qc_route_to_its_structural_bounds`, `the_committed_envelope_routes_every_dvb_t2_code_on_the_qc_route`, `the_installed_envelope_routes_each_qc_call_as_its_bounds_document`, `committed_worker_default_preserves_the_envelope_bytes` (9 tests; `fresh_tuning_process_child` reads nothing) | T | coding c62356d2 | yes | remove all 9 and delete the file | lands after 9a1b24fc or goes to the gf2-a4 lead as a request (it depends on the held support file) |
| `crates/gf2-coding/tests/support/fresh_tuning_process.rs` :: `MEASURED_OWNER`, `measured_owner`, `install_measured_owner`, `execute_measured_routes_child`, `execute_measured_decode_child`, `execute_measured_qc_child`, `FreshProcessCase::MeasuredOwner{Routes,Decode,Qc}` and names; plus the helpers only they use (`code_with_edges`, `QC_CALLS`, `unstructured_batch_code`, `route_report` if unused elsewhere) | T support | coding c62356d2 | yes | remove these items | lands after 9a1b24fc or goes to the gf2-a4 lead as a request |
| `crates/gf2-coding/src/tuning.rs` | L | none | yes | no change | (held; not a reader) |
| `experiments/aff3ct-ldpc-gaps/src/tuned.rs` :: `ENVELOPE` (`include_str!` of c62356d2), `run()`, `install_envelope` | Tool (experiment arm `gf2-batch-tuned`) | coding c62356d2 | yes | keep: owner 2026-11-14, tuned arm keeps its included coding profile | - |
| same :: 8 unit tests reading `ENVELOPE` (`the_committed_envelope_selects_the_candidates_decode_family`, `the_committed_envelope_routes_every_min_sum_cell_of_the_attached_nr_code_to_qc`, `the_report_names_every_worker_route_and_refuses_another_route`, `the_qc_route_satisfies_the_batch_contract_under_the_installed_envelope`, `committed_profile_routes_multicore_cells_to_single_frame`, `default_construction_decodes_under_the_installed_envelope`, `the_report_probes_the_stages_of_the_observed_route`, `a_batch_beyond_one_wave_takes_the_production_route`) | T (experiment) | coding c62356d2 | yes | keep with the tuned arm, if the owner's reason covers the arm's own tests (open question 2) | - |
| same :: `CANDIDATE_ENVELOPE`, `run_candidate()` (arm `gf2-batch-qc-candidate`) | Tool | qc-route-candidate (measured values, inherited label) | yes | steward/owner decides (open question 3) | - |
| `experiments/aff3ct-ldpc-gaps/arms.json` :: `gf2-batch-tuned.tuning_profile`, `gf2-batch-qc-candidate.tuning_profile`, `gf2-batch-pre-change.tuning_profile` | Tool config | c62356d2, qc-route-candidate, 0a77ecfc | yes | follows the arm decisions | - |
| `experiments/aff3ct-ldpc-gaps/make-family.py` :: `generate` (reads profile id+sha) and `experiments/aff3ct-ldpc-gaps/record-gf2-arms-build.py` :: build record | Tool | per arms.json | changed (both edited on 506f76d4; the profile reads remain) | follows the arm decisions | - |
| `experiments/aff3ct-ldpc-gaps/test_campaign.py` :: `test_declarations_reproduce_their_tracked_configuration` (CI step `aff3ct-ldpc-gaps-python`; regenerates `experiments/aff3ct-ldpc-gaps/plans/55c3e433-integrated-adoption/plan.json` = 0a77ecfc + candidate, and `experiments/aff3ct-ldpc-gaps/plans/55c3e433-adopted-vs-aff3ct/plan.json` = c62356d2) | T (experiment) | 0a77ecfc, qc-route-candidate, c62356d2 | changed (file edited; the test remains) | keep, with the arms. Removing 0a77ecfc breaks the integrated-adoption case unless that family and plan go too | - |
| `dev/tools/tuning-campaign-support/config/dbd8787d/campaign-declaration.json` :: `imported_owners[0].envelope` | Tool config | algebra a83583e0 (path + sha256) | yes | delete (owner: dbd8787d declaration retired) | - |
| `dev/tools/tuning-campaign-support/src/bin/tuning-extent-campaign-driver.rs` :: tests via `seam_declaration()` / `coding_declaration()`. On 506f76d4 there are 10: `incomplete_executable_staging_replays_before_campaign_config_exists`, `campaign_stage_policy_rejects_non_tmp_and_mismatched_paths`, `campaign_stage_policy_accepts_the_launcher_minted_id`, `declarations_select_owners_counts_and_imports`, `producing_input_manifest_rejects_authority_and_path_mutations`, `imported_owner_is_staged_reopened_and_journaled`, `coding_declaration_measures_one_owner_and_imports_the_required_two`, `coding_campaign_stages_its_producer_and_no_imported_owner_producer`, `imported_core_and_algebra_are_staged_and_reopened_beside_conservative_probes`, `coding_composition_joins_three_owner_envelopes_in_composition_order`. On main there are 15 (adds `seam_publication_keeps_the_imported_owner_and_commits_its_evidence_index`, `evidence_index_presence_and_content_follow_the_declaration`, `full_scale_receipt_stays_within_a_quarter_of_the_committed_limit`, `rendered_receipt_documents_pass_the_validator_receipt_checks`, `coding_receipt_states_the_imports_and_no_core_decision`, `coding_publication_lands_the_owner_envelope_and_keeps_both_imports`; the main names differ: `declarations_select_owners_counts_imports_and_publication`, `imported_owner_is_staged_reopened_journaled_and_independently_validated`) | T (tool) | algebra a83583e0 (`import_owner` → `envelope.read`); core a83583e0 (`coding_declaration` `fs::read` of `RepositoryLayout.core_owner()`) | changed (10 remain) | remove (owner decision; the count is open question 1). Remove the `seam_declaration` and `coding_declaration` helpers | - |
| same :: `RepositoryLayout::{core_owner,algebra_owner,coding_owner}` (publication target `crates/<crate>/data/tuning-profiles/<id>.json`) | Tool (writer) | writes, does not read | yes | open question 5 | - |
| `dev/scripts/validate-tuning-extent-campaign.py` :: self-test `launcher_run_id_self_test` and declaration self-test (loads the dbd8787d declaration; CI step `tuning-campaign-validator`); l.2836/5146 read core conservative.json | Tool + CI self-test | dbd8787d declaration; core conservative (not measured) | no (deleted) | moot after 506f76d4. Before it, drop `dbd8787d` from the self-test lists at l.5234/5304/5540 and the block at l.5267-5273 | sequence after 506f76d4 |
| `dev/tools/tuning-profile-compose/src/main.rs` :: unit-test consts `CORE_OWNER`, `ALGEBRA_OWNER`, `COMPLETE` | T (tool) | the three conservative files | yes | keep (not measured) | - |
| `dev/tools/tuning-profile-compose/tests/modes.rs` | T (tool) | golden/*.json (inherited) | yes | keep | - |
| `crates/gf2-coding/tests/bch_encode_dispatch_profile.rs` :: `ENCODE_FAMILY_PROFILE` | T | `crates/gf2-coding/tests/data/tuning_profile_encode_family.json` (inherited fixture) | yes | keep | - |
| `scripts/cargo-ci.sh` l.323 `baked-core` (`--test backend_selection_baked … gemm_tiles_baked … prime_route_baked … field_vec_baked`), l.328 `tuning-core-artifact`, l.329 `tuning-algebra-artifacts` | B | via tests | yes | edit l.323 to drop the deleted test targets. l.328-329 stay while those files keep their conservative tests | gf2-d5 |
| `crates/gf2-core/Cargo.toml` `[[test]]` `backend_selection_baked` (l.394), `gemm_tiles_baked` (l.503) | B | via tests | yes | remove the entries of deleted files | - |
| `scripts/check-references.py` l.1385 | self-test string | none (example glob) | yes | no change | - |
| `crates/gf2-core/benches/selector_non_regression.rs` l.2497 | - | `target/benchmarks/tuning_profiles/receipt.csv` (untracked output) | yes | not a reader | - |

The tuning-calibration benches (`experiments/tuning-calibration/benches/{core,algebra,coding}.rs`) contain campaign-ID tokens but read no tracked profile.

## 3. Coverage of each removed test by structural or synthetic input

| Removed test | Covering test (synthetic/structural input) |
|---|---|
| core `committed_measured_owner_is_canonical_and_states_the_declared_campaign` | `crates/gf2-core/tests/tuning_envelope_v2.rs`: `calibrated_core_format_two_accepts_current_harness_and_rejects_others` (synthetic calibrated section), `registration_and_insertion_order_do_not_change_canonical_bytes` (canonical bytes), `core_omission_is_encoding_state_but_not_dispatch_state`, `programmatic_core_conservative_encoding_declares_the_canonical_inventory`. The pinned selector values are campaign facts with no behaviour to cover |
| core `committed_owners_resolve_the_converged_selectors_to_their_conservative_values` | conservative half: `committed_core_owner_envelope_is_strict_canonical_and_complete` (section == CONSERVATIVE), `crates/gf2-core/tests/tuning_profile_prime_k_chunk_install.rs`, `crates/gf2-core/tests/tuning_profile_sparse_block_rows_install.rs`. That a measured owner omitting a selector resolves it to the conservative value: `core_omission_is_encoding_state_but_not_dispatch_state` |
| core baked unit tests in `crates/gf2-core/src/tuning/baked.rs` (hash pin + 4 drift checks) | none. They are drift checks of hand-copied constants against the measured file. Without the file, the constants are the single source |
| `crates/gf2-core/tests/backend_selection_baked.rs` (2) | partial: `crates/gf2-core/tests/backend_selection.rs` under the baked cfg (3 words scalar, 8 simd); `crates/gf2-core/tests/backend_selection_profile.rs` / `crates/gf2-core/tests/backend_selection_tunable.rs` (an install does not move the boundary). The exact baked boundary at 4: none |
| `crates/gf2-core/tests/field_vec_baked.rs` | default build: `crates/gf2-core/tests/field_vec_dot_chunk.rs`. Baked build: none (the baked value equals the conservative 256) |
| `crates/gf2-core/tests/gemm_tiles_baked.rs` | `crates/gf2-core/tests/tuning_conservative_cfg.rs` `conservative_gemm_tiles_are_unconditional` (runs in baked-core too; an install does not move the tiles). Seven-site observation: none outside this file |
| `crates/gf2-core/tests/prime_route_baked.rs` (4) | default build: `crates/gf2-core/tests/prime_route_dispatch.rs`, `crates/gf2-core/tests/prime_route_toggle.rs`, `crates/gf2-core/tests/prime_route_reporter.rs`. Baked build: none (the baked values equal conservative) |
| algebra `committed_measured_algebra_owner_is_canonical_and_cites_the_campaign` | canonical round trip and omission: `crates/gf2-algebra/tests/tuning_section.rs` `owner_parse_encode_preserves_omission_and_exact_id_set`, `omission_preserves_wire_identity_but_not_dispatch_semantics`. Calibrated harness-schema acceptance for the algebra codec: none |
| algebra `measured_complete_envelope_preserves_both_owner_wrappers_exactly` | `complete_envelope_is_mechanical_composition_with_identical_wrappers` (inherited sections), `dev/tools/tuning-profile-compose/tests/modes.rs` `two_owner_modes_reproduce_their_pinned_outputs`. Wrapper preservation of a calibrated section in a complete envelope: `complete_mode_joins_the_coding_owner_as_a_third_section` (synthetic calibrated coding section, dev tool) |
| coding `a_selector_the_measured_owner_omits_keeps_its_conservative_value` | none in gf2-coding for coding-section omission (only core and algebra have one) |
| coding `the_installed_envelope_routes_each_side_of_each_stated_selector` | `crates/gf2-coding/tests/ldpc_decode_dispatch.rs` `every_route_threshold_is_a_decode_selector`; `crates/gf2-coding/src/ldpc/route.rs` units `lane_min_frames_bounds_occupied_lanes_from_below`, `lane_max_edges_bounds_edge_count_from_above`. Fresh-process install of a decode family: `crates/gf2-coding/tests/bch_encode_dispatch_profile.rs` `an_installed_profile_resolves_both_families_through_one_section` |
| coding `a_decode_under_the_installed_envelope_equals_the_single_frame_decoder` | `crates/gf2-coding/tests/ldpc_decode_dispatch.rs` `qc_waves_decode_as_the_single_frame_decoder`; the LDPC batch contract suite (`crates/gf2-coding/tests/ldpc_batch_contract.rs`) |
| coding `each_committed_owner_decodes_under_the_codec_harness_schema` | partial: `dev/tools/tuning-profile-compose/tests/modes.rs` `coding_owner_mode_reassembles_a_calibrated_section_under_the_callers_identity` (synthetic calibrated coding section with `CodingTuningCodec::HARNESS_SCHEMA`). Rejection of another harness schema for coding: none |
| coding `committed_lane_domain_rejects_multicore_loss_configurations` | `crates/gf2-coding/src/ldpc/route.rs` `worker_limit_bounds_configured_decode_concurrency` |
| coding `the_committed_envelope_leaves_the_qc_route_to_its_structural_bounds` | `crates/gf2-coding/tests/ldpc_decode_dispatch.rs` `every_min_sum_wave_of_a_qc_code_takes_the_qc_route_unless_lanes_claim_it`; route.rs `without_an_override_the_lane_claim_scales_with_the_qc_vector_width`, `the_lane_claim_is_bounded_by_lifting_size_from_above` |
| coding `the_committed_envelope_routes_every_dvb_t2_code_on_the_qc_route` | `crates/gf2-coding/tests/ldpc_decode_dispatch.rs` `every_min_sum_wave_of_a_qc_code_takes_the_qc_route_unless_lanes_claim_it` (`qc_codes()` includes every DVB-T2 code) |
| coding `the_installed_envelope_routes_each_qc_call_as_its_bounds_document` | `crates/gf2-coding/tests/ldpc_decode_dispatch.rs` `every_wave_of_a_longer_batch_takes_the_qc_route`, `qc_waves_decode_as_the_single_frame_decoder` (NR BG1 Z=384), `each_qc_bound_moves_its_region_to_the_route_without_qc` |
| coding `committed_worker_default_preserves_the_envelope_bytes` | `crates/gf2-coding/tests/bch_encode_dispatch_profile.rs` `DecodeFamilyEncoded` case (codec round trip of a synthetic decode family) |
| driver tests through the dbd8787d declaration | owner-ruled removal. The extent (a83583e0) declaration tests via `extent_declaration()` and `dev/tools/tuning-campaign-support/tests/driver_launcher.rs` (synthetic declarations) keep the declaration mechanics covered |

The structural gaps: coding-section omission, and harness-schema rejection for the coding and algebra codecs. Generalizing the core's calibrated test in `crates/gf2-core/tests/tuning_envelope_v2.rs` into a shared section-codec conformance check for all three codecs would close them (`@/inv/shared-test-contracts`). This is optional; REQ-02 does not need it.

## 4. `crates/gf2-core/src/tuning/baked.rs`

**What the default reads today.** Nothing. The module is `#[cfg(any(test, gf2_tuning_baked))]` (`crates/gf2-core/src/tuning/mod.rs:33`). The only profile read is the `#[cfg(test)]` `include_bytes!` of 63bad95d, used by its unit tests. It has no build script and no run-time read. The default build uses the conservative constants at each selection site: `crates/gf2-core/src/kernels/backend.rs` `SIMD_MIN_WORDS_DEFAULT` = 8, `crates/gf2-core/src/matrix.rs` `MATVEC_SIMD_MIN_WORDS` = 8, `crates/gf2-core/src/field/matrix.rs` GEMM 32/64, `crates/gf2-core/src/field/vec.rs` `DOT_CHUNK_LEN`, and `crates/gf2-core/src/gfp/simd_ops.rs` prime bounds. With `RUSTFLAGS="--cfg gf2_tuning_baked"`, the sites take `baked::*`. Those are hand-copied literals, and only one differs from conservative: `SIMD_MIN_WORDS` = 4 (conservative 8). `MATVEC_SIMD_MIN_WORDS` 8, `GEMM_ROW_TILE` 32, `GEMM_COL_TILE` 64, `DOT_CHUNK_LEN` 256, `N_THRESH_PRIME` 251 and `F32_MIN_COLS`/`F64_MIN_COLS` 512 equal conservative. 63bad95d is therefore a test input (a drift oracle), not a compiled-in production input.

**Options.**
1. Keep as a compiled-in input under the opt-in cfg. The constants stay. The l.13-14 doc citation of the removed file becomes `@/issue/63bad95d`, and the 5 drift tests go. The default path is unchanged: conservative 8. This is the smallest change and fits this issue.
2. Replace with a structural default. Derive `bit_backend.simd_min_words` from the selected backend's vector width: 4 u64 words = one 256-bit AVX2 vector, the form `@/inv/structural-performance-defaults` asks for. 63bad95d is then the cited motivating example. Promote it to the default build, keep it caller-overridable, and retire `crates/gf2-core/src/tuning/baked.rs` and the `gf2_tuning_baked` cfg, since every other baked value already equals conservative. This puts the measured-faster threshold on the default path, so it is the option that satisfies D-4 ("default path is the fastest conforming one") and the invariant. It needs its own issue: an indication, then a window result, before the default moves.
3. Move the profile elsewhere, for example `experiments/tuning-calibration/`. A measured file stays tracked, nothing reads it in production, and nothing gains.

**Recommendation.** Option 1 inside 5f33fb28, with option 2 filed as a follow-up issue. Today the default path does not use the measured value at all, so only option 2 makes the default the fastest conforming route.

**Overlap with the planned "scope `gf2_tuning_baked` to gf2-core" issue.**
- `crates/gf2-kernels-simd/Cargo.toml:13` declares `cfg(gf2_tuning_baked)` in check-cfg, and nothing in that crate uses it.
- `scripts/cargo-ci.sh:317-323` `baked-core` is the step this issue edits.
- Option 2 would remove the cfg entirely and supersede that issue.
- Both touch `crates/gf2-core/tests/backend_selection{,_profile,_tunable}.rs` cfg arms and the docs lines below.

## 5. Files the implementation edits or deletes

**Mine (the lead's)**
- delete: `crates/gf2-core/data/tuning-profiles/gf2-389aa4de-20260901-040229-2742533.json`, `crates/gf2-core/data/tuning-profiles/gf2-eaae1b56-20260904-215231-898522.json`, `crates/gf2-core/data/tuning-profiles/gf2-a83583e0-20260930t230000z-2728298.json`, `crates/gf2-core/data/tuning-profiles/gf2-dbd8787d-20261001t230000z-2601601.json`, `crates/gf2-core/data/tuning-profiles/gf2-63bad95d-20261006t230547z-2073085.json` (if the steward takes option 1 or 2)
- delete: `crates/gf2-algebra/data/tuning-profiles/gf2-a83583e0-20260930t230000z-2728298.json`, `dev/reference_data/tuning-profiles/gf2-63bad95d-20261006t230547z-2073085.json`
- delete: `crates/gf2-core/tests/support/measured_format2.rs`, `crates/gf2-core/tests/backend_selection_baked.rs`, `crates/gf2-core/tests/field_vec_baked.rs`, `crates/gf2-core/tests/gemm_tiles_baked.rs`, `crates/gf2-core/tests/prime_route_baked.rs`
- edit: `crates/gf2-core/tests/tuning_profile_committed.rs` (drop 2 tests, `MEASURED_OWNER`, `COMMITTED_OWNERS`), `crates/gf2-core/tests/backend_selection_profile.rs`, `crates/gf2-core/tests/backend_selection_tunable.rs`, `crates/gf2-core/Cargo.toml` (`[[test]]` l.394, l.503)
- edit: `crates/gf2-algebra/tests/tuning_repository_envelopes.rs` (drop 2 tests and the measured consts)
- delete: `dev/tools/tuning-campaign-support/config/dbd8787d/campaign-declaration.json`; probably also `dev/tools/tuning-campaign-support/config/dbd8787d/premeasurement-protocol.md` and `dev/tools/tuning-campaign-support/config/dbd8787d/producing-build-inputs.json` (open question 4)
- edit: `dev/tools/tuning-campaign-support/src/bin/tuning-extent-campaign-driver.rs` (remove the dbd8787d-dependent tests and helpers; conflicts with 506f76d4's edits to the same file, so land after it)
- edit, prose sweep: `docs/how-to/select-acceleration.md` (l.71-84 "committed calibrated values", "decode a file from `crates/gf2-core/data/tuning-profiles/`", l.180-185), `docs/concepts/acceleration-architecture.md` l.54, `docs/reference/supported-configurations.md` l.93, `docs/reference/ldpc-decoder-numerical-contract.md` l.363-367 (cites the deleted coding test), `dev/index.md` l.95 (check its wording), `experiments/aff3ct-ldpc-gaps/README.md` l.81-85 (only if arms change)
- unchanged (exempt frozen protocols): `dev/tools/tuning-campaign-support/config/a83583e0/premeasurement-protocol.md` cites the deleted test files at l.991-1017; `scripts/reference-exceptions.toml` l.108-111 exempts it

**gf2-a4 hold (9a1b24fc branch A)**
- delete: `crates/gf2-coding/tests/tuning_profile_committed.rs` (it depends on the held support file)
- edit: `crates/gf2-coding/tests/support/fresh_tuning_process.rs` (the measured-owner items listed in §2, and the "committed production coding owner envelope" doc at l.345)

**gf2-d5 (`scripts/`)**
- `scripts/tracked-budget.toml`:
  - remove l.142-144 (`dev/reference_data/tuning-profiles/*.json`)
  - narrow l.138-140 to the one kept calibrated file, or remove it if that file moves (open question 6)
  - keep l.146-148 while 0a77ecfc stays
  - optionally lower `max_tree_bytes`: the ratchet allows, but does not require, measured + headroom
- `scripts/cargo-ci.sh` l.323 (drop `--test backend_selection_baked`, `gemm_tiles_baked`, `prime_route_baked`, `field_vec_baked`), l.317-322 comment
- `scripts/reference-exceptions.toml` l.76-78 and l.110, if the dbd8787d config files are deleted
- only if this lands before 506f76d4: `dev/scripts/validate-tuning-extent-campaign.py` self-test (l.5234, l.5267-5273, l.5304, l.5540). It is outside `scripts/` but is a CI step

**Steward ruling needed**
- `crates/gf2-core/src/tuning/baked.rs` (§4)
- `crates/gf2-coding/data/tuning-profiles/gf2-c62356d2-20261109t233411z-3067230.json`: keep in place, or move to `experiments/aff3ct-ldpc-gaps/tuning-profiles/` with `experiments/aff3ct-ldpc-gaps/src/tuned.rs` l.26-28 and `experiments/aff3ct-ldpc-gaps/arms.json` l.44
- `experiments/aff3ct-ldpc-gaps/tuning-profiles/gf2-0a77ecfc-20261013t011147z-815998.json` (pre-change arm) and `experiments/aff3ct-ldpc-gaps/tuning-profiles/qc-route-candidate.json` (candidate arm), with `experiments/aff3ct-ldpc-gaps/arms.json`, `experiments/aff3ct-ldpc-gaps/families/55c3e433-integrated-adoption.json`, `experiments/aff3ct-ldpc-gaps/plans/55c3e433-integrated-adoption/`

## 6. Open questions

1. **Driver test count.** The owner ruling names nine tests. On 506f76d4, ten test functions depend on `seam_declaration()` or `coding_declaration()`. Five of them read a83583e0 bytes: `imported_owner_is_staged_reopened_and_journaled` and the four `coding_declaration` users. The other five only parse the declaration, which fails once the declaration is deleted. On main the count is 15. Removing all ten is the only state that compiles and passes. The issue should record ten, not nine.
2. **Tuned-arm tests.** Does the owner's tuned-arm reason also keep the 8 unit tests in `experiments/aff3ct-ldpc-gaps/src/tuned.rs` that read the embedded profile? They are experiment tests, not library tests. REQ-02 needs the issue to record the keep reason for each kept test.
3. **The other two aff3ct profiles.** The ruling does not cover the `gf2-batch-qc-candidate` and `gf2-batch-pre-change` arms.
   - `experiments/aff3ct-ldpc-gaps/tuning-profiles/qc-route-candidate.json` holds measured values under an `inherited` label. The checker admits it without an exception.
   - `gf2-0a77ecfc` is calibrated. It is read by the pre-change arm's build record and by the CI pytest `test_declarations_reproduce_their_tracked_configuration`, which regenerates the integrated-adoption plan.
   - Options: (a) keep both under the same performance-deliverable reason; (b) delete both, with the integrated-adoption family and plan.
   - Recommend (a) if the confirmation family is still live, otherwise (b).
4. **Rest of the retired dbd8787d directory.** Do the `dev/tools/tuning-campaign-support/config/dbd8787d/premeasurement-protocol.md` and `dev/tools/tuning-campaign-support/config/dbd8787d/producing-build-inputs.json` retire with the declaration? Their only readers are the declaration and `scripts/reference-exceptions.toml`. Recommend deleting the whole `dev/tools/tuning-campaign-support/config/dbd8787d/` directory. 506f76d4 edits all three files, so land after it.
5. **Driver publication target.** The driver's publication target is `crates/<crate>/data/tuning-profiles/<id>.json` (`RepositoryLayout`, kept on 506f76d4). Once the exceptions go, every future campaign publication is refused by the budget checker. Should the target change, for example to a path outside the tree that a run writes? Or is that the intended end state under `@/inv/committed-evidence-budget`? File it as a tracked issue under `@/inv/no-deferred-defects`.
6. **Where c62356d2 lives.** It stays, because the tuned arm reads it. Its only readers after this issue are in `experiments/`. Recommend moving it to `experiments/aff3ct-ldpc-gaps/tuning-profiles/`, so that no library crate holds a measured profile and the `crates/*` exception goes. The arm embeds the content, not the path, so plan ids and sha256 values are unchanged. The owner's words "keeps its included coding profile" may mean "in place", so the steward should confirm.
7. **Sequencing.** The driver and dbd8787d edits should land after 506f76d4, which rewrites the same files and deletes the validator. The coding deletions land after 9a1b24fc branch A, or go to the gf2-a4 lead as a request. The gf2-core and gf2-algebra parts are independent and could land first.
