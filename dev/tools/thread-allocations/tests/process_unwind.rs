//! A process-wide section that unwinds stops counting.

use std::hint::black_box;
use std::panic::{catch_unwind, resume_unwind};

use thread_allocations::{count_process, process_counting, CountingAllocator};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[test]
fn a_panicking_section_stops_the_process_count() {
    let section = || count_process(1, || resume_unwind(Box::new(())));
    assert!(catch_unwind(section).is_err());
    assert!(!process_counting());
    let (_, requests) = count_process(4096, || black_box(vec![0u8; 4096]));
    assert_eq!((requests.allocations, requests.bytes), (1, 4096));
    assert!(!process_counting());
}
