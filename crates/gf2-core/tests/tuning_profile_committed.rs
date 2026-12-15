#![cfg(feature = "tuning-profile")]

use gf2_core::tuning::{
    CoreTuning, CoreTuningCodec, ProfileRegistryBuilder, SkinnyOutputGemm, TuningSection,
};

const CONSERVATIVE_OWNER: &str = include_str!("../data/tuning-profiles/conservative.json");

fn registry() -> gf2_core::tuning::ProfileRegistry {
    ProfileRegistryBuilder::new()
        .register::<CoreTuning, CoreTuningCodec>()
        .unwrap()
        .build()
        .unwrap()
}

#[test]
fn committed_core_owner_envelope_is_strict_canonical_and_complete() {
    let registry = registry();

    let prepared = registry.from_json(CONSERVATIVE_OWNER).unwrap();
    assert_eq!(
        prepared.section_ids().collect::<Vec<_>>(),
        [CoreTuning::ID.as_str()]
    );
    assert_eq!(
        prepared.section::<CoreTuning>().unwrap().unwrap().section,
        &CoreTuning::CONSERVATIVE
    );
    let section = prepared.section::<CoreTuning>().unwrap().unwrap().section;
    assert!(!section.gemm().byte_prime_register_block());
    assert_eq!(section.gemm().m31_gemm_row_grain(), None);
    assert_eq!(section.gemm().gf256_gemm_row_grain(), None);
    assert_eq!(section.gemm().gf256_gemm_padding_lines(), None);
    assert_eq!(section.gemm().sliced_karatsuba_min_order(), None);
    assert_eq!(section.gemm().panel_parallel_batch_cap(), None);
    assert_eq!(section.gemm().panel_parallel_min_vector_chunks(), None);
    assert!(section.gemm().panel_signed_owned_finish());
    assert_eq!(section.gemm().skinny_output(), SkinnyOutputGemm::default());
    assert_eq!(section.m4rm().parallel_min_worker_bytes(), None);

    let assembly = prepared.verified_assembly().unwrap().provenance.clone();
    assert_eq!(
        registry.to_json(&prepared, &assembly).unwrap(),
        CONSERVATIVE_OWNER
    );
}
