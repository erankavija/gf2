use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

// Pair two of the reference's eight-sample groups within the same
// one-block index budget. A shorter or wider layout uses the reference.
const LANES: usize = 16;
const MAX_SOCKETS: usize = DE_SAMPLE_BLOCK_SIZE / LANES;

pub(super) struct Plan {
    constant: Vec<Option<f64>>,
    dormant: Vec<bool>,
    terminal: usize,
    shift: u32,
    checks: Vec<Inputs>,
    pub(super) variables: Vec<Inputs>,
    pub(super) app: Vec<Inputs>,
    invalid: AtomicBool,
}

impl Plan {
    pub(super) fn compile(graph: &Ensemble, config: &DeConfig) -> Option<Self> {
        #[cfg(test)]
        if graph.reference {
            return None;
        }
        let width = config.sample_count;
        if width < LANES
            || !width.is_power_of_two()
            || graph
                .variables
                .iter()
                .any(|v| v.sockets.len() > MAX_SOCKETS)
        {
            return None;
        }
        for routes in [&graph.variable_routes, &graph.check_routes] {
            for (edge, routes) in routes.iter().enumerate() {
                let [route] = routes.0.as_slice() else {
                    return None;
                };
                if route.sockets.len() > MAX_SOCKETS || route.sockets.contains(&EdgeType(edge)) {
                    return None;
                }
            }
        }
        let constant: Vec<_> = graph
            .variable_routes
            .iter()
            .map(|routes| {
                let route = &routes.0[0];
                if route.channel == ChannelMix::KNOWN {
                    Some(f64::INFINITY)
                } else if route.channel == ChannelMix::ERASED && route.sockets.is_empty() {
                    Some(0.0)
                } else {
                    None
                }
            })
            .collect();
        if constant.iter().all(Option::is_none) {
            return None;
        }
        // An erased leaf suppresses only the checks to its other neighbours.
        // Its own incoming message is still sampled for APP.
        let zero: Vec<_> = graph
            .check_routes
            .iter()
            .map(|routes| {
                routes.0[0]
                    .sockets
                    .iter()
                    .any(|edge| constant[edge.0] == Some(0.0))
            })
            .collect();
        let known = |edge: EdgeType| constant[edge.0] == Some(f64::INFINITY);
        let dormant = zero
            .iter()
            .enumerate()
            .map(|(i, &z)| z || known(EdgeType(i)))
            .collect();
        let sum = |sockets: &[EdgeType]| Inputs::new(sockets, |edge| zero[edge.0]);
        Some(Self {
            checks: graph
                .check_routes
                .iter()
                .map(|r| Inputs::new(&r.0[0].sockets, known))
                .collect(),
            variables: graph
                .variable_routes
                .iter()
                .map(|r| sum(&r.0[0].sockets))
                .collect(),
            app: graph.variables.iter().map(|v| sum(&v.sockets)).collect(),
            constant,
            dormant,
            // Every iteration could be the last when stopping at a target.
            terminal: match config.stopping_rule {
                DeStoppingRule::IterationCap => config.iteration_cap - 1,
                DeStoppingRule::TargetOrCap => 0,
            },
            shift: usize::BITS - width.ilog2(),
            invalid: AtomicBool::new(false),
        })
    }

    pub(super) fn skip(
        &self,
        phase: Phase,
        iteration: usize,
        edge: usize,
        output: &mut [f64],
    ) -> bool {
        match phase {
            Phase::Channel | Phase::Variable => {
                if let Some(value) = self.constant[edge] {
                    if matches!(phase, Phase::Channel) {
                        output.fill(value);
                    }
                    return true;
                }
                false
            }
            Phase::Check => iteration < self.terminal && self.dormant[edge],
            Phase::App => false,
        }
    }

    // Known +∞ absorbs all check messages unless −∞ or NaN is reachable.
    // Omitting ±0 from a strict sum can change only a −0 accumulator.
    pub(super) fn guard(&self, block: &[f64]) {
        if block
            .iter()
            .any(|&v| v == f64::NEG_INFINITY || v.is_nan() || v.to_bits() == (-0.0f64).to_bits())
        {
            self.invalid.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn invalid(&self) -> bool {
        self.invalid.load(Ordering::Relaxed)
    }

    pub(super) fn check(
        &self,
        edge: usize,
        block: &mut [f64],
        populations: &[Vec<f64>],
        rng: &mut BlockRng,
        factor: f64,
    ) {
        let inputs = &self.checks[edge];
        let initial = if inputs.slots == 0 {
            0.0
        } else {
            f64::INFINITY
        };
        inputs.tile::<true>(block, populations, rng, self.shift, |_| initial, factor);
    }

    pub(super) fn sum(
        &self,
        inputs: &Inputs,
        block: &mut [f64],
        populations: &[Vec<f64>],
        rng: &mut BlockRng,
        init: impl Fn(&mut BlockRng) -> f64,
    ) {
        inputs.tile::<false>(
            block,
            populations,
            rng,
            self.shift,
            |rng| {
                let llr = init(rng);
                // Even APP may start at −0. Use the full signed inputs on replay.
                if llr.to_bits() == (-0.0f64).to_bits() {
                    self.invalid.store(true, Ordering::Relaxed);
                }
                llr
            },
            1.0,
        );
    }
}

pub(super) struct Inputs {
    slots: usize,
    live: Vec<(usize, EdgeType)>,
}

impl Inputs {
    fn new(sockets: &[EdgeType], neutral: impl Fn(EdgeType) -> bool) -> Self {
        Self {
            slots: sockets.len(),
            live: sockets
                .iter()
                .copied()
                .enumerate()
                .filter(|&(_, edge)| !neutral(edge))
                .collect(),
        }
    }

    fn tile<const CHECK: bool>(
        &self,
        block: &mut [f64],
        populations: &[Vec<f64>],
        rng: &mut BlockRng,
        shift: u32,
        init: impl Fn(&mut BlockRng) -> f64,
        factor: f64,
    ) {
        let mut scratch = [[0usize; LANES]; MAX_SOCKETS];
        let draws = &mut scratch[..self.slots];
        debug_assert!(block.len().is_multiple_of(LANES));
        for group in block.chunks_exact_mut(LANES) {
            let mut values = [0.0; LANES];
            let mut negative = [false; LANES];
            for (lane, value) in values.iter_mut().enumerate() {
                // A Gaussian may take extra words. Consume even neutral input
                // slots before advancing to the next channel sample.
                *value = init(rng);
                for indices in &mut *draws {
                    indices[lane] = rng.gen::<usize>() >> shift;
                }
            }
            for &(slot, edge) in &self.live {
                let input = &populations[edge.0];
                #[cfg(test)]
                rng.gathered(LANES);
                for lane in 0..LANES {
                    let x = input[draws[slot][lane]];
                    if CHECK {
                        values[lane] = values[lane].min(x.abs());
                        negative[lane] ^= x < 0.0;
                    } else {
                        values[lane] += x;
                    }
                }
            }
            if CHECK {
                for (value, neg) in values.iter_mut().zip(negative) {
                    if neg {
                        *value = -*value;
                    }
                    *value *= factor;
                }
            }
            group.copy_from_slice(&values);
        }
    }
}
