//! Identity, repository-root, durable-publish and execution-log mechanics
//! shared by the gf2 experiments.

#![deny(unsafe_code)]
#![warn(missing_docs)]

#[cfg(test)]
mod build_profile;
mod execution_log;
mod identity;
#[cfg(feature = "ldpc-frames")]
pub mod ldpc;
mod publish;
mod repository;
mod run;

pub use execution_log::ExecutionLog;
pub use identity::{
    write_executable_digests, ArtifactPath, GitRevision, IdentityError, Sha256Digest,
};
pub use publish::{create_durable, publish_atomic, DurabilityUnconfirmed};
pub use repository::RepositoryRoot;
pub use run::{
    AcceleratorIdentity, BuildFlags, CpuIdentity, HostFacts, RngAlgorithm, RngIdentity,
    RunIdentity, RunRecord,
};
