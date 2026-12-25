//! Edges and stage identifiers of a [`Pipeline`](crate::Pipeline)'s stage graph.

use std::any::TypeId;

/// A directed edge in the pipeline graph, connecting a producer to a consumer.
///
/// Built during graph construction; the build pass type-checks `element_type`
/// against the producing and consuming stages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge {
    /// The producing stage.
    pub from: StageId,
    /// The consuming stage.
    pub to: StageId,
    /// The [`TypeId`] of the batch element flowing across this edge.
    pub element_type: TypeId,
}

/// An opaque, stable identifier for a stage within one pipeline build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StageId(pub u32);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_stage_id_ordering() {
        assert!(StageId(0) < StageId(1));
        assert_eq!(StageId(5), StageId(5));
    }
}
