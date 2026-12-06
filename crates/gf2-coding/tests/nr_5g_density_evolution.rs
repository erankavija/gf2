use gf2_coding::ldpc::density_evolution::{
    ChannelMix, CheckType, DeConfig, DeError, EdgeType, Ensemble, VariableType,
};
use gf2_coding::ldpc::flooding_profile::{
    flooding_profile_universe, FloodingProfile, NrBaseGraph, NrFloodingProfile, ReducedRational,
};
use gf2_coding::ldpc::nr_5g::{
    density_evolution::ensemble, lifting::LIFTING_SIZE_SETS, shift_table, FILLER_LLR,
};
use gf2_coding::ldpc::{LdpcCode, QuasiCyclicLdpc};
use gf2_coding::llr::Llr;
use gf2_coding::EbN0Db;

fn nr_profile(code: &LdpcCode) -> NrFloodingProfile {
    let Some(FloodingProfile::Nr5g(profile)) = code.flooding_profile() else {
        panic!("expected an NR flooding profile")
    };
    profile
}

fn config() -> DeConfig {
    DeConfig::nr(128, 8, 0.05, [EbN0Db(-10.0), EbN0Db(12.0)])
}

#[test]
fn nr_base_graph_support_is_independent_of_the_lifting_set() {
    for base_graph in [NrBaseGraph::Bg1, NrBaseGraph::Bg2] {
        let mask = |i_ls| {
            shift_table(base_graph.number(), i_ls)
                .into_iter()
                .flatten()
                .map(|shift| shift >= 0)
                .collect::<Vec<_>>()
        };
        let first = mask(0);
        for i_ls in 1..LIFTING_SIZE_SETS.len() {
            assert_eq!(mask(i_ls), first, "{base_graph:?} set {i_ls}");
        }
    }
}

#[test]
fn profiles_without_a_physical_effective_rate_are_rejected() {
    let integer = |value| ReducedRational::new(value, 1);
    for (k, parity_end) in [(0, 52), (2, 10), (2, 11)] {
        let profile = NrFloodingProfile::new(NrBaseGraph::Bg2, 2, integer(k), integer(parity_end));
        assert!(matches!(
            ensemble(profile),
            Err(DeError::InvalidEnsemble(_))
        ));
    }
}

#[test]
fn rounded_rate_one_profile_builds_an_ensemble() {
    assert!(ensemble(rounded_high_rate_profile()).is_ok());
}

fn rounded_high_rate_profile() -> NrFloodingProfile {
    let code = QuasiCyclicLdpc::nr_5g_rate_matched(2, 122, 121);
    let exact = nr_profile(code.mother_code());
    assert_eq!(code.params().lifting_factor, 22);
    assert_eq!(exact.filler_start(), ReducedRational::new(121, 22));
    assert_eq!(exact.parity_end(), ReducedRational::new(265, 22));
    let key = FloodingProfile::Nr5g(exact).table_key();
    assert!(flooding_profile_universe()
        .iter()
        .any(|entry| entry.key == key));
    let FloodingProfile::Nr5g(rounded) = key.profile() else {
        unreachable!();
    };
    // Rounding the retained parity to two columns matches the puncture.
    assert_eq!(rounded.filler_start(), ReducedRational::new(11, 2));
    assert_eq!(rounded.parity_end(), ReducedRational::new(12, 1));
    rounded
}

#[test]
#[ignore = "slow: full BG2 threshold endpoints for a punctured stopping set"]
fn high_snr_can_leave_a_rounded_rate_one_profile_unbracketed() {
    let config = DeConfig::nr(128, 8, 0.05, [EbN0Db(-10.0), EbN0Db(40.0)]);
    let search = ensemble(rounded_high_rate_profile()).unwrap();
    assert!(matches!(
        search.threshold(&config, 0.75),
        Err(DeError::UnbracketedThreshold {
            lower_reached_target: false,
            upper_reached_target: false,
            ..
        })
    ));
}

#[test]
#[ignore = "slow: full BG2 populations at fractional and whole-column boundaries"]
fn nr_populations_match_the_constructor_channel_states() {
    for (n, k, fractional) in [(256, 121, true), (122, 121, true), (24, 12, false)] {
        let code = QuasiCyclicLdpc::nr_5g_rate_matched(2, n, k);
        let profile = nr_profile(code.mother_code());
        let z = code.params().lifting_factor;
        assert_eq!(profile.filler_start().denominator() != 1, fractional);
        assert_eq!(profile.parity_end().denominator() != 1, fractional);
        let received = Llr::new(1.0);
        let llrs = code.prepare_llrs(&vec![received; n]);
        let channels = llrs.chunks_exact(z).map(|column| {
            let count =
                |state| column.iter().filter(|&&llr| llr == state).count() as f64 / z as f64;
            ChannelMix {
                gaussian: count(received),
                erased: count(Llr::new(0.0)),
                known: count(Llr::new(FILLER_LLR)),
            }
        });
        let matrix = code
            .mother_code()
            .quasi_cyclic()
            .unwrap()
            .base_matrix()
            .unwrap();
        let incidences: Vec<_> = matrix
            .iter()
            .enumerate()
            .flat_map(|(row, shifts)| {
                shifts
                    .iter()
                    .enumerate()
                    .filter_map(move |(column, &shift)| (shift >= 0).then_some((row, column)))
            })
            .enumerate()
            .map(|(index, (row, column))| (EdgeType(index), row, column))
            .collect();
        let variables = channels
            .enumerate()
            .map(|(column, channel)| VariableType {
                weight: 1.0,
                sockets: incidences
                    .iter()
                    .filter_map(|&(edge, _, c)| (c == column).then_some(edge))
                    .collect(),
                channel,
            })
            .collect();
        let checks = (0..matrix.len())
            .map(|row| CheckType {
                weight: 1.0,
                sockets: incidences
                    .iter()
                    .filter_map(|&(edge, r, _)| (r == row).then_some(edge))
                    .collect(),
            })
            .collect();
        let reference =
            Ensemble::new(k as f64 / n as f64, incidences.len(), variables, checks).unwrap();
        let config = config();
        let expected = reference.evolve(&config, 0.75, EbN0Db(1.0)).unwrap();
        let actual = ensemble(profile)
            .unwrap()
            .evolve(&config, 0.75, EbN0Db(1.0))
            .unwrap();
        assert!(actual == expected, "BG2 ({n}, {k}) population mismatch");
    }
}

#[test]
#[ignore = "slow: full BG1 threshold searches across lifting sizes"]
fn equal_reduced_boundaries_give_identical_search_results() {
    let a = QuasiCyclicLdpc::nr_5g_rate_matched(1, 100, 43);
    let b = QuasiCyclicLdpc::nr_5g_rate_matched(1, 200, 86);
    assert_ne!(a.params().lifting_factor, b.params().lifting_factor);
    let a = nr_profile(a.mother_code());
    let b = nr_profile(b.mother_code());
    assert_eq!(a, b);
    assert_ne!(a.filler_start().denominator(), 1);
    let a = ensemble(a).unwrap();
    let b = ensemble(b).unwrap();
    let config = config();
    assert_eq!(
        a.threshold(&config, 0.75).unwrap(),
        b.threshold(&config, 0.75).unwrap(),
    );
    assert_eq!(
        a.optimal_factor(&config).unwrap(),
        b.optimal_factor(&config).unwrap()
    );
}

#[test]
#[ignore = "slow: full BG1 and BG2 mother-code factor-grid searches"]
fn unpunctured_mother_profiles_have_reproducible_thresholds() {
    let config = config();
    for base_graph in [NrBaseGraph::Bg1, NrBaseGraph::Bg2] {
        let code = LdpcCode::nr_5g(base_graph.number(), 2);
        let ensemble = ensemble(nr_profile(&code)).unwrap();
        let grid = ensemble.optimal_factor(&config).unwrap();
        let threshold = ensemble.threshold(&config, grid.optimal.factor).unwrap();
        assert_eq!(grid.optimal, threshold);
        assert_eq!(grid.per_factor.len(), config.factor_grid.len());
        assert!(
            threshold.passing_eb_n0_db.0 - threshold.failing_eb_n0_db.0
                <= config.threshold_precision_db
        );
    }
}
