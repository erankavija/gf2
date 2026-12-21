//! Selection and preparation of optional field tables.

use super::ConstField;

mod byte;
#[cfg(any(test, feature = "test-support"))]
pub use byte::byte_table_bound;

#[cfg(any(test, feature = "test-support"))]
mod observation;
#[cfg(all(feature = "parallel", any(test, feature = "test-support")))]
pub(crate) use observation::TABLE_OBSERVATIONS;
#[cfg(any(test, feature = "test-support"))]
pub use observation::{take_table_observations, TableCounts, TableKind, TableObservations};

/// The optional precomputation allowed for operations on a field element.
///
/// Read the policy with [`FiniteField::resource_policy`](super::FiniteField::resource_policy)
/// and invoke preparation with [`FiniteField::prepare_resources`](super::FiniteField::prepare_resources).
/// Selecting a marker on a compile-time field costs no storage or setup.
///
/// # One-word [`Gf2mWide`](crate::gf2m::Gf2mWide), degrees 2 through 8
///
/// Ordinary and Prepare use the same routes. The first inverse of a nonzero
/// element or explicit preparation binds a reference on this thread. Bulk
/// operations can also obtain the shared record once before an inner loop.
/// The first request per monic modulus builds up to 256 split product rows
/// and computes inverses with three table products per nonzero residue.
/// Concurrent requests for that modulus wait for publication. The registry
/// reserves 512 slots of 8,448 payload bytes plus metadata for the lifetime
/// of the process. Each thread reserves 512 pointers. After binding,
/// inverses use thread-local reads without further synchronization.
///
/// Quartic elimination panels and triangular leaves build 16 split tables
/// (512 stack bytes) per call. Eligible quartic and degree-eight triangular
/// leaves decode 256 elements on first use of their workspace. The resulting
/// 2,048 bytes remain within the [thread scratch limit](super::panel_gemm::release_thread_scratch).
/// Explicit preparation does not allocate these operation-specific tables.
///
/// Prohibit skips even previously published or bound records, uses
/// exponentiation for inversion and declines table-based matrix hooks.
/// It leaves ordinary scratch and compile-time constants available.
/// Other degrees have no optional tables on this carrier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ResourcePolicy {
    /// Build the tables selected by the default route on first use.
    #[default]
    Ordinary,
    /// Admit optional tables and allow explicit preparation before first use.
    Prepare,
    /// Neither construct nor read optional tables, even during preparation.
    Prohibit,
}

impl ResourcePolicy {
    /// The more restrictive choice. Prepare survives only unanimous requests.
    #[must_use]
    pub const fn meet(self, other: Self) -> Self {
        use ResourcePolicy::*;
        match (self, other) {
            (Prohibit, _) | (_, Prohibit) => Prohibit,
            (Ordinary, _) | (_, Ordinary) => Ordinary,
            (Prepare, Prepare) => Prepare,
        }
    }
}

/// A compile-time choice of [`ResourcePolicy`].
pub trait ResourceMarker:
    'static + Send + Sync + Copy + Eq + core::hash::Hash + core::fmt::Debug + Default
{
    /// The choice carried by this marker.
    const POLICY: ResourcePolicy;
}

/// Selects [`ResourcePolicy::Ordinary`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Ordinary;
impl ResourceMarker for Ordinary {
    const POLICY: ResourcePolicy = ResourcePolicy::Ordinary;
}

/// Selects [`ResourcePolicy::Prepare`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Prepare;
impl ResourceMarker for Prepare {
    const POLICY: ResourcePolicy = ResourcePolicy::Prepare;
}

/// Selects [`ResourcePolicy::Prohibit`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Prohibit;
impl ResourceMarker for Prohibit {
    const POLICY: ResourcePolicy = ResourcePolicy::Prohibit;
}

/// A compile-time field that can replace its resource marker.
pub trait Rebound<R: ResourceMarker>: ConstField {
    /// The same field and representation under `R`.
    type Field: ConstField;

    /// Changes only the marker, without arithmetic or preparation.
    #[must_use]
    fn rebound(self) -> Self::Field;
}

/// The carrier `F` with its resource marker replaced by `R`.
pub type Resourced<F, R> = <F as Rebound<R>>::Field;
/// The carrier `F` with [`Prohibit`].
pub type Prohibited<F> = Resourced<F, Prohibit>;
/// The carrier `F` with [`Prepare`].
pub type Prepared<F> = Resourced<F, Prepare>;

/// Only a resolved policy may admit a table access.
#[derive(Clone, Copy)]
pub(crate) struct TablePermit(());

pub(crate) struct Resolution(ResourcePolicy);

impl Resolution {
    pub(crate) const fn of(policy: ResourcePolicy) -> Self {
        Self(policy)
    }

    pub(crate) const fn byte_tables(self, eligible: bool) -> Option<TablePermit> {
        if eligible && !matches!(self.0, ResourcePolicy::Prohibit) {
            Some(TablePermit(()))
        } else {
            None
        }
    }
}
