//! Allocation witness: applying AWGN to caller-owned slices reaches no
//! allocator.

use gf2_sim::channels::Awgn;
use gf2_sim::EsN0Db;
use rand::SeedableRng as _;
use rand_chacha::ChaCha20Rng;
use thread_allocations::{count, CountingAllocator};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[test]
fn slice_entry_points_reach_no_allocator() {
    let channel = Awgn::new(EsN0Db(3.0), 2);
    let mut rng = ChaCha20Rng::seed_from_u64(1);
    let mut i = vec![1.0_f32; 65];
    let mut q = vec![0.0_f32; 65];
    let ((), counts) = count(|| {
        channel.apply_real(&mut i, &mut rng);
        channel.apply_complex(&mut i, &mut q, &mut rng);
    });
    assert_eq!(counts.allocations, 0);
    assert_eq!(counts.reallocations, 0);
}
