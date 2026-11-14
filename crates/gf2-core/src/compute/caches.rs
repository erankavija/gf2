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

impl HostCaches {
    const FALLBACK: Self = Self {
        l1d: 32 << 10,
        l2: 256 << 10,
        line: 64,
    };

    /// CPU 0's first-level data and second-level caches, each unreadable field
    /// taken from the conservative fallback.
    ///
    /// The first query reads Linux sysfs metadata in time proportional to the
    /// cache entries; subsequent queries return the process-wide cached value
    /// in constant time without file I/O or allocation.
    /// Missing or unreadable metadata uses conservative cache sizes. This
    /// query returns fallback values rather than errors and has
    /// no input-dependent panics; allocations follow Rust allocator behavior.
    pub fn detect() -> Self {
        static CACHES: OnceLock<HostCaches> = OnceLock::new();
        *CACHES.get_or_init(Self::detect_uncached)
    }

    fn detect_uncached() -> Self {
        let mut caches = Self::FALLBACK;
        let Ok(entries) = std::fs::read_dir("/sys/devices/system/cpu/cpu0/cache") else {
            return caches;
        };
        for entry in entries.flatten() {
            let read = |name: &str| {
                std::fs::read_to_string(entry.path().join(name))
                    .map(|text| text.trim().to_owned())
                    .ok()
            };
            let Some(size) = read("size").as_deref().and_then(parse_cache_size) else {
                continue;
            };
            match (read("level").as_deref(), read("type").as_deref()) {
                (Some("1"), Some("Data")) => {
                    caches.l1d = size;
                    if let Some(line) = read("coherency_line_size").and_then(|l| l.parse().ok()) {
                        caches.line = line;
                    }
                }
                (Some("2"), Some("Unified" | "Data")) => caches.l2 = size,
                _ => {}
            }
        }
        caches
    }
}

/// Bytes of a sysfs cache size such as `32K` or `1M`.
fn parse_cache_size(text: &str) -> Option<usize> {
    let (digits, scale) = match text.as_bytes().last()? {
        b'K' => (&text[..text.len() - 1], 1 << 10),
        b'M' => (&text[..text.len() - 1], 1 << 20),
        _ => (text, 1),
    };
    digits.parse::<usize>().ok()?.checked_mul(scale)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sysfs_cache_sizes_parse_with_their_suffix() {
        assert_eq!(parse_cache_size("32K"), Some(32 << 10));
        assert_eq!(parse_cache_size("1M"), Some(1 << 20));
        assert_eq!(parse_cache_size("512"), Some(512));
        assert_eq!(parse_cache_size("K"), None);
        assert_eq!(parse_cache_size(""), None);
    }
}
