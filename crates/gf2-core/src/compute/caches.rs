//! Shared host-cache detection for structural working-set budgets.

use std::sync::OnceLock;

/// Per-core cache sizes in bytes.
#[derive(Clone, Copy, Debug)]
pub struct HostCaches {
    /// First-level data cache capacity in bytes.
    pub l1d: usize,
    /// Per-core second-level cache capacity in bytes.
    pub l2: usize,
    /// First-level coherency line size in bytes.
    pub line: usize,
}

/// Mapping of consecutive cache lines to L2 sets. Each set holds `ways` lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct L2Geometry {
    pub(crate) line: usize,
    pub(crate) sets: usize,
    pub(crate) ways: usize,
}

impl L2Geometry {
    fn from_sysfs(
        size: usize,
        mut field: impl FnMut(&'static str) -> Option<String>,
    ) -> Option<Self> {
        let mut value = |key| field(key)?.parse::<usize>().ok().filter(|&v| v > 0);
        let line = value("coherency_line_size")?;
        let sets = value("number_of_sets")?;
        let ways = value("ways_of_associativity")?;
        (line.is_power_of_two() && line.checked_mul(sets)?.checked_mul(ways)? == size)
            .then_some(Self { line, sets, ways })
    }

    fn fallback(caches: HostCaches) -> Self {
        // Use the L1 line size and the eight-way L2 of the fallback cache model.
        let line = if caches.line.is_power_of_two() {
            caches.line
        } else {
            HostCaches::FALLBACK.line
        };
        let ways = 8;
        let sets = (caches.l2 / line / ways).max(1);
        Self { line, sets, ways }
    }
}

impl HostCaches {
    const FALLBACK: Self = Self {
        l1d: 32 << 10,
        l2: 256 << 10,
        line: 64,
    };

    /// Detects CPU 0's first-level data and second-level caches and its last-level
    /// data or unified cache.
    ///
    /// The first query reads Linux sysfs metadata in time proportional to the
    /// cache entries and CPUs sharing the last-level cache. Later queries return
    /// the process-wide snapshot in constant time without file I/O or allocation.
    /// Missing or unreadable first- and second-level cache sizes use conservative
    /// fallbacks. Missing or unreadable last-level metadata is reported as zero,
    /// which callers treat as unknown. Detection returns fallback values rather
    /// than errors and has no input-dependent panics; allocations follow Rust
    /// allocator behavior.
    pub fn detect() -> Self {
        Self::detected().0
    }

    /// Returns CPU 0's last-level data or unified cache size in bytes.
    ///
    /// Returns zero when sysfs cannot identify the size; callers treat zero as
    /// unknown. Detection is shared with [`Self::detect`] and this lookup is
    /// constant time without file I/O or allocation.
    pub fn last_level_size(&self) -> usize {
        Self::detected().1.size
    }

    /// Returns the number of physical cores sharing CPU 0's last-level cache.
    ///
    /// Returns zero when sysfs cannot identify the sharing topology; callers
    /// treat zero as unknown. Detection is shared with [`Self::detect`] and this
    /// lookup is constant time without file I/O or allocation.
    pub fn last_level_sharing_cores(&self) -> usize {
        Self::detected().1.sharing_cores
    }

    /// Returns the last-level cache capacity available per sharing physical core.
    ///
    /// Returns zero when the cache size or sharing topology is unknown. Detection
    /// is shared with [`Self::detect`] and this lookup is constant time without
    /// file I/O or allocation.
    pub fn last_level_per_core(&self) -> usize {
        Self::detected().1.per_core
    }

    pub(crate) fn l2_geometry() -> L2Geometry {
        Self::detected().2
    }

    fn detected() -> &'static (Self, LastLevelCache, L2Geometry) {
        static CACHES: OnceLock<(HostCaches, LastLevelCache, L2Geometry)> = OnceLock::new();
        CACHES.get_or_init(Self::detect_uncached)
    }

    fn detect_uncached() -> (Self, LastLevelCache, L2Geometry) {
        let entries = std::fs::read_dir("/sys/devices/system/cpu/cpu0/cache")
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        detect_from_entries(entries, |path| {
            std::fs::read_to_string(path)
                .map(|text| text.trim().to_owned())
                .ok()
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct LastLevelCache {
    size: usize,
    sharing_cores: usize,
    per_core: usize,
}

impl LastLevelCache {
    fn new(size: usize, sharing_cores: usize) -> Self {
        let per_core = size.checked_div(sharing_cores).unwrap_or(0);
        Self {
            size,
            sharing_cores,
            per_core,
        }
    }
}

fn detect_from_entries(
    entries: Vec<std::path::PathBuf>,
    mut read: impl FnMut(&std::path::Path) -> Option<String>,
) -> (HostCaches, LastLevelCache, L2Geometry) {
    let mut caches = HostCaches::FALLBACK;
    let mut geometry = None;
    let mut last_level: Option<(usize, bool, Option<usize>, Option<String>)> = None;
    // An entry whose level or type is unreadable could be the last level, so
    // the last level is then unknown.
    let mut unclassified = false;
    for entry in entries {
        // sysfs also exposes device attributes, including the uevent file.
        if !entry
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("index"))
            .is_some_and(|index| !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let mut field = |name: &str| read(&entry.join(name));
        let cache_type = field("type");
        let Some(level) = field("level").and_then(|value| value.parse::<usize>().ok()) else {
            unclassified = true;
            continue;
        };
        if cache_type.is_none() {
            unclassified = true;
        }
        let size = field("size").as_deref().and_then(parse_cache_size);
        match (level, cache_type.as_deref(), size) {
            (1, Some("Data"), Some(size)) => {
                caches.l1d = size;
                if let Some(line) = field("coherency_line_size").and_then(|l| l.parse().ok()) {
                    caches.line = line;
                }
            }
            (2, Some("Unified" | "Data"), Some(size)) => {
                caches.l2 = size;
                geometry = L2Geometry::from_sysfs(size, &mut field);
            }
            _ => {}
        }
        if matches!(cache_type.as_deref(), Some("Data" | "Unified")) {
            let unified = cache_type.as_deref() == Some("Unified");
            let replace = last_level
                .as_ref()
                .is_none_or(|(highest, was_unified, _, _)| {
                    level > *highest || (level == *highest && unified && !was_unified)
                });
            if replace {
                last_level = Some((level, unified, size, field("shared_cpu_list")));
            }
        }
    }

    let geometry = geometry.unwrap_or_else(|| L2Geometry::fallback(caches));
    let Some((_, _, size, shared_cpus)) = last_level.filter(|_| !unclassified) else {
        return (caches, LastLevelCache::default(), geometry);
    };
    let sharing_cores = shared_cpus
        .as_deref()
        .and_then(|cpus| {
            sharing_cores(cpus, |cpu| {
                let path = format!("/sys/devices/system/cpu/cpu{cpu}/topology/core_cpus_list");
                read(std::path::Path::new(&path))
            })
        })
        .unwrap_or(0);
    (
        caches,
        LastLevelCache::new(size.unwrap_or(0), sharing_cores),
        geometry,
    )
}

fn sharing_cores(cpus: &str, mut siblings: impl FnMut(usize) -> Option<String>) -> Option<usize> {
    let mut cores = std::collections::BTreeSet::new();
    for cpu in parse_cpu_list(cpus)? {
        let core_cpus = parse_cpu_list(&siblings(cpu)?)?;
        cores.insert(core_cpus);
    }
    (!cores.is_empty()).then_some(cores.len())
}

fn parse_cpu_list(cpus: &str) -> Option<Vec<usize>> {
    let mut result = Vec::new();
    for part in cpus.trim().split(',') {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        let first = first.trim().parse::<usize>().ok()?;
        let last = last.trim().parse::<usize>().ok()?;
        if first > last {
            return None;
        }
        result.extend(first..=last);
    }
    (!result.is_empty()).then_some(result)
}

/// Bytes of a sysfs cache size such as `32K` or `1M`.
fn parse_cache_size(text: &str) -> Option<usize> {
    let text = text.trim();
    let (digits, scale) = if let Some(digits) = text.strip_suffix('K') {
        (digits, 1 << 10)
    } else if let Some(digits) = text.strip_suffix('M') {
        (digits, 1 << 20)
    } else {
        (text, 1)
    };
    digits
        .parse::<usize>()
        .ok()?
        .checked_mul(scale)
        .filter(|bytes| *bytes > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(name: &str) -> std::path::PathBuf {
        std::path::PathBuf::from(format!("/sys/devices/system/cpu/cpu0/cache/{name}"))
    }

    #[test]
    fn sysfs_cache_sizes_parse_with_their_suffix() {
        assert_eq!(parse_cache_size("32K"), Some(32 << 10));
        assert_eq!(parse_cache_size("1M"), Some(1 << 20));
        assert_eq!(parse_cache_size("512"), Some(512));
        assert_eq!(parse_cache_size("0K"), None);
        assert_eq!(parse_cache_size("K"), None);
        assert_eq!(parse_cache_size(""), None);
    }

    #[test]
    fn cache_sharing_counts_physical_cores_across_disjoint_ranges_and_smt_siblings() {
        let cores = sharing_cores("0-1,4,8-9", |cpu| match cpu {
            0 | 8 => Some("0,8".into()),
            1 | 9 => Some("1,9".into()),
            4 => Some("4".into()),
            _ => None,
        });
        assert_eq!(cores, Some(3));
    }

    #[test]
    fn missing_cache_metadata_uses_fallbacks_and_zero_for_unknown_values() {
        let (caches, last, _) = detect_from_entries(vec![path("index0")], |_| None);
        assert_eq!(caches.l1d, HostCaches::FALLBACK.l1d);
        assert_eq!(caches.l2, HostCaches::FALLBACK.l2);
        assert_eq!(last, LastLevelCache::default());
    }

    #[test]
    fn l2_geometry_uses_complete_consistent_second_level_metadata() {
        let entry = path("index2");
        let detect = |sets: Option<&str>, ways: &str| {
            detect_from_entries(vec![entry.clone()], |file| {
                let value = match file.file_name()?.to_str()? {
                    "level" => "2",
                    "type" => "Unified",
                    "size" => "512K",
                    "coherency_line_size" => "128",
                    "number_of_sets" => sets?,
                    "ways_of_associativity" => ways,
                    _ => return None,
                };
                Some(value.to_owned())
            })
            .2
        };
        assert_eq!(
            detect(Some("1024"), "4"),
            L2Geometry {
                line: 128,
                sets: 1024,
                ways: 4
            }
        );
        let fallback = L2Geometry {
            line: 64,
            sets: 1024,
            ways: 8,
        };
        let oversized = usize::MAX.to_string();
        for sets in [
            None,
            Some("0"),
            Some("512"),
            Some("invalid"),
            Some(oversized.as_str()),
        ] {
            assert_eq!(detect(sets, "4"), fallback);
        }
        assert_eq!(detect(Some("1024"), "0"), fallback);
    }

    #[test]
    fn unreadable_level_or_type_on_any_entry_reports_an_unknown_last_level() {
        let l2 = path("index2");
        let unknown = path("index3");
        for missing in ["level", "type"] {
            let (caches, last, _) =
                detect_from_entries(vec![l2.clone(), unknown.clone()], |file| {
                    if let Ok(field) = file.strip_prefix(&l2) {
                        return match field.to_str()? {
                            "type" => Some("Unified".into()),
                            "level" => Some("2".into()),
                            "size" => Some("512K".into()),
                            "shared_cpu_list" => Some("0".into()),
                            _ => None,
                        };
                    }
                    let field = file.strip_prefix(&unknown).ok()?.to_str()?;
                    match field {
                        "type" if missing != "type" => Some("Unified".into()),
                        "level" if missing != "level" => Some("3".into()),
                        "size" => Some("32M".into()),
                        _ => None,
                    }
                });
            assert_eq!(caches.l2, 512 << 10);
            assert_eq!(last, LastLevelCache::default(), "missing {missing}");
        }
    }

    #[test]
    fn missing_core_topology_keeps_size_and_reports_zero_sharing() {
        let entry = path("index3");
        let (caches, last, _) = detect_from_entries(vec![entry.clone()], |file| {
            match file.strip_prefix(&entry).ok()?.to_str()? {
                "type" => Some("Unified".into()),
                "level" => Some("3".into()),
                "size" => Some("8M".into()),
                "shared_cpu_list" => Some("0-1".into()),
                _ => None,
            }
        });
        assert_eq!(last.size, 8 << 20);
        assert_eq!(last.sharing_cores, 0);
        assert_eq!(last.per_core, 0);
        assert_eq!(caches.l1d, HostCaches::FALLBACK.l1d);
    }

    #[test]
    fn a_full_cache_directory_with_its_uevent_file_reports_every_level() {
        // The shape of a Linux cpu0/cache directory: four indices and uevent.
        let entries = ["index0", "index1", "index2", "index3", "uevent"]
            .map(path)
            .to_vec();
        let (caches, last, _) = detect_from_entries(entries, |file| {
            let index = file.parent()?.file_name()?.to_str()?;
            let field = file.file_name()?.to_str()?;
            let value = match (index, field) {
                ("index0", "type") => "Data",
                ("index0", "level") => "1",
                ("index0", "size") => "32K",
                ("index1", "type") => "Instruction",
                ("index1", "level") => "1",
                ("index1", "size") => "32K",
                ("index2", "type") => "Unified",
                ("index2", "level") => "2",
                ("index2", "size") => "512K",
                ("index3", "type") => "Unified",
                ("index3", "level") => "3",
                ("index3", "size") => "32768K",
                ("index3", "shared_cpu_list") => "0-5,12-17",
                (_, "coherency_line_size") => "64",
                _ => return None,
            };
            Some(value.into())
        });
        assert_eq!(caches.l1d, 32 << 10);
        assert_eq!(caches.l2, 512 << 10);
        assert_eq!(last.size, 32 << 20);
    }

    #[test]
    fn last_level_size_and_per_core_share_come_from_injected_sysfs_metadata() {
        let entry = path("index3");
        let (caches, last, _) = detect_from_entries(vec![entry.clone(), path("uevent")], |file| {
            if let Ok(field) = file.strip_prefix(&entry) {
                return match field.to_str()? {
                    "type" => Some("Unified".into()),
                    "level" => Some("3".into()),
                    "size" => Some("12M".into()),
                    "shared_cpu_list" => Some("0-1,4,8-9".into()),
                    _ => None,
                };
            }
            match file.to_str()? {
                "/sys/devices/system/cpu/cpu0/topology/core_cpus_list" => Some("0,8".into()),
                "/sys/devices/system/cpu/cpu1/topology/core_cpus_list" => Some("1,9".into()),
                "/sys/devices/system/cpu/cpu4/topology/core_cpus_list" => Some("4".into()),
                "/sys/devices/system/cpu/cpu8/topology/core_cpus_list" => Some("0,8".into()),
                "/sys/devices/system/cpu/cpu9/topology/core_cpus_list" => Some("1,9".into()),
                _ => None,
            }
        });
        assert_eq!(caches.l2, HostCaches::FALLBACK.l2);
        assert_eq!(last.size, 12 << 20);
        assert_eq!(last.sharing_cores, 3);
        assert_eq!(last.per_core, (12 << 20) / 3);
    }
}
