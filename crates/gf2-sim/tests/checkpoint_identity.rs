//! Checkpoint identity of a preset-built [`Pipeline`]: it separates link
//! configurations, and a resume under another identity is rejected.

use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};

use gf2_coding::ldpc::dvb_t2::bit_interleaver::DvbT2Modulation;
use gf2_coding::ldpc::{DecoderAlgorithm, DecoderConfig};
use gf2_coding::modem::DemapMethod;
use gf2_coding::CodeRate;

use gf2_sim::error::{BuildError, FatalError};
use gf2_sim::presets::{dvb_t2::Modcod, Channel};
use gf2_sim::snr_checkpoint::{checkpoint_path, pipeline_config_hash, pipeline_link, SweepError};
use gf2_sim::{ConfigHash, Pipeline, Scheduler};

#[derive(Clone, Copy)]
struct Link {
    rate: CodeRate,
    modulation: DvbT2Modulation,
    decoder: DecoderConfig,
    demap: DemapMethod,
}

const ES_N0_DB: f64 = 6.0;

impl Link {
    fn base() -> Self {
        Self {
            rate: CodeRate::Rate1_2,
            modulation: DvbT2Modulation::Qam16,
            decoder: DecoderConfig::new(DecoderAlgorithm::SumProduct, true),
            demap: DemapMethod::MaxLog,
        }
    }

    fn pipeline(self, checkpoint_dir: Option<PathBuf>) -> Pipeline {
        let mut pipeline = Pipeline::dvb_t2()
            .modcod(Modcod::Normal {
                rate: self.rate,
                modulation: self.modulation,
            })
            .decoder(self.decoder)
            .demap(self.demap)
            .channel(Channel::awgn(gf2_sim::EsN0Db(f64::from(ES_N0_DB as f32))))
            .parallelism(NonZeroUsize::new(2).unwrap())
            .seed(0x3305_7520)
            .checkpoint_dir(checkpoint_dir)
            .build()
            .expect("pipeline builds");
        let cfg = pipeline.config_mut();
        cfg.es_n0_points_db = vec![gf2_sim::EsN0Db(ES_N0_DB)];
        cfg.max_frames = 1;
        cfg.heartbeat_every_frames = 0;
        pipeline
    }

    fn identity(self) -> ConfigHash {
        pipeline_config_hash(&self.pipeline(None))
    }
}

/// One variant of [`Link::base`] per link field, each differing in that field
/// only.
fn single_field_variants() -> [(&'static str, Link); 4] {
    let base = Link::base();
    [
        (
            "rate",
            Link {
                rate: CodeRate::Rate2_3,
                ..base
            },
        ),
        (
            "modulation",
            Link {
                modulation: DvbT2Modulation::Qam64,
                ..base
            },
        ),
        (
            "decoder",
            Link {
                decoder: DecoderConfig::new(DecoderAlgorithm::MinSum, true),
                ..base
            },
        ),
        (
            "demapper",
            Link {
                demap: DemapMethod::ExactLogMap,
                ..base
            },
        ),
    ]
}

fn variant(field: &str) -> Link {
    single_field_variants()
        .into_iter()
        .find(|(name, _)| *name == field)
        .expect("a variant exists per link field")
        .1
}

#[test]
fn identity_is_stable_for_one_configuration() {
    assert_eq!(Link::base().identity(), Link::base().identity());
}

#[test]
fn identity_separates_code_rates() {
    assert_ne!(Link::base().identity(), variant("rate").identity());
}

#[test]
fn identity_separates_modulations() {
    assert_ne!(Link::base().identity(), variant("modulation").identity());
}

#[test]
fn identity_separates_every_decoder_config_field() {
    let base = Link::base();
    let decoder_variants = [
        DecoderConfig::new(DecoderAlgorithm::MinSum, true),
        DecoderConfig::new(DecoderAlgorithm::NormalizedMinSum(0.75), true),
        DecoderConfig::new(DecoderAlgorithm::NormalizedMinSum(0.8), true),
        DecoderConfig::new(DecoderAlgorithm::OffsetMinSum(0.5), true),
        DecoderConfig::new(DecoderAlgorithm::OffsetMinSum(0.7), true),
        DecoderConfig::new(DecoderAlgorithm::SumProduct, false),
    ];
    let identities: Vec<_> = std::iter::once(base.identity())
        .chain(
            decoder_variants
                .into_iter()
                .map(|decoder| Link { decoder, ..base }.identity()),
        )
        .collect();
    for (i, a) in identities.iter().enumerate() {
        for b in &identities[i + 1..] {
            assert_ne!(
                a, b,
                "decoder configurations differing in one field must have distinct identities"
            );
        }
    }
}

#[test]
fn identity_separates_demappers() {
    assert_ne!(Link::base().identity(), variant("demapper").identity());
}

#[test]
fn identity_ignores_output_locations() {
    let mut relocated = Link::base().pipeline(Some("/elsewhere/checkpoints".into()));
    relocated.config_mut().tracing_log_path = Some("/elsewhere/tracing.jsonl".into());
    relocated.config_mut().diagnostic_dump_dir = Some("/elsewhere/dumps".into());
    assert_eq!(pipeline_config_hash(&relocated), Link::base().identity());
}

fn checkpoint_bytes(dir: &Path) -> Vec<u8> {
    std::fs::read(checkpoint_path(dir, 0)).expect("point-0 checkpoint exists")
}

#[test]
fn resume_under_a_different_identity_reuses_no_checkpoint() {
    let dir = gf2_core::test_scratch::scratch("gf2sim-ck-identity-mismatch");

    let written = Link::base().pipeline(Some(dir.path().to_path_buf()));
    let sweep = Scheduler::from_pipeline(&written)
        .unwrap()
        .run_sweep_checkpointed(&written, false, &|_, _| {})
        .expect("the checkpoint-writing sweep completes");
    assert_eq!(sweep.results.per_point[0].frames, 1);
    let on_disk = checkpoint_bytes(dir.path());

    let base = pipeline_link(&written);
    for (field, link) in single_field_variants() {
        let resumed = link.pipeline(Some(dir.path().to_path_buf()));
        let error = Scheduler::from_pipeline(&resumed)
            .unwrap()
            .run_sweep_checkpointed(&resumed, true, &|_, _| panic!("refused resume ran a frame"))
            .unwrap_err();
        assert!(
            matches!(&error,
                SweepError::Load(FatalError::BuildError(BuildError::LinkMismatch { loaded, expected, .. }))
                if loaded.as_deref() == base.as_ref()
                    && expected.as_deref() == pipeline_link(&resumed).as_ref()
            ),
            "{field}: {error}"
        );
        assert_eq!(
            checkpoint_bytes(dir.path()),
            on_disk,
            "{field}: the rejected resume leaves the checkpoint untouched"
        );
    }
}

#[test]
fn fallback_schedule_is_checked_before_resume() {
    let dir = gf2_core::test_scratch::scratch("gf2sim-fallback-identity");
    let mut pipeline = Link::base().pipeline(Some(dir.path().to_path_buf()));
    let off = pipeline_config_hash(&pipeline);
    pipeline.config_mut().inject_gpu_oom_modulus = NonZeroU64::new(32);
    let enabled = pipeline_config_hash(&pipeline);
    assert_ne!(off, enabled);
    let scheduler = Scheduler::from_pipeline(&pipeline).unwrap();
    scheduler
        .run_sweep_checkpointed(&pipeline, false, &|_, _| {})
        .unwrap();
    for modulus in [None, NonZeroU64::new(16)] {
        pipeline.config_mut().inject_gpu_oom_modulus = modulus;
        let before = checkpoint_bytes(dir.path());
        let expected_hash = scheduler.checkpoint_hash(&pipeline);
        let error = scheduler
            .run_sweep_checkpointed(&pipeline, true, &|_, _| {
                panic!("refused resume ran a frame")
            })
            .unwrap_err();
        assert!(matches!(error,
            SweepError::Load(FatalError::BuildError(BuildError::ConfigHashMismatch { loaded, expected }))
            if loaded == enabled && expected == expected_hash
        ));
        assert_eq!(checkpoint_bytes(dir.path()), before);
    }
}
