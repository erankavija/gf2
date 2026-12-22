//! Rounds per arm, selected from the verified single calls of one invocation.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::flint::{Arm, Arms};
use crate::SEEDS;

pub const ROUNDS: usize = 9;
pub const REDUCED_ROUNDS: usize = 1;
/// An arm slower than this multiple of the cell's fastest call is reduced.
pub const REDUCTION_RATIO: u64 = 20;

/// Why an arm above [`REDUCTION_RATIO`] keeps every round.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Exemption {
    FastestReference,
    DefaultRoute,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Decision {
    /// Mean of the verified calls, one per input.
    pub single_call_ns: f64,
    pub ratio: f64,
    /// Present only when it changed the outcome.
    pub exemption: Option<Exemption>,
    /// Outcome of this invocation's test.
    pub selected: usize,
    /// Rounds required: the maximum selected under this run identity, so a
    /// resumed run only adds rounds and every logged sample stays in use.
    pub rounds: usize,
}

pub type Plan = BTreeMap<String, Decision>;

/// Applies the rule to `verified`, each arm's total time in nanoseconds for
/// one call per input. `logged` holds the rounds earlier invocations required.
pub fn plan(
    arms: &Arms,
    default_route: &str,
    verified: &BTreeMap<String, u64>,
    logged: &BTreeMap<String, usize>,
) -> Plan {
    let fastest = verified.values().copied().min().unwrap_or(0);
    let reference = verified
        .iter()
        .filter(|(name, _)| matches!(arms[*name], Arm::Flint { .. }))
        .map(|(_, &time)| time)
        .min();
    verified
        .iter()
        .map(|(name, &time)| {
            let slow = u128::from(time) > u128::from(fastest) * u128::from(REDUCTION_RATIO);
            let exemption = if !slow {
                None
            } else if name == default_route {
                Some(Exemption::DefaultRoute)
            } else if matches!(arms[name], Arm::Flint { .. }) && Some(time) == reference {
                Some(Exemption::FastestReference)
            } else {
                None
            };
            let selected = if slow && exemption.is_none() {
                REDUCED_ROUNDS
            } else {
                ROUNDS
            };
            let decision = Decision {
                single_call_ns: time as f64 / SEEDS.len() as f64,
                ratio: time as f64 / fastest as f64,
                exemption,
                selected,
                rounds: logged.get(name).map_or(selected, |&old| old.max(selected)),
            };
            (name.clone(), decision)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{flint, Cell};
    use std::path::Path;

    const FAST: &str = "flint-system-fq_zech-kaltofen_shoup";
    const SLOW: &str = "flint-native-fq_nmod-berlekamp";
    const DEFAULT: &str = "gf2-U64";

    fn decide(times: &[(&str, u64)], logged: &[(&str, usize)]) -> Plan {
        let cell = Cell::parse("2^16", "16", "dense").unwrap();
        assert_eq!(cell.default_route(), DEFAULT);
        let verified = times.iter().map(|&(n, t)| (n.to_owned(), t)).collect();
        let logged = logged.iter().map(|&(n, r)| (n.to_owned(), r)).collect();
        plan(
            &flint::configurations(cell, Path::new(".")),
            DEFAULT,
            &verified,
            &logged,
        )
    }

    #[test]
    fn only_a_ratio_above_twenty_reduces_an_arm() {
        for (time, rounds) in [(1999, 9), (2000, 9), (2001, 1)] {
            let plan = decide(&[(FAST, 100), (SLOW, time), (DEFAULT, 100)], &[]);
            assert_eq!(plan[SLOW].rounds, rounds, "{time}");
            assert_eq!(plan[SLOW].exemption, None);
            assert_eq!(plan[FAST].rounds, 9);
        }
        let plan = decide(&[(FAST, 100), (SLOW, 2001)], &[]);
        assert_eq!(plan[SLOW].single_call_ns, 500.25);
        assert_eq!(plan[SLOW].ratio, 20.01);
    }

    #[test]
    fn the_fastest_reference_keeps_every_round_at_any_ratio() {
        let plan = decide(
            &[("gf2-Wide", 1), (FAST, 5000), (SLOW, 5001), (DEFAULT, 2)],
            &[],
        );
        assert_eq!(plan[FAST].rounds, 9);
        assert_eq!(plan[FAST].exemption, Some(Exemption::FastestReference));
        assert_eq!(plan[SLOW].rounds, 1);
        assert_eq!(plan[SLOW].exemption, None);
    }

    #[test]
    fn the_default_route_keeps_every_round_at_any_ratio() {
        let plan = decide(&[(FAST, 1), (DEFAULT, 5000), ("gf2-U128", 5000)], &[]);
        assert_eq!(plan[DEFAULT].rounds, 9);
        assert_eq!(plan[DEFAULT].exemption, Some(Exemption::DefaultRoute));
        assert_eq!(plan["gf2-U128"].rounds, 1);
    }

    #[test]
    fn a_differing_logged_decision_only_adds_rounds() {
        let slow = decide(&[(FAST, 1), (SLOW, 30)], &[(SLOW, 9)]);
        assert_eq!((slow[SLOW].selected, slow[SLOW].rounds), (1, 9));
        let near = decide(&[(FAST, 1), (SLOW, 10)], &[(SLOW, 1)]);
        assert_eq!((near[SLOW].selected, near[SLOW].rounds), (9, 9));
        let same = decide(&[(FAST, 1), (SLOW, 30)], &[(SLOW, 1)]);
        assert_eq!((same[SLOW].selected, same[SLOW].rounds), (1, 1));
    }
}
