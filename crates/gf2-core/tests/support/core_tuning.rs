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
