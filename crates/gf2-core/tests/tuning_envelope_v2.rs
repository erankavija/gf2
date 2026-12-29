//! The format-2 tuning envelope.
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
        }) if id == Alpha::ID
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
            }) if id == Alpha::ID && found == version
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
    assert_eq!(reopened.section_ids().collect::<Vec<_>>(), [CoreTuning::ID]);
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
            }) if id == CoreTuning::ID && found == rejected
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
fn a_section_id_is_formatted_as_its_wire_spelling() {
    assert_eq!(format!("{}", Alpha::ID), "test/alpha");
    assert_eq!(format!("{:?}", [Alpha::ID]), r#"["test/alpha"]"#);
}

#[test]
fn two_section_envelope_has_pinned_bytes_in_section_id_order() {
    let registry = ProfileRegistryBuilder::new()
        .register::<Beta, BetaCodec>()
        .unwrap()
        .register::<Alpha, AlphaCodec>()
        .unwrap()
        .build()
        .unwrap();
    let prepared = PreparedEnvelope::compiled(profile_id(), compiled_provenance())
        .insert(Beta { value: 2 })
        .unwrap()
        .insert(Alpha { value: 1 })
        .unwrap()
        .build()
        .unwrap();
    let json = registry.to_json(&prepared, &assembly()).unwrap();

    assert_eq!(
        json,
        "{\"profile_format_version\":2,\"profile_id\":\"format-two-test\",\"assembly\":{\"kind\":\"assembled\",\"assembled_at\":\"2026-08-25T19:00:00Z\",\"source_revision\":\"0123456789abcdef0123456789abcdef01234567\",\"source_dirty\":false,\"tool\":\"crates/gf2-core/tests/tuning_envelope_v2.rs\",\"tool_sha256\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\",\"content_sha256\":\"8db6b4fafcdac38271018223b55f42a796cba235660e5c6953583e6c6ed3d506\"},\"sections\":{\"test/alpha\":{\"schema_version\":1,\"measurement\":{\"kind\":\"inherited\"},\"selectors\":{\"value\":1}},\"test/beta\":{\"schema_version\":1,\"measurement\":{\"kind\":\"inherited\"},\"selectors\":{\"value\":2}}}}\n"
    );
    let reopened = registry.from_json(&json).unwrap();
    assert_eq!(registry.to_json(&reopened, &assembly()).unwrap(), json);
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
        Err(RegistryError::DuplicateSectionId(id)) if id == Alpha::ID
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
        Err(ProfileError::DuplicateSectionId { id }) if id == Alpha::ID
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
        }) if id == Alpha::ID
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
        }) if id == Alpha::ID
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
        "{{\"gemm\":{{\"axpy_fast_path_min_volume\":{}}}}}",
        CoreTuning::CONSERVATIVE.gemm().axpy_fast_path_min_volume()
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
    assert!(explicit_json.contains("\"gemm\":{\"axpy_fast_path_min_volume\":"));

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
    assert!(!selectors.contains_key("extension_field"));
    let owner: serde_json::Value =
        serde_json::from_str(include_str!("../data/tuning-profiles/conservative.json")).unwrap();
    assert_eq!(
        selectors,
        owner["sections"]["gf2-core/selectors"]["selectors"]
            .as_object()
            .unwrap()
    );
}

#[test]
fn retired_keys_are_rejected() {
    let accepted: Vec<_> = [
        ("extension_field", "fixed_sparse_matvec_coordinates"),
        ("extension_field", "fixed_sparse_matmat_decode"),
        ("extension_field", "fixed_sparse_decode"),
        ("extension_field", "max_panel_base_products"),
        ("extension_field", "sparse_matmul_route"),
        ("extension_field", "tower_flat_route"),
        ("extension_field", "log_table_bytes"),
        ("extension_field", "sparse_convolution"),
        ("dense_inverse", "m4ri_min_dim"),
        ("dense_inverse", "blocked_min_dim"),
        ("triangular", "base_case_max_dim"),
        ("triangular", "trsm_blocked_min_dim"),
        ("triangular", "trsm_panel_rows"),
        ("ple", "blocked_back_sub_min_dim"),
    ]
    .into_iter()
    .filter(|&(family, key)| {
        let body = serde_json::from_value(serde_json::json!({family: {key: 1}})).unwrap();
        !matches!(
            CoreTuningCodec::decode_body(body),
            Err(SectionError::InvalidBody(_))
        )
    })
    .collect();
    assert!(
        accepted.is_empty(),
        "expected unknown-field errors for {accepted:?}"
    );
}

#[test]
fn empty_diagnostic_families_are_rejected() {
    for family in ["bit_backend", "charpoly", "ple", "sparse"] {
        let body = serde_json::from_value(serde_json::json!({family: {}})).unwrap();
        let unknown = format!("unknown field `{family}`");
        assert!(
            matches!(CoreTuningCodec::decode_body(body),Err(SectionError::InvalidBody(message)) if message.contains(&unknown))
        );
    }
}

#[test]
fn retired_extension_family_is_rejected_even_without_overrides() {
    for fields in [
        serde_json::json!({}),
        serde_json::json!({"sparse_convolution": 0}),
        serde_json::json!({"log_table_bytes": 0}),
    ] {
        let body = serde_json::from_value(serde_json::json!({"extension_field": fields})).unwrap();
        assert!(matches!(
            CoreTuningCodec::decode_body(body),
            Err(SectionError::InvalidBody(message)) if message.contains("unknown field `extension_field`")
        ));
    }
}

#[test]
fn optional_gemm_limits_round_trip_independently() {
    use std::num::NonZeroUsize;

    for (json, cap, retention, skinny) in [
        (r#"{"gemm":{}}"#, None, None, None),
        (
            r#"{"gemm":{"panel_parallel_batch_cap":1}}"#,
            Some(1),
            None,
            None,
        ),
        (
            r#"{"gemm":{"panel_workspace_retention_bytes":0}}"#,
            None,
            Some(0),
            None,
        ),
        (
            r#"{"gemm":{"skinny_output_max_bytes":0}}"#,
            None,
            None,
            None,
        ),
        (
            r#"{"gemm":{"skinny_output_max_bytes":8192}}"#,
            None,
            None,
            Some(8192),
        ),
        (
            r#"{"gemm":{"panel_parallel_batch_cap":2,"panel_workspace_retention_bytes":32,"skinny_output_max_bytes":16}}"#,
            Some(2),
            Some(32),
            Some(16),
        ),
    ] {
        let body: CanonicalValue = serde_json::from_str(json).unwrap();
        let section = CoreTuningCodec::decode_body(body.clone()).unwrap();
        let gemm = section.gemm();
        assert_eq!(
            gemm.panel_parallel_batch_cap(),
            cap.and_then(NonZeroUsize::new)
        );
        assert_eq!(gemm.panel_workspace_retention_bytes(), retention);
        assert_eq!(
            gemm.skinny_output_max_bytes(),
            skinny.and_then(NonZeroUsize::new)
        );
        assert_eq!(CoreTuningCodec::encode_body(&section).unwrap(), body);

        let mut selectors = CoreSelectors::CONSERVATIVE;
        selectors.gemm = gemm.clone();
        let typed = CoreTuning::from_selectors(selectors);
        let encoded = CoreTuningCodec::encode_body(&typed).unwrap();
        assert_eq!(CoreTuningCodec::decode_body(encoded).unwrap(), typed);
    }
    let body = serde_json::from_str(r#"{"gemm":{"panel_parallel_batch_cap":0}}"#).unwrap();
    assert!(matches!(
        CoreTuningCodec::decode_body(body),
        Err(SectionError::SelectorOutOfRange {
            family: "gemm",
            field: "panel_parallel_batch_cap",
            value: 0,
        })
    ));
}

#[test]
fn core_codec_rejects_removed_prime_gemm_keys() {
    for (family, name) in [
        ("gemm", "gf251_route"),
        ("prime_route", "f32_min_prime"),
        ("prime_route", "f32_min_cols"),
        ("prime_route", "f32_k_chunk_cap"),
        ("prime_route", "f64_min_cols"),
    ] {
        for value in [0, 1] {
            let body: CanonicalValue =
                serde_json::from_value(serde_json::json!({ (family): { (name): value } })).unwrap();
            assert!(
                matches!(
                    CoreTuningCodec::decode_body(body),
                    Err(SectionError::InvalidBody(_))
                ),
                "{family}.{name}"
            );
        }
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
        r#"{"gemm":{"winograd_min_dim":128}}"#,
        r#"{"gemm":{"axpy_fast_path_min_volume":4096,"winograd_min_dim":128}}"#,
        r#"{"soa_batch":{"parallel_min_len":32768}}"#,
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
fn core_codec_rejects_row_grain_keys() {
    for name in ["gemm_row_grain", "gf256_gemm_row_grain"] {
        let value: CanonicalValue =
            serde_json::from_value(serde_json::json!({"gemm": { (name): 3 }})).unwrap();
        assert!(
            matches!(
                CoreTuningCodec::decode_body(value),
                Err(SectionError::InvalidBody(_))
            ),
            "{name}"
        );
    }
}

#[test]
fn core_codec_rejects_the_removed_transpose_entry_key() {
    for value in [0, 16, usize::MAX] {
        let body: CanonicalValue = serde_json::from_value(
            serde_json::json!({"bit_matrix": {"transpose_simple_max_blocks": value}}),
        )
        .unwrap();
        assert!(
            matches!(
                CoreTuningCodec::decode_body(body),
                Err(SectionError::InvalidBody(_))
            ),
            "{value}"
        );
    }
}

#[test]
fn core_codec_rejects_diagnostic_routes_as_profile_keys() {
    let accepted: Vec<_> = [
        ("bit_backend", "simd_min_words", "1"),
        ("charpoly", "block_krylov_width", "1"),
        ("charpoly", "minpoly_early_stop_bits", "1"),
        ("gemm", "byte_row_panel_cols", "1"),
        ("gemm", "gf256_gemm_padding_lines", "1"),
        ("gemm", "montgomery_digit_width", "1"),
        ("gemm", "montgomery_min_operand_bytes", "1"),
        ("gemm", "montgomery_panel_group", "1"),
        ("gemm", "montgomery_route", "1"),
        ("gemm", "montgomery_tile", "1"),
        ("gemm", "panel_evaluation_min_operand_bytes", "1"),
        ("gemm", "panel_parallel_min_products", "1"),
        ("gemm", "panel_parallel_min_vector_chunks", "1"),
        ("gemm", "skinny_output_max_cols", "1"),
        ("gemm", "skinny_output_min_cols", "1"),
        ("gemm", "skinny_output_min_inner", "1"),
        ("gemm", "skinny_output_min_rows", "1"),
        ("gemm", "skinny_output_route", "1"),
        ("gemm", "skinny_output_slab_bytes", "1"),
        ("gemm", "sliced_karatsuba_min_order", "1"),
        ("gemm", "transpose_tile_bytes", "1"),
        ("m4rm", "row_block", "1"),
        ("m4rm", "table_count", "1"),
        ("m4rm", "table_width", "1"),
        ("ple", "panel_base_max_cols", "1"),
        ("ple", "panel_byte_lane_max_cols", "1"),
        ("ple", "panel_u16_lane_max_cols", "1"),
        ("ple", "scalar_base_max_cols", "1"),
        ("sparse", "rref_direct_max_degree", "1"),
        ("charpoly", "keller_gehrig_min_dim", "0"),
        ("gemm", "panel_signed_owned_finish", "true"),
        ("gemm", "byte_prime_register_block", "false"),
        ("sparse", "rref_pivot_lookahead", "0"),
    ]
    .into_iter()
    .filter(|(family, key, value)| {
        let body = format!(r#"{{"{family}":{{"{key}":{value}}}}}"#);
        let removed = match *family {
            "bit_backend" | "charpoly" | "ple" | "sparse" => family,
            _ => key,
        };
        let unknown = format!("unknown field `{removed}`");
        !matches!(
            CoreTuningCodec::decode_body(serde_json::from_str(&body).unwrap()),
            Err(SectionError::InvalidBody(message)) if message.contains(&unknown)
        )
    })
    .collect();
    assert_eq!(accepted, []);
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
fn core_codec_rejects_null_instead_of_treating_it_as_omission() {
    for malformed in [
        r#"{"gemm":{"skinny_output_max_bytes":null}}"#,
        r#"{"m4rm":{"parallel_min_worker_bytes":null}}"#,
        r#"{"bit_matrix":null}"#,
        r#"{"bit_matrix":{"transpose_macro_tile_blocks":null}}"#,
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
        "\"bit_matrix\":{}",
        "\"bit_matrix\":{\"transpose_macro_tile_blocks\":0}",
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
        }) if id == CoreTuning::ID
    ));
}
