//! DVB-T2 staircase ensembles for flooding density evolution.

use super::{dvb_t2_matrices::code_table, DvbParams, FrameSize};
use crate::bch::CodeRate;
use crate::ldpc::density_evolution::{
    ChannelMix, CheckType, DeError, EdgeType, Ensemble, VariableType,
};
use std::collections::BTreeMap;

const INFORMATION: EdgeType = EdgeType(0);
const STAIRCASE: EdgeType = EdgeType(1);

// Degrees are indexed by edge type.
type NodeCounts = BTreeMap<[usize; 2], usize>;

/// Builds the two-edge-type flooding ensemble from a DVB-T2 profile's code table.
///
/// Information columns keep their table degrees. Staircase parity columns have
/// degree two after omitting the final degree-one parity column. The two end
/// checks each have one staircase socket. The AWGN channel uses the code rate
/// `k / n` of the transmitted frame.
///
/// Returns a density-evolution error if the table yields invalid node weights
/// or sockets. Construction counts table entries by check-group residue
/// without expanding the lifted parity-check matrix.
pub fn ensemble(frame_size: FrameSize, rate: CodeRate) -> Result<Ensemble, DeError> {
    let params = DvbParams::for_code(frame_size, rate);
    let (variables, checks) = node_counts(code_table(frame_size, rate), &params);
    compile_ensemble(params.k as f64 / params.n as f64, variables, checks)
}

fn node_counts(table: &[&[usize]], params: &DvbParams) -> (NodeCounts, NodeCounts) {
    let z = params.expansion_factor;
    let q = params.step_size;
    let mut variables = NodeCounts::from([([0, 2], params.m - 1)]);
    let mut information_degree = vec![0; q];
    for &addresses in table {
        *variables.entry([addresses.len(), 0]).or_default() += z;
        // One address reaches each lifted check of its residue exactly once.
        for &address in addresses {
            information_degree[address % q] += 1;
        }
    }

    let mut checks = NodeCounts::new();
    for (group, degree) in information_degree.into_iter().enumerate() {
        let ends = usize::from(group == 0) + usize::from(group == q - 1);
        *checks.entry([degree, 2]).or_default() += z - ends;
        if ends != 0 {
            *checks.entry([degree, 1]).or_default() += ends;
        }
    }
    (variables, checks)
}

fn compile_ensemble(
    rate: f64,
    variables: NodeCounts,
    checks: NodeCounts,
) -> Result<Ensemble, DeError> {
    fn sockets([information, staircase]: [usize; 2]) -> Vec<EdgeType> {
        std::iter::repeat_n(INFORMATION, information)
            .chain(std::iter::repeat_n(STAIRCASE, staircase))
            .collect()
    }

    let edge_type_count = 1 + usize::from(variables.keys().any(|&[_, staircase]| staircase != 0));
    let variables = variables
        .into_iter()
        .map(|(degrees, count)| VariableType {
            weight: count as f64,
            sockets: sockets(degrees),
            channel: ChannelMix::GAUSSIAN,
        })
        .collect();
    let checks = checks
        .into_iter()
        .map(|(degrees, count)| CheckType {
            weight: count as f64,
            sockets: sockets(degrees),
        })
        .collect();
    Ensemble::new(rate, edge_type_count, variables, checks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ldpc::dvb_t2::dvb_t2_matrices::CODE_TABLES;
    use crate::ldpc::{density_evolution::DeConfig, LdpcCode};
    use crate::EbN0Db;

    #[test]
    fn staircase_node_counts_match_the_built_parity_check_matrix() {
        let config = DeConfig::dvb_t2(64, 2, 1e-4, [EbN0Db(0.0), EbN0Db(3.0)]);
        for &(frame_size, rate, table) in CODE_TABLES {
            let code = match frame_size {
                FrameSize::Normal => LdpcCode::dvb_t2_normal(rate),
                FrameSize::Short => LdpcCode::dvb_t2_short(rate),
            };
            let h = code.parity_check_matrix();
            let endpoint = h.cols() - 1;
            assert_eq!(
                h.col_iter(endpoint).collect::<Vec<_>>(),
                [h.rows() - 1],
                "{frame_size:?} {rate:?}"
            );

            let mut variables = NodeCounts::new();
            for col in 0..endpoint {
                let degree = h.col_iter(col).len();
                let shape = if col < code.k() {
                    [degree, 0]
                } else {
                    assert_eq!(degree, 2, "{frame_size:?} {rate:?} parity column {col}");
                    [0, degree]
                };
                *variables.entry(shape).or_default() += 1;
            }
            let mut checks = NodeCounts::new();
            for row in 0..h.rows() {
                let mut shape = [0, 0];
                for col in h.row_iter(row).filter(|&col| col != endpoint) {
                    shape[usize::from(col >= code.k())] += 1;
                }
                let is_end = row == 0 || row + 1 == h.rows();
                assert_eq!(shape[1], 2 - usize::from(is_end));
                *checks.entry(shape).or_default() += 1;
            }

            let params = DvbParams::for_code(frame_size, rate);
            let (table_variables, table_checks) = node_counts(table, &params);
            assert_eq!(table_variables, variables, "{frame_size:?} {rate:?}");
            assert_eq!(table_checks, checks, "{frame_size:?} {rate:?}");
            let expected = compile_ensemble(code.rate(), variables, checks).unwrap();
            let actual = ensemble(frame_size, rate).unwrap();
            assert_eq!(
                actual.evolve(&config, 0.875, EbN0Db(1.0)).unwrap(),
                expected.evolve(&config, 0.875, EbN0Db(1.0)).unwrap(),
                "{frame_size:?} {rate:?}"
            );
        }
    }

    #[test]
    fn counts_without_staircase_sockets_match_plain_density_evolution() {
        let variables = NodeCounts::from([([2, 0], 2), ([4, 0], 1)]);
        let checks = NodeCounts::from([([2, 0], 1), ([6, 0], 1)]);
        let typed = compile_ensemble(1.0 - 2.0 / 3.0, variables, checks).unwrap();
        let plain =
            Ensemble::degree_distributions(&[(2, 4.0), (4, 4.0)], &[(2, 2.0), (6, 6.0)]).unwrap();
        let config = DeConfig::dvb_t2(256, 4, 1e-4, [EbN0Db(0.0), EbN0Db(3.0)]);
        assert_eq!(
            typed.evolve(&config, 0.875, EbN0Db(1.0)).unwrap(),
            plain.evolve(&config, 0.875, EbN0Db(1.0)).unwrap()
        );
    }
}
