//! Published packed-power tables. A runtime handle owns the table of its
//! presentation. Presentations fixed by a type share a process-wide chain.

#[cfg(test)]
use super::TableKind;
use super::{Resolution, ResourcePolicy, TablePermit};
use crate::field::packed_powers::PackedPowers;
use crate::field::FieldId;
#[cfg(not(verify_lean))]
use crate::field::{FiniteField, PresentationCoordinates};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, OnceLock};

/// `None` records a presentation without a table for every policy, such as a
/// reducible declared modulus. A declined admission is never recorded.
type Entry = Option<Arc<PackedPowers>>;

/// Packed powers owned by one runtime field handle and released with it. A
/// lookup of the published table reads one pointer and writes no shared state.
#[doc(hidden)]
#[derive(Default)]
pub struct PackedPowersSlot(OnceLock<Entry>);

impl std::fmt::Debug for PackedPowersSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackedPowersSlot").finish_non_exhaustive()
    }
}

/// Where a presentation keeps its packed powers.
pub(crate) enum PackedPowersHome<'a> {
    /// The slot of a runtime handle.
    Handle(&'a PackedPowersSlot),
    /// The process-wide chain, for a presentation fixed by its type.
    Type,
    /// The requesting operation alone.
    Operation,
}

/// Packed powers borrowed from where they are published, or built for one
/// operation.
pub(crate) enum PackedTable<'a> {
    /// Published for the process.
    Fixed(&'static PackedPowers),
    /// Published in the slot of a runtime handle.
    Handle(&'a Arc<PackedPowers>),
    /// Built by one operation of a runtime carrier without a slot, for that
    /// operation alone.
    Owned(Arc<PackedPowers>),
}

impl PackedTable<'_> {
    /// The table for a holder that can outlive the handle it came from. Only
    /// a borrow from a handle increments a reference count.
    #[cfg(not(verify_lean))]
    pub(crate) fn retain(self) -> PackedTable<'static> {
        match self {
            Self::Fixed(table) => PackedTable::Fixed(table),
            Self::Handle(table) => {
                #[cfg(test)]
                TableKind::PackedPowers.record(|counts| counts.clones += 1);
                PackedTable::Owned(Arc::clone(table))
            }
            Self::Owned(table) => PackedTable::Owned(table),
        }
    }

    /// The table of a presentation fixed by its type.
    #[cfg(not(verify_lean))]
    pub(crate) fn fixed(self) -> Option<&'static PackedPowers> {
        match self {
            Self::Fixed(table) => Some(table),
            _ => None,
        }
    }

    /// The form for a holder that keeps an element of the handle this table
    /// came from. It increments no reference count.
    #[cfg(not(verify_lean))]
    pub(crate) fn stored(self) -> StoredTable {
        match self {
            Self::Fixed(table) => StoredTable::Fixed(table),
            Self::Handle(_) => StoredTable::OfHandle,
            Self::Owned(table) => StoredTable::Owned(table),
        }
    }
}

/// What a holder of an element keeps of that element's table.
#[cfg(not(verify_lean))]
pub(crate) enum StoredTable {
    Fixed(&'static PackedPowers),
    /// Published in the slot of the handle that the element shares.
    OfHandle,
    /// Built by the operation that runs the holder; see
    /// [`PackedTable::Owned`].
    Owned(Arc<PackedPowers>),
}

#[cfg(not(verify_lean))]
impl StoredTable {
    /// The table, given the coordinates of the element kept beside it.
    ///
    /// # Panics
    /// Panics if that element's handle has no published table.
    pub(crate) fn table<'a, F: FiniteField>(
        &'a self,
        coordinates: &'a impl PresentationCoordinates<F>,
    ) -> &'a PackedPowers {
        match self {
            Self::Fixed(table) => table,
            Self::Owned(table) => table,
            Self::OfHandle => {
                #[cfg(test)]
                TableKind::PackedPowers.record(|counts| counts.published += 1);
                coordinates
                    .packed_powers_slot()
                    .and_then(|slot| slot.0.get()?.as_deref())
                    .expect("admission published the table of this handle")
            }
        }
    }
}

impl std::ops::Deref for PackedTable<'_> {
    type Target = PackedPowers;

    #[inline]
    fn deref(&self) -> &PackedPowers {
        match self {
            Self::Fixed(table) => table,
            Self::Handle(table) => table,
            Self::Owned(table) => table,
        }
    }
}

const CHUNK: usize = 32;

/// Grow-only chain of published entries. A key probes each chunk from the
/// position its hash gives and stops at the first empty slot. Slots are never
/// cleared, so every requester of a key meets the same slots in order.
struct Chain<K, V> {
    slots: [OnceLock<(K, V)>; CHUNK],
    next: OnceLock<Box<Self>>,
}

impl<K: Eq + Clone, V> Chain<K, V> {
    const fn new() -> Self {
        Self {
            slots: [const { OnceLock::new() }; CHUNK],
            next: OnceLock::new(),
        }
    }

    fn probe(&self, hash: usize) -> impl Iterator<Item = &OnceLock<(K, V)>> {
        (0..CHUNK).map(move |i| &self.slots[(hash % CHUNK + i) % CHUNK])
    }

    /// Reads published slots only. With `n` entries it visits at most `n + 1`.
    #[inline]
    fn find(&self, key: &K, hash: usize) -> Option<&V> {
        let mut chunk = self;
        loop {
            for slot in chunk.probe(hash) {
                let (found, value) = slot.get()?;
                if found == key {
                    return Some(value);
                }
            }
            chunk = chunk.next.get()?;
        }
    }

    /// Publishes `key` in the first slot no other key holds. Concurrent first
    /// requests for one key wait for a single construction.
    #[cold]
    #[inline(never)]
    fn insert(&self, key: &K, hash: usize, build: impl FnOnce() -> V) -> &V {
        let mut build = Some(build);
        let mut chunk = self;
        loop {
            for slot in chunk.probe(hash) {
                #[cfg(test)]
                TableKind::PackedPowers.record_lock(slot.get().is_none());
                let (found, value) = slot.get_or_init(|| {
                    let build = build.take().expect("a request constructs once");
                    (key.clone(), build())
                });
                if found == key {
                    return value;
                }
            }
            #[cfg(test)]
            TableKind::PackedPowers.record_lock(chunk.next.get().is_none());
            chunk = chunk.next.get_or_init(|| Box::new(Self::new()));
        }
    }
}

static TYPE_FIXED: Chain<FieldId, Entry> = Chain::new();

impl Resolution {
    /// Admits the packed powers of a field of order `q` beside `extra` bytes
    /// that the operation derives from them. A nonzero `budget` caps every
    /// policy. Zero is structural: Ordinary fits the private L2 cache and
    /// Prepare admits each eligible order.
    pub(crate) fn packed_powers(
        self,
        q: usize,
        extra: usize,
        budget: usize,
    ) -> Option<TablePermit> {
        let cap = match (self.0, budget) {
            (ResourcePolicy::Prohibit, _) => return None,
            (ResourcePolicy::Prepare, 0) => usize::MAX,
            (ResourcePolicy::Ordinary, 0) => crate::tuning::host_caches().l2,
            (_, cap) => cap,
        };
        self.admit(PackedPowers::bytes(q).saturating_add(extra) <= cap)
    }
}

impl TablePermit {
    /// The packed powers kept at `home`, built on the first request there.
    /// `id` names the presentation. A handle needs it only to build.
    pub(crate) fn packed_powers<'a>(
        &self,
        home: PackedPowersHome<'a>,
        id: impl FnOnce() -> FieldId,
        build: impl FnOnce(FieldId) -> Option<PackedPowers>,
    ) -> Option<PackedTable<'a>> {
        let request = |_published: bool| {
            #[cfg(test)]
            TableKind::PackedPowers.record(|counts| {
                counts.published += 1;
                counts.slow += usize::from(!_published);
            });
        };
        let build = |id| {
            #[cfg(test)]
            TableKind::PackedPowers.record(|counts| counts.build += 1);
            build(id).map(Arc::new)
        };
        match home {
            PackedPowersHome::Handle(PackedPowersSlot(slot)) => {
                request(slot.get().is_some());
                #[cfg(test)]
                TableKind::PackedPowers.record_lock(slot.get().is_none());
                slot.get_or_init(|| build(id()))
                    .as_ref()
                    .map(PackedTable::Handle)
            }
            PackedPowersHome::Type => {
                let id = id();
                let mut hasher = DefaultHasher::new();
                id.hash(&mut hasher);
                let hash = hasher.finish() as usize;
                let found = TYPE_FIXED.find(&id, hash);
                request(found.is_some());
                found
                    .unwrap_or_else(|| TYPE_FIXED.insert(&id, hash, || build(id.clone())))
                    .as_deref()
                    .map(PackedTable::Fixed)
            }
            PackedPowersHome::Operation => build(id()).map(PackedTable::Owned),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Barrier;

    /// Requests every key from every thread at once, in rotated orders, and
    /// returns the constructions per key.
    fn race(chain: &Chain<usize, usize>, keys: usize, hash: fn(usize) -> usize) -> Vec<usize> {
        const THREADS: usize = 8;
        let builds: Vec<_> = (0..keys).map(|_| AtomicUsize::new(0)).collect();
        let start = Barrier::new(THREADS);
        std::thread::scope(|scope| {
            for t in 0..THREADS {
                let (builds, start) = (&builds, &start);
                scope.spawn(move || {
                    start.wait();
                    for i in 0..keys {
                        let key = (i + t % 2) % keys;
                        let value = chain.insert(&key, hash(key), || {
                            builds[key].fetch_add(1, Ordering::Relaxed);
                            std::thread::yield_now();
                            10 * key
                        });
                        assert_eq!(*value, 10 * key);
                    }
                });
            }
        });
        builds.into_iter().map(AtomicUsize::into_inner).collect()
    }

    #[test]
    fn racing_requests_construct_each_key_once() {
        for _ in 0..50 {
            assert_eq!(race(&Chain::new(), 1, |_| 7), [1]);
            // Distinct keys collide on every slot and wrap inside the chunk.
            assert_eq!(race(&Chain::new(), 5, |_| CHUNK - 1), [1; 5]);
        }
    }

    #[test]
    fn a_full_chunk_continues_in_the_next() {
        let hashes: [fn(usize) -> usize; 2] = [|_| CHUNK - 1, |key| key.wrapping_mul(7)];
        for hash in hashes {
            let chain = Chain::new();
            for key in 0..2 * CHUNK + 1 {
                assert_eq!(chain.next.get().is_some(), key > CHUNK);
                assert_eq!(chain.find(&key, hash(key)), None);
                chain.insert(&key, hash(key), || 10 * key);
            }
            // Later entries leave the earlier ones published.
            for key in 0..2 * CHUNK + 1 {
                assert_eq!(chain.find(&key, hash(key)), Some(&(10 * key)));
                let kept = chain.insert(&key, hash(key), || unreachable!("published"));
                assert_eq!(*kept, 10 * key);
            }
            assert_eq!(race(&chain, 2 * CHUNK + 1, hash), [0; 2 * CHUNK + 1]);
            assert_eq!(chain.find(&usize::MAX, 0), None);
        }
    }

    #[test]
    fn a_panicking_construction_leaves_the_key_unpublished() {
        let chain = Chain::new();
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            chain.insert(&1, 0, || panic!("construction"));
        }));
        assert!(failed.is_err());
        assert_eq!(chain.find(&1, 0), None);
        assert_eq!(*chain.insert(&1, 0, || 2), 2);
    }

    #[test]
    fn one_admission_rule_orders_policy_and_budget() {
        use ResourcePolicy::{Ordinary, Prepare, Prohibit};
        let l2 = crate::tuning::host_caches().l2;
        let admits = |policy, q, extra, budget| {
            Resolution::of(policy)
                .packed_powers(q, extra, budget)
                .is_some()
        };
        let q = 125;
        let bytes = PackedPowers::bytes(q);
        for budget in [0, 1, bytes - 1, bytes, l2, usize::MAX] {
            assert!(!admits(Prohibit, q, 0, budget));
        }
        for policy in [Ordinary, Prepare] {
            assert!(admits(policy, q, 0, 0));
            assert!(!admits(policy, q, 0, 1));
            assert!(!admits(policy, q, 0, bytes - 1));
            assert!(admits(policy, q, 0, bytes));
            assert!(!admits(policy, q, 1, bytes));
            assert!(admits(policy, q, 1, bytes + 1));
            assert!(admits(policy, 1 << 16, 0, usize::MAX));
        }
        // Raw zero is structural; an explicit L2 is a cap for both.
        let extra = l2 - bytes;
        for (extra, fits) in [(extra, true), (extra + 1, false)] {
            assert_eq!(admits(Ordinary, q, extra, 0), fits);
            assert!(admits(Prepare, q, extra, 0));
            assert_eq!(admits(Ordinary, q, extra, l2), fits);
            assert_eq!(admits(Prepare, q, extra, l2), fits);
        }
    }
}
