//! Randomly lifted 5G NR base-graph ensembles for flooding density evolution.

use super::{bg1, bg2};
use crate::ldpc::density_evolution::{
    ChannelMix, CheckType, DeError, EdgeType, Ensemble, VariableType,
};
use crate::ldpc::flooding_profile::{NrFloodingProfile, ReducedRational};
use crate::ldpc::nr_5g::NrBaseGraph;

/// Builds the density-evolution ensemble of an exact NR flooding profile
/// (@/issue/bfe6faa5).
///
/// Each base column is an equally weighted variable type, each row is an
/// equally weighted check type, and each present entry is its own edge type.
/// Under random lifting the channel of a column has Gaussian, erased and known
/// weights given by its transmitted, punctured and filler fractions. The
/// fractions are converted to `f64` without rounding boundaries to columns
/// or table keys. Lifting sizes and circulant shifts do not enter the model.
///
/// The effective BPSK AWGN rate is the information length in base-column units
/// (the filler-start boundary) divided by the total transmitted column mass.
/// This yields `k / n` for a rate-matched code and `K_b / N_b` for a mother code.
/// Use [`Ensemble::threshold`] or [`Ensemble::optimal_factor`] with a declared
/// search configuration such as [`DeConfig::nr`](crate::ldpc::density_evolution::DeConfig::nr).
/// Punctured stopping sets or insufficient iterations can keep the error above
/// the target even at high SNR, producing an unbracketed threshold.
///
/// # Errors
///
/// Returns [`DeError::InvalidEnsemble`] for a custom profile whose effective rate
/// is outside `(0, 1]` or undefined.
///
/// # Complexity
///
/// Scans the base matrix once, then compiles the routes with [`Ensemble::new`].
pub fn ensemble(profile: NrFloodingProfile) -> Result<Ensemble, DeError> {
    let base_graph = profile.base_graph();
    let filler_start = profile.filler_start();
    let parity_denominator = u128::from(profile.parity_end().denominator());
    // Every reduced column fraction has a denominator dividing this product.
    let denominator = u128::from(filler_start.denominator()) * parity_denominator;
    let information = u128::from(filler_start.numerator()) * parity_denominator;
    let mut transmitted = 0;
    let mut channels = Vec::with_capacity(base_graph.columns());
    for column in 0..base_graph.columns() {
        let fractions = profile.column_fractions(column);
        let observed = fractions.transmitted;
        transmitted +=
            u128::from(observed.numerator()) * (denominator / u128::from(observed.denominator()));
        channels.push(ChannelMix {
            gaussian: probability(observed),
            erased: probability(fractions.punctured),
            known: probability(fractions.filler),
        });
    }
    if information == 0 || information > transmitted {
        return Err(DeError::InvalidEnsemble(
            "NR effective rate must be in (0, 1]",
        ));
    }
    let rate = information as f64 / transmitted as f64;

    // Lifting sets have the same support, so the first table suffices.
    match base_graph {
        NrBaseGraph::Bg1 => protograph(rate, channels, bg1::bg1_raw_shift_table(0)),
        NrBaseGraph::Bg2 => protograph(rate, channels, bg2::bg2_raw_shift_table(0)),
    }
}

fn probability(fraction: ReducedRational) -> f64 {
    f64::from(fraction.numerator()) / f64::from(fraction.denominator())
}

fn protograph(
    rate: f64,
    channels: Vec<ChannelMix>,
    rows: &[impl AsRef<[i16]>],
) -> Result<Ensemble, DeError> {
    let mut variables: Vec<_> = channels
        .into_iter()
        .map(|channel| VariableType {
            weight: 1.0,
            sockets: Vec::new(),
            channel,
        })
        .collect();
    let mut checks = Vec::with_capacity(rows.len());
    let mut edge_count = 0;
    for row in rows {
        let mut sockets = Vec::new();
        for (column, &shift) in row.as_ref().iter().enumerate() {
            if shift < 0 {
                continue;
            }
            let edge = EdgeType(edge_count);
            edge_count += 1;
            sockets.push(edge);
            variables[column].sockets.push(edge);
        }
        checks.push(CheckType {
            weight: 1.0,
            sockets,
        });
    }
    Ensemble::new(rate, edge_count, variables, checks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ldpc::density_evolution::DeConfig;
    use crate::EbN0Db;

    #[test]
    fn regular_protograph_agrees_with_degree_distribution() {
        // Every directed edge follows the (3,6) recurrence under random lifting.
        let protograph = protograph(0.5, vec![ChannelMix::GAUSSIAN; 6], &[[0; 6]; 3]).unwrap();
        let regular = Ensemble::degree_distributions(&[(3, 1.0)], &[(6, 1.0)]).unwrap();
        let config = DeConfig::nr(8192, 8, 0.01, [EbN0Db(0.0), EbN0Db(4.0)]);
        let typed = protograph.threshold(&config, 0.75).unwrap();
        let untyped = regular.threshold(&config, 0.75).unwrap();
        assert!(
            (typed.passing_eb_n0_db.0 - untyped.passing_eb_n0_db.0).abs()
                <= config.threshold_precision_db,
            "{typed:?} vs {untyped:?}"
        );
    }
}
