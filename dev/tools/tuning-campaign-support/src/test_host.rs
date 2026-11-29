//! Host observations for this crate's tests. Protocol-logic tests take
//! [`fixed_observation`], which every host can give; tests whose subject is the
//! real observation, or that run a binary which observes the host, call
//! [`governors_unobservable`] first, because [`HostObservation::observe`]
//! refuses a host without CPU frequency governors, as virtual CI runners are.

use std::collections::BTreeMap;
use std::fs;

use crate::host::{CpuAffinity, CpuTopology, HostObservation, LogicalCpu};

/// A complete observation of a two-core, four-thread host, shaped as
/// [`HostObservation::observe`] records one, observed now.
///
/// # Panics
///
/// Panics when the system clock is before the Unix epoch.
pub fn fixed_observation() -> HostObservation {
    let cpus: Vec<u32> = (0..4).collect();
    let topology = CpuTopology {
        cpus: cpus
            .iter()
            .map(|&cpu| LogicalCpu {
                cpu,
                core_id: cpu % 2,
                package_id: 0,
                thread_siblings: vec![cpu % 2, cpu % 2 + 2],
                l3_shared: cpus.clone(),
            })
            .collect(),
        smt_active: Some(true),
    };
    HostObservation {
        observed_utc: crate::journal::utc_now().expect("UTC time"),
        hostname: "fixture-host".into(),
        cpu_model: "AMD Ryzen 9 5900X 12-Core Processor".into(),
        cpu_flags: [
            "avx",
            "avx2",
            "bmi1",
            "bmi2",
            "fma",
            "fpu",
            "lm",
            "pclmulqdq",
            "popcnt",
            "sse",
            "sse2",
            "sse4_1",
            "sse4_2",
            "ssse3",
        ]
        .map(str::to_owned)
        .to_vec(),
        os_kernel: "Linux 7.3.5-arch1-1".into(),
        governors: cpus
            .iter()
            .map(|cpu| (format!("cpu{cpu}"), "powersave".to_owned()))
            .collect::<BTreeMap<_, _>>(),
        smt_active: topology.smt_active,
        affinity: CpuAffinity::try_from(cpus).expect("an increasing CPU set"),
        topology,
        load_average: [0.5, 0.75, 1.0],
        available_memory_kib: 32 * 1024 * 1024,
    }
}

/// Reports whether this host exposes no CPU frequency governor, printing
/// `SKIP <test>: no cpufreq governors` when it does not, so the caller returns.
pub fn governors_unobservable(test: &str) -> bool {
    let observable = fs::read_dir("/sys/devices/system/cpu")
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| entry.path().join("cpufreq/scaling_governor").is_file());
    if !observable {
        eprintln!("SKIP {test}: no cpufreq governors");
    }
    !observable
}
