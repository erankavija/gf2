//! Population density evolution for unquantized flooding normalized min-sum.
//!
//! Each edge type carries independent empirical variable-to-check and
//! check-to-variable LLR densities. Incoming sockets draw independently with
//! replacement; repeated sockets of a type are distinct edges. Node types are
//! selected in proportion to their node weight times their socket multiplicity.
//! Channel LLRs for the all-zero word are natural-log LLRs distributed as
//! `N(mu, 2 mu)`, with `mu = 4 R Eb/N0` and linear `Eb/N0`.
//!
//! Estimates have finite-population noise; bisection precision bounds the
//! search interval, not statistical uncertainty. In particular, a population
//! should resolve the target error probability with many samples. A plain
//! degree-distribution model can miss a structured ensemble's fixed points
//! (@/issue/3461a52a).
//!
//! ```
//! use gf2_coding::ldpc::density_evolution::{DeConfig, Ensemble};
//!
//! let ensemble = Ensemble::degree_distributions(&[(3, 1.0)], &[(6, 1.0)])?;
//! let config = DeConfig::dvb_t2(4096, 20, 0.01, [gf2_coding::EbN0Db(-2.0), gf2_coding::EbN0Db(6.0)]);
//! let threshold = ensemble.threshold(&config, 0.75)?;
//! assert!(threshold.passing_eb_n0_db > threshold.failing_eb_n0_db);
//! # Ok::<(), gf2_coding::ldpc::density_evolution::DeError>(())
//! ```

#[cfg(test)]
mod audit;
mod joint;

use crate::EbN0Db;
#[cfg(test)]
use audit::BlockRng;
use gf2_core::rng::splitmix64;
use rand::distributions::{Distribution, Uniform};
#[cfg(not(test))]
use rand::rngs::StdRng as BlockRng;
use rand::{Rng, SeedableRng};
use rand_distr::StandardNormal;
#[cfg(feature = "parallel")]
use rayon::prelude::*;
use std::fmt;

/// Samples per independently seeded block; fixes the reproducibility partition.
pub const DE_SAMPLE_BLOCK_SIZE: usize = 1024;

/// Maximum geometric bracket expansions per factor in [`Ensemble::optimal_factor`].
pub const DE_MAX_BRACKET_EXPANSIONS: usize = 8;

/// Index of an edge population in an [`Ensemble`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EdgeType(pub usize);

/// Channel-state probabilities of a variable type; the weights sum to one.
///
/// Gaussian observations use the ensemble's effective rate. Erasure is LLR
/// zero (puncturing); known zero is positive infinity (shortening).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChannelMix {
    /// Probability of a BPSK AWGN observation.
    pub gaussian: f64,
    /// Probability of an erased observation.
    pub erased: f64,
    /// Probability of a known-zero bit.
    pub known: f64,
}

impl ChannelMix {
    /// All bits have Gaussian channel observations.
    pub const GAUSSIAN: Self = Self {
        gaussian: 1.0,
        erased: 0.0,
        known: 0.0,
    };
    /// All bits are punctured.
    pub const ERASED: Self = Self {
        gaussian: 0.0,
        erased: 1.0,
        known: 0.0,
    };
    /// All bits are known zeros.
    pub const KNOWN: Self = Self {
        gaussian: 0.0,
        erased: 0.0,
        known: 1.0,
    };

    fn validate(self) -> bool {
        [self.gaussian, self.erased, self.known]
            .iter()
            .all(|&x| x.is_finite() && x >= 0.0)
            && (self.gaussian + self.erased + self.known - 1.0).abs() <= 1e-12
    }

    fn non_known(self) -> f64 {
        self.gaussian + self.erased
    }

    fn sample(self, rng: &mut BlockRng, mean: f64, sigma: f64) -> f64 {
        let state = if self.gaussian == 1.0 {
            0.0
        } else {
            rng.gen::<f64>()
        };
        if state < self.gaussian {
            let normal: f64 = StandardNormal.sample(rng);
            mean + sigma * normal
        } else if state < self.gaussian + self.erased {
            0.0
        } else {
            f64::INFINITY
        }
    }
}

/// Variable-node class, weighted by its relative number of nodes.
#[derive(Debug, Clone, PartialEq)]
pub struct VariableType {
    /// Nonnegative node weight, normalized across variable types by the engine.
    pub weight: f64,
    /// Incident sockets, including repetitions of an edge type.
    pub sockets: Vec<EdgeType>,
    /// Distribution of the channel state of a node of this type.
    pub channel: ChannelMix,
}

/// Check-node class, weighted by its relative number of nodes.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckType {
    /// Nonnegative node weight, normalized across check types by the engine.
    pub weight: f64,
    /// Incident sockets, including repetitions of an edge type.
    pub sockets: Vec<EdgeType>,
}

/// Stopping rule applied after each full flooding iteration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeStoppingRule {
    /// Stop at the first bit error probability strictly below the target, or cap.
    TargetOrCap,
    /// Always run to the cap, recording whether the target was reached earlier.
    IterationCap,
}

/// All numerical and search parameters of a density-evolution computation.
///
/// There is no implicit configuration. The named constructors supply only the
/// fixed `de-configuration` values of @/issue/3461a52a; every field is overridable.
#[derive(Clone, Debug, PartialEq)]
pub struct DeConfig {
    /// Seed for independent `rand` 0.8 `StdRng` sample-block streams, keyed by
    /// SNR, iteration, edge (or APP variable) type, phase and block index.
    pub seed: u64,
    /// Number of samples in each edge population and each variable-type APP.
    pub sample_count: usize,
    /// Candidate NMS factors in `(0, 1]`; their input order is retained.
    pub factor_grid: Vec<f64>,
    /// Maximum width in dB of the returned failing/passing threshold interval.
    pub threshold_precision_db: f64,
    /// Finite increasing `[lower, upper]` SNR bracket in dB; lower must fail
    /// and upper must reach the target for [`Ensemble::threshold`].
    /// [`Ensemble::optimal_factor`] expands this bracket separately per factor.
    pub threshold_bracket_eb_n0_db: [EbN0Db; 2],
    /// Iteration stopping rule.
    pub stopping_rule: DeStoppingRule,
    /// Positive maximum number of flooding iterations.
    pub iteration_cap: usize,
    /// Target bit error over non-known nodes, strictly between zero and 0.5:
    /// weighted APP error divided by the total Gaussian and erased node mass.
    /// Punctured nodes contribute to this population; known nodes do not.
    pub target_bit_error_probability: f64,
}

impl DeConfig {
    /// DVB-T2 search configuration: seed 3461, factors `0.5..=1.0` in steps
    /// of 0.025, 0.05 dB bisection precision, and target-or-cap stopping.
    pub fn dvb_t2(
        sample_count: usize,
        iteration_cap: usize,
        target_bit_error_probability: f64,
        threshold_bracket_eb_n0_db: [EbN0Db; 2],
    ) -> Self {
        Self {
            seed: 3461,
            sample_count,
            factor_grid: (20..=40).map(|i| f64::from(i) / 40.0).collect(),
            threshold_precision_db: 0.05,
            threshold_bracket_eb_n0_db,
            stopping_rule: DeStoppingRule::TargetOrCap,
            iteration_cap,
            target_bit_error_probability,
        }
    }

    /// NR search configuration, as [`Self::dvb_t2`] with 0.1 dB precision.
    pub fn nr(
        sample_count: usize,
        iteration_cap: usize,
        target_bit_error_probability: f64,
        threshold_bracket_eb_n0_db: [EbN0Db; 2],
    ) -> Self {
        Self {
            threshold_precision_db: 0.1,
            ..Self::dvb_t2(
                sample_count,
                iteration_cap,
                target_bit_error_probability,
                threshold_bracket_eb_n0_db,
            )
        }
    }

    fn validate(&self) -> Result<(), DeError> {
        let [lower, upper] = self.threshold_bracket_eb_n0_db;
        if self.sample_count == 0 || self.iteration_cap == 0 {
            return Err(DeError::InvalidConfig(
                "sample count and iteration cap must be positive",
            ));
        }
        if self.factor_grid.is_empty() || self.factor_grid.iter().any(|&f| !valid_factor(f)) {
            return Err(DeError::InvalidConfig(
                "factor grid must be nonempty with factors in (0, 1]",
            ));
        }
        if !self.threshold_precision_db.is_finite()
            || self.threshold_precision_db <= 0.0
            || !lower.0.is_finite()
            || !upper.0.is_finite()
            || lower >= upper
            || !(upper.0 - lower.0).is_finite()
        {
            return Err(DeError::InvalidConfig(
                "precision must be positive and bracket finite and increasing",
            ));
        }
        if !self.target_bit_error_probability.is_finite()
            || self.target_bit_error_probability <= 0.0
            || self.target_bit_error_probability >= 0.5
        {
            return Err(DeError::InvalidConfig(
                "target bit error probability must lie in (0, 0.5)",
            ));
        }
        Ok(())
    }
}

/// Invalid model/search input or a threshold outside the declared bracket.
#[derive(Debug, Clone, PartialEq)]
pub enum DeError {
    /// Invalid ensemble weights, sockets, channel mix or effective rate.
    InvalidEnsemble(&'static str),
    /// Invalid computation parameters or an SNR outside finite LLR arithmetic.
    InvalidConfig(&'static str),
    /// NMS factors must be finite and in `(0, 1]`.
    InvalidFactor,
    /// A bisection endpoint fails its required convergence classification.
    UnbracketedThreshold {
        /// Factor whose endpoints were evaluated.
        factor: f64,
        /// Whether the declared lower endpoint reached the target.
        lower_reached_target: bool,
        /// Whether the declared upper endpoint reached the target.
        upper_reached_target: bool,
    },
}

impl fmt::Display for DeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidEnsemble(reason) => write!(f, "invalid DE ensemble: {reason}"),
            Self::InvalidConfig(reason) => write!(f, "invalid DE configuration: {reason}"),
            Self::InvalidFactor => write!(f, "NMS factor must be finite and in (0, 1]"),
            Self::UnbracketedThreshold { factor, lower_reached_target, upper_reached_target } =>
                write!(f, "DE threshold unbracketed at factor {factor}: lower reached target={lower_reached_target}, upper reached target={upper_reached_target}"),
        }
    }
}

impl std::error::Error for DeError {}

/// Final densities and non-known-node bit error probability at one SNR.
#[derive(Clone, PartialEq)]
pub struct DeEvolution {
    /// Error probability after the final iteration over non-known nodes,
    /// including punctured nodes; zero LLR contributes 1/2.
    pub bit_error_probability: f64,
    /// Final unconditional APP error per variable type in construction order,
    /// including its known fraction. Zero-weight types are skipped and report 0.
    pub variable_bit_error_probabilities: Vec<f64>,
    /// Non-known-node APP error after each iteration; its length is the number
    /// of completed iterations. The initial channel-only state is excluded.
    pub error_history: Vec<f64>,
    /// Whether any completed iteration had error strictly below the target.
    pub reached_target: bool,
    /// Final variable-to-check LLR populations, indexed by edge type.
    pub variable_to_check: Vec<Vec<f64>>,
    /// Final check-to-variable LLR populations, indexed by edge type.
    pub check_to_variable: Vec<Vec<f64>>,
}

impl std::fmt::Debug for DeEvolution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeEvolution")
            .field("bit_error_probability", &self.bit_error_probability)
            .field("reached_target", &self.reached_target)
            .field("iterations", &self.error_history.len())
            .field(
                "variable_types",
                &self.variable_bit_error_probabilities.len(),
            )
            .field("edge_types", &self.variable_to_check.len())
            .field(
                "population_width",
                &self.variable_to_check.first().map_or(0, Vec::len),
            )
            .finish_non_exhaustive()
    }
}

/// Threshold estimate at a factor, bounded by a failing and a passing SNR.
///
/// The passing endpoint is the reported threshold; their difference is at
/// most the configured precision. Sampling noise can violate SNR monotonicity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeThreshold {
    /// NMS factor.
    pub factor: f64,
    /// Last failing endpoint in dB.
    pub failing_eb_n0_db: EbN0Db,
    /// Last passing endpoint in dB, the threshold estimate.
    pub passing_eb_n0_db: EbN0Db,
}

/// Grid search result, including every factor's threshold.
#[derive(Clone, PartialEq)]
pub struct DeOptimum {
    /// Smallest passing threshold; equal thresholds prefer the smaller factor.
    pub optimal: DeThreshold,
    /// Thresholds in the declared factor-grid order.
    pub per_factor: Vec<DeThreshold>,
}

impl std::fmt::Debug for DeOptimum {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeOptimum")
            .field("optimal", &self.optimal)
            .field("factors", &self.per_factor.len())
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
struct Route {
    node: usize,
    cumulative: f64,
    sockets: Vec<EdgeType>,
    channel: ChannelMix,
}

#[derive(Clone)]
struct Routes(Vec<Route>);

impl Routes {
    fn new(nodes: impl Iterator<Item = (f64, Vec<EdgeType>, ChannelMix)>, edge: EdgeType) -> Self {
        let mut total = 0.0;
        let mut routes = Vec::new();
        for (node, (weight, mut sockets, channel)) in nodes.enumerate() {
            let count = sockets.iter().filter(|&&e| e == edge).count();
            if weight == 0.0 || count == 0 {
                continue;
            }
            total += weight * count as f64;
            sockets.remove(sockets.iter().position(|&e| e == edge).unwrap());
            routes.push(Route {
                node,
                cumulative: total,
                sockets,
                channel,
            });
        }
        for route in &mut routes {
            route.cumulative /= total;
        }
        routes.last_mut().unwrap().cumulative = 1.0;
        Self(routes)
    }

    fn sample(&self, rng: &mut BlockRng) -> &Route {
        if self.0.len() == 1 {
            return &self.0[0];
        }
        let u = rng.gen::<f64>();
        &self.0[self.0.partition_point(|route| route.cumulative <= u)]
    }

    fn check_messages(
        &self,
        block: &mut [f64],
        inputs: &[Vec<f64>],
        rng: &mut BlockRng,
        factor: f64,
    ) {
        self.messages(
            block,
            inputs,
            rng,
            |route, _| {
                if route.sockets.is_empty() {
                    0.0
                } else {
                    f64::INFINITY
                }
            },
            check_update,
        );
        for llr in block {
            *llr *= factor;
        }
    }

    fn messages(
        &self,
        block: &mut [f64],
        inputs: &[Vec<f64>],
        rng: &mut BlockRng,
        init: impl Fn(&Route, &mut BlockRng) -> f64,
        reduce: impl Fn(f64, f64) -> f64,
    ) {
        let width = inputs[0].len();
        // Unroll eight independent reductions. Bound the scratch to one block
        // of indices regardless of the node degree.
        const LANES: usize = 8;
        const MAX_SOCKETS: usize = DE_SAMPLE_BLOCK_SIZE / LANES;
        if let [route] = self.0.as_slice() {
            if width > 1 && width.is_power_of_two() && route.sockets.len() <= MAX_SOCKETS {
                // Uniform<usize> in rand 0.8 takes the high bits without rejection
                // for this width. Stage the indices in sample order; then gather
                // from one population at a time, keeping each sum in socket order.
                let shift = usize::BITS - width.ilog2();
                let mut scratch = [[0usize; LANES]; MAX_SOCKETS];
                let draws = &mut scratch[..route.sockets.len()];
                for group in block.chunks_mut(LANES) {
                    for (i, start) in group.iter_mut().enumerate() {
                        *start = init(route, rng);
                        for draw in &mut *draws {
                            draw[i] = rng.gen::<usize>() >> shift;
                        }
                    }
                    for (edge, indices) in route.sockets.iter().zip(&*draws) {
                        #[cfg(test)]
                        rng.gathered(group.len());
                        let input = &inputs[edge.0];
                        for (out, &index) in group.iter_mut().zip(indices) {
                            *out = reduce(*out, input[index]);
                        }
                    }
                }
                return;
            }
        }
        let index = Uniform::new(0, width);
        for out in block {
            let route = self.sample(rng);
            let mut llr = init(route, rng);
            for edge in &route.sockets {
                #[cfg(test)]
                rng.gathered(1);
                llr = reduce(llr, inputs[edge.0][index.sample(rng)]);
            }
            *out = llr;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kernel {
    Automatic,
    Reference,
}

/// An edge-typed, locally cycle-free ensemble with independent socket inputs.
///
/// Variable and check node weights are normalized separately. Their induced
/// edge-type fractions must agree. The effective AWGN rate is supplied
/// explicitly to cover puncturing and shortening; it need not be the mother
/// graph's design rate. All arithmetic is `f64`, without quantization or clipping.
#[derive(Clone)]
pub struct Ensemble {
    rate: f64,
    non_known_mass: f64,
    variables: Vec<VariableType>,
    variable_routes: Vec<Routes>,
    check_routes: Vec<Routes>,
    kernel: Kernel,
    #[cfg(test)]
    guard_probe: Option<f64>,
    #[cfg(test)]
    audit: Option<audit::Audit>,
}

impl std::fmt::Debug for Ensemble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ensemble")
            .field("rate", &self.rate)
            .field("variable_types", &self.variables.len())
            .field("edge_types", &self.variable_routes.len())
            .finish_non_exhaustive()
    }
}

impl Ensemble {
    /// Validates and compiles weighted node sockets into edge-perspective routes.
    ///
    /// Isolated variable nodes are supported. A degree-one check sends zero,
    /// matching the flooding decoder's empty-input convention.
    /// Route storage is at most quadratic in a node's degree.
    ///
    /// # Errors
    ///
    /// Returns [`DeError::InvalidEnsemble`] for invalid rate, weights, mixes or
    /// indices, a check without sockets, unused edge types, unequal variable
    /// and check edge-type fractions, zero non-known mass, or a positive weight
    /// that underflows to zero during normalization.
    pub fn new(
        rate: f64,
        edge_type_count: usize,
        mut variables: Vec<VariableType>,
        mut checks: Vec<CheckType>,
    ) -> Result<Self, DeError> {
        if !rate.is_finite() || rate <= 0.0 || rate > 1.0 || edge_type_count == 0 {
            return Err(DeError::InvalidEnsemble(
                "rate must be in (0, 1] and edge type count positive",
            ));
        }
        if variables.iter().any(|v| !v.channel.validate())
            || checks.iter().any(|c| c.sockets.is_empty())
        {
            return Err(DeError::InvalidEnsemble(
                "invalid channel mix or empty check sockets",
            ));
        }
        let variable_edges = validate_nodes(
            variables.iter().map(|v| (v.weight, &v.sockets)),
            edge_type_count,
        )?;
        let check_edges = validate_nodes(
            checks.iter().map(|c| (c.weight, &c.sockets)),
            edge_type_count,
        )?;
        if variable_edges
            .iter()
            .zip(&check_edges)
            .any(|(a, b)| (a - b).abs() > 1e-10)
        {
            return Err(DeError::InvalidEnsemble(
                "variable and check edge-type fractions must agree",
            ));
        }
        let variable_weight: f64 = variables.iter().map(|v| v.weight).sum();
        let check_weight: f64 = checks.iter().map(|c| c.weight).sum();
        for v in &mut variables {
            v.weight = weight_fraction(v.weight, variable_weight)?;
        }
        for c in &mut checks {
            c.weight = weight_fraction(c.weight, check_weight)?;
        }
        let mut non_known_mass = 0.0;
        for variable in &variables {
            let non_known = variable.channel.non_known();
            let mass = variable.weight * non_known;
            if mass == 0.0 && variable.weight > 0.0 && non_known > 0.0 {
                return Err(DeError::InvalidEnsemble("non-known node mass underflows"));
            }
            non_known_mass += mass;
        }
        if non_known_mass <= 0.0 {
            return Err(DeError::InvalidEnsemble(
                "non-known variable mass must be positive",
            ));
        }
        let variable_routes = (0..edge_type_count)
            .map(|e| {
                Routes::new(
                    variables
                        .iter()
                        .map(|v| (v.weight, v.sockets.clone(), v.channel)),
                    EdgeType(e),
                )
            })
            .collect();
        let check_routes = (0..edge_type_count)
            .map(|e| {
                Routes::new(
                    checks
                        .iter()
                        .map(|c| (c.weight, c.sockets.clone(), ChannelMix::ERASED)),
                    EdgeType(e),
                )
            })
            .collect();
        Ok(Self {
            rate,
            non_known_mass,
            variables,
            variable_routes,
            check_routes,
            kernel: Kernel::Automatic,
            #[cfg(test)]
            guard_probe: None,
            #[cfg(test)]
            audit: None,
        })
    }

    /// Constructs the one-edge-type instance of edge-perspective `(lambda,rho)`.
    ///
    /// Entries are `(positive degree, nonnegative relative edge weight)`.
    /// Node weights are proportional to edge weight divided by degree, and
    /// `R = 1 - sum(rho_j/j) / sum(lambda_i/i)` after normalizing edge weights.
    /// Invalid distributions or nonpositive design rate return an error.
    pub fn degree_distributions(
        lambda: &[(usize, f64)],
        rho: &[(usize, f64)],
    ) -> Result<Self, DeError> {
        let variable_weights = degree_weights(lambda)?;
        let check_weights = degree_weights(rho)?;
        let rate = 1.0 - check_weights.iter().sum::<f64>() / variable_weights.iter().sum::<f64>();
        let variables = lambda
            .iter()
            .zip(variable_weights)
            .map(|(&(d, _), weight)| VariableType {
                weight,
                sockets: vec![EdgeType(0); d],
                channel: ChannelMix::GAUSSIAN,
            })
            .collect();
        let checks = rho
            .iter()
            .zip(check_weights)
            .map(|(&(d, _), weight)| CheckType {
                weight,
                sockets: vec![EdgeType(0); d],
            })
            .collect();
        Self::new(rate, 1, variables, checks)
    }

    /// Selects the unpruned reference kernel for every call to
    /// [`evolve`](Self::evolve), including those made by [`threshold`](Self::threshold)
    /// and [`optimal_factor`](Self::optimal_factor).
    ///
    /// The default may skip independent constant populations and neutral
    /// gathers. Both paths use the same seeded streams for live samples
    /// and return bit-identical results. The selection takes constant time
    /// and leaves the worker pool and stopping rule unchanged.
    #[must_use]
    pub fn with_reference_kernel(mut self) -> Self {
        self.kernel = Kernel::Reference;
        self
    }

    /// Evolves channel-initialized populations at `eb_n0_db` and NMS `factor`.
    ///
    /// For a fixed binary and configuration, results are bit-identical regardless
    /// of worker count or the `parallel` feature: each [`DE_SAMPLE_BLOCK_SIZE`]
    /// block has an independent stream keyed by seed, SNR, iteration, type and
    /// phase. With `parallel`, blocks run in the current Rayon pool; otherwise
    /// the same blocks run sequentially. Invalid configuration, factor or
    /// nonrepresentable channel variance returns an error. There are no
    /// message saturation bounds.
    ///
    /// For population size N, E edge types, V variable types, maximum degree D,
    /// and T node types, each iteration costs O(N (E (D + log T) + V (D + 1)));
    /// message storage is O(N E), with two populations of 8-byte `f64` messages
    /// per edge type, plus an N-element APP scratch buffer, an edge ordering,
    /// compiled routes, at most O((E + V) D) live socket indices and at most
    /// one sample block of indices per active worker. A non-finite negative
    /// message, NaN or negative zero can require one unpruned replay.
    pub fn evolve(
        &self,
        config: &DeConfig,
        factor: f64,
        eb_n0_db: EbN0Db,
    ) -> Result<DeEvolution, DeError> {
        config.validate()?;
        if !valid_factor(factor) {
            return Err(DeError::InvalidFactor);
        }
        let mean = 4.0 * self.rate * 10.0_f64.powf(eb_n0_db.0 / 10.0);
        if !eb_n0_db.0.is_finite() || !mean.is_finite() || mean <= 0.0 || !(2.0 * mean).is_finite()
        {
            return Err(DeError::InvalidConfig(
                "SNR must yield finite positive channel mean and variance",
            ));
        }
        let mut streams = SampleStreams {
            plan: joint::Plan::compile(self, config),
            seed: config.seed,
            snr_bits: eb_n0_db.0.to_bits(),
            #[cfg(test)]
            audit: self.audit.clone(),
        };
        loop {
            if let Some(evolution) = self.evaluate(config, factor, mean, &streams) {
                return Ok(evolution);
            }
            // Discard all work if an exceptional input invalidates an elision.
            streams.plan = None;
            #[cfg(test)]
            if let Some(audit) = &streams.audit {
                audit.lock().unwrap().clear();
            }
        }
    }

    fn evaluate(
        &self,
        config: &DeConfig,
        factor: f64,
        mean: f64,
        streams: &SampleStreams,
    ) -> Option<DeEvolution> {
        let sigma = (2.0 * mean).sqrt();
        let index = Uniform::new(0, config.sample_count);
        let mut variable_to_check =
            vec![vec![0.0; config.sample_count]; self.variable_routes.len()];
        streams.fill_edges(
            &mut variable_to_check,
            &self.variable_routes,
            0,
            Phase::Channel,
            |_, routes, rng, block| {
                for out in block {
                    *out = routes.sample(rng).channel.sample(rng, mean, sigma);
                }
            },
        );
        if streams.plan.as_ref().is_some_and(joint::Plan::invalid) {
            return None;
        }
        let mut check_to_variable = vec![vec![0.0; config.sample_count]; self.check_routes.len()];
        let mut app_errors = vec![0.0; config.sample_count];
        let mut result = DeEvolution {
            bit_error_probability: 0.0,
            variable_bit_error_probabilities: vec![0.0; self.variables.len()],
            error_history: Vec::new(),
            reached_target: false,
            variable_to_check: Vec::new(),
            check_to_variable: Vec::new(),
        };
        for iteration in 0..config.iteration_cap {
            streams.fill_edges(
                &mut check_to_variable,
                &self.check_routes,
                iteration,
                Phase::Check,
                |edge, routes, rng, block| {
                    if let Some(plan) = &streams.plan {
                        plan.check(edge, block, &variable_to_check, rng, factor);
                    } else {
                        routes.check_messages(block, &variable_to_check, rng, factor);
                    }
                },
            );
            streams.fill_edges(
                &mut variable_to_check,
                &self.variable_routes,
                iteration,
                Phase::Variable,
                |edge, routes, rng, block| {
                    if let Some(plan) = &streams.plan {
                        return plan.sum(
                            &plan.variables[edge],
                            block,
                            &check_to_variable,
                            rng,
                            |rng| routes.0[0].channel.sample(rng, mean, sigma),
                        );
                    }
                    routes.messages(
                        block,
                        &check_to_variable,
                        rng,
                        |route, rng| route.channel.sample(rng, mean, sigma),
                        |llr, input| llr + input,
                    );
                },
            );
            #[cfg(test)]
            if let (Some(probe), Some(plan)) = (self.guard_probe, &streams.plan) {
                plan.guard(&[probe]);
            }
            if streams.plan.as_ref().is_some_and(joint::Plan::invalid) {
                return None;
            }
            let mut probability = 0.0;
            for (variable_type, (variable, error)) in self
                .variables
                .iter()
                .zip(&mut result.variable_bit_error_probabilities)
                .enumerate()
            {
                let non_known = variable.channel.non_known();
                if variable.weight == 0.0 || non_known == 0.0 {
                    continue;
                }
                let gaussian = variable.channel.gaussian / non_known;
                let conditional = ChannelMix {
                    gaussian,
                    erased: 1.0 - gaussian,
                    known: 0.0,
                };
                streams.fill(
                    &mut app_errors,
                    iteration,
                    variable_type,
                    Phase::App,
                    |rng, block| {
                        if let Some(plan) = &streams.plan {
                            plan.sum(
                                &plan.app[variable_type],
                                block,
                                &check_to_variable,
                                rng,
                                |rng| conditional.sample(rng, mean, sigma),
                            );
                            for output in block {
                                *output = app_error(*output);
                            }
                        } else {
                            for output in block {
                                let mut llr = conditional.sample(rng, mean, sigma);
                                for edge in &variable.sockets {
                                    #[cfg(test)]
                                    rng.gathered(1);
                                    llr += check_to_variable[edge.0][index.sample(rng)];
                                }
                                *output = app_error(llr);
                            }
                        }
                    },
                );
                let conditional_error = app_errors.iter().sum::<f64>() / config.sample_count as f64;
                *error = non_known * conditional_error;
                let mass_fraction = (variable.weight * non_known) / self.non_known_mass;
                probability += mass_fraction * conditional_error;
            }
            if streams.plan.as_ref().is_some_and(joint::Plan::invalid) {
                return None;
            }
            result.bit_error_probability = probability;
            result.error_history.push(probability);
            result.reached_target |= probability < config.target_bit_error_probability;
            if result.reached_target && config.stopping_rule == DeStoppingRule::TargetOrCap {
                break;
            }
        }
        result.variable_to_check = variable_to_check;
        result.check_to_variable = check_to_variable;
        Some(result)
    }

    /// Bisects the declared SNR bracket, returning its passing endpoint as the
    /// threshold estimate. Both endpoints are checked; an unbracketed threshold
    /// returns an error. The target is weighted APP error divided by the
    /// non-known mass `sum(weight * (channel.gaussian + channel.erased))`.
    /// Each SNR uses independently keyed, reproducible sampling streams.
    ///
    /// Costs O(log2(bracket width / precision)) evolution evaluations plus
    /// endpoints, with at most the declared iteration cap per evaluation.
    pub fn threshold(&self, config: &DeConfig, factor: f64) -> Result<DeThreshold, DeError> {
        self.threshold_with_expansion(config, factor, 0)
    }

    fn threshold_with_expansion(
        &self,
        config: &DeConfig,
        factor: f64,
        max_expansions: usize,
    ) -> Result<DeThreshold, DeError> {
        config.validate()?;
        let [mut lower, mut upper] = config.threshold_bracket_eb_n0_db.map(|snr| snr.0);
        let mut lower_reached_target = self.evolve(config, factor, EbN0Db(lower))?.reached_target;
        let mut upper_reached_target = self.evolve(config, factor, EbN0Db(upper))?.reached_target;
        for _ in 0..max_expansions {
            if !lower_reached_target && upper_reached_target {
                break;
            }
            let width = upper - lower;
            if lower_reached_target {
                lower -= width;
                lower_reached_target = self.evolve(config, factor, EbN0Db(lower))?.reached_target;
            }
            if !upper_reached_target {
                upper += width;
                upper_reached_target = self.evolve(config, factor, EbN0Db(upper))?.reached_target;
            }
        }
        if lower_reached_target || !upper_reached_target {
            return Err(DeError::UnbracketedThreshold {
                factor,
                lower_reached_target,
                upper_reached_target,
            });
        }
        while upper - lower > config.threshold_precision_db {
            let middle = lower + (upper - lower) / 2.0;
            if middle == lower || middle == upper {
                return Err(DeError::InvalidConfig(
                    "threshold precision is below floating-point resolution",
                ));
            }
            if self.evolve(config, factor, EbN0Db(middle))?.reached_target {
                upper = middle;
            } else {
                lower = middle;
            }
        }
        Ok(DeThreshold {
            factor,
            failing_eb_n0_db: EbN0Db(lower),
            passing_eb_n0_db: EbN0Db(upper),
        })
    }

    /// Returns every grid threshold and the smallest passing threshold, breaking
    /// exact ties toward the smaller factor. For each factor, a passing lower
    /// endpoint moves down by the current bracket width and a failing upper
    /// endpoint moves up by that width, for at most [`DE_MAX_BRACKET_EXPANSIONS`]
    /// rounds. An unbracketed threshold after that limit, or an SNR outside
    /// finite channel arithmetic, returns an error.
    /// Cost is the sum of the per-factor searches, including expansion endpoints.
    pub fn optimal_factor(&self, config: &DeConfig) -> Result<DeOptimum, DeError> {
        config.validate()?;
        let per_factor: Vec<_> = config
            .factor_grid
            .iter()
            .map(|&factor| self.threshold_with_expansion(config, factor, DE_MAX_BRACKET_EXPANSIONS))
            .collect::<Result<_, _>>()?;
        let optimal = *per_factor
            .iter()
            .min_by(|a, b| {
                a.passing_eb_n0_db
                    .0
                    .total_cmp(&b.passing_eb_n0_db.0)
                    .then(a.factor.total_cmp(&b.factor))
            })
            .unwrap();
        Ok(DeOptimum {
            optimal,
            per_factor,
        })
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Channel,
    Check,
    Variable,
    App,
}

struct SampleStreams {
    plan: Option<joint::Plan>,
    seed: u64,
    snr_bits: u64,
    #[cfg(test)]
    audit: Option<audit::Audit>,
}

impl SampleStreams {
    fn fill_edges(
        &self,
        populations: &mut [Vec<f64>],
        routes: &[Routes],
        iteration: usize,
        phase: Phase,
        sample: impl Fn(usize, &Routes, &mut BlockRng, &mut [f64]) + Sync,
    ) {
        // A node's outgoing populations draw from the same incoming populations.
        // Work on these together without renumbering any streams.
        let mut edges = populations.iter_mut().enumerate().collect::<Vec<_>>();
        edges.sort_unstable_by_key(|(edge, _)| routes[*edge].0[0].node);
        for group in
            edges.chunk_by_mut(|(i, _), (j, _)| routes[*i].0[0].node == routes[*j].0[0].node)
        {
            #[cfg(feature = "parallel")]
            let edges = group.par_iter_mut();
            #[cfg(not(feature = "parallel"))]
            let edges = group.iter_mut();
            edges.for_each(|(edge, population)| {
                if self
                    .plan
                    .as_ref()
                    .is_some_and(|p| p.skip(phase, *edge, population))
                {
                    return;
                }
                self.fill(population, iteration, *edge, phase, |rng, block| {
                    sample(*edge, &routes[*edge], rng, block);
                    if let Some(plan) = &self.plan {
                        if matches!(phase, Phase::Channel | Phase::Variable) {
                            plan.guard(block);
                        }
                    }
                });
            });
        }
    }

    fn fill(
        &self,
        population: &mut [f64],
        iteration: usize,
        type_index: usize,
        phase: Phase,
        sample: impl Fn(&mut BlockRng, &mut [f64]) + Sync,
    ) {
        let fill_block = |(block_index, block): (usize, &mut [f64])| {
            // A specified mix keeps block streams stable across toolchains and targets.
            let mut key = self.seed;
            for word in [
                self.snr_bits,
                iteration as u64,
                type_index as u64,
                phase as u64,
                block_index as u64,
            ] {
                key = splitmix64(&mut key) ^ word;
            }
            let mut rng = BlockRng::seed_from_u64(splitmix64(&mut key));
            #[cfg(test)]
            if self.audit.is_some() {
                rng.work = Some(audit::Work::default());
            }
            sample(&mut rng, block);
            #[cfg(test)]
            if let Some(audit) = &self.audit {
                let key = (phase as usize, iteration, type_index, block_index);
                assert!(audit
                    .lock()
                    .unwrap()
                    .insert(key, rng.work.unwrap())
                    .is_none());
            }
        };
        #[cfg(feature = "parallel")]
        population
            .par_chunks_mut(DE_SAMPLE_BLOCK_SIZE)
            .enumerate()
            .for_each(fill_block);
        #[cfg(not(feature = "parallel"))]
        population
            .chunks_mut(DE_SAMPLE_BLOCK_SIZE)
            .enumerate()
            .for_each(fill_block);
    }
}

fn valid_factor(factor: f64) -> bool {
    factor.is_finite() && factor > 0.0 && factor <= 1.0
}

fn weight_fraction(weight: f64, total: f64) -> Result<f64, DeError> {
    let fraction = weight / total;
    if weight > 0.0 && fraction == 0.0 {
        return Err(DeError::InvalidEnsemble(
            "positive weight fraction underflows",
        ));
    }
    Ok(fraction)
}

fn validate_nodes<'a>(
    nodes: impl Iterator<Item = (f64, &'a Vec<EdgeType>)>,
    count: usize,
) -> Result<Vec<f64>, DeError> {
    let mut edges = vec![0.0; count];
    let mut total_weight = 0.0;
    for (weight, sockets) in nodes {
        if !weight.is_finite() || weight < 0.0 || sockets.iter().any(|e| e.0 >= count) {
            return Err(DeError::InvalidEnsemble(
                "node weights must be nonnegative and sockets in range",
            ));
        }
        total_weight += weight;
        for edge in sockets {
            edges[edge.0] += weight;
        }
    }
    let total_edges: f64 = edges.iter().sum();
    if !total_weight.is_finite()
        || total_weight <= 0.0
        || !total_edges.is_finite()
        || edges.iter().any(|&w| w <= 0.0)
    {
        return Err(DeError::InvalidEnsemble(
            "node weight totals must be positive and finite, with every edge type used",
        ));
    }
    for weight in &mut edges {
        *weight = weight_fraction(*weight, total_edges)?;
    }
    Ok(edges)
}

fn degree_weights(distribution: &[(usize, f64)]) -> Result<Vec<f64>, DeError> {
    let total: f64 = distribution.iter().map(|&(_, w)| w).sum();
    if total <= 0.0
        || !total.is_finite()
        || distribution
            .iter()
            .any(|&(d, w)| d == 0 || !w.is_finite() || w < 0.0)
    {
        return Err(DeError::InvalidEnsemble(
            "degrees must be positive and edge weights nonnegative with positive finite total",
        ));
    }
    distribution
        .iter()
        .map(|&(degree, weight)| {
            let edge_fraction = weight_fraction(weight, total)?;
            weight_fraction(edge_fraction, degree as f64)
        })
        .collect()
}

fn app_error(llr: f64) -> f64 {
    if llr < 0.0 {
        1.0
    } else if llr == 0.0 {
        0.5
    } else {
        0.0
    }
}

fn check_update(llr: f64, input: f64) -> f64 {
    // The accumulator retains the sign even at zero. A negative zero input
    // does not change it, matching the decoder's strict comparison.
    let magnitude = llr.abs().min(input.abs());
    let sign = llr.to_bits() ^ (u64::from(input < 0.0) << 63);
    magnitude.copysign(f64::from_bits(sign))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ldpc::{min_sum_check_row, MinSumRule};
    use crate::llr::Llr;

    #[test]
    fn block_messages_match_sample_order_bit_for_bit() {
        let routes = Routes::new(
            std::iter::once((
                1.0,
                vec![EdgeType(0), EdgeType(1), EdgeType(0), EdgeType(1)],
                ChannelMix {
                    gaussian: 0.5,
                    erased: 0.25,
                    known: 0.25,
                },
            )),
            EdgeType(0),
        );
        for width in [1, 2, 4, 1024, 1025, 65_536] {
            let inputs = vec![
                (0..width).map(|i| (i as f64) - 0.5).collect(),
                (0..width).map(|i| [-0.0, 0.0, -3.0, 3.0][i % 4]).collect(),
            ];
            let index = Uniform::new(0, width);
            let mut rng = BlockRng::seed_from_u64(3461);
            let mut reference = rng.clone();
            let mut block = [0.0; 31];
            routes.messages(
                &mut block,
                &inputs,
                &mut rng,
                |route, rng| route.channel.sample(rng, 1.0, 2.0),
                |a, b| a + b,
            );
            let route = &routes.0[0];
            for sample in block {
                let mut expected = route.channel.sample(&mut reference, 1.0, 2.0);
                for edge in &route.sockets {
                    expected += inputs[edge.0][index.sample(&mut reference)];
                }
                assert_eq!(sample.to_bits(), expected.to_bits());
            }
            routes.messages(
                &mut block,
                &inputs,
                &mut rng,
                |_, _| f64::INFINITY,
                check_update,
            );
            for sample in block {
                let mut sign = 1.0;
                let mut minimum = f64::INFINITY;
                for edge in &route.sockets {
                    let input = inputs[edge.0][index.sample(&mut reference)];
                    if input < 0.0 {
                        sign = -sign;
                    }
                    minimum = minimum.min(input.abs());
                }
                assert_eq!(sample.to_bits(), (sign * minimum).to_bits());
            }
            assert_eq!(rng.gen::<u64>(), reference.gen::<u64>());
        }
    }

    #[test]
    fn population_check_update_matches_flooding_decoder() {
        let mut rng = BlockRng::seed_from_u64(3461);
        for degree in 0..=12 {
            for _ in 0..32 {
                let inputs: Vec<_> = (0..degree)
                    .map(|_| Llr::new(rng.gen_range(-8..=8) as f32))
                    .collect();
                let factor = rng.gen_range(1..=8) as f32 / 8.0;
                let mut expected = vec![Llr::zero(); degree];
                min_sum_check_row(MinSumRule::Normalized(factor), &inputs, &mut expected);
                let populations = inputs
                    .iter()
                    .map(|input| vec![f64::from(input.value())])
                    .collect::<Vec<_>>();
                for (excluded, expected) in expected.iter().enumerate() {
                    let sockets = (0..degree).map(EdgeType).collect();
                    let routes = Routes::new(
                        std::iter::once((1.0, sockets, ChannelMix::ERASED)),
                        EdgeType(excluded),
                    );
                    let mut actual = [0.0];
                    routes.check_messages(&mut actual, &populations, &mut rng, f64::from(factor));
                    assert_eq!((actual[0] as f32).to_bits(), expected.value().to_bits());
                }
            }
        }
    }
}
