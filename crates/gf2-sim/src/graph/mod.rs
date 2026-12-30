//! Graph-based chain construction API: a caller [`Chain::add`]s type-erased
//! stages, [`Chain::connect`]s producers to consumers with a runtime type
//! check, and [`Chain::build`]s a [`Pipeline`] whose stage list is a
//! topological order of the DAG. A stage may have several outgoing and several
//! incoming edges. [`Edge`] and [`StageId`] identify the graph's connections
//! and stages.

use std::any::TypeId;
use std::collections::VecDeque;

use gf2_coding::simulation::LinkIdentity;

use crate::error::BuildError;
use crate::pipeline::Pipeline;
use crate::stage::{AnyStage, ExecutionClass};
use crate::PipelineConfig;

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

/// A mutable builder for a stage graph that compiles into a [`Pipeline`].
///
/// # Examples
///
/// [`dvb_t2_bicm_stages`](crate::stages::dvb_t2_bicm_stages) returns the
/// forward and inverse stages type-erased; each is added in order and
/// connected to the next. The forward→inverse hop is a noiseless
/// `SymbolBatch` edge.
///
/// ```
/// use gf2_sim::graph::Chain;
/// use gf2_sim::stages::{dvb_t2_bicm_stages, DEFAULT_DEMAP_NOISE_VAR};
/// use gf2_coding::CodeRate;
/// use gf2_coding::ldpc::{DecoderAlgorithm, DecoderConfig};
/// use gf2_coding::ldpc::dvb_t2::bit_interleaver::DvbT2Modulation;
/// use gf2_coding::modem::DemapMethod;
///
/// // The factory wires the codec, interleaver, and modem for one MODCOD into
/// // erased forward + inverse stages. This example connects map → demap with no
/// // channel (a noiseless roundtrip), so the demapper uses the default N0.
/// let factory = dvb_t2_bicm_stages(
///     CodeRate::Rate1_2,
///     DvbT2Modulation::Qam16,
///     DecoderConfig::new(DecoderAlgorithm::SumProduct, true),
///     DemapMethod::ExactLogMap,
///     DEFAULT_DEMAP_NOISE_VAR,
/// )
/// .unwrap();
///
/// let mut chain = Chain::new();
/// let mut ids = Vec::new();
/// // Forward path: encode → interleave → map.
/// for stage in factory.forward {
///     ids.push(chain.add(stage));
/// }
/// // Inverse path: demap → deinterleave → decode.
/// for stage in factory.inverse {
///     ids.push(chain.add(stage));
/// }
///
/// // Join consecutively: fwd0 → fwd1 → fwd2 → inv0 → inv1 → inv2. The
/// // fwd2 → inv0 hop is the noiseless SymbolBatch → SymbolBatch gap.
/// for pair in ids.windows(2) {
///     chain
///         .connect(pair[0], pair[1])
///         .expect("each consecutive BICM hop is type-compatible");
/// }
///
/// let pipeline = chain.build().expect("the full BICM chain is a valid DAG");
/// assert_eq!(pipeline.stage_count(), 6, "six BICM stages");
/// assert_eq!(pipeline.edges().len(), 5, "five consecutive edges");
/// ```
pub struct Chain {
    /// `StageId(i)` ⇒ `stages[i]`.
    stages: Vec<Box<dyn AnyStage>>,
    edges: Vec<Edge>,
    config: Option<PipelineConfig>,
    link: Option<LinkIdentity>,
}

impl std::fmt::Debug for Chain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Chain")
            .field("stages", &self.stages.len())
            .field("edges", &self.edges)
            .field("config", &self.config)
            .field("link", &self.link)
            .finish_non_exhaustive()
    }
}

impl Default for Chain {
    fn default() -> Self {
        Self::new()
    }
}

impl Chain {
    /// Creates an empty chain.
    ///
    /// The built [`Pipeline`] receives a default [`PipelineConfig`] (single
    /// worker, no SNR sweep) unless one is supplied via [`Chain::with_config`].
    pub fn new() -> Self {
        Self {
            stages: Vec::new(),
            edges: Vec::new(),
            config: None,
            link: None,
        }
    }

    /// Sets the [`PipelineConfig`] the built [`Pipeline`] carries.
    pub fn with_config(mut self, config: PipelineConfig) -> Self {
        self.config = Some(config);
        self
    }

    /// States the code, channel and decoder that the chain simulates, for the
    /// checkpoints of its sweeps.
    ///
    /// The stages do not describe themselves: the caller names every parameter
    /// that affects the counted results, since two chains with equal links and
    /// run configurations continue each other's checkpoint. The library's
    /// decoder configurations convert into their description. A chain without
    /// a link builds and runs, and
    /// [`pipeline_link`](crate::snr_checkpoint::pipeline_link) refuses it, so
    /// it writes and resumes no checkpoint. The [`presets`](crate::presets)
    /// take their link from their own settings and offer no way to state
    /// another.
    #[must_use]
    pub fn with_link(mut self, link: LinkIdentity) -> Self {
        self.link = Some(link);
        self
    }

    /// Adds a type-erased stage and returns its [`StageId`].
    ///
    /// A concrete `Stage<I, O>` is erased via [`erase`](crate::stage::erase).
    pub fn add(&mut self, stage: Box<dyn AnyStage>) -> StageId {
        let id = StageId(self.stages.len() as u32);
        self.stages.push(stage);
        id
    }

    /// Connects a producer stage to a consumer stage, comparing the producer's
    /// [`output_type()`](AnyStage::output_type) with the consumer's
    /// [`input_type()`](AnyStage::input_type). An error records no edge.
    ///
    /// # Errors
    ///
    /// * [`BuildError::TypeMismatch`] if the producer output type and consumer
    ///   input type differ.
    /// * [`BuildError::UnknownStage`] if either id refers to no added stage.
    pub fn connect(&mut self, from: StageId, to: StageId) -> Result<(), BuildError> {
        let from_stage = self
            .stage(from)
            .ok_or(BuildError::UnknownStage { stage: from })?;
        let to_stage = self
            .stage(to)
            .ok_or(BuildError::UnknownStage { stage: to })?;

        let from_type = from_stage.output_type();
        let to_type = to_stage.input_type();
        if from_type != to_type {
            return Err(BuildError::TypeMismatch {
                from_stage: from,
                from_type,
                to_stage: to,
                to_type,
            });
        }

        self.edges.push(Edge {
            from,
            to,
            element_type: from_type,
        });
        Ok(())
    }

    /// Topologically sorts the graph and compiles it into a [`Pipeline`].
    ///
    /// Each [`Edge`]'s `from` and `to` are remapped to post-sort positions in
    /// [`Pipeline::stages()`]: `pipeline.stages()[from]` is the producer and
    /// `pipeline.stages()[to]` the consumer. The built pipeline drops the
    /// insertion-order [`StageId`]s.
    ///
    /// # Errors
    ///
    /// * [`BuildError::NoFallback`] — a GPU-only stage has no
    ///   [`cpu_fallback`](crate::Stage::cpu_fallback).
    /// * [`BuildError::Cyclic`] — the graph contains a cycle.
    /// * [`BuildError::Disconnected`] — the graph is not a single
    ///   weakly-connected component.
    pub fn build(self) -> Result<Pipeline, BuildError> {
        for (position, stage) in self.stages.iter().enumerate() {
            if stage.execution_class() == ExecutionClass::GpuOnly && !stage.has_cpu_fallback() {
                return Err(BuildError::NoFallback {
                    gpu_stage: StageId(position as u32),
                });
            }
        }
        let order = topological_order(self.stages.len(), &self.edges)?;
        let stages = weakly_disconnected(self.stages.len(), &self.edges);
        if !stages.is_empty() {
            return Err(BuildError::Disconnected { stages });
        }

        // `position[id]` is the post-sort position of the stage added as `id`.
        let mut position = vec![StageId(0); order.len()];
        for (new, &id) in order.iter().enumerate() {
            position[id] = StageId(new as u32);
        }
        let mut stages: Vec<_> = position.iter().zip(self.stages).collect();
        stages.sort_by_key(|&(position, _)| position);
        let edges = self
            .edges
            .into_iter()
            .map(|e| Edge {
                from: position[e.from.0 as usize],
                to: position[e.to.0 as usize],
                ..e
            })
            .collect();

        Ok(Pipeline::from_parts(
            stages.into_iter().map(|(_, stage)| stage).collect(),
            edges,
            self.config.unwrap_or_else(default_pipeline_config),
            self.link,
        ))
    }

    fn stage(&self, id: StageId) -> Option<&dyn AnyStage> {
        self.stages.get(id.0 as usize).map(|b| b.as_ref())
    }
}

/// Computes a Kahn topological order of the stages `0..n`, breaking ties by
/// the lowest id.
///
/// Returns [`BuildError::Cyclic`] listing the stages on or downstream of a
/// cycle if one prevents a complete ordering.
fn topological_order(n: usize, edges: &[Edge]) -> Result<Vec<usize>, BuildError> {
    let mut indegree = vec![0usize; n];
    let mut successors = vec![Vec::new(); n];
    for e in edges {
        indegree[e.to.0 as usize] += 1;
        successors[e.from.0 as usize].push(e.to.0 as usize);
    }

    let mut ready: VecDeque<usize> = (0..n).filter(|&id| indegree[id] == 0).collect();
    let mut order = Vec::with_capacity(n);
    while let Some(id) = ready.pop_front() {
        order.push(id);
        successors[id].sort_unstable();
        for &successor in &successors[id] {
            indegree[successor] -= 1;
            if indegree[successor] == 0 {
                ready.push_back(successor);
            }
        }
    }

    if order.len() != n {
        let involved = stage_ids(n, |id| indegree[id] > 0);
        return Err(BuildError::Cyclic { involved });
    }
    Ok(order)
}

/// The stages of `0..n` outside the undirected component of stage 0, ascending.
fn weakly_disconnected(n: usize, edges: &[Edge]) -> Vec<StageId> {
    let mut neighbours = vec![Vec::new(); n];
    for e in edges {
        neighbours[e.from.0 as usize].push(e.to.0 as usize);
        neighbours[e.to.0 as usize].push(e.from.0 as usize);
    }
    let mut seen = vec![false; n];
    let mut pending = if n == 0 { Vec::new() } else { vec![0] };
    while let Some(id) = pending.pop() {
        if !std::mem::replace(&mut seen[id], true) {
            pending.append(&mut neighbours[id]);
        }
    }
    stage_ids(n, |id| !seen[id])
}

fn stage_ids(n: usize, include: impl Fn(usize) -> bool) -> Vec<StageId> {
    (0..n)
        .filter(|&id| include(id))
        .map(|id| StageId(id as u32))
        .collect()
}

/// The [`PipelineConfig`] applied when a [`Chain`] is built without an
/// explicit config: single worker, empty SNR sweep, no checkpointing.
fn default_pipeline_config() -> PipelineConfig {
    PipelineConfig {
        seed: 0,
        es_n0_points_db: Vec::new(),
        target_errors: 0,
        max_frames: 0,
        heartbeat_every_frames: 0,
        checkpoint_dir: None,
        tracing_log_path: None,
        parallelism: std::num::NonZeroUsize::new(1).expect("1 is non-zero"),
        gpu_enabled: false,
        strict_gpu: false,
        diagnostic_dump_dir: None,
        inject_gpu_oom_modulus: None,
        interrupt: Default::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batch::{BitPackedBatch, LlrBatch, SymbolBatch};
    use crate::error::StageError;
    use crate::stage::{erase, ExecutionClass, Stage};
    use gf2_core::BitVec;

    struct BitId;
    impl Stage<BitPackedBatch, BitPackedBatch> for BitId {
        type Scratch = ();
        type CpuFallback = Self;
        fn process(&self, i: &BitPackedBatch, _: &mut ()) -> Result<BitPackedBatch, StageError> {
            Ok(i.clone())
        }
        fn execution_class(&self) -> ExecutionClass {
            ExecutionClass::CpuOnly
        }
    }

    struct BitToSym;
    impl Stage<BitPackedBatch, SymbolBatch> for BitToSym {
        type Scratch = ();
        type CpuFallback = Self;
        fn process(&self, i: &BitPackedBatch, _: &mut ()) -> Result<SymbolBatch, StageError> {
            let n = i.frames.len();
            Ok(SymbolBatch::new(vec![vec![]; n], vec![vec![]; n]))
        }
        fn execution_class(&self) -> ExecutionClass {
            ExecutionClass::CpuOnly
        }
    }

    struct SymToLlr;
    impl Stage<SymbolBatch, LlrBatch> for SymToLlr {
        type Scratch = ();
        type CpuFallback = Self;
        fn process(&self, i: &SymbolBatch, _: &mut ()) -> Result<LlrBatch, StageError> {
            Ok(LlrBatch::new(vec![vec![]; i.i.len()]))
        }
        fn execution_class(&self) -> ExecutionClass {
            ExecutionClass::CpuOnly
        }
    }

    /// A GPU stage with an optional CPU fallback.
    struct GpuBitId(Option<BitId>);
    impl Stage<BitPackedBatch, BitPackedBatch> for GpuBitId {
        type Scratch = ();
        type CpuFallback = BitId;
        fn process(&self, i: &BitPackedBatch, _: &mut ()) -> Result<BitPackedBatch, StageError> {
            Ok(i.clone())
        }
        fn execution_class(&self) -> ExecutionClass {
            ExecutionClass::GpuOnly
        }
        fn cpu_fallback(&self) -> Option<&BitId> {
            self.0.as_ref()
        }
    }

    #[test]
    fn test_stage_id_ordering() {
        assert!(StageId(0) < StageId(1));
        assert_eq!(StageId(5), StageId(5));
    }

    #[test]
    fn test_add_assigns_sequential_ids() {
        let mut chain = Chain::new();
        let a = chain.add(erase(BitId));
        let b = chain.add(erase(BitId));
        assert_eq!(a, StageId(0));
        assert_eq!(b, StageId(1));
    }

    #[test]
    fn test_connect_compatible_types_records_edge() {
        let mut chain = Chain::new();
        let a = chain.add(erase(BitToSym));
        let b = chain.add(erase(SymToLlr));
        chain.connect(a, b).expect("Symbol → Symbol is compatible");
        let pipeline = chain.build().expect("valid linear chain");
        assert_eq!(pipeline.stage_count(), 2);
        assert_eq!(pipeline.edges().len(), 1);
    }

    #[test]
    fn test_connect_incompatible_types_is_type_mismatch() {
        let mut chain = Chain::new();
        let s = chain.add(erase(SymToLlr));
        let b = chain.add(erase(BitId));
        match chain.connect(s, b) {
            Err(BuildError::TypeMismatch {
                from_stage,
                to_stage,
                ..
            }) => {
                assert_eq!(from_stage, s);
                assert_eq!(to_stage, b);
            }
            other => panic!("expected TypeMismatch, got {other:?}"),
        }
    }

    #[test]
    fn test_connect_unknown_id_is_unknown_stage() {
        let mut chain = Chain::new();
        let a = chain.add(erase(BitId));
        for (from, to) in [(a, StageId(99)), (StageId(99), a)] {
            match chain.connect(from, to) {
                Err(BuildError::UnknownStage { stage }) => assert_eq!(stage, StageId(99)),
                other => panic!("expected UnknownStage, got {other:?}"),
            }
        }
    }

    #[test]
    fn test_build_detects_cycle() {
        let mut chain = Chain::new();
        let a = chain.add(erase(BitId));
        let b = chain.add(erase(BitId));
        chain.connect(a, b).unwrap();
        chain.connect(b, a).unwrap();
        match chain.build() {
            Err(BuildError::Cyclic { involved }) => {
                assert_eq!(involved, vec![a, b]);
            }
            Err(other) => panic!("expected Cyclic, got {other:?}"),
            Ok(_) => panic!("expected Cyclic, got a built pipeline"),
        }
    }

    #[test]
    fn test_build_detects_disconnected_components() {
        let mut chain = Chain::new();
        let a = chain.add(erase(BitId));
        let b = chain.add(erase(BitId));
        chain.connect(a, b).unwrap();
        let c = chain.add(erase(BitId));
        let d = chain.add(erase(BitId));
        chain.connect(c, d).unwrap();
        match chain.build() {
            Err(BuildError::Disconnected { stages }) => {
                // The reported set is the complement of the component holding
                // the lowest id.
                assert_eq!(stages, vec![c, d]);
            }
            Err(other) => panic!("expected Disconnected, got {other:?}"),
            Ok(_) => panic!("expected Disconnected, got a built pipeline"),
        }
    }

    #[test]
    fn test_build_rejects_gpu_stage_without_fallback() {
        let mut chain = Chain::new();
        let s = chain.add(erase(BitId));
        let g = chain.add(erase(GpuBitId(None)));
        chain.connect(s, g).unwrap();
        match chain.build() {
            Err(BuildError::NoFallback { gpu_stage }) => assert_eq!(gpu_stage, g),
            Err(other) => panic!("expected NoFallback, got {other:?}"),
            Ok(_) => panic!("expected NoFallback, got a built pipeline"),
        }
    }

    #[test]
    fn test_build_accepts_gpu_stage_with_fallback() {
        let mut chain = Chain::new();
        chain.add(erase(GpuBitId(Some(BitId))));
        let pipeline = chain.build().expect("the GPU stage has a fallback");
        assert_eq!(pipeline.stage_count(), 1);
    }

    #[test]
    fn test_build_branching_dag_topological_order() {
        let mut chain = Chain::new();
        let a = chain.add(erase(BitId));
        let b = chain.add(erase(BitId));
        let c = chain.add(erase(BitId));
        let d = chain.add(erase(BitId));
        chain.connect(a, b).unwrap();
        chain.connect(a, c).unwrap();
        chain.connect(b, d).unwrap();
        chain.connect(c, d).unwrap();
        let pipeline = chain.build().expect("valid DAG");
        assert_eq!(pipeline.stage_count(), 4);
        assert_eq!(pipeline.edges().len(), 4);
    }

    #[test]
    fn test_empty_chain_builds_empty_pipeline() {
        let chain = Chain::new();
        let pipeline = chain.build().expect("empty chain is vacuously valid");
        assert_eq!(pipeline.stage_count(), 0);
    }

    #[test]
    fn test_single_stage_chain_is_connected() {
        let mut chain = Chain::new();
        chain.add(erase(BitId));
        let pipeline = chain.build().expect("a single stage is connected");
        assert_eq!(pipeline.stage_count(), 1);
    }

    #[test]
    fn test_bitid_processes_a_real_batch() {
        let s = BitId;
        let out = s
            .process(&BitPackedBatch::new(vec![BitVec::zeros(8)]), &mut ())
            .unwrap();
        assert_eq!(out.frames[0].len(), 8);
    }

    #[test]
    fn test_edge_positions_remapped_after_non_topo_insertion() {
        // Insertion: C = StageId(0), M = StageId(1), P = StageId(2), with
        // P → M → C. Post-sort positions: P→0, M→1, C→2.
        let mut chain = Chain::new();
        let c = chain.add(erase(SymToLlr));
        let m = chain.add(erase(BitToSym));
        let p = chain.add(erase(BitId));
        chain.connect(p, m).unwrap();
        chain.connect(m, c).unwrap();
        let pipeline = chain.build().expect("valid non-topo-inserted chain");

        assert_eq!(pipeline.stage_count(), 3);
        assert_eq!(pipeline.edges().len(), 2);

        use crate::batch::{BitPackedBatch, LlrBatch, SymbolBatch};
        use std::any::TypeId;
        let stages = pipeline.stages();
        assert_eq!(stages[0].input_type(), TypeId::of::<BitPackedBatch>());
        assert_eq!(stages[0].output_type(), TypeId::of::<BitPackedBatch>());
        assert_eq!(stages[1].input_type(), TypeId::of::<BitPackedBatch>());
        assert_eq!(stages[1].output_type(), TypeId::of::<SymbolBatch>());
        assert_eq!(stages[2].input_type(), TypeId::of::<SymbolBatch>());
        assert_eq!(stages[2].output_type(), TypeId::of::<LlrBatch>());

        let edges = pipeline.edges();
        let mut sorted_edges = edges.to_vec();
        sorted_edges.sort_by_key(|e| e.from);

        assert_eq!(
            sorted_edges[0].from,
            StageId(0),
            "P→M edge from must be position 0 (P)"
        );
        assert_eq!(
            sorted_edges[0].to,
            StageId(1),
            "P→M edge to must be position 1 (M)"
        );
        assert_eq!(
            sorted_edges[1].from,
            StageId(1),
            "M→C edge from must be position 1 (M)"
        );
        assert_eq!(
            sorted_edges[1].to,
            StageId(2),
            "M→C edge to must be position 2 (C)"
        );
    }

    #[test]
    fn test_chain_default_is_same_as_new() {
        let chain = Chain::default();
        let pipeline = chain.build().unwrap();
        assert_eq!(
            pipeline.stage_count(),
            0,
            "default chain builds an empty pipeline"
        );
    }
}
