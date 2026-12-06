//! Host checks shared by this crate's integration tests.

/// Reports whether this host exposes no CPU frequency governor, printing
/// `SKIP <test>: no cpufreq governors` when it does not, so the caller returns.
pub fn governors_unobservable(test: &str) -> bool {
    let unobservable = tuning_campaign_support::test_host::governors_unobservable();
    if unobservable {
        eprintln!("SKIP {test}: no cpufreq governors");
    }
    unobservable
}
