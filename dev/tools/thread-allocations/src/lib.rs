//! Heap-request counting for a section of the calling thread. The counting
//! allocator records requests only while a thread-local flag is set, so a
//! count excludes the test harness's own threads and tests running in
//! parallel. [`count_process`] counts the requests of every thread instead.

use std::alloc::{GlobalAlloc, Layout, System};
use std::backtrace::Backtrace;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
    static REALLOCATIONS: Cell<u64> = const { Cell::new(0) };
    static DEALLOCATIONS: Cell<u64> = const { Cell::new(0) };
    static BYTES: Cell<u64> = const { Cell::new(0) };
    static LARGEST: Cell<u64> = const { Cell::new(0) };
    static TRACING: Cell<bool> = const { Cell::new(false) };
    static FIRST_SITE: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The smallest request [`count_process`] records, `usize::MAX` outside it.
static PROCESS_MINIMUM: AtomicUsize = AtomicUsize::new(usize::MAX);
/// Allocations, reallocations, deallocations, requested bytes and the largest
/// request.
static PROCESS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn bump_process(kind: usize, size: usize) {
    if size >= PROCESS_MINIMUM.load(Relaxed) {
        PROCESS[kind].fetch_add(1, Relaxed);
        if kind != 2 {
            PROCESS[3].fetch_add(size as u64, Relaxed);
            PROCESS[4].fetch_max(size as u64, Relaxed);
        }
    }
}

/// Whether the calling thread is counting. False during thread-local teardown,
/// when the flag is unreachable.
fn counting() -> bool {
    COUNTING.try_with(Cell::get).unwrap_or(false)
}

fn bump(counter: &'static std::thread::LocalKey<Cell<u64>>, by: u64) {
    let _ = counter.try_with(|cell| cell.set(cell.get() + by));
}

fn record_bytes(size: usize) {
    bump(&BYTES, size as u64);
    let _ = LARGEST.try_with(|cell| cell.set(cell.get().max(size as u64)));
}

/// Records the backtrace of the first request inside [`count_traced`].
/// Counting and tracing are off while the capture runs, so the capture's own
/// requests are neither counted nor traced.
fn trace_first_request() {
    if !TRACING.try_with(Cell::get).unwrap_or(false) {
        return;
    }
    let _ = TRACING.try_with(|flag| flag.set(false));
    let _ = COUNTING.try_with(|flag| flag.set(false));
    let site = Backtrace::force_capture().to_string();
    let _ = FIRST_SITE.try_with(|slot| *slot.borrow_mut() = Some(site));
    let _ = COUNTING.try_with(|flag| flag.set(true));
}

/// Global allocator that forwards to [`System`] and records requests made by
/// threads inside [`count`]. A test binary installs it with
/// `#[global_allocator]`; without that static, [`count`] reports zeros.
pub struct CountingAllocator;

// SAFETY: every method forwards to `System` with the caller's arguments
// unchanged; the counters are atomics and thread-local `Cell`s with a `const`
// initializer and allocate nothing themselves. The one traced capture allocates through
// this allocator re-entrantly with counting and tracing off, so it records
// nothing and does not recurse into another capture.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        bump_process(0, layout.size());
        if counting() {
            bump(&ALLOCATIONS, 1);
            record_bytes(layout.size());
            trace_first_request();
        }
        // SAFETY: forwarded unchanged.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        bump_process(0, layout.size());
        if counting() {
            bump(&ALLOCATIONS, 1);
            record_bytes(layout.size());
            trace_first_request();
        }
        // SAFETY: forwarded unchanged.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        bump_process(2, layout.size());
        if counting() {
            bump(&DEALLOCATIONS, 1);
        }
        // SAFETY: forwarded unchanged.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        bump_process(1, new_size);
        if counting() {
            bump(&REALLOCATIONS, 1);
            record_bytes(new_size);
            trace_first_request();
        }
        // SAFETY: forwarded unchanged.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

/// What one counted section requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub allocations: u64,
    pub reallocations: u64,
    pub deallocations: u64,
    pub bytes: u64,
    /// Bytes of the largest single request.
    pub largest: u64,
}

impl Counts {
    pub fn is_zero(self) -> bool {
        self.allocations == 0 && self.reallocations == 0 && self.deallocations == 0
    }
}

/// Runs `body` with this thread's counters recording, and returns its value
/// beside them.
pub fn count<T>(body: impl FnOnce() -> T) -> (T, Counts) {
    for counter in [
        &ALLOCATIONS,
        &REALLOCATIONS,
        &DEALLOCATIONS,
        &BYTES,
        &LARGEST,
    ] {
        counter.with(|cell| cell.set(0));
    }
    COUNTING.with(|flag| flag.set(true));
    let value = body();
    COUNTING.with(|flag| flag.set(false));
    let counts = Counts {
        allocations: ALLOCATIONS.with(Cell::get),
        reallocations: REALLOCATIONS.with(Cell::get),
        deallocations: DEALLOCATIONS.with(Cell::get),
        bytes: BYTES.with(Cell::get),
        largest: LARGEST.with(Cell::get),
    };
    (value, counts)
}

/// Whether a [`count_process`] section is recording.
pub fn process_counting() -> bool {
    PROCESS_MINIMUM.load(Relaxed) != usize::MAX
}

/// Runs `body` and returns its value beside the requests of at least `minimum`
/// bytes that all threads of the process made meanwhile. The process must
/// run no other section and no unrelated work.
pub fn count_process<T>(minimum: usize, body: impl FnOnce() -> T) -> (T, Counts) {
    for counter in &PROCESS {
        counter.store(0, Relaxed);
    }
    struct Stop;
    impl Drop for Stop {
        fn drop(&mut self) {
            PROCESS_MINIMUM.store(usize::MAX, Relaxed);
        }
    }
    let stop = Stop;
    PROCESS_MINIMUM.store(minimum, Relaxed);
    let value = body();
    drop(stop);
    let [allocations, reallocations, deallocations, bytes, largest] =
        PROCESS.each_ref().map(|counter| counter.load(Relaxed));
    let counts = Counts {
        allocations,
        reallocations,
        deallocations,
        bytes,
        largest,
    };
    (value, counts)
}

/// [`count`], also returning the backtrace of the section's first allocation
/// or reallocation, or `None` when it requested nothing.
pub fn count_traced<T>(body: impl FnOnce() -> T) -> (T, Counts, Option<String>) {
    FIRST_SITE.with(|slot| *slot.borrow_mut() = None);
    TRACING.with(|flag| flag.set(true));
    let (value, counts) = count(body);
    TRACING.with(|flag| flag.set(false));
    let site = FIRST_SITE.with(|slot| slot.borrow_mut().take());
    (value, counts, site)
}
