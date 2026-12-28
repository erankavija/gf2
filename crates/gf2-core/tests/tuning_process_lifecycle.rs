//! Process-wide installation of tuning.

use gf2_core::tuning::{
    self, ActiveSectionInvariant, CompiledProfileProvenance, CoreSelectors, CoreTuning,
    PreparedEnvelope, ProfileId, ResolutionCause, SectionId, SectionResolution, TuningSection,
};
use serde::{Deserialize, Serialize};
use tuning_campaign_support::transport;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
enum FreshProcessCase {
    FreezeBeforeInstall,
    InstallPresent,
    InstallMissing,
    ProjectionThenInstall,
    ActiveTypeMismatch,
}

fn fresh_tuning_process(case: FreshProcessCase) -> Result<serde_json::Value, String> {
    transport::run_libtest_child(module_path!(), "fresh_tuning_process_child", &case, &[])
}

#[derive(Clone)]
struct CoreAlias;

static CORE_ALIAS_CONSERVATIVE: CoreAlias = CoreAlias;

impl TuningSection for CoreAlias {
    const ID: SectionId = CoreTuning::ID;
    type Selectors = ();

    fn conservative() -> &'static Self {
        &CORE_ALIAS_CONSERVATIVE
    }

    fn selectors(&self) -> &Self::Selectors {
        &()
    }
}

fn profile_id(name: &str) -> ProfileId {
    ProfileId::parse(name).unwrap()
}

fn compiled(name: &str) -> CompiledProfileProvenance {
    CompiledProfileProvenance {
        artifact_id: profile_id(name),
    }
}

fn prepared_core(value: usize) -> PreparedEnvelope {
    let mut selectors = CoreSelectors::CONSERVATIVE.clone();
    selectors.gemm = selectors
        .gemm
        .with_panel_workspace_retention_bytes(Some(value));
    PreparedEnvelope::compiled(profile_id("process-test"), compiled("process-test"))
        .insert(CoreTuning::from_selectors(selectors))
        .unwrap()
        .build()
        .unwrap()
}

fn prepared_core_alias() -> PreparedEnvelope {
    PreparedEnvelope::compiled(profile_id("type-mismatch"), compiled("type-mismatch"))
        .insert(CoreAlias)
        .unwrap()
        .build()
        .unwrap()
}

#[track_caller]
fn first_core_access() -> gf2_core::tuning::ActiveSection<'static, CoreTuning> {
    tuning::active()
}

#[test]
fn access_before_install_freezes_and_reports_the_original_site() {
    let result = fresh_tuning_process(FreshProcessCase::FreezeBeforeInstall).unwrap();
    assert_eq!(result["resolution"], "frozen-before-install");
    assert_eq!(result["late_install"], "already-resolved");
    assert_eq!(result["same_site"], true);
    assert_eq!(result["cause"], "first-access");
}

#[test]
fn install_before_access_reports_installed_and_rejects_a_second_install() {
    let result = fresh_tuning_process(FreshProcessCase::InstallPresent).unwrap();
    assert_eq!(result["resolution"], "installed");
    assert_eq!(result["value"], 16);
    assert_eq!(result["late_install"], "already-resolved");
    assert_eq!(result["cause"], "installed");
}

#[test]
fn installed_envelope_missing_the_type_defaults_conservatively() {
    let result = fresh_tuning_process(FreshProcessCase::InstallMissing).unwrap();
    assert_eq!(result["resolution"], "defaulted-missing");
    assert_eq!(
        CoreTuning::CONSERVATIVE
            .gemm()
            .panel_workspace_retention_bytes(),
        None
    );
    assert!(result["value"].is_null());
}

#[test]
fn prepared_projection_is_read_only_and_does_not_freeze_installation() {
    let result = fresh_tuning_process(FreshProcessCase::ProjectionThenInstall).unwrap();
    assert_eq!(result["projected"], 31);
    assert_eq!(result["resolution"], "installed");
    assert_eq!(result["value"], 31);
}

#[test]
fn installed_id_and_type_mismatch_raises_the_typed_active_invariant() {
    let result = fresh_tuning_process(FreshProcessCase::ActiveTypeMismatch).unwrap();
    assert_eq!(result["panic"], "active-section-invariant");
    assert_eq!(result["section_id"], CoreTuning::ID.as_str());
}

#[test]
fn fresh_tuning_process_child() {
    let Some(case) = transport::child_case().expect("fresh-process protocol is valid") else {
        return;
    };
    let result = match case {
        FreshProcessCase::FreezeBeforeInstall => {
            let active = first_core_access();
            let SectionResolution::FrozenBeforeInstall {
                first_resolution, ..
            } = active.resolution
            else {
                panic!("pre-install access did not freeze");
            };
            let error = tuning::install(prepared_core(16)).unwrap_err();
            serde_json::json!({
                "resolution": "frozen-before-install",
                "late_install": "already-resolved",
                "same_site": error.first_resolution == first_resolution,
                "cause": match first_resolution.cause {
                    ResolutionCause::FirstAccess { .. } => "first-access",
                    ResolutionCause::Installed => "installed",
                }
            })
        }
        FreshProcessCase::InstallPresent => {
            tuning::install(prepared_core(16)).unwrap();
            let active = tuning::active();
            assert!(matches!(
                active.resolution,
                SectionResolution::Installed { .. }
            ));
            let error = tuning::install(prepared_core(17)).unwrap_err();
            serde_json::json!({
                "resolution": "installed",
                "value": active.gemm().panel_workspace_retention_bytes(),
                "late_install": "already-resolved",
                "cause": match error.first_resolution.cause {
                    ResolutionCause::Installed => "installed",
                    ResolutionCause::FirstAccess { .. } => "first-access",
                }
            })
        }
        FreshProcessCase::InstallMissing => {
            let prepared =
                PreparedEnvelope::compiled(profile_id("missing-test"), compiled("missing-test"))
                    .build()
                    .unwrap();
            tuning::install(prepared).unwrap();
            let active = tuning::active();
            assert!(matches!(
                active.resolution,
                SectionResolution::DefaultedMissing { .. }
            ));
            serde_json::json!({
                "resolution": "defaulted-missing",
                "value": active.gemm().panel_workspace_retention_bytes()
            })
        }
        FreshProcessCase::ProjectionThenInstall => {
            let prepared = prepared_core(31);
            let projected = prepared
                .section::<CoreTuning>()
                .unwrap()
                .unwrap()
                .section
                .gemm()
                .panel_workspace_retention_bytes();
            tuning::install(prepared).unwrap();
            let active = tuning::active();
            assert!(matches!(
                active.resolution,
                SectionResolution::Installed { .. }
            ));
            serde_json::json!({
                "projected": projected,
                "resolution": "installed",
                "value": active.gemm().panel_workspace_retention_bytes()
            })
        }
        FreshProcessCase::ActiveTypeMismatch => {
            tuning::install(prepared_core_alias()).unwrap();
            let panic = std::panic::catch_unwind(tuning::active)
                .expect_err("a mismatched installed entry must not produce a typed section");
            let invariant = panic
                .downcast_ref::<ActiveSectionInvariant>()
                .expect("active mismatch uses the typed invariant payload");
            serde_json::json!({
                "panic": "active-section-invariant",
                "section_id": invariant.section_id.as_str(),
            })
        }
    };
    transport::write_result_line(std::io::stdout(), &result).expect("structured result is written");
}
