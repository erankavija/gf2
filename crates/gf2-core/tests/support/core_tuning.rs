#[cfg(feature = "tuning-profile")]
use gf2_core::tuning::{CanonicalValue, CoreTuningCodec, SectionCodec};
use gf2_core::tuning::{CompiledProfileProvenance, CoreTuning, PreparedEnvelope, ProfileId};

include!("fresh_case.rs");

#[allow(dead_code)]
#[cfg(feature = "tuning-profile")]
pub fn prepared_core_json(body: &str) -> Result<PreparedEnvelope, String> {
    let canonical: CanonicalValue = serde_json::from_str(body)
        .map_err(|error| format!("core selector body is not JSON: {error}"))?;
    let section = CoreTuningCodec::decode_body(canonical)
        .map_err(|error| format!("core selector body is invalid: {error}"))?;
    Ok(prepared_core(section))
}

pub fn prepared_core(section: CoreTuning) -> PreparedEnvelope {
    let id = ProfileId::parse("core-route-test").unwrap();
    PreparedEnvelope::compiled(id.clone(), CompiledProfileProvenance { artifact_id: id })
        .insert(section)
        .unwrap()
        .build()
        .unwrap()
}

#[allow(dead_code)]
#[cfg(all(feature = "parallel", feature = "tuning-profile"))]
pub fn install_serial_panel_batches() {
    let profile = prepared_core_json(
        r#"{"gemm":{"panel_parallel_batch_cap":1,"panel_parallel_min_vector_chunks":0,"panel_evaluation_min_operand_bytes":0}}"#,
    ).unwrap();
    gf2_core::tuning::install(profile).unwrap();
}

#[allow(dead_code)]
pub fn install_gf251_route(route: gf2_core::tuning::Gf251GemmRoute) {
    use gf2_core::tuning::{self, CoreSelectors};

    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.gemm = selectors.gemm.with_gf251_route(route);
    tuning::install(prepared_core(CoreTuning::from_selectors(selectors))).unwrap();
}
