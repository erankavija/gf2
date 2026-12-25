//! The host precondition of a kernel test, that at least one required
//! implementation is available, and the generator of its operands.

/// Advances `state` by one SplitMix64 step (`@/citation/Vigna2015`) and
/// returns the output word, so a failing case is reproducible from its seed.
/// This crate cannot depend on `gf2-core`, which has the same step.
pub fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Returns the labels of available candidates.
///
/// # Panics
///
/// Panics when no candidate is available, so a host without the kernel's
/// instruction set fails the test instead of passing without comparing.
pub fn require<'a>(candidates: &[(&'a str, bool)]) -> Vec<&'a str> {
    let available: Vec<&str> = candidates
        .iter()
        .filter(|(_, present)| *present)
        .map(|(label, _)| *label)
        .collect();
    assert!(
        !available.is_empty(),
        "no implementation was enumerated: this host lacks {}",
        candidates
            .iter()
            .map(|(label, _)| *label)
            .collect::<Vec<_>>()
            .join(", ")
    );
    available
}

/// The bundle a `detect` function published, under `label`.
///
/// # Panics
///
/// Panics when `detected` is `None`.
pub fn require_detected<T>(label: &str, detected: Option<T>) -> T {
    require(&[(label, detected.is_some())]);
    detected.expect("require checked presence")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "no implementation was enumerated")]
    fn a_host_without_the_instruction_set_is_refused() {
        require(&[("avx2", false), ("avx512f", false)]);
    }

    #[test]
    fn available_candidates_are_returned_by_label() {
        assert_eq!(require(&[("avx2", true), ("avx512f", false)]), ["avx2"]);
    }
}
