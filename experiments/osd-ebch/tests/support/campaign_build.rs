//! Synthetic build context for tests that exercise the campaign, outside the builder.

use experiments_common::Sha256Digest;
use std::path::Path;

pub fn attach(executable: &Path) {
    let record = serde_json::json!({
        "sha256": Sha256Digest::of_file(executable).unwrap(),
        "behavior_sha256": Sha256Digest::of(b"fixed test measurement inputs"),
        "git_revision": "0123456789abcdef0123456789abcdef01234567",
        "deps_source_revision": "0123456789abcdef0123456789abcdef01234567",
        "deps_source_dirty": false,
        "compiler_version": "fixture",
        "rng_version": "fixture",
        "configuration": {
            "path": "target/reference.md",
            "sha256": Sha256Digest::of(b"fixture reference"),
        },
        "measurement_behavior": {
            "path": "campaign.rs",
            "sha256": Sha256Digest::of(b"fixture source"),
        }
    });
    std::fs::write(
        executable.with_added_extension("build.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
}
