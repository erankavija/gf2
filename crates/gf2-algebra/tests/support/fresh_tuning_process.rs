use serde::{Deserialize, Serialize};
use tuning_campaign_support::transport;

use gf2_algebra::tuning::{self, AlgebraTuning, CHUNK_SUBSETS};
use gf2_core::tuning::SectionResolution;

#[cfg(all(feature = "parallel", feature = "tuning-profile"))]
use gf2_algebra::packed::Bipedal3Matrix;
#[cfg(all(feature = "parallel", feature = "tuning-profile"))]
use gf2_algebra::permanent::parallel_bipedal3::{last_effective_chunk, permanent_chunk_len};
#[cfg(all(feature = "parallel", feature = "tuning-profile"))]
use gf2_algebra::permanent::{permanent_bipedal3, permanent_bipedal3_parallel};
#[cfg(all(feature = "parallel", feature = "tuning-profile"))]
use gf2_algebra::tuning::{AlgebraTuningCodec, PermanentSelectors};
#[cfg(all(feature = "parallel", feature = "tuning-profile"))]
use gf2_core::gfp::Fp;
#[cfg(all(feature = "parallel", feature = "tuning-profile"))]
use gf2_core::tuning::{
    AssemblyProvenance, CompiledProfileProvenance, GitRevision, PreparedEnvelope, ProfileId,
    ProfileRegistryBuilder, RepoRelPath, Rfc3339Utc, Sha256,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum FreshProcessCase {
    ConservativeDefault,
    #[cfg(all(feature = "parallel", feature = "tuning-profile"))]
    Chunk3,
    #[cfg(all(feature = "parallel", feature = "tuning-profile"))]
    Chunk4000000,
}

#[cfg(all(feature = "parallel", feature = "tuning-profile"))]
impl FreshProcessCase {
    fn chunk(self) -> usize {
        match self {
            Self::ConservativeDefault => unreachable!("conservative default has no install chunk"),
            Self::Chunk3 => 3,
            Self::Chunk4000000 => 4_000_000,
        }
    }
}

pub fn fresh_tuning_process(case: FreshProcessCase) -> Result<serde_json::Value, String> {
    transport::run_libtest_child(module_path!(), "fresh_tuning_process_child", &case, &[])
}

#[test]
fn fresh_tuning_process_child() {
    let Some(case) = transport::child_case().expect("fresh-process protocol is valid") else {
        return;
    };
    transport::write_result_line(std::io::stdout(), &execute_child(case))
        .expect("structured result is written");
}

#[cfg(all(feature = "parallel", feature = "tuning-profile"))]
fn prepared_algebra(chunk: usize) -> PreparedEnvelope {
    let id = ProfileId::parse("permanent-install-test").unwrap();
    let typed = PreparedEnvelope::compiled(
        id.clone(),
        CompiledProfileProvenance {
            artifact_id: id.clone(),
        },
    )
    .insert(AlgebraTuning::from_selectors(
        PermanentSelectors::try_new(chunk).unwrap(),
    ))
    .unwrap()
    .build()
    .unwrap();
    let registry = ProfileRegistryBuilder::new()
        .register::<AlgebraTuning, AlgebraTuningCodec>()
        .unwrap()
        .build()
        .unwrap();
    let assembly = AssemblyProvenance {
        assembled_at: Rfc3339Utc::parse("2026-08-25T19:00:00Z").unwrap(),
        source_revision: GitRevision::parse("0123456789abcdef0123456789abcdef01234567").unwrap(),
        source_dirty: false,
        tool: RepoRelPath::parse("crates/gf2-algebra/tests/support/fresh_tuning_process.rs")
            .unwrap(),
        tool_sha256: Sha256::parse(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        )
        .unwrap(),
    };
    let json = registry.to_json(&typed, &assembly).unwrap();
    registry.from_json(&json).unwrap()
}

#[cfg(all(feature = "parallel", feature = "tuning-profile"))]
fn test_matrix() -> Bipedal3Matrix {
    let n = 8;
    let data: Vec<Fp<3>> = (0..n * n)
        .map(|i| Fp::<3>::new((i as u64 * 7 + 1) % 3))
        .collect();
    Bipedal3Matrix::from_row_major(&data, n, n)
}

fn execute_child(case: FreshProcessCase) -> serde_json::Value {
    match case {
        FreshProcessCase::ConservativeDefault => execute_conservative_child(),
        #[cfg(all(feature = "parallel", feature = "tuning-profile"))]
        FreshProcessCase::Chunk3 | FreshProcessCase::Chunk4000000 => execute_install_child(case),
    }
}

fn execute_conservative_child() -> serde_json::Value {
    let active = tuning::active();
    assert_eq!(active.section, &AlgebraTuning::CONSERVATIVE);
    assert_eq!(active.permanent().gray_chunk_subsets(), CHUNK_SUBSETS);
    assert!(matches!(
        active.resolution,
        SectionResolution::FrozenBeforeInstall { .. }
    ));
    serde_json::json!({
        "chunk": CHUNK_SUBSETS,
        "resolution": "frozen-before-install",
    })
}

#[cfg(all(feature = "parallel", feature = "tuning-profile"))]
fn execute_install_child(case: FreshProcessCase) -> serde_json::Value {
    let chunk = case.chunk();
    gf2_core::tuning::install(prepared_algebra(chunk)).unwrap();
    let active = gf2_algebra::tuning::active();
    assert!(matches!(
        active.resolution,
        SectionResolution::Installed { .. }
    ));
    assert_eq!(permanent_chunk_len(), chunk);

    let matrix = test_matrix();
    let reference = permanent_bipedal3(&matrix);
    let result = permanent_bipedal3_parallel(&matrix);
    assert_eq!(last_effective_chunk(), chunk);
    assert_eq!(result, reference);
    serde_json::json!({
        "chunk": chunk,
        "resolution": "installed",
        "permanent": result.value(),
    })
}
