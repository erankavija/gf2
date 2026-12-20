//! LDPC density evolution.

use gf2_coding::ldpc::density_evolution::{
    ChannelMix, CheckType, DeConfig, DeError, DeStoppingRule, EdgeType, Ensemble, VariableType,
};
use gf2_coding::EbN0Db;

fn config() -> DeConfig {
    DeConfig {
        seed: 3461,
        sample_count: 1024,
        factor_grid: vec![0.75, 1.0],
        threshold_precision_db: 0.1,
        threshold_bracket_eb_n0_db: [EbN0Db(-4.0), EbN0Db(8.0)],
        stopping_rule: DeStoppingRule::TargetOrCap,
        iteration_cap: 8,
        target_bit_error_probability: 0.01,
    }
}

fn regular() -> Ensemble {
    Ensemble::degree_distributions(&[(3, 1.0)], &[(6, 1.0)]).unwrap()
}

#[test]
fn isolated_known_nodes_do_not_dilute_threshold_error() {
    let with_known = Ensemble::new(
        0.5,
        1,
        vec![
            VariableType {
                weight: 1.0,
                sockets: vec![EdgeType(0); 3],
                channel: ChannelMix::GAUSSIAN,
            },
            VariableType {
                weight: 7.0,
                sockets: vec![],
                channel: ChannelMix::KNOWN,
            },
        ],
        vec![CheckType {
            weight: 1.0,
            sockets: vec![EdgeType(0); 6],
        }],
    )
    .unwrap();
    let config = config();
    assert_eq!(
        regular().threshold(&config, 0.75).unwrap(),
        with_known.threshold(&config, 0.75).unwrap()
    );
}

#[test]
fn ensemble_without_unknown_mass_is_rejected() {
    assert!(matches!(
        Ensemble::new(
            0.5,
            1,
            vec![
                VariableType {
                    weight: 1.0,
                    sockets: vec![EdgeType(0); 3],
                    channel: ChannelMix::KNOWN,
                },
                VariableType {
                    weight: 0.0,
                    sockets: vec![],
                    channel: ChannelMix::GAUSSIAN,
                },
            ],
            vec![CheckType {
                weight: 1.0,
                sockets: vec![EdgeType(0); 6],
            }],
        ),
        Err(DeError::InvalidEnsemble(_))
    ));
}

#[test]
fn zero_weight_variable_has_no_app_samples_or_error_contribution() {
    let ensemble = Ensemble::new(
        0.5,
        1,
        vec![
            VariableType {
                weight: 1.0,
                sockets: vec![EdgeType(0); 3],
                channel: ChannelMix::GAUSSIAN,
            },
            VariableType {
                weight: 0.0,
                sockets: vec![],
                channel: ChannelMix::ERASED,
            },
        ],
        vec![CheckType {
            weight: 1.0,
            sockets: vec![EdgeType(0); 6],
        }],
    )
    .unwrap();
    let expected = regular().evolve(&config(), 0.75, EbN0Db(1.5)).unwrap();
    let mut actual = ensemble.evolve(&config(), 0.75, EbN0Db(1.5)).unwrap();
    assert_eq!(actual.variable_bit_error_probabilities.pop(), Some(0.0));
    assert_eq!(actual, expected);
}

#[test]
fn optimal_factor_expands_brackets_for_extreme_grid_factors() {
    let ensemble = regular();
    let mut config = config();
    let central = ensemble.threshold(&config, 0.75).unwrap();
    config.threshold_bracket_eb_n0_db = [central.failing_eb_n0_db, central.passing_eb_n0_db];
    config.factor_grid = vec![0.75, 0.1, 1.0];
    assert!(matches!(
        ensemble.threshold(&config, 0.1),
        Err(DeError::UnbracketedThreshold { .. })
    ));
    let result = ensemble.optimal_factor(&config).unwrap();
    assert_eq!(result.per_factor.len(), 3);
    for threshold in result.per_factor {
        assert!(threshold.passing_eb_n0_db.0 - threshold.failing_eb_n0_db.0 <= 0.1);
        assert!(
            !ensemble
                .evolve(&config, threshold.factor, threshold.failing_eb_n0_db)
                .unwrap()
                .reached_target
        );
        assert!(
            ensemble
                .evolve(&config, threshold.factor, threshold.passing_eb_n0_db)
                .unwrap()
                .reached_target
        );
    }

    config.factor_grid = vec![0.75];
    config.threshold_bracket_eb_n0_db = [EbN0Db(8.0), EbN0Db(9.0)];
    let result = ensemble.optimal_factor(&config).unwrap();
    assert!(result.optimal.failing_eb_n0_db < EbN0Db(8.0));

    // Even geometric expansion cannot move this bracket far enough in its limit.
    config.threshold_bracket_eb_n0_db = [EbN0Db(8.0), EbN0Db(8.000_001)];
    assert!(matches!(
        ensemble.optimal_factor(&config),
        Err(DeError::UnbracketedThreshold { .. })
    ));
}

#[cfg(feature = "parallel")]
#[test]
fn populations_and_grid_search_are_identical_across_worker_counts() {
    // Six distinct edge types exercise both the edge and sample partitions.
    let sockets: Vec<_> = (0..6).map(EdgeType).collect();
    let variables = sockets
        .chunks(3)
        .map(|sockets| VariableType {
            weight: 1.0,
            sockets: sockets.to_vec(),
            channel: ChannelMix::GAUSSIAN,
        })
        .collect();
    let typed = Ensemble::new(
        0.5,
        6,
        variables,
        vec![CheckType {
            weight: 1.0,
            sockets,
        }],
    )
    .unwrap();
    let mut config = config();
    config.stopping_rule = DeStoppingRule::IterationCap;
    for (ensemble, count) in [(regular(), 4097), (typed, 2048)] {
        config.sample_count = count;
        let run = |threads| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap()
                .install(|| {
                    (
                        ensemble.evolve(&config, 0.75, EbN0Db(1.5)).unwrap(),
                        ensemble.optimal_factor(&config).unwrap(),
                    )
                })
        };
        let single = run(1);
        for count in [2, 4] {
            assert_eq!(single, run(count));
        }
    }
}

#[test]
fn identical_inputs_give_identical_populations_and_thresholds() {
    let ensemble = regular();
    let config = config();
    assert_eq!(
        ensemble.evolve(&config, 0.75, EbN0Db(1.5)).unwrap(),
        ensemble.evolve(&config, 0.75, EbN0Db(1.5)).unwrap()
    );
    let first = ensemble.optimal_factor(&config).unwrap();
    assert_eq!(first, ensemble.optimal_factor(&config).unwrap());
    assert_eq!(first.per_factor.len(), config.factor_grid.len());
    for threshold in &first.per_factor {
        assert!(first.optimal.passing_eb_n0_db <= threshold.passing_eb_n0_db);
        assert!(threshold.passing_eb_n0_db.0 - threshold.failing_eb_n0_db.0 <= 0.1);
        assert!(
            !ensemble
                .evolve(&config, threshold.factor, threshold.failing_eb_n0_db)
                .unwrap()
                .reached_target
        );
        assert!(
            ensemble
                .evolve(&config, threshold.factor, threshold.passing_eb_n0_db)
                .unwrap()
                .reached_target
        );
    }
}

fn homogeneous(channel: ChannelMix) -> Ensemble {
    let mut variables = vec![VariableType {
        weight: 1.0,
        sockets: vec![EdgeType(0); 3],
        channel,
    }];
    if channel == ChannelMix::KNOWN {
        // Keep a non-known error population without changing the known edges.
        variables.push(VariableType {
            weight: 1.0,
            sockets: vec![],
            channel: ChannelMix::ERASED,
        });
    }
    Ensemble::new(
        0.5,
        1,
        variables,
        vec![CheckType {
            weight: 1.0,
            sockets: vec![EdgeType(0); 6],
        }],
    )
    .unwrap()
}

#[test]
fn erased_and_known_channel_limits_are_exact() {
    let mut config = config();
    config.stopping_rule = DeStoppingRule::IterationCap;
    for (channel, probability, density) in [
        (ChannelMix::ERASED, 0.5, 0.0),
        (ChannelMix::KNOWN, 0.5, f64::INFINITY),
    ] {
        let result = homogeneous(channel)
            .evolve(&config, 0.75, EbN0Db(0.0))
            .unwrap();
        assert_eq!(result.bit_error_probability, probability);
        if channel == ChannelMix::KNOWN {
            assert_eq!(result.variable_bit_error_probabilities, vec![0.0, 0.5]);
        }
        assert_eq!(
            result.error_history,
            vec![probability; config.iteration_cap]
        );
        for population in result
            .variable_to_check
            .iter()
            .chain(&result.check_to_variable)
        {
            assert!(population.iter().all(|&value| value == density));
        }
    }
}

#[test]
fn typed_check_recovers_punctured_variable_from_known_neighbor() {
    // A degree-two check transfers certainty from edge 0 to edge 1.
    let ensemble = Ensemble::new(
        0.5,
        2,
        vec![
            VariableType {
                weight: 1.0,
                sockets: vec![EdgeType(0)],
                channel: ChannelMix::KNOWN,
            },
            VariableType {
                weight: 1.0,
                sockets: vec![EdgeType(1)],
                channel: ChannelMix::ERASED,
            },
        ],
        vec![CheckType {
            weight: 1.0,
            sockets: vec![EdgeType(0), EdgeType(1)],
        }],
    )
    .unwrap();
    let result = ensemble.evolve(&config(), 0.75, EbN0Db(0.0)).unwrap();
    assert_eq!(result.variable_bit_error_probabilities, vec![0.0, 0.0]);
    assert!(result.check_to_variable[0].iter().all(|&x| x == 0.0));
    assert!(result.check_to_variable[1]
        .iter()
        .all(|&x| x == f64::INFINITY));
    assert!(result.variable_to_check[1].iter().all(|&x| x == 0.0));
}

#[test]
fn awgn_error_probability_falls_with_eb_n0() {
    let mut config = config();
    config.sample_count = 8192;
    config.stopping_rule = DeStoppingRule::IterationCap;
    let ensemble = regular();
    let low = ensemble.evolve(&config, 0.75, EbN0Db(-2.0)).unwrap();
    let high = ensemble.evolve(&config, 0.75, EbN0Db(4.0)).unwrap();
    assert!(low.bit_error_probability > 0.05);
    assert!(high.bit_error_probability < low.bit_error_probability / 10.0);
}

#[test]
fn equal_thresholds_prefer_smallest_factor_regardless_of_grid_order() {
    let mut config = config();
    config.factor_grid = vec![1.0, 0.75, 0.5];
    config.threshold_precision_db = 12.0;
    let result = regular().optimal_factor(&config).unwrap();
    assert_eq!(result.optimal.factor, 0.5);
    assert_eq!(
        result
            .per_factor
            .iter()
            .map(|t| t.factor)
            .collect::<Vec<_>>(),
        config.factor_grid
    );
    assert!(result
        .per_factor
        .iter()
        .all(|t| t.passing_eb_n0_db == EbN0Db(8.0)));
}

#[test]
fn irregular_edge_distribution_matches_node_weighted_ensemble() {
    let distribution = Ensemble::degree_distributions(&[(2, 0.5), (4, 0.5)], &[(6, 1.0)]).unwrap();
    // Two degree-2 nodes and one degree-4 node have equal edge fractions.
    let nodes = Ensemble::new(
        5.0 / 9.0,
        1,
        vec![
            VariableType {
                weight: 2.0,
                sockets: vec![EdgeType(0); 2],
                channel: ChannelMix::GAUSSIAN,
            },
            VariableType {
                weight: 1.0,
                sockets: vec![EdgeType(0); 4],
                channel: ChannelMix::GAUSSIAN,
            },
        ],
        vec![CheckType {
            weight: 1.0,
            sockets: vec![EdgeType(0); 6],
        }],
    )
    .unwrap();
    assert_eq!(
        distribution.evolve(&config(), 0.75, EbN0Db(1.0)).unwrap(),
        nodes.evolve(&config(), 0.75, EbN0Db(1.0)).unwrap()
    );
}

#[test]
fn socket_multiplicity_weights_check_messages_and_app_errors() {
    // The degree-two check passes the known
    // fraction (3/4 of sockets) on; a degree-two erased variable then has APP
    // zero only when both incoming messages were erased: (1/4)^2.
    let ensemble = Ensemble::new(
        0.5,
        1,
        vec![
            VariableType {
                weight: 1.0,
                sockets: vec![EdgeType(0); 2],
                channel: ChannelMix::ERASED,
            },
            VariableType {
                weight: 6.0,
                sockets: vec![EdgeType(0)],
                channel: ChannelMix::KNOWN,
            },
        ],
        vec![CheckType {
            weight: 1.0,
            sockets: vec![EdgeType(0); 2],
        }],
    )
    .unwrap();
    let mut config = config();
    config.sample_count = 16_384;
    config.iteration_cap = 1;
    let result = ensemble.evolve(&config, 0.75, EbN0Db(0.0)).unwrap();
    let known_fraction = result.check_to_variable[0]
        .iter()
        .filter(|v| v.is_infinite())
        .count() as f64
        / config.sample_count as f64;
    assert!((known_fraction - 0.75).abs() < 0.02);
    assert!((result.variable_bit_error_probabilities[0] - 0.5 / 16.0).abs() < 0.005);
    assert_eq!(result.variable_bit_error_probabilities[1], 0.0);
    assert!(
        (result.bit_error_probability - result.variable_bit_error_probabilities[0]).abs() < 1e-15
    );
}

fn degree_one_types(types: &[(f64, ChannelMix)]) -> Result<Ensemble, DeError> {
    let variables = types
        .iter()
        .enumerate()
        .map(|(i, &(weight, channel))| VariableType {
            weight,
            sockets: vec![EdgeType(i)],
            channel,
        })
        .collect();
    let checks = types
        .iter()
        .enumerate()
        .map(|(i, &(weight, _))| CheckType {
            weight,
            sockets: vec![EdgeType(i)],
        })
        .collect();
    Ensemble::new(0.5, types.len(), variables, checks)
}

#[test]
fn gaussian_blocks_differ_across_edge_types() {
    use gf2_coding::ldpc::density_evolution::DE_SAMPLE_BLOCK_SIZE;

    let ensemble = degree_one_types(&[(1.0, ChannelMix::GAUSSIAN); 2]).unwrap();
    let config = DeConfig::nr(
        14 * DE_SAMPLE_BLOCK_SIZE,
        1,
        0.1,
        [EbN0Db(-1.0), EbN0Db(1.0)],
    );
    let result = ensemble.evolve(&config, 0.75, EbN0Db(0.0)).unwrap();
    assert!(
        result.variable_to_check[0][13 * DE_SAMPLE_BLOCK_SIZE..]
            != result.variable_to_check[1][..DE_SAMPLE_BLOCK_SIZE]
    );
}

#[test]
fn rare_erased_channel_has_exact_conditional_and_per_type_errors() {
    let rare = ChannelMix {
        gaussian: 0.0,
        erased: 0.001,
        known: 0.999,
    };
    let ensemble = degree_one_types(&[(1.0, rare)]).unwrap();
    let config = DeConfig::nr(100, 1, 0.1, [EbN0Db(-1.0), EbN0Db(1.0)]);
    let result = ensemble.evolve(&config, 0.75, EbN0Db(0.0)).unwrap();
    assert_eq!(result.bit_error_probability, 0.5);
    assert_eq!(result.variable_bit_error_probabilities, [0.0005]);
    assert!(!result.reached_target);
}

#[test]
fn conditional_errors_are_weighted_by_non_known_node_mass() {
    let config = DeConfig::nr(1024, 1, 0.1, [EbN0Db(-1.0), EbN0Db(1.0)]);
    let unknown = ChannelMix {
        gaussian: 0.25,
        erased: 0.75,
        known: 0.0,
    };
    let reference = degree_one_types(&[(1.0, unknown)])
        .unwrap()
        .evolve(&config, 0.75, EbN0Db(0.0))
        .unwrap()
        .bit_error_probability;

    // Equal non-known node mass, with distinct conditional error probabilities.
    let fraction = 1.0 / 1024.0;
    let rare = ChannelMix {
        gaussian: unknown.gaussian * fraction,
        erased: unknown.erased * fraction,
        known: 1.0 - fraction,
    };
    let result = degree_one_types(&[(1.0, rare), (fraction, ChannelMix::ERASED)])
        .unwrap()
        .evolve(&config, 0.75, EbN0Db(0.0))
        .unwrap();
    assert_eq!(
        result.variable_bit_error_probabilities,
        [reference * fraction, 0.5]
    );
    assert_eq!(result.bit_error_probability, (reference + 0.5) / 2.0);
}

#[test]
fn rejects_unrepresentable_positive_weight_ratios() {
    let types = [
        (1e-300, ChannelMix::GAUSSIAN),
        (1e100, ChannelMix::GAUSSIAN),
    ];
    assert!(matches!(
        degree_one_types(&types),
        Err(DeError::InvalidEnsemble(_))
    ));
    assert!(matches!(
        Ensemble::degree_distributions(&[(2, 1e-300), (3, 1e100)], &[(6, 1.0)]),
        Err(DeError::InvalidEnsemble(_))
    ));
}

#[test]
fn gaussian_channel_has_natural_log_llr_mean_and_variance() {
    let ensemble = degree_one_types(&[(1.0, ChannelMix::GAUSSIAN)]).unwrap();
    let mut config = config();
    config.sample_count = 16_384;
    config.iteration_cap = 1;
    let result = ensemble.evolve(&config, 0.75, EbN0Db(0.0)).unwrap();
    let llrs = &result.variable_to_check[0];
    let mean = llrs.iter().sum::<f64>() / llrs.len() as f64;
    let variance = llrs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / llrs.len() as f64;
    assert!((mean - 2.0).abs() < 0.06);
    assert!((variance - 4.0).abs() < 0.15);
    // Q(sqrt(2 R Eb/N0)) = Q(1) for rate 1/2 at 0 dB.
    assert!((result.bit_error_probability - 0.158655).abs() < 0.01);
}

#[test]
fn fixed_configuration_declares_grid_and_precisions() {
    let dvb = DeConfig::dvb_t2(1024, 50, 1e-4, [EbN0Db(0.0), EbN0Db(5.0)]);
    let nr = DeConfig::nr(1024, 50, 1e-4, [EbN0Db(0.0), EbN0Db(5.0)]);
    assert_eq!(dvb.seed, 3461);
    assert_eq!(dvb.factor_grid.first(), Some(&0.5));
    assert_eq!(dvb.factor_grid.last(), Some(&1.0));
    assert!(dvb
        .factor_grid
        .windows(2)
        .all(|w| w[1] - w[0] <= 0.025 + 1e-15));
    assert_eq!(dvb.threshold_precision_db, 0.05);
    assert_eq!(nr.threshold_precision_db, 0.1);
}

#[test]
fn rejects_invalid_inputs_and_unbracketed_searches() {
    let ensemble = regular();
    let mut config = config();
    config.sample_count = 0;
    assert!(matches!(
        ensemble.evolve(&config, 0.75, EbN0Db(1.0)),
        Err(DeError::InvalidConfig(_))
    ));
    config.sample_count = 1024;
    assert!(matches!(
        ensemble.evolve(&config, 0.0, EbN0Db(1.0)),
        Err(DeError::InvalidFactor)
    ));
    assert!(ensemble.evolve(&config, 0.75, EbN0Db(f64::NAN)).is_err());
    config.threshold_bracket_eb_n0_db = [EbN0Db(8.0), EbN0Db(9.0)];
    assert!(matches!(
        ensemble.threshold(&config, 0.75),
        Err(DeError::UnbracketedThreshold { .. })
    ));
    assert!(Ensemble::degree_distributions(&[(0, 1.0)], &[(6, 1.0)]).is_err());
    assert!(Ensemble::degree_distributions(&[(6, 1.0)], &[(3, 1.0)]).is_err());
    assert!(Ensemble::new(
        0.5,
        2,
        vec![VariableType {
            weight: 1.0,
            sockets: vec![EdgeType(0)],
            channel: ChannelMix::GAUSSIAN,
        }],
        vec![CheckType {
            weight: 1.0,
            sockets: vec![EdgeType(1)]
        }]
    )
    .is_err());
}

/// Discrete density evolution puts the threshold at 1.212 dB; the population
/// fails 0.05 dB below it and passes 0.05 dB above.
#[test]
fn regular_3_6_nms_threshold_matches_discrete_de() {
    let config = DeConfig::dvb_t2(32_768, 200, 1e-4, [EbN0Db(1.0), EbN0Db(1.4)]);
    let error_at = |eb_n0_db| {
        let evolution = regular().evolve(&config, 0.75, EbN0Db(eb_n0_db)).unwrap();
        evolution.bit_error_probability
    };
    assert!(error_at(1.212 - 0.05) > 1e-4);
    assert!(error_at(1.212 + 0.05) <= 1e-4);
}
