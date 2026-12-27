use super::*;
use rand::RngCore;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq)]
enum Draw {
    U32(u32),
    U64(u64),
}

#[derive(Default, Clone, Debug, PartialEq)]
pub(super) struct Work {
    words: Vec<Draw>,
    gathers: usize,
}

#[derive(Clone)]
pub(super) struct BlockRng {
    rng: rand::rngs::StdRng,
    pub(super) work: Option<Work>,
}

impl BlockRng {
    pub(super) fn seed_from_u64(seed: u64) -> Self {
        Self {
            rng: rand::rngs::StdRng::seed_from_u64(seed),
            work: None,
        }
    }

    pub(super) fn gathered(&mut self, n: usize) {
        if let Some(work) = &mut self.work {
            work.gathers += n;
        }
    }
}

impl RngCore for BlockRng {
    fn next_u32(&mut self) -> u32 {
        let word = self.rng.next_u32();
        if let Some(work) = &mut self.work {
            work.words.push(Draw::U32(word));
        }
        word
    }
    fn next_u64(&mut self) -> u64 {
        let word = self.rng.next_u64();
        if let Some(work) = &mut self.work {
            work.words.push(Draw::U64(word));
        }
        word
    }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        assert!(self.work.is_none());
        self.rng.fill_bytes(dest)
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand::Error> {
        assert!(self.work.is_none());
        self.rng.try_fill_bytes(dest)
    }
}

type Records = BTreeMap<(usize, usize, usize, usize), Work>;
pub(super) type Audit = Arc<Mutex<Records>>;

fn graph() -> Ensemble {
    with_channels(ChannelMix::GAUSSIAN, ChannelMix::GAUSSIAN)
}

fn with_channels(a: ChannelMix, b: ChannelMix) -> Ensemble {
    let variables = [
        (ChannelMix::KNOWN, vec![0, 1]),
        (ChannelMix::ERASED, vec![2]),
        (a, vec![3, 4]),
        (ChannelMix::ERASED, vec![5, 6, 7]),
        (b, vec![8, 9]),
    ]
    .into_iter()
    .map(|(channel, sockets)| VariableType {
        weight: 1.0,
        sockets: sockets.into_iter().map(EdgeType).collect(),
        channel,
    })
    .collect();
    let checks = [vec![0, 2, 3, 5], vec![1, 4, 6], vec![7, 8], vec![9]]
        .into_iter()
        .map(|sockets| CheckType {
            weight: 1.0,
            sockets: sockets.into_iter().map(EdgeType).collect(),
        })
        .collect();
    Ensemble::new(0.5, 10, variables, checks).unwrap()
}

fn run(mut graph: Ensemble, config: &DeConfig, reference: bool) -> (DeEvolution, Records) {
    let audit = Audit::default();
    graph.audit = Some(audit.clone());
    graph.reference = reference;
    let evolution = graph.evolve(config, 0.75, EbN0Db(-2.0)).unwrap();
    drop(graph);
    (
        evolution,
        Arc::try_unwrap(audit).unwrap().into_inner().unwrap(),
    )
}

fn same(a: &DeEvolution, b: &DeEvolution) {
    let bits = |v: &[f64]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
    assert_eq!(a.reached_target, b.reached_target);
    assert_eq!(
        a.bit_error_probability.to_bits(),
        b.bit_error_probability.to_bits()
    );
    assert_eq!(bits(&a.error_history), bits(&b.error_history));
    assert_eq!(
        bits(&a.variable_bit_error_probabilities),
        bits(&b.variable_bit_error_probabilities)
    );
    for (x, y) in [
        (&a.variable_to_check, &b.variable_to_check),
        (&a.check_to_variable, &b.check_to_variable),
    ] {
        assert_eq!(x.len(), y.len());
        for (u, v) in x.iter().zip(y) {
            assert_eq!(bits(u), bits(v));
        }
    }
}

#[test]
fn dormant_streams_and_neutral_gathers() {
    let n = 2048;
    let mut config = DeConfig::nr(n, 2, 0.01, [EbN0Db(-8.0), EbN0Db(8.0)]);
    config.stopping_rule = DeStoppingRule::IterationCap;
    let (control, baseline) = run(graph(), &config, true);
    let (actual, trial) = run(graph(), &config, false);
    same(&actual, &control);
    assert!(control.check_to_variable[3]
        .iter()
        .any(|x| x.to_bits() == (-0.0f64).to_bits()));
    assert_ne!(control.variable_bit_error_probabilities[1], 0.5);
    let words = |m: &Records| m.values().map(|work| work.words.len()).sum::<usize>();
    let reads = |m: &Records| m.values().map(|work| work.gathers).sum::<usize>();
    // Each omitted variable pass saves three state slots plus two
    // sockets. Initialization saves three states. The first check
    // pass saves eleven sockets. Live streams keep all their draws.
    let physical = |m: &Records| {
        m.values()
            .flat_map(|work| &work.words)
            .map(|w| match w {
                Draw::U32(_) => 1,
                Draw::U64(_) => 2,
            })
            .sum::<usize>()
    };
    assert_eq!(
        physical(&baseline) - physical(&trial),
        (9 * 2 + 15 * (usize::BITS as usize / 32)) * n
    );
    assert_eq!(reads(&baseline), 80 * n);
    assert_eq!(words(&baseline) - words(&trial), 24 * n);
    assert_eq!(reads(&baseline) - reads(&trial), 33 * n);
    for (key @ &(phase, iteration, edge, _), work) in &baseline {
        let skipped = ((phase == Phase::Channel as usize || phase == Phase::Variable as usize)
            && edge <= 2)
            || (phase == Phase::Check as usize && iteration == 0 && matches!(edge, 0 | 1 | 3 | 5));
        if skipped {
            assert!(!trial.contains_key(key));
        } else {
            assert_eq!(trial[key].words, work.words);
        }
    }
    assert!(trial.keys().all(|key| baseline.contains_key(key)));
}

#[test]
fn short_blocks_fallback_and_mixed_routes() {
    let repeated = Ensemble::degree_distributions(&[(3, 1.0)], &[(6, 1.0)]).unwrap();
    let multiple = Ensemble::degree_distributions(&[(2, 0.5), (3, 0.5)], &[(6, 1.0)]).unwrap();
    let mixed = Ensemble::new(
        0.5,
        1,
        vec![VariableType {
            weight: 1.0,
            sockets: vec![EdgeType(0)],
            channel: ChannelMix {
                known: 0.25,
                erased: 0.25,
                gaussian: 0.5,
            },
        }],
        vec![CheckType {
            weight: 1.0,
            sockets: vec![EdgeType(0)],
        }],
    )
    .unwrap();
    for (g, n) in [
        (graph(), 1),
        (graph(), 8),
        (graph(), 1025),
        (mixed, 64),
        (repeated, 64),
        (multiple, 64),
    ] {
        let config = DeConfig::nr(n, 2, 0.01, [EbN0Db(-8.0), EbN0Db(8.0)]);
        assert!(joint::Plan::compile(&g, &config).is_none());
        let (control, baseline) = run(g.clone(), &config, true);
        let (actual, trial) = run(g, &config, false);
        same(&actual, &control);
        assert_eq!(baseline, trial);
    }
}

#[test]
fn exceptional_messages_discard_partial_evaluation() {
    let graph = graph();
    let config = DeConfig::nr(16, 2, 0.01, [EbN0Db(-8.0), EbN0Db(8.0)]);
    for invalid in [f64::NEG_INFINITY, f64::NAN, -0.0] {
        let plan = joint::Plan::compile(&graph, &config).unwrap();
        plan.guard(&[0.0, -1.0, f64::INFINITY]);
        assert!(!plan.invalid());
        plan.guard(&[invalid]);
        let streams = SampleStreams {
            plan: Some(plan),
            seed: config.seed,
            snr_bits: 0,
            audit: None,
        };
        assert!(graph.evaluate(&config, 0.75, 2.0, &streams).is_none());
    }
}

fn compare_stops_and_grid() {
    let graph = graph();
    let mut reference = graph.clone();
    reference.reference = true;
    let mut config = DeConfig::nr(256, 4, 0.1, [EbN0Db(-20.0), EbN0Db(20.0)]);
    config.factor_grid = vec![1.0, 0.75, 0.5];
    for (rule, cap, snr, expected) in [
        (DeStoppingRule::IterationCap, 1, -2.0, 1),
        (DeStoppingRule::IterationCap, 4, 20.0, 4),
        (DeStoppingRule::TargetOrCap, 4, 20.0, 2),
        (DeStoppingRule::TargetOrCap, 4, -20.0, 4),
    ] {
        config.iteration_cap = cap;
        config.stopping_rule = rule;
        for n in [16, 256, 1024, 2048] {
            config.sample_count = n;
            assert!(joint::Plan::compile(&graph, &config).is_some());
            let control = reference.evolve(&config, 0.75, EbN0Db(snr)).unwrap();
            let actual = graph.evolve(&config, 0.75, EbN0Db(snr)).unwrap();
            same(&actual, &control);
            assert_eq!(actual.error_history.len(), expected);
        }
    }
    config.sample_count = 256;
    for precision in [0.5, 40.0] {
        config.threshold_precision_db = precision;
        let control = reference.optimal_factor(&config).unwrap();
        let actual = graph.optimal_factor(&config).unwrap();
        assert_eq!(actual.per_factor.len(), control.per_factor.len());
        let bits = |t: &DeThreshold| {
            [
                t.factor.to_bits(),
                t.failing_eb_n0_db.0.to_bits(),
                t.passing_eb_n0_db.0.to_bits(),
            ]
        };
        assert_eq!(bits(&actual.optimal), bits(&control.optimal));
        for (x, y) in actual.per_factor.iter().zip(&control.per_factor) {
            assert_eq!(bits(x), bits(y));
        }
        if precision == 40.0 {
            assert_eq!(actual.optimal.factor, 0.5);
        }
    }
}

#[test]
fn partial_and_full_blocks_exact_at_early_stop_and_cap() {
    #[cfg(feature = "parallel")]
    for count in [1, 2, 4] {
        rayon::ThreadPoolBuilder::new()
            .num_threads(count)
            .build()
            .unwrap()
            .install(compare_stops_and_grid);
    }
    #[cfg(not(feature = "parallel"))]
    compare_stops_and_grid();
}

#[test]
fn live_mixed_channels_preserve_conditional_app_draws() {
    let graph = with_channels(
        ChannelMix {
            gaussian: 0.75,
            known: 0.25,
            erased: 0.0,
        },
        ChannelMix {
            gaussian: 0.75,
            known: 0.0,
            erased: 0.25,
        },
    );
    let config = DeConfig::nr(256, 3, 0.01, [EbN0Db(-8.0), EbN0Db(8.0)]);
    let (a, original) = run(graph.clone(), &config, true);
    let (b, optimized) = run(graph, &config, false);
    same(&a, &b);
    assert!(optimized.len() < original.len());
    for (key, work) in &optimized {
        assert_eq!(work.words, original[key].words);
    }
    for i in [2, 4] {
        assert!(optimized.contains_key(&(Phase::App as usize, 0, i, 0)));
    }
}

#[test]
fn negative_zero_initializer_requests_signed_replay_even_for_app() {
    let graph = graph();
    let config = DeConfig::nr(16, 1, 0.1, [EbN0Db(-8.0), EbN0Db(8.0)]);
    let plan = joint::Plan::compile(&graph, &config).unwrap();
    let mut rng = BlockRng::seed_from_u64(config.seed);
    let populations = vec![vec![0.0; 16]; graph.check_routes.len()];
    plan.sum(&plan.app[2], &mut [0.0; 16], &populations, &mut rng, |_| {
        -0.0
    });
    assert!(plan.invalid());
}
