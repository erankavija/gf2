#![cfg(feature = "tuning-profile")]

use gf2_core::tuning::{
    AssemblyProvenance, CanonicalValue, CompiledProfileProvenance, CoreSelectors, CoreTuning,
    CoreTuningCodec, GitRevision, HarnessSchema, MeasurementProvenance, PreparedEnvelope,
    ProfileError, ProfileId, ProfileRegistryBuilder, RegistryError, RepoRelPath, Rfc3339Utc,
    SectionCodec, SectionError, SectionId, Sha256, TuningSection, PROFILE_FORMAT_VERSION,
};
use sha2::{Digest, Sha256 as Sha256Hasher};

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
struct Alpha {
    value: u64,
}

static ALPHA_CONSERVATIVE: Alpha = Alpha { value: 7 };

impl TuningSection for Alpha {
    const ID: SectionId = SectionId::from_static("test/alpha");
    type Selectors = u64;

    fn conservative() -> &'static Self {
        &ALPHA_CONSERVATIVE
    }

    fn selectors(&self) -> &Self::Selectors {
        &self.value
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AlphaAlias(u64);

static ALPHA_ALIAS_CONSERVATIVE: AlphaAlias = AlphaAlias(31);

impl TuningSection for AlphaAlias {
    const ID: SectionId = Alpha::ID;
    type Selectors = u64;

    fn conservative() -> &'static Self {
        &ALPHA_ALIAS_CONSERVATIVE
    }

    fn selectors(&self) -> &Self::Selectors {
        &self.0
    }
}

struct AlphaAliasCodec;

impl SectionCodec<AlphaAlias> for AlphaAliasCodec {
    const SCHEMA_VERSION: u32 = 1;

    fn validate_measurement(value: &MeasurementProvenance) -> Result<(), SectionError> {
        match value {
            MeasurementProvenance::Inherited => Ok(()),
            MeasurementProvenance::Calibrated { harness_schema, .. } => Err(
                SectionError::unsupported_harness_found(harness_schema, "test-alpha-alias-v1"),
            ),
        }
    }

    fn decode_body(body: CanonicalValue) -> Result<AlphaAlias, SectionError> {
        body.deserialize().map(AlphaAlias)
    }

    fn encode_body(section: &AlphaAlias) -> Result<CanonicalValue, SectionError> {
        CanonicalValue::serialize(&section.0)
    }
}

struct AlphaCodec;

impl SectionCodec<Alpha> for AlphaCodec {
    const SCHEMA_VERSION: u32 = 1;

    fn validate_measurement(value: &MeasurementProvenance) -> Result<(), SectionError> {
        match value {
            MeasurementProvenance::Inherited => Ok(()),
            MeasurementProvenance::Calibrated { harness_schema, .. } => Err(
                SectionError::unsupported_harness_found(harness_schema, "test-alpha-v1"),
            ),
        }
    }

    fn decode_body(body: CanonicalValue) -> Result<Alpha, SectionError> {
        body.deserialize()
    }

    fn encode_body(section: &Alpha) -> Result<CanonicalValue, SectionError> {
        CanonicalValue::serialize(section)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
struct Beta {
    value: u64,
}

static BETA_CONSERVATIVE: Beta = Beta { value: 11 };

impl TuningSection for Beta {
    const ID: SectionId = SectionId::from_static("test/beta");
    type Selectors = u64;

    fn conservative() -> &'static Self {
        &BETA_CONSERVATIVE
    }

    fn selectors(&self) -> &Self::Selectors {
        &self.value
    }
}

struct BetaCodec;

impl SectionCodec<Beta> for BetaCodec {
    const SCHEMA_VERSION: u32 = 1;

    fn validate_measurement(value: &MeasurementProvenance) -> Result<(), SectionError> {
        match value {
            MeasurementProvenance::Inherited => Ok(()),
            MeasurementProvenance::Calibrated { harness_schema, .. } => Err(
                SectionError::unsupported_harness_found(harness_schema, "test-beta-v1"),
            ),
        }
    }

    fn decode_body(body: CanonicalValue) -> Result<Beta, SectionError> {
        body.deserialize()
    }

    fn encode_body(section: &Beta) -> Result<CanonicalValue, SectionError> {
        CanonicalValue::serialize(section)
    }
}

fn profile_id() -> ProfileId {
    ProfileId::parse("format-two-test").unwrap()
}

fn compiled_provenance() -> CompiledProfileProvenance {
    CompiledProfileProvenance {
        artifact_id: profile_id(),
    }
}

fn assembly() -> AssemblyProvenance {
    AssemblyProvenance {
        assembled_at: Rfc3339Utc::parse("2026-08-25T19:00:00Z").unwrap(),
        source_revision: gf2_core::tuning::GitRevision::parse(
            "0123456789abcdef0123456789abcdef01234567",
        )
        .unwrap(),
        source_dirty: false,
        tool: RepoRelPath::parse("crates/gf2-core/tests/tuning_envelope_v2.rs").unwrap(),
        tool_sha256: Sha256::parse(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        )
        .unwrap(),
    }
}

fn recompute_content_digest(json: &str) -> String {
    let mut document = json.trim_end_matches('\n').to_owned();
    let assembly = document
        .find(",\"assembly\":")
        .expect("the registry emits assembly before sections");
    let sections = document
        .find(",\"sections\":")
        .expect("the registry emits a sections object");
    let content = format!("{},{}", &document[..assembly], &document[sections + 1..]);
    let digest = format!("{:x}", Sha256Hasher::digest(content.as_bytes()));
    let digest_marker = "\"content_sha256\":\"";
    let digest_start = document
        .find(digest_marker)
        .expect("the registry emits an assembly digest")
        + digest_marker.len();
    document.replace_range(digest_start..digest_start + 64, &digest);
    document.push('\n');
    document
}

fn calibrated_core_measurement() -> MeasurementProvenance {
    MeasurementProvenance::Calibrated {
        measured_at: Rfc3339Utc::parse("2026-08-25T18:00:00Z").unwrap(),
        source_revision: GitRevision::parse("0123456789abcdef0123456789abcdef01234567").unwrap(),
        source_dirty: false,
        harness: RepoRelPath::parse("experiments/tuning-calibration/benches/core.rs").unwrap(),
        harness_schema: HarnessSchema::parse(CoreTuningCodec::HARNESS_SCHEMA).unwrap(),
        binary_sha256: Sha256::parse(
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        )
        .unwrap(),
        toolchain: "rustc 1.95.0".to_owned(),
        host: "test-host".to_owned(),
        cpu_model: "test-cpu".to_owned(),
        cpu_features: vec!["avx2".to_owned()],
        os_kernel: "Linux 6.test".to_owned(),
        governor: "performance".to_owned(),
        receipt: RepoRelPath::parse("experiments/tuning-calibration/benches/core.rs").unwrap(),
    }
}

#[test]
fn registration_and_insertion_order_do_not_change_canonical_bytes() {
    let alpha_beta = ProfileRegistryBuilder::new()
        .register::<Alpha, AlphaCodec>()
        .unwrap()
        .register::<Beta, BetaCodec>()
        .unwrap()
        .build()
        .unwrap();
    let beta_alpha = ProfileRegistryBuilder::new()
        .register::<Beta, BetaCodec>()
        .unwrap()
        .register::<Alpha, AlphaCodec>()
        .unwrap()
        .build()
        .unwrap();

    let first = PreparedEnvelope::compiled(profile_id(), compiled_provenance())
        .insert(Beta { value: 13 })
        .unwrap()
        .insert(Alpha { value: 17 })
        .unwrap()
        .build()
        .unwrap();
    let second = PreparedEnvelope::compiled(profile_id(), compiled_provenance())
        .insert(Alpha { value: 17 })
        .unwrap()
        .insert(Beta { value: 13 })
        .unwrap()
        .build()
        .unwrap();

    let first_json = alpha_beta.to_json(&first, &assembly()).unwrap();
    let second_json = beta_alpha.to_json(&second, &assembly()).unwrap();
    assert_eq!(first_json, second_json);
    assert!(first_json.ends_with('\n'));
    assert!(first_json.starts_with(&format!(
        "{{\"profile_format_version\":{PROFILE_FORMAT_VERSION},\"profile_id\":"
    )));

    let reopened = alpha_beta.from_json(&first_json).unwrap();
    assert_eq!(
        reopened.section::<Alpha>().unwrap().unwrap().section.value,
        17
    );
    assert_eq!(
        reopened.section::<Beta>().unwrap().unwrap().section.value,
        13
    );
}

#[test]
fn present_sections_are_strict_and_registered_but_absent_sections_are_valid() {
    let complete_registry = ProfileRegistryBuilder::new()
        .register::<Alpha, AlphaCodec>()
        .unwrap()
        .register::<Beta, BetaCodec>()
        .unwrap()
        .build()
        .unwrap();
    let alpha_registry = ProfileRegistryBuilder::new()
        .register::<Alpha, AlphaCodec>()
        .unwrap()
        .build()
        .unwrap();

    let owner = PreparedEnvelope::compiled(profile_id(), compiled_provenance())
        .insert(Alpha { value: 19 })
        .unwrap()
        .build()
        .unwrap();
    let owner_json = alpha_registry.to_json(&owner, &assembly()).unwrap();
    assert_eq!(
        complete_registry.to_json(&owner, &assembly()).unwrap(),
        owner_json,
        "an extra registered codec does not emit an absent section"
    );
    let reopened = complete_registry.from_json(&owner_json).unwrap();
    assert!(reopened.section::<Beta>().unwrap().is_none());

    let complete = PreparedEnvelope::compiled(profile_id(), compiled_provenance())
        .insert(Alpha { value: 19 })
        .unwrap()
        .insert(Beta { value: 23 })
        .unwrap()
        .build()
        .unwrap();
    let complete_json = complete_registry.to_json(&complete, &assembly()).unwrap();
    assert!(matches!(
        alpha_registry.from_json(&complete_json),
        Err(ProfileError::UnexpectedSection { .. })
    ));
}

#[test]
fn unsupported_envelope_versions_duplicate_keys_and_floats_are_rejected() {
    let registry = ProfileRegistryBuilder::new()
        .register::<Alpha, AlphaCodec>()
        .unwrap()
        .build()
        .unwrap();
    let prepared = PreparedEnvelope::compiled(profile_id(), compiled_provenance())
        .insert(Alpha { value: 29 })
        .unwrap()
        .build()
        .unwrap();
    let json = registry.to_json(&prepared, &assembly()).unwrap();

    for version in [1, 3, u32::MAX] {
        let changed = json.replacen(
            &format!("\"profile_format_version\":{PROFILE_FORMAT_VERSION}"),
            &format!("\"profile_format_version\":{version}"),
            1,
        );
        assert!(matches!(
            registry.from_json(&changed),
            Err(ProfileError::UnsupportedProfileFormatVersion { found, .. }) if found == version
        ));
    }

    let duplicate = json.replacen(
        "\"profile_id\":",
        "\"profile_id\":\"duplicate\",\"profile_id\":",
        1,
    );
    assert!(matches!(
        registry.from_json(&duplicate),
        Err(ProfileError::Malformed)
    ));

    let float = json.replacen("\"value\":29", "\"value\":29.0", 1);
    assert!(matches!(
        registry.from_json(&float),
        Err(ProfileError::Malformed)
    ));
}

#[test]
fn strict_loading_obeys_the_global_validation_phase_order() {
    let registry = ProfileRegistryBuilder::new()
        .register::<Alpha, AlphaCodec>()
        .unwrap()
        .build()
        .unwrap();
    let prepared = PreparedEnvelope::compiled(profile_id(), compiled_provenance())
        .insert(Alpha { value: 29 })
        .unwrap()
        .build()
        .unwrap();
    let json = registry.to_json(&prepared, &assembly()).unwrap();

    let unsupported_envelope = json
        .replacen(
            &format!("\"profile_format_version\":{PROFILE_FORMAT_VERSION}"),
            "\"profile_format_version\":3",
            1,
        )
        .replacen(
            "\"measurement\":{\"kind\":\"inherited\"}",
            "\"measurement\":false",
            1,
        );
    assert!(matches!(
        registry.from_json(&unsupported_envelope),
        Err(ProfileError::UnsupportedProfileFormatVersion {
            found: 3,
            supported: PROFILE_FORMAT_VERSION,
        })
    ));

    let invalid_assembly_and_bad_digest = json
        .replacen(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "not-a-sha256",
            1,
        )
        .replacen("\"value\":29", "\"value\":30", 1);
    assert!(matches!(
        registry.from_json(&invalid_assembly_and_bad_digest),
        Err(ProfileError::Malformed)
    ));

    let bad_digest_and_malformed_measurement = json.replacen(
        "\"measurement\":{\"kind\":\"inherited\"}",
        "\"measurement\":false",
        1,
    );
    assert!(matches!(
        registry.from_json(&bad_digest_and_malformed_measurement),
        Err(ProfileError::ContentDigestMismatch { .. })
    ));

    let unknown_id_and_malformed_measurement =
        recompute_content_digest(&json.replacen("test/alpha", "test/unknown", 1).replacen(
            "\"measurement\":{\"kind\":\"inherited\"}",
            "\"measurement\":false",
            1,
        ));
    let unknown_error = registry
        .from_json(&unknown_id_and_malformed_measurement)
        .expect_err("the unknown section must be rejected");
    assert!(
        matches!(
            &unknown_error,
            ProfileError::UnexpectedSection { id } if id == "test/unknown"
        ),
        "unexpected phase result: {unknown_error:?}"
    );

    let unsupported_section_and_malformed_payload = recompute_content_digest(
        &json
            .replacen("\"schema_version\":1", "\"schema_version\":2", 1)
            .replacen(
                "\"measurement\":{\"kind\":\"inherited\"}",
                "\"measurement\":false",
                1,
            )
            .replacen("\"selectors\":{\"value\":29}", "\"selectors\":null", 1),
    );
    assert!(matches!(
        registry.from_json(&unsupported_section_and_malformed_payload),
        Err(ProfileError::UnsupportedSectionSchemaVersion {
            id,
            found: 2,
            supported: AlphaCodec::SCHEMA_VERSION,
        }) if id == Alpha::ID.as_str()
    ));
}

#[test]
fn section_versions_are_checked_after_a_valid_content_digest() {
    let registry = ProfileRegistryBuilder::new()
        .register::<Alpha, AlphaCodec>()
        .unwrap()
        .build()
        .unwrap();
    let prepared = PreparedEnvelope::compiled(profile_id(), compiled_provenance())
        .insert(Alpha { value: 29 })
        .unwrap()
        .build()
        .unwrap();
    let json = registry.to_json(&prepared, &assembly()).unwrap();

    for version in [0, 2, u32::MAX] {
        let changed = json.replacen(
            &format!("\"schema_version\":{}", AlphaCodec::SCHEMA_VERSION),
            &format!("\"schema_version\":{version}"),
            1,
        );
        let changed = recompute_content_digest(&changed);
        assert!(matches!(
            registry.from_json(&changed),
            Err(ProfileError::UnsupportedSectionSchemaVersion {
                id,
                found,
                supported: AlphaCodec::SCHEMA_VERSION,
            }) if id == Alpha::ID.as_str() && found == version
        ));
    }
}

#[test]
fn selector_changes_without_reassembly_fail_the_content_digest() {
    let registry = ProfileRegistryBuilder::new()
        .register::<Alpha, AlphaCodec>()
        .unwrap()
        .build()
        .unwrap();
    let prepared = PreparedEnvelope::compiled(profile_id(), compiled_provenance())
        .insert(Alpha { value: 29 })
        .unwrap()
        .build()
        .unwrap();
    let json = registry.to_json(&prepared, &assembly()).unwrap();
    let changed = json.replacen("\"value\":29", "\"value\":30", 1);

    assert!(matches!(
        registry.from_json(&changed),
        Err(ProfileError::ContentDigestMismatch { .. })
    ));
}

#[test]
fn calibrated_core_format_two_accepts_current_harness_and_rejects_others() {
    assert_eq!(CoreTuningCodec::HARNESS_SCHEMA, "tuning-calibration-v4");
    let registry = core_registry();
    let measurement = calibrated_core_measurement();
    let prepared = PreparedEnvelope::compiled(profile_id(), compiled_provenance())
        .insert_measured::<CoreTuning, CoreTuningCodec>(
            CoreTuning::CONSERVATIVE,
            measurement.clone(),
        )
        .unwrap()
        .build()
        .unwrap();
    let json = registry.to_json(&prepared, &assembly()).unwrap();
    let reopened = registry.from_json(&json).unwrap();
    assert_eq!(
        reopened.section_ids().collect::<Vec<_>>(),
        [CoreTuning::ID.as_str()]
    );
    assert_eq!(
        reopened
            .section::<CoreTuning>()
            .unwrap()
            .unwrap()
            .measurement,
        &measurement
    );

    for rejected in [
        "tuning-calibration-v1",
        "tuning-calibration-v2",
        "tuning-calibration-v3",
        "unknown-core-harness-v9",
    ] {
        let changed = json.replacen(CoreTuningCodec::HARNESS_SCHEMA, rejected, 1);
        let changed = recompute_content_digest(&changed);
        assert!(matches!(
            registry.from_json(&changed),
            Err(ProfileError::UnsupportedHarnessSchema {
                id,
                found,
                supported: CoreTuningCodec::HARNESS_SCHEMA,
            }) if id == CoreTuning::ID.as_str() && found == rejected
        ));
    }
}

#[test]
fn synthetic_codecs_retain_the_actual_unsupported_harness_token() {
    let measurement = calibrated_core_measurement();
    assert!(matches!(
        AlphaCodec::validate_measurement(&measurement),
        Err(SectionError::UnsupportedHarnessSchema {
            found,
            supported: "test-alpha-v1",
        }) if found == CoreTuningCodec::HARNESS_SCHEMA
    ));
}

#[test]
fn duplicate_registry_and_prepared_identities_are_rejected() {
    assert!(ProfileRegistryBuilder::new().build().is_err());
    assert!(matches!(
        ProfileRegistryBuilder::new()
            .register::<Alpha, AlphaCodec>()
            .unwrap()
            .register::<Alpha, AlphaCodec>(),
        Err(RegistryError::DuplicateSectionType(_))
    ));
    assert!(matches!(
        ProfileRegistryBuilder::new()
            .register::<Alpha, AlphaCodec>()
            .unwrap()
            .register::<AlphaAlias, AlphaAliasCodec>(),
        Err(RegistryError::DuplicateSectionId(id)) if id == Alpha::ID.as_str()
    ));
    assert!(matches!(
        PreparedEnvelope::compiled(profile_id(), compiled_provenance())
            .insert(Alpha { value: 1 })
            .unwrap()
            .insert(Alpha { value: 2 }),
        Err(ProfileError::DuplicateSectionType { .. })
    ));
    assert!(matches!(
        PreparedEnvelope::compiled(profile_id(), compiled_provenance())
            .insert(Alpha { value: 1 })
            .unwrap()
            .insert(AlphaAlias(2)),
        Err(ProfileError::DuplicateSectionId { id }) if id == Alpha::ID.as_str()
    ));
}

#[test]
fn prepared_projection_checks_the_stable_id_and_rust_type_without_resolving() {
    let prepared = PreparedEnvelope::compiled(profile_id(), compiled_provenance())
        .insert(Alpha { value: 37 })
        .unwrap()
        .build()
        .unwrap();

    assert!(matches!(
        prepared.section::<AlphaAlias>(),
        Err(ProfileError::RegistryInvariant {
            id,
            expected_type: _,
            stored_type: _,
        }) if id == Alpha::ID.as_str()
    ));
    assert_eq!(
        prepared.section::<Alpha>().unwrap().unwrap().section.value,
        37
    );
}

#[test]
fn registry_encoding_reports_an_id_type_mismatch_without_panicking() {
    let registry = ProfileRegistryBuilder::new()
        .register::<Alpha, AlphaCodec>()
        .unwrap()
        .build()
        .unwrap();
    let prepared = PreparedEnvelope::compiled(profile_id(), compiled_provenance())
        .insert(AlphaAlias(41))
        .unwrap()
        .build()
        .unwrap();

    assert!(matches!(
        registry.to_json(&prepared, &assembly()),
        Err(ProfileError::RegistryInvariant {
            id,
            expected_type: _,
            stored_type: _,
        }) if id == Alpha::ID.as_str()
    ));
}

#[test]
fn a_strict_empty_envelope_is_valid_and_projects_every_type_as_absent() {
    let registry = ProfileRegistryBuilder::new()
        .register::<Alpha, AlphaCodec>()
        .unwrap()
        .build()
        .unwrap();
    let empty = PreparedEnvelope::compiled(profile_id(), compiled_provenance())
        .build()
        .unwrap();
    let json = registry.to_json(&empty, &assembly()).unwrap();
    let reopened = registry.from_json(&json).unwrap();

    assert_eq!(reopened.section_ids().count(), 0);
    assert!(reopened.section::<Alpha>().unwrap().is_none());
}

fn core_registry() -> gf2_core::tuning::ProfileRegistry {
    ProfileRegistryBuilder::new()
        .register::<CoreTuning, CoreTuningCodec>()
        .unwrap()
        .build()
        .unwrap()
}

fn core_envelope(section: CoreTuning) -> PreparedEnvelope {
    PreparedEnvelope::compiled(profile_id(), compiled_provenance())
        .insert(section)
        .unwrap()
        .build()
        .unwrap()
}

#[test]
fn core_omission_is_encoding_state_but_not_dispatch_state() {
    let omitted = CoreTuningCodec::decode_body(
        CanonicalValue::serialize(&std::collections::BTreeMap::<String, u64>::new()).unwrap(),
    )
    .unwrap();
    let explicit_default: CanonicalValue = serde_json::from_str(&format!(
        "{{\"bit_matrix\":{{\"transpose_simple_max_blocks\":{}}}}}",
        CoreTuning::CONSERVATIVE
            .bit_matrix()
            .transpose_simple_max_blocks()
    ))
    .unwrap();
    let explicit = CoreTuningCodec::decode_body(explicit_default).unwrap();

    assert_eq!(omitted.selectors(), explicit.selectors());
    assert_ne!(omitted, explicit);
    assert_ne!(format!("{omitted:?}"), format!("{explicit:?}"));

    let omitted_json = core_registry()
        .to_json(&core_envelope(omitted), &assembly())
        .unwrap();
    let explicit_json = core_registry()
        .to_json(&core_envelope(explicit), &assembly())
        .unwrap();
    assert_ne!(omitted_json, explicit_json);
    assert!(omitted_json.contains("\"selectors\":{}"));
    assert!(explicit_json.contains("\"bit_matrix\":{\"transpose_simple_max_blocks\":"));

    let reopened = core_registry().from_json(&omitted_json).unwrap();
    assert_eq!(
        core_registry().to_json(&reopened, &assembly()).unwrap(),
        omitted_json
    );
}

#[test]
fn programmatic_core_conservative_encoding_declares_the_canonical_inventory() {
    let section = CoreTuning::from_selectors(CoreSelectors::CONSERVATIVE);
    let json = core_registry()
        .to_json(&core_envelope(section), &assembly())
        .unwrap();
    let wire: serde_json::Value = serde_json::from_str(&json).unwrap();
    let sections = wire["sections"].as_object().unwrap();
    assert_eq!(sections.len(), 1);
    let selectors = sections["gf2-core/selectors"]["selectors"]
        .as_object()
        .unwrap();
    assert_eq!(selectors["extension_field"]["log_table_bytes"], 0);
    assert_eq!(selectors["extension_field"]["max_panel_base_products"], 3);
    let owner: serde_json::Value =
        serde_json::from_str(include_str!("../data/tuning-profiles/conservative.json")).unwrap();
    assert_eq!(
        selectors["extension_field"]["fixed_sparse_matvec_coordinates"],
        1
    );
    let mut canonical = selectors.clone();
    canonical["extension_field"]
        .as_object_mut()
        .unwrap()
        .remove("fixed_sparse_matvec_coordinates");
    assert_eq!(
        selectors["extension_field"]["fixed_sparse_matmat_decode"],
        1
    );
    canonical["extension_field"]
        .as_object_mut()
        .unwrap()
        .remove("fixed_sparse_matmat_decode");
    assert_eq!(selectors["extension_field"]["sparse_convolution"], 1);
    canonical["extension_field"]
        .as_object_mut()
        .unwrap()
        .remove("sparse_convolution");
    assert_eq!(selectors["extension_field"]["tower_flat_route"], 0);
    canonical["extension_field"]
        .as_object_mut()
        .unwrap()
        .remove("tower_flat_route");
    assert_eq!(selectors["extension_field"]["sparse_matmul_route"], 0);
    canonical["extension_field"]
        .as_object_mut()
        .unwrap()
        .remove("sparse_matmul_route");
    assert_eq!(
        &canonical,
        owner["sections"]["gf2-core/selectors"]["selectors"]
            .as_object()
            .unwrap()
    );
    assert_eq!(selectors["gemm"]["panel_parallel_min_products"], 2);
}

#[test]
fn extension_field_selectors_round_trip_independently() {
    for (json, budget, limit, fixed_matvec, fixed_matmat) in [
        (
            r#"{"extension_field":{"log_table_bytes":4358}}"#,
            4358,
            3,
            true,
            true,
        ),
        (
            r#"{"extension_field":{"max_panel_base_products":0}}"#,
            CoreTuning::CONSERVATIVE.extension_field().log_table_bytes(),
            0,
            true,
            true,
        ),
        (
            r#"{"extension_field":{"fixed_sparse_matvec_coordinates":0}}"#,
            CoreTuning::CONSERVATIVE.extension_field().log_table_bytes(),
            3,
            false,
            true,
        ),
        (
            r#"{"extension_field":{"fixed_sparse_matvec_coordinates":1}}"#,
            CoreTuning::CONSERVATIVE.extension_field().log_table_bytes(),
            3,
            true,
            true,
        ),
        (
            r#"{"extension_field":{"fixed_sparse_matmat_decode":0}}"#,
            CoreTuning::CONSERVATIVE.extension_field().log_table_bytes(),
            3,
            true,
            false,
        ),
        (
            r#"{"extension_field":{"fixed_sparse_matmat_decode":1}}"#,
            CoreTuning::CONSERVATIVE.extension_field().log_table_bytes(),
            3,
            true,
            true,
        ),
    ] {
        let body: CanonicalValue = serde_json::from_str(json).unwrap();
        let section = CoreTuningCodec::decode_body(body.clone()).unwrap();
        assert_eq!(section.extension_field().log_table_bytes(), budget);
        assert_eq!(section.extension_field().max_panel_base_products(), limit);
        assert_eq!(
            section.extension_field().fixed_sparse_matvec_coordinates(),
            fixed_matvec
        );
        assert_eq!(
            section.extension_field().fixed_sparse_matmat_decode(),
            fixed_matmat
        );
        assert_eq!(CoreTuningCodec::encode_body(&section).unwrap(), body);
    }
    let invalid =
        serde_json::from_str(r#"{"extension_field":{"fixed_sparse_matvec_coordinates":2}}"#)
            .unwrap();
    assert!(matches!(
        CoreTuningCodec::decode_body(invalid),
        Err(SectionError::SelectorOutOfRange {
            family: "extension_field",
            field: "fixed_sparse_matvec_coordinates",
            value: 2,
        })
    ));
    let invalid =
        serde_json::from_str(r#"{"extension_field":{"fixed_sparse_matmat_decode":2}}"#).unwrap();
    assert!(matches!(
        CoreTuningCodec::decode_body(invalid),
        Err(SectionError::SelectorOutOfRange {
            family: "extension_field",
            field: "fixed_sparse_matmat_decode",
            value: 2,
        })
    ));
}

#[test]
fn sparse_convolution_presence_round_trips() {
    for (fields, enabled) in [
        (serde_json::json!({}), true),
        (serde_json::json!({"sparse_convolution": 0}), false),
        (serde_json::json!({"sparse_convolution": 1}), true),
    ] {
        let body: CanonicalValue =
            serde_json::from_value(serde_json::json!({"extension_field": fields})).unwrap();
        let section = CoreTuningCodec::decode_body(body.clone()).unwrap();
        assert_eq!(
            section.extension_field(),
            &CoreSelectors::CONSERVATIVE
                .extension_field
                .with_sparse_convolution(enabled)
        );
        assert_eq!(CoreTuningCodec::encode_body(&section).unwrap(), body);
    }
    let body = serde_json::from_str(r#"{"extension_field":{"sparse_convolution":2}}"#).unwrap();
    assert!(matches!(
        CoreTuningCodec::decode_body(body),
        Err(SectionError::SelectorOutOfRange {
            family: "extension_field",
            field: "sparse_convolution",
            value: 2,
        })
    ));
}

#[test]
fn tower_presentation_profile_round_trip() {
    use gf2_core::tuning::TowerFlatRoute;
    for route in [
        TowerFlatRoute::Auto,
        TowerFlatRoute::Native,
        TowerFlatRoute::Flat,
    ] {
        let json = serde_json::json!({"extension_field":{"tower_flat_route":route as u64}});
        let body: CanonicalValue = serde_json::from_value(json).unwrap();
        let section = CoreTuningCodec::decode_body(body.clone()).unwrap();
        assert_eq!(
            section.extension_field(),
            &CoreSelectors::CONSERVATIVE
                .extension_field
                .with_tower_flat_route(route)
        );
        assert_eq!(CoreTuningCodec::encode_body(&section).unwrap(), body);
    }
    let invalid = serde_json::json!({"extension_field":{"tower_flat_route":3}});
    assert!(matches!(
        CoreTuningCodec::decode_body(serde_json::from_value(invalid).unwrap()),
        Err(SectionError::SelectorOutOfRange {
            field: "tower_flat_route",
            ..
        })
    ));
}

#[test]
fn sparse_matmul_route_round_trips_by_discriminant() {
    use gf2_core::tuning::SparseMatmulRoute;
    let budget = CoreTuning::CONSERVATIVE.extension_field().log_table_bytes();
    for (json, route) in [
        (
            r#"{"extension_field":{"sparse_matmul_route":0}}"#,
            SparseMatmulRoute::Auto,
        ),
        (
            r#"{"extension_field":{"sparse_matmul_route":1}}"#,
            SparseMatmulRoute::Generic,
        ),
        (
            r#"{"extension_field":{"sparse_matmul_route":2}}"#,
            SparseMatmulRoute::Table,
        ),
    ] {
        let body: CanonicalValue = serde_json::from_str(json).unwrap();
        let section = CoreTuningCodec::decode_body(body.clone()).unwrap();
        assert_eq!(section.extension_field().sparse_matmul_route(), route);
        assert_eq!(section.extension_field().log_table_bytes(), budget);
        assert!(section.extension_field().fixed_sparse_matmat_decode());
        assert_eq!(CoreTuningCodec::encode_body(&section).unwrap(), body);
    }
    let invalid: CanonicalValue =
        serde_json::from_str(r#"{"extension_field":{"sparse_matmul_route":3}}"#).unwrap();
    assert!(matches!(
        CoreTuningCodec::decode_body(invalid),
        Err(SectionError::SelectorOutOfRange {
            family: "extension_field",
            field: "sparse_matmul_route",
            value: 3,
        })
    ));
}

#[test]
fn montgomery_overrides_round_trip_and_older_profiles_use_structural_defaults() {
    use gf2_core::tuning::{ExactTile, MontgomeryGemm, MontgomeryGemmRoute};
    for (json, expected) in [
        (
            r#"{"gemm":{"winograd_min_dim":32}}"#,
            MontgomeryGemm::default(),
        ),
        (
            r#"{"gemm":{"montgomery_route":1}}"#,
            MontgomeryGemm {
                route: MontgomeryGemmRoute::Integer,
                ..Default::default()
            },
        ),
        (
            r#"{"gemm":{"montgomery_route":2,"montgomery_tile":1,"montgomery_min_operand_bytes":4096,"montgomery_digit_width":21,"montgomery_panel_group":3}}"#,
            MontgomeryGemm {
                route: MontgomeryGemmRoute::Digits,
                tile: ExactTile::OneByFour,
                min_operand_bytes: 4096.try_into().ok(),
                digit_width: 21.try_into().ok(),
                panel_group: 3.try_into().ok(),
            },
        ),
    ] {
        let body: CanonicalValue = serde_json::from_str(json).unwrap();
        let section = CoreTuningCodec::decode_body(body.clone()).unwrap();
        assert_eq!(section.gemm().montgomery(), expected);
        assert_eq!(CoreTuningCodec::encode_body(&section).unwrap(), body);
    }
}

#[test]
fn skinny_output_overrides_round_trip_and_omission_uses_structural_defaults() {
    use gf2_core::tuning::{SkinnyOutputGemm, SkinnyOutputRoute};
    use std::num::NonZeroUsize;

    let all_limits = SkinnyOutputGemm {
        route: SkinnyOutputRoute::ForceSkinny,
        min_rows: NonZeroUsize::new(64),
        min_inner: NonZeroUsize::new(128),
        min_cols: NonZeroUsize::new(4),
        max_cols: NonZeroUsize::new(16),
        max_bytes: NonZeroUsize::new(4096),
        slab_bytes: NonZeroUsize::new(512),
    };
    let slab_only = SkinnyOutputGemm {
        slab_bytes: all_limits.slab_bytes,
        ..SkinnyOutputGemm::default()
    };
    const ALL_LIMITS: &str = r#"{"gemm":{"skinny_output_route":2,"skinny_output_min_rows":64,"skinny_output_min_inner":128,"skinny_output_min_cols":4,"skinny_output_max_cols":16,"skinny_output_max_bytes":4096,"skinny_output_slab_bytes":512}}"#;
    const ALL_ZERO: &str = r#"{"gemm":{"skinny_output_route":0,"skinny_output_min_rows":0,"skinny_output_min_inner":0,"skinny_output_min_cols":0,"skinny_output_max_cols":0,"skinny_output_max_bytes":0,"skinny_output_slab_bytes":0}}"#;
    for (json, expected, canonical) in [
        (
            r#"{"gemm":{"winograd_min_dim":32}}"#,
            SkinnyOutputGemm::default(),
            r#"{"gemm":{"winograd_min_dim":32}}"#,
        ),
        (ALL_ZERO, SkinnyOutputGemm::default(), ALL_ZERO),
        (
            r#"{"gemm":{"skinny_output_max_cols":0}}"#,
            SkinnyOutputGemm::default(),
            ALL_ZERO,
        ),
        (
            r#"{"gemm":{"skinny_output_slab_bytes":0}}"#,
            SkinnyOutputGemm::default(),
            ALL_ZERO,
        ),
        (
            r#"{"gemm":{"skinny_output_slab_bytes":512}}"#,
            slab_only,
            r#"{"gemm":{"skinny_output_route":0,"skinny_output_min_rows":0,"skinny_output_min_inner":0,"skinny_output_min_cols":0,"skinny_output_max_cols":0,"skinny_output_max_bytes":0,"skinny_output_slab_bytes":512}}"#,
        ),
        (
            r#"{"gemm":{"skinny_output_min_inner":128}}"#,
            SkinnyOutputGemm {
                min_inner: all_limits.min_inner,
                ..SkinnyOutputGemm::default()
            },
            r#"{"gemm":{"skinny_output_route":0,"skinny_output_min_rows":0,"skinny_output_min_inner":128,"skinny_output_min_cols":0,"skinny_output_max_cols":0,"skinny_output_max_bytes":0,"skinny_output_slab_bytes":0}}"#,
        ),
        (
            r#"{"gemm":{"skinny_output_route":1,"skinny_output_min_rows":64}}"#,
            SkinnyOutputGemm {
                route: SkinnyOutputRoute::Baseline,
                min_rows: all_limits.min_rows,
                ..SkinnyOutputGemm::default()
            },
            r#"{"gemm":{"skinny_output_route":1,"skinny_output_min_rows":64,"skinny_output_min_inner":0,"skinny_output_min_cols":0,"skinny_output_max_cols":0,"skinny_output_max_bytes":0,"skinny_output_slab_bytes":0}}"#,
        ),
        (ALL_LIMITS, all_limits, ALL_LIMITS),
    ] {
        let canonical: CanonicalValue = serde_json::from_str(canonical).unwrap();
        let section = CoreTuningCodec::decode_body(serde_json::from_str(json).unwrap()).unwrap();
        assert_eq!(section.gemm().skinny_output(), expected);
        assert_eq!(CoreTuningCodec::encode_body(&section).unwrap(), canonical);
        assert_eq!(CoreTuningCodec::decode_body(canonical).unwrap(), section);
    }

    for options in [all_limits, slab_only] {
        let mut selectors = CoreSelectors::CONSERVATIVE;
        selectors.gemm = selectors.gemm.with_skinny_output(options);
        let section = CoreTuning::from_selectors(selectors);
        let body = CoreTuningCodec::encode_body(&section).unwrap();
        assert_eq!(CoreTuningCodec::decode_body(body).unwrap(), section);
    }

    let invalid = serde_json::from_str(r#"{"gemm":{"skinny_output_route":3}}"#).unwrap();
    assert!(matches!(
        CoreTuningCodec::decode_body(invalid),
        Err(SectionError::SelectorOutOfRange {
            family: "gemm",
            field: "skinny_output_route",
            value: 3,
        })
    ));
    for json in [
        r#"{"gemm":{"skinny_output_route":null}}"#,
        r#"{"gemm":{"skinny_output_max_bytes":null}}"#,
        r#"{"gemm":{"skinny_output_slab_bytes":null}}"#,
        r#"{"gemm":{"skinny_output_slab_bytes":-1}}"#,
        r#"{"gemm":{"skinny_output_min_cols":-1}}"#,
        r#"{"gemm":{"skinny_output_min_rows":"64"}}"#,
        r#"{"gemm":{"skinny_output_max_rows":8}}"#,
        r#"{"gemm":{"skinny_output":{"route":0}}}"#,
    ] {
        assert!(matches!(
            CoreTuningCodec::decode_body(serde_json::from_str(json).unwrap()),
            Err(SectionError::InvalidBody(_))
        ));
    }
}

#[test]
fn gf251_gemm_route_round_trips_as_an_optional_selector() {
    use gf2_core::tuning::Gf251GemmRoute;

    for (json, route) in [
        (r#"{"gemm":{"winograd_min_dim":32}}"#, Gf251GemmRoute::Auto),
        (r#"{"gemm":{"gf251_route":0}}"#, Gf251GemmRoute::Auto),
        (r#"{"gemm":{"gf251_route":1}}"#, Gf251GemmRoute::F32Cascade),
        (
            r#"{"gemm":{"gf251_route":2}}"#,
            Gf251GemmRoute::IntegerPanel,
        ),
        (
            r#"{"gemm":{"gf251_route":3}}"#,
            Gf251GemmRoute::ByteLaneBaseline,
        ),
    ] {
        let body: CanonicalValue = serde_json::from_str(json).unwrap();
        let section = CoreTuningCodec::decode_body(body.clone()).unwrap();
        assert_eq!(section.gemm().gf251_route(), route);
        assert_eq!(CoreTuningCodec::encode_body(&section).unwrap(), body);

        let mut selectors = CoreSelectors::CONSERVATIVE;
        selectors.gemm = selectors.gemm.with_gf251_route(route);
        let programmatic = CoreTuning::from_selectors(selectors);
        let encoded = CoreTuningCodec::encode_body(&programmatic).unwrap();
        assert_eq!(CoreTuningCodec::decode_body(encoded).unwrap(), programmatic);
    }

    let invalid = serde_json::from_str(r#"{"gemm":{"gf251_route":4}}"#).unwrap();
    assert!(matches!(
        CoreTuningCodec::decode_body(invalid),
        Err(SectionError::SelectorOutOfRange {
            family: "gemm",
            field: "gf251_route",
            value: 4,
        })
    ));
}

#[test]
fn byte_prime_register_block_preserves_explicit_and_omitted_values() {
    for (json, enabled) in [
        (r#"{"gemm":{}}"#, false),
        (r#"{"gemm":{"byte_prime_register_block":false}}"#, false),
        (r#"{"gemm":{"byte_prime_register_block":true}}"#, true),
    ] {
        let body: CanonicalValue = serde_json::from_str(json).unwrap();
        let section = CoreTuningCodec::decode_body(body.clone()).unwrap();
        let mut expected = CoreSelectors::CONSERVATIVE;
        expected.gemm = expected.gemm.with_byte_prime_register_block(enabled);
        assert_eq!(section.selectors(), &expected);
        assert_eq!(CoreTuningCodec::encode_body(&section).unwrap(), body);
    }
}

#[test]
fn core_codec_rejects_compiled_choices_as_profile_keys() {
    for body in [
        r#"{"bit_matrix":{"matvec_simd_min_words":8}}"#,
        r#"{"field_vec":{"dot_chunk_len":256}}"#,
        r#"{"field_vec":{}}"#,
        r#"{"gemm":{"row_tile":32}}"#,
        r#"{"gemm":{"col_tile":64}}"#,
    ] {
        let value: CanonicalValue = serde_json::from_str(body).unwrap();
        assert!(
            matches!(
                CoreTuningCodec::decode_body(value),
                Err(SectionError::InvalidBody(_))
            ),
            "{body}"
        );
    }
}

#[test]
fn m31_gemm_row_grain_round_trips_and_rejects_zero() {
    let body = |rows| {
        serde_json::from_value(serde_json::json!({"gemm": {"m31_gemm_row_grain": rows}})).unwrap()
    };
    let input: CanonicalValue = body(3);
    let section = CoreTuningCodec::decode_body(input.clone()).unwrap();
    assert_eq!(CoreTuningCodec::encode_body(&section).unwrap(), input);
    assert!(matches!(
        CoreTuningCodec::decode_body(body(0)),
        Err(SectionError::SelectorOutOfRange {
            family: "gemm",
            field: "m31_gemm_row_grain",
            value: 0
        })
    ));
}

#[test]
fn gf256_gemm_overrides_preserve_partial_profiles_and_reject_zero() {
    use std::num::NonZeroUsize;

    for (name, value, expected) in [
        ("gf256_gemm_row_grain", 3, [Some(3), None, None]),
        ("gf256_gemm_padding_lines", 5, [None, Some(5), None]),
        ("sliced_karatsuba_min_order", 64, [None, None, Some(64)]),
    ] {
        let body =
            |value| serde_json::from_value(serde_json::json!({"gemm": { (name): value }})).unwrap();
        let input: CanonicalValue = body(value);
        let section = CoreTuningCodec::decode_body(input.clone()).unwrap();
        let gemm = section.gemm();
        assert_eq!(
            [
                gemm.gf256_gemm_row_grain(),
                gemm.gf256_gemm_padding_lines(),
                gemm.sliced_karatsuba_min_order(),
            ],
            expected.map(|value| value.and_then(NonZeroUsize::new))
        );
        assert_eq!(CoreTuningCodec::encode_body(&section).unwrap(), input);
        assert!(matches!(
            CoreTuningCodec::decode_body(body(0)),
            Err(SectionError::SelectorOutOfRange { family: "gemm", field, value: 0 }) if field == name
        ));
    }

    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.gemm = selectors
        .gemm
        .with_gf256_gemm_row_grain(NonZeroUsize::new(3))
        .with_gf256_gemm_padding_lines(NonZeroUsize::new(5))
        .with_sliced_karatsuba_min_order(NonZeroUsize::new(usize::MAX));
    let section = CoreTuning::from_selectors(selectors);
    let encoded = CoreTuningCodec::encode_body(&section).unwrap();
    assert_eq!(CoreTuningCodec::decode_body(encoded).unwrap(), section);
}

#[test]
fn panel_gemm_selectors_round_trip_independently() {
    use std::num::NonZeroUsize;

    for (json, cap, grain, operand_bytes, retention, transpose, signed) in [
        (r#"{"gemm":{}}"#, None, None, None, None, None, true),
        (
            r#"{"gemm":{"panel_parallel_batch_cap":1}}"#,
            Some(1),
            None,
            None,
            None,
            None,
            true,
        ),
        (
            r#"{"gemm":{"panel_parallel_min_vector_chunks":0}}"#,
            None,
            Some(0),
            None,
            None,
            None,
            true,
        ),
        (
            r#"{"gemm":{"panel_evaluation_min_operand_bytes":0}}"#,
            None,
            None,
            Some(0),
            None,
            None,
            true,
        ),
        (
            r#"{"gemm":{"panel_workspace_retention_bytes":0}}"#,
            None,
            None,
            None,
            Some(0),
            None,
            true,
        ),
        (
            r#"{"gemm":{"transpose_tile_bytes":0}}"#,
            None,
            None,
            None,
            None,
            Some(0),
            true,
        ),
        (
            r#"{"gemm":{"panel_signed_owned_finish":false}}"#,
            None,
            None,
            None,
            None,
            None,
            false,
        ),
        (
            r#"{"gemm":{"panel_signed_owned_finish":true}}"#,
            None,
            None,
            None,
            None,
            None,
            true,
        ),
    ] {
        let body: CanonicalValue = serde_json::from_str(json).unwrap();
        let section = CoreTuningCodec::decode_body(body.clone()).unwrap();
        let selectors = section.gemm();
        assert_eq!(
            selectors.panel_parallel_batch_cap(),
            cap.and_then(NonZeroUsize::new)
        );
        assert_eq!(selectors.panel_parallel_min_vector_chunks(), grain);
        assert_eq!(
            selectors.panel_evaluation_min_operand_bytes(),
            operand_bytes
        );
        assert_eq!(selectors.panel_workspace_retention_bytes(), retention);
        assert_eq!(selectors.transpose_tile_bytes(), transpose);
        assert_eq!(selectors.panel_signed_owned_finish(), signed);
        assert_eq!(CoreTuningCodec::encode_body(&section).unwrap(), body);
    }

    for bytes in [1, 7, usize::MAX] {
        let mut selectors = CoreTuning::CONSERVATIVE.selectors().clone();
        selectors.gemm = selectors
            .gemm
            .with_gf256_gemm_row_grain(NonZeroUsize::new(bytes))
            .with_gf256_gemm_padding_lines(NonZeroUsize::new(2))
            .with_panel_parallel_batch_cap(NonZeroUsize::new(4))
            .with_panel_parallel_min_vector_chunks(Some(0))
            .with_panel_evaluation_min_operand_bytes(Some(65))
            .with_panel_workspace_retention_bytes(Some(4096))
            .with_transpose_tile_bytes(Some(bytes))
            .with_panel_signed_owned_finish(false);
        let section = CoreTuning::from_selectors(selectors);
        let body = CoreTuningCodec::encode_body(&section).unwrap();
        assert_eq!(CoreTuningCodec::decode_body(body).unwrap(), section);
    }

    let zero_cap = serde_json::from_str(r#"{"gemm":{"panel_parallel_batch_cap":0}}"#).unwrap();
    assert!(matches!(
        CoreTuningCodec::decode_body(zero_cap),
        Err(SectionError::SelectorOutOfRange {
            family: "gemm",
            field: "panel_parallel_batch_cap",
            value: 0
        })
    ));
}

#[test]
fn tuning_byte_row_panel_cols_round_trip() {
    use std::num::NonZeroUsize;

    for (json, cols) in [
        (r#"{"gemm":{}}"#, None),
        (
            r#"{"gemm":{"byte_row_panel_cols":13}}"#,
            NonZeroUsize::new(13),
        ),
    ] {
        let body: CanonicalValue = serde_json::from_str(json).unwrap();
        let section = CoreTuningCodec::decode_body(body.clone()).unwrap();
        assert_eq!(section.gemm().byte_row_panel_cols(), cols);
        assert_eq!(CoreTuningCodec::encode_body(&section).unwrap(), body);

        let mut selectors = CoreSelectors::CONSERVATIVE;
        selectors.gemm = selectors.gemm.with_byte_row_panel_cols(cols);
        let section = CoreTuning::from_selectors(selectors);
        let body = CoreTuningCodec::encode_body(&section).unwrap();
        assert_eq!(CoreTuningCodec::decode_body(body).unwrap(), section);
    }

    let zero = serde_json::from_str(r#"{"gemm":{"byte_row_panel_cols":0}}"#).unwrap();
    assert!(matches!(
        CoreTuningCodec::decode_body(zero),
        Err(SectionError::SelectorOutOfRange {
            family: "gemm",
            field: "byte_row_panel_cols",
            value: 0,
        })
    ));
}

#[test]
fn tuning_m4rm_geometry_round_trips_independently() {
    for (key, value) in [("table_width", 8), ("table_count", 3), ("row_block", 33)] {
        let json = |value| {
            serde_json::from_str::<CanonicalValue>(&format!(r#"{{"m4rm":{{"{key}":{value}}}}}"#))
                .unwrap()
        };
        let body = json(value);
        let section = CoreTuningCodec::decode_body(body.clone()).unwrap();
        assert_eq!(CoreTuningCodec::encode_body(&section).unwrap(), body);
        assert!(CoreTuningCodec::decode_body(json(0)).is_err());
        if key != "row_block" {
            assert!(CoreTuningCodec::decode_body(json(9)).is_err());
        }
    }
}

#[test]
fn tuning_m4rm_parallel_threshold_round_trips_independently() {
    use std::num::NonZeroUsize;

    let body: CanonicalValue =
        serde_json::from_str(r#"{"m4rm":{"parallel_min_worker_bytes":4096}}"#).unwrap();
    let section = CoreTuningCodec::decode_body(body.clone()).unwrap();
    assert_eq!(
        section.m4rm().parallel_min_worker_bytes(),
        NonZeroUsize::new(4096)
    );
    assert_eq!(CoreTuningCodec::encode_body(&section).unwrap(), body);

    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.m4rm = selectors
        .m4rm
        .with_parallel_min_worker_bytes(NonZeroUsize::new(1));
    let section = CoreTuning::from_selectors(selectors);
    let encoded = CoreTuningCodec::encode_body(&section).unwrap();
    assert_eq!(CoreTuningCodec::decode_body(encoded).unwrap(), section);

    let zero = serde_json::from_str(r#"{"m4rm":{"parallel_min_worker_bytes":0}}"#).unwrap();
    assert!(matches!(
        CoreTuningCodec::decode_body(zero),
        Err(SectionError::SelectorOutOfRange {
            family: "m4rm",
            field: "parallel_min_worker_bytes",
            value: 0
        })
    ));
}

#[test]
fn tuning_block_krylov_width_round_trips_independently() {
    let conservative = CoreTuning::CONSERVATIVE.charpoly();
    for (json, width, kg_min_dim) in [
        (r#"{"charpoly":{"keller_gehrig_min_dim":2}}"#, 0, 2),
        (
            r#"{"charpoly":{"block_krylov_width":0}}"#,
            0,
            conservative.keller_gehrig_min_dim(),
        ),
        (
            r#"{"charpoly":{"block_krylov_width":1,"keller_gehrig_min_dim":2}}"#,
            1,
            2,
        ),
        (
            r#"{"charpoly":{"block_krylov_width":24},"gemm":{}}"#,
            24,
            conservative.keller_gehrig_min_dim(),
        ),
    ] {
        let body: CanonicalValue = serde_json::from_str(json).unwrap();
        let section = CoreTuningCodec::decode_body(body.clone()).unwrap();
        let charpoly = section.charpoly();
        assert_eq!(charpoly.block_krylov_width(), width);
        assert_eq!(charpoly.keller_gehrig_min_dim(), kg_min_dim);
        assert_eq!(
            charpoly.minpoly_early_stop_bits(),
            conservative.minpoly_early_stop_bits()
        );
        assert_eq!(CoreTuningCodec::encode_body(&section).unwrap(), body);
    }
}

#[test]
fn core_codec_rejects_null_instead_of_treating_it_as_omission() {
    for malformed in [
        r#"{"charpoly":{"block_krylov_width":null}}"#,
        r#"{"extension_field":{"fixed_sparse_matvec_coordinates":null}}"#,
        r#"{"extension_field":{"fixed_sparse_matmat_decode":null}}"#,
        r#"{"extension_field":{"sparse_matmul_route":null}}"#,
        r#"{"m4rm":{"parallel_min_worker_bytes":null}}"#,
        r#"{"bit_backend":null}"#,
        r#"{"bit_backend":{"simd_min_words":null}}"#,
    ] {
        let value: CanonicalValue = serde_json::from_str(malformed).unwrap();
        assert!(matches!(
            CoreTuningCodec::decode_body(value),
            Err(SectionError::InvalidBody(_))
        ));
    }
}

#[test]
fn core_range_errors_retain_the_exact_owner_family_field_and_value() {
    let registry = core_registry();
    let json = registry
        .to_json(&core_envelope(CoreTuning::CONSERVATIVE), &assembly())
        .unwrap();
    let changed = recompute_content_digest(&json.replacen(
        "\"transpose_macro_tile_blocks\":8",
        "\"transpose_macro_tile_blocks\":0",
        1,
    ));

    assert!(matches!(
        registry.from_json(&changed),
        Err(ProfileError::InvalidSection {
            id,
            source: SectionError::SelectorOutOfRange {
                family: "bit_matrix",
                field: "transpose_macro_tile_blocks",
                value: 0,
            },
        }) if id == CoreTuning::ID.as_str()
    ));
}

#[test]
fn typed_ple_sibling_override_preserves_automatic_panel_width() {
    use gf2_core::tuning::PleSelectors;
    let mut selectors = CoreSelectors::CONSERVATIVE;
    let p = &selectors.ple;
    let make = |width| {
        PleSelectors::try_new(
            width,
            p.blocked_back_sub_min_dim(),
            3,
            p.panel_byte_lane_max_cols(),
            p.panel_u16_lane_max_cols(),
        )
    };
    assert!(make(Some(0)).is_err());
    selectors.ple = make(None).unwrap();
    let section = CoreTuning::from_selectors(selectors);
    let encoded = CoreTuningCodec::encode_body(&section).unwrap();
    let body = serde_json::to_value(&encoded).unwrap();
    assert!(body["ple"].get("panel_base_max_cols").is_none());
    assert_eq!(body["ple"]["scalar_base_max_cols"], 3);
    assert_eq!(CoreTuningCodec::decode_body(encoded).unwrap(), section);
}
