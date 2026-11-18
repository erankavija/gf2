//! Cell outcomes of a fresh run under the protocol's decision rule: the
//! runner's claimed interval, window stability, paired decoder quality and
//! confirmatory readiness combine into one outcome per cell.

use crate::abtest::{
    bootstrap_seed, decide, flagged_windows, paired_bootstrap_speedup, AbError, BootstrapInterval,
    Decision, Margins, PairedObservation,
};
use crate::protocol::{
    CellDeclaration, CellObjective, CellRole, DecoderArmKind, DecoderCell, FamilyAddendum,
    SharedSettings, FROZEN_PROTOCOL_VERSION,
};
use crate::receipt::{
    tail_supported, CellClaim, CellRecord, CellStatus, DecoderQualityRecord, PairRecord,
};
use serde::{Deserialize, Serialize};

/// Seed stream of the second bootstrap that checks endpoint stability (P-20).
pub const ENDPOINT_CHECK_STREAM: u64 = 0xd1b54a32d192ed03;

/// Outcome of one cell of a fresh run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CellOutcome {
    Pass,
    NotMaterial,
    Fail,
    Inconclusive,
    Unstable,
    Unavailable,
    Pilot,
    NotConfirmatory,
    QualityIncompatible,
}

/// Run facts every cell outcome depends on.
#[derive(Clone, Copy, Debug)]
pub struct OutcomeContext<'a> {
    pub addendum: &'a FamilyAddendum,
    /// Settings in force for the run.
    pub settings: SharedSettings,
    /// Whether those settings deviate from the frozen shared settings.
    pub settings_deviation: bool,
    pub campaign_seed: u64,
    /// Per-comparison two-sided error rate of the family.
    pub corrected_alpha: f64,
}

/// The run summary's account of one cell.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CellSummary {
    pub cell_id: String,
    pub pairs: usize,
    /// The speedup interval, present for every measured cell.
    pub interval: Option<BootstrapInterval>,
    /// The margin decision; absent when the margins are unresolved or the
    /// cell is `unstable` or `quality-incompatible`.
    pub decision: Option<Decision>,
    pub outcome: CellOutcome,
    pub flagged_windows: usize,
    pub total_windows: usize,
    /// Paired FER non-inferiority of a fastest-quality-compatible decoder cell.
    pub quality_compatible: Option<bool>,
    /// Settings the cell still needs before it may be confirmatory.
    pub unresolved_settings: Vec<String>,
    /// Whether a non-exploratory interval's endpoints fit the declared
    /// resolution with tail support.
    pub endpoints_resolved: Option<bool>,
    pub reason: Option<String>,
    pub resolved_cpus: Vec<u32>,
}

/// The paired speedup interval of `pairs` and, when the margins resolve, its decision.
pub fn claim(
    pairs: &[PairRecord],
    margins: Option<Margins>,
    resamples: u32,
    corrected_alpha: f64,
    seed: u64,
) -> Result<CellClaim, AbError> {
    let interval =
        paired_bootstrap_speedup(&observations(pairs), resamples, corrected_alpha, seed)?;
    let decision = margins
        .map(|margins| decide(&interval, &margins))
        .transpose()?;
    Ok(CellClaim {
        interval,
        decision,
        margins,
    })
}

fn observations(pairs: &[PairRecord]) -> Vec<PairedObservation> {
    pairs
        .iter()
        .map(|pair| PairedObservation {
            baseline_ns_per_call: pair.baseline.ns_per_call,
            candidate_ns_per_call: pair.candidate.ns_per_call,
        })
        .collect()
}

/// Flagged and total timing windows of a cell; each execution's windows are
/// flagged against that execution's own median.
pub fn cell_flagged_windows(cell: &CellRecord, factor: f64) -> Result<(usize, usize), AbError> {
    let mut flagged = 0;
    let mut total = 0;
    for execution in cell
        .pairs
        .iter()
        .flat_map(|pair| [&pair.baseline, &pair.candidate])
    {
        let values: Vec<f64> = execution
            .windows
            .iter()
            .map(|window| window.ns_per_call())
            .collect();
        flagged += flagged_windows(&values, factor)?;
        total += values.len();
    }
    Ok((flagged, total))
}

/// Whether a fastest-quality-compatible candidate meets the declared FER
/// tolerance (P-19). Version 1 compares aggregate Wilson upper bounds.
/// Later versions use the paired upper bound at the per-comparison confidence.
/// Returns `None` for other decoder arm kinds.
pub fn quality_compatible(
    quality: &DecoderQualityRecord,
    decoder: &DecoderCell,
    protocol_version: u32,
    corrected_alpha: f64,
) -> Result<Option<bool>, AbError> {
    if decoder.arm_kind != DecoderArmKind::FastestQualityCompatible {
        return Ok(None);
    }
    let ratio = decoder.quality_tolerance.fer_ratio_max;
    if protocol_version < FROZEN_PROTOCOL_VERSION {
        return Ok(Some(
            quality.candidate.fer_interval[1] <= ratio * quality.baseline.fer_interval[1],
        ));
    }
    crate::abtest::paired_fer_upper(
        &quality.baseline.frame_bit_errors,
        &quality.candidate.frame_bit_errors,
        ratio,
        1.0 - corrected_alpha,
    )
    .map(|upper| Some(upper <= 0.0))
}

/// Classifies one cell of a fresh run.
///
/// Fails when the addendum declares no such cell, a measured cell carries no
/// claimed interval, or a statistic cannot be computed from its samples.
pub fn summarize_cell(cell: &CellRecord, context: &OutcomeContext) -> Result<CellSummary, String> {
    let declared = context
        .addendum
        .cell(&cell.cell_id)
        .ok_or_else(|| format!("the addendum declares no cell {}", cell.cell_id))?;
    let mut summary = CellSummary {
        cell_id: cell.cell_id.clone(),
        pairs: cell.pairs.len(),
        interval: None,
        decision: None,
        outcome: CellOutcome::Unavailable,
        flagged_windows: 0,
        total_windows: 0,
        quality_compatible: None,
        unresolved_settings: context.addendum.unresolved_settings(declared),
        endpoints_resolved: None,
        reason: cell.unavailable_reason.clone(),
        resolved_cpus: cell.resolved_cpus.clone(),
    };
    if cell.status == CellStatus::Unavailable {
        return Ok(summary);
    }
    let claim = cell
        .claimed
        .as_ref()
        .ok_or_else(|| format!("measured cell {} carries no interval", cell.cell_id))?;
    summary.interval = Some(claim.interval);
    (summary.flagged_windows, summary.total_windows) =
        cell_flagged_windows(cell, context.settings.flagged_window_factor)
            .map_err(|error| error.to_string())?;
    if let (Some(decoder), Some(quality)) = (&declared.decoder, &cell.decoder_quality) {
        summary.quality_compatible = quality_compatible(
            quality,
            decoder,
            context.addendum.protocol.version,
            context.corrected_alpha,
        )
        .map_err(|error| error.to_string())?;
    }
    if declared.role != CellRole::Exploratory {
        summary.endpoints_resolved = Some(endpoints_resolved(cell, claim, context)?);
    }
    summary.outcome = outcome(declared, claim.decision, &summary, context);
    summary.decision = match summary.outcome {
        CellOutcome::Unstable | CellOutcome::QualityIncompatible => None,
        _ => claim.decision,
    };
    Ok(summary)
}

/// Whether both endpoints of an independent bootstrap stream shift by at most
/// the declared measurement resolution relative to the estimate, with
/// [`crate::receipt::MIN_TAIL_DRAWS`] expected draws in each tail (P-20).
fn endpoints_resolved(
    cell: &CellRecord,
    claim: &CellClaim,
    context: &OutcomeContext,
) -> Result<bool, String> {
    let interval = claim.interval;
    let check = paired_bootstrap_speedup(
        &observations(&cell.pairs),
        interval.resamples,
        context.corrected_alpha,
        bootstrap_seed(context.campaign_seed, &cell.key) ^ ENDPOINT_CHECK_STREAM,
    )
    .map_err(|error| error.to_string())?;
    let shift = (check.lower - interval.lower)
        .abs()
        .max((check.upper - interval.upper).abs())
        / interval.estimate;
    Ok(context
        .addendum
        .effect
        .measurement_resolution
        .is_some_and(|resolution| shift <= resolution)
        && tail_supported(interval.resamples, context.corrected_alpha))
}

fn outcome(
    declared: &CellDeclaration,
    decision: Option<Decision>,
    summary: &CellSummary,
    context: &OutcomeContext,
) -> CellOutcome {
    let flagged_fraction = summary.flagged_windows as f64 / summary.total_windows.max(1) as f64;
    if declared.role == CellRole::Exploratory {
        CellOutcome::Pilot
    } else if context.settings_deviation
        || !summary.unresolved_settings.is_empty()
        || summary.endpoints_resolved == Some(false)
    {
        CellOutcome::NotConfirmatory
    } else if flagged_fraction > context.settings.max_flagged_fraction {
        CellOutcome::Unstable
    } else if summary.quality_compatible == Some(false) {
        CellOutcome::QualityIncompatible
    } else {
        match (decision, declared.objective) {
            (Some(Decision::Improved), _) => CellOutcome::Pass,
            (Some(Decision::NotWorse), CellObjective::NonRegression) => CellOutcome::Pass,
            (Some(Decision::NotWorse), _) => CellOutcome::NotMaterial,
            (Some(Decision::Regressed), _) => CellOutcome::Fail,
            (Some(Decision::Inconclusive), _) => CellOutcome::Inconclusive,
            (None, _) => CellOutcome::NotConfirmatory,
        }
    }
}

/// Whether a run qualifies for production selection: it records every cell the
/// addendum declares, holds at least one non-exploratory cell, and every
/// non-exploratory cell passes.
pub fn qualifies(addendum: &FamilyAddendum, cells: &[CellSummary]) -> bool {
    let declared = |summary: &CellSummary| addendum.cell(&summary.cell_id);
    let non_exploratory: Vec<_> = cells
        .iter()
        .filter(|summary| declared(summary).is_some_and(|cell| cell.role != CellRole::Exploratory))
        .collect();
    addendum
        .cells
        .iter()
        .all(|cell| cells.iter().any(|summary| summary.cell_id == cell.cell_id))
        && !non_exploratory.is_empty()
        && non_exploratory
            .iter()
            .all(|summary| summary.outcome == CellOutcome::Pass)
}
