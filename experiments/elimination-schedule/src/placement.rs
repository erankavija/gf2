//! Heap placement for matched-layout arms. The global [`PlacingAllocator`]
//! forwards to [`System`], except that inside [`with`] at
//! [`Placement::Aligned`] the calling thread's requests of at least [`LARGE`]
//! bytes start on a cache line, which is a multiple of every vector load
//! width. A registry of the placed blocks lets any thread free them; when it
//! is full a request falls back to `System` and is counted, so the caller can
//! reject an unmatched layout.

#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

use serde::{Deserialize, Serialize};

/// Requests from this size are placed and their offsets observed; the
/// threshold of the @/issue/5b8b4374 fixed-layout arena.
pub const LARGE: usize = 4096;
const LINE: usize = 64;
const SLOTS: usize = 256;

/// Where a thread's large heap blocks start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    /// Wherever `System` puts them.
    Default,
    /// At a 64-byte boundary.
    Aligned,
}

/// Large requests of one [`with`] section.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Observed {
    /// Large blocks by start address mod 64, in 8-byte steps.
    pub by_offset: [u64; LINE / 8],
    /// Aligned requests that the full registry sent to `System`.
    pub fallbacks: u64,
}

thread_local! {
    static ALIGNED: Cell<bool> = const { Cell::new(false) };
    static OBSERVED: Cell<Observed> = const {
        Cell::new(Observed { by_offset: [0; LINE / 8], fallbacks: 0 })
    };
}

/// Placed blocks by address; 0 marks a free slot.
static BLOCKS: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];
static LIVE: AtomicUsize = AtomicUsize::new(0);

/// Runs `body` with this thread's large blocks at `placement`, and returns
/// its value beside what the section requested.
pub fn with<T>(placement: Placement, body: impl FnOnce() -> T) -> (T, Observed) {
    OBSERVED.with(|cell| cell.set(Observed::default()));
    ALIGNED.with(|flag| flag.set(placement == Placement::Aligned));
    let value = body();
    ALIGNED.with(|flag| flag.set(false));
    (value, OBSERVED.with(Cell::get))
}

fn record(update: impl FnOnce(&mut Observed)) {
    let _ = OBSERVED.try_with(|cell| {
        let mut observed = cell.get();
        update(&mut observed);
        cell.set(observed);
    });
}

fn observe(block: *mut u8, size: usize) {
    if size >= LARGE && !block.is_null() {
        record(|observed| observed.by_offset[(block as usize % LINE) / 8] += 1);
    }
}

fn places(layout: Layout) -> bool {
    layout.size() >= LARGE && layout.align() <= LINE && ALIGNED.try_with(Cell::get).unwrap_or(false)
}

fn line_layout(layout: Layout) -> Layout {
    Layout::from_size_align(layout.size(), LINE).expect("a size valid at a smaller alignment")
}

fn register(block: *mut u8) -> bool {
    let address = block as usize;
    let claimed = BLOCKS
        .iter()
        .any(|slot| slot.compare_exchange(0, address, SeqCst, SeqCst).is_ok());
    if claimed {
        LIVE.fetch_add(1, SeqCst);
    }
    claimed
}

/// Whether `block` is placed, releasing its slot when `release` is set.
fn placed(block: *mut u8, release: bool) -> bool {
    if LIVE.load(SeqCst) == 0 {
        return false;
    }
    let address = block as usize;
    let Some(slot) = BLOCKS.iter().find(|slot| slot.load(SeqCst) == address) else {
        return false;
    };
    if release {
        slot.store(0, SeqCst);
        LIVE.fetch_sub(1, SeqCst);
    }
    true
}

/// [`System`] with the calling thread's [`Placement`].
pub struct PlacingAllocator;

impl PlacingAllocator {
    fn allocate(layout: Layout, zeroed: bool) -> *mut u8 {
        if places(layout) {
            let line = line_layout(layout);
            // SAFETY: `line` has the nonzero size of `layout` and a valid alignment.
            let block = unsafe {
                if zeroed {
                    System.alloc_zeroed(line)
                } else {
                    System.alloc(line)
                }
            };
            if block.is_null() || register(block) {
                observe(block, layout.size());
                return block;
            }
            // SAFETY: `block` came from `System` with `line` just above.
            unsafe { System.dealloc(block, line) };
            record(|observed| observed.fallbacks += 1);
        }
        // SAFETY: `layout` is the caller's valid, nonzero-size layout.
        let block = unsafe {
            if zeroed {
                System.alloc_zeroed(layout)
            } else {
                System.alloc(layout)
            }
        };
        observe(block, layout.size());
        block
    }
}

// SAFETY: a placed block is allocated by `System` at `line_layout(layout)`
// and registered before it is returned, and only a registered block is freed
// at that layout; every other block goes to and from `System` with the
// caller's layout. A placed block satisfies the caller's alignment because it
// is placed only when that alignment divides 64. The registry and the
// thread-local state allocate nothing.
unsafe impl GlobalAlloc for PlacingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        Self::allocate(layout, false)
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        Self::allocate(layout, true)
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        if placed(block, true) {
            // SAFETY: a registered block was allocated by `System` at the line layout.
            unsafe { System.dealloc(block, line_layout(layout)) };
        } else {
            // SAFETY: an unregistered block was allocated by `System` at `layout`.
            unsafe { System.dealloc(block, layout) };
        }
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller guarantees `new_size` is valid at `layout.align()`.
        let new_layout = unsafe { Layout::from_size_align_unchecked(new_size, layout.align()) };
        if !placed(block, false) && !places(new_layout) {
            // SAFETY: an unregistered block was allocated by `System` at `layout`.
            let moved = unsafe { System.realloc(block, layout, new_size) };
            observe(moved, new_size);
            return moved;
        }
        let moved = Self::allocate(new_layout, false);
        if !moved.is_null() {
            // SAFETY: both blocks are live, distinct and at least the copied size.
            unsafe { ptr::copy_nonoverlapping(block, moved, layout.size().min(new_size)) };
            // SAFETY: `block` and `layout` are the caller's live allocation.
            unsafe { self.dealloc(block, layout) };
        }
        moved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offsets(placement: Placement, sizes: &[usize]) -> Observed {
        with(placement, || {
            let mut kept = Vec::new();
            for &size in sizes {
                let mut words: Vec<u64> = Vec::with_capacity(size / 8);
                words.resize(size / 8, 1);
                kept.push(words);
            }
            // A growth across the threshold and one within placed blocks.
            let mut grown: Vec<u64> = vec![1; 16];
            grown.resize(LARGE / 4, 2);
            grown.resize(LARGE, 3);
            assert!(grown[..16].iter().all(|&w| w == 1));
            assert!(grown[16..LARGE / 4].iter().all(|&w| w == 2));
            kept
        })
        .1
    }

    #[test]
    fn aligned_sections_start_large_blocks_on_a_line() {
        let observed = offsets(Placement::Aligned, &[LARGE, 3 * LARGE + 8, 1 << 20]);
        assert_eq!(observed.fallbacks, 0);
        assert_eq!(observed.by_offset[1..], [0; 7]);
        assert!(observed.by_offset[0] >= 5);
    }

    #[test]
    fn placed_blocks_free_outside_their_section() {
        let (block, _) = with(Placement::Aligned, || vec![7u64; LARGE]);
        assert_eq!(block.as_ptr() as usize % LINE, 0);
        let moved = std::thread::spawn(move || {
            let mut block = block;
            block.resize(4 * LARGE, 8);
            block
        })
        .join()
        .expect("the thread runs");
        assert!(moved[..LARGE].iter().all(|&w| w == 7));
    }

    #[test]
    fn default_sections_count_without_placing() {
        let observed = offsets(Placement::Default, &[LARGE, 1 << 20]);
        assert_eq!(observed.fallbacks, 0);
        assert!(observed.by_offset.iter().sum::<u64>() >= 4);
    }
}
