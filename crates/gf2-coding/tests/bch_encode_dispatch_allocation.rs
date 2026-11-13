//! Guarded fresh-process witnesses that selecting a family beyond the
//! reference reaches no allocator on the workspace batch path, first call
//! included. Each case installs a profile that selects the family it
//! witnesses, so the check names that family whatever the default section
//! selects.

#[path = "support/fresh_tuning_process.rs"]
mod fresh;

use gf2_coding::bch::encode::{clmul_fold_accumulators, clmul_fold_frames, EncodeFamily, SystematicLayout};
use gf2_coding::bch::spec::{BchSpec, BinaryBchCode, DesignedDistance};
use gf2_coding::traits::block::BlockCode;
use gf2_coding::test_support;
use gf2_core::field::extension::BinaryPrimeExt;
use gf2_core::gf2m::Gf2mField;
use gf2_core::BitVec;
use thread_allocations::{count, CountingAllocator};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[test]
fn lockstep_fold_allocates_nothing_including_the_first_workspace_call() {
    for forced in [false, true] {
        let restore = test_support::force_scalar_encode_kernels(forced);
        for (degree, modulus, distance) in [(4, 0b10011, 7), (7, 0b10000011, 21)] {
            let code = BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
                extension: BinaryPrimeExt::new(Gf2mField::new(degree, modulus)).unwrap(),
                designed_distance: DesignedDistance::try_from(distance).unwrap(),
            }).unwrap();
            let redundancy = code.n() - code.k();
            assert_eq!(clmul_fold_accumulators(redundancy, code.k()), 0);
            let group = clmul_fold_frames(redundancy, code.k()).get();
            for layout in [SystematicLayout::MessageParityAscending, SystematicLayout::MessageParityDescending] {
                for batch in [1, group - 1, group, group + 1] {
                    let messages: Vec<_> = (0..batch)
                        .map(|index| BitVec::random_seeded(code.k(), index as u64 + 1)).collect();
                    let mut output = vec![BitVec::ones(code.n()); batch];
                    let mut workspace = code.encode_workspace();
                    let shape = test_support::encode_workspace_shape(&workspace);
                    for _ in 0..2 {
                        let (result, requests) = count(|| code.encode_batch_family_into(
                            EncodeFamily::ClmulFold, &messages, layout, &mut workspace, &mut output));
                        result.unwrap();
                        assert!(requests.is_zero(), "n={}, batch={batch}: {requests:?}", code.n());
                        assert_eq!(test_support::encode_workspace_shape(&workspace), shape);
                    }
                }
            }
        }
        test_support::force_scalar_encode_kernels(restore);
    }
}

fn check_dvb(family: EncodeFamily, scalar: bool) {
    let report =
        fresh::fresh_tuning_process(fresh::FreshProcessCase::DvbBatch(family, scalar)).unwrap();
    assert_eq!(report["matrix"], true);
}

#[test]
fn dvb_t2_reference_batch_matrix_and_allocations() {
    check_dvb(EncodeFamily::REFERENCE, false);
}
#[test]
fn dvb_t2_reference_scalar_batch_matrix_and_allocations() {
    check_dvb(EncodeFamily::REFERENCE, true);
}
#[test]
fn dvb_t2_table_batch_matrix_and_allocations() {
    check_dvb(EncodeFamily::TableRemainder, false);
}
#[test]
fn dvb_t2_table_scalar_batch_matrix_and_allocations() {
    check_dvb(EncodeFamily::TableRemainder, true);
}
#[test]
fn dvb_t2_bitslice_batch_matrix_and_allocations() {
    check_dvb(EncodeFamily::BitsliceInterleaved, false);
}
#[test]
fn dvb_t2_bitslice_scalar_batch_matrix_and_allocations() {
    check_dvb(EncodeFamily::BitsliceInterleaved, true);
}
#[test]
fn dvb_t2_fold_batch_matrix_and_allocations() {
    check_dvb(EncodeFamily::ClmulFold, false);
}
#[test]
fn dvb_t2_fold_scalar_batch_matrix_and_allocations() {
    check_dvb(EncodeFamily::ClmulFold, true);
}

fn assert_allocation_free(case: fresh::FreshProcessCase, family: EncodeFamily) {
    let result = fresh::fresh_tuning_process(case).unwrap();
    assert_eq!(result["family"], family.name());
    assert_eq!(result["resolution"], "installed");
    assert_eq!(
        result["allocation_free"], true,
        "the counting allocator observes no heap requests"
    );
    assert_eq!(
        result["workspace_shape_stable_from_creation"], true,
        "a workspace is prepared for {family} when it is built, so its first \
         batch grows no buffer"
    );
    assert_eq!(
        result["scratch_shape_stable_after_first_batch"], true,
        "the thread scratch of the allocating batch path sizes once and is \
         reused afterwards under {family}"
    );
}

#[test]
fn a_selected_table_family_allocates_nothing_over_a_workspace() {
    assert_allocation_free(
        fresh::FreshProcessCase::TableRemainderAllocation,
        EncodeFamily::TableRemainder,
    );
}

#[test]
fn a_selected_bit_sliced_family_allocates_nothing_over_a_workspace() {
    assert_allocation_free(
        fresh::FreshProcessCase::BitsliceInterleavedAllocation,
        EncodeFamily::BitsliceInterleaved,
    );
}

#[test]
fn a_selected_fold_family_allocates_nothing_over_a_workspace() {
    assert_allocation_free(
        fresh::FreshProcessCase::ClmulFoldAllocation,
        EncodeFamily::ClmulFold,
    );
}

#[test]
fn fresh_tuning_process_child() {
    let Some(case) = fresh::child_case().expect("fresh-process protocol is valid") else {
        return;
    };
    fresh::emit_result(fresh::execute_child(case));
}

struct PartitionFailures(std::sync::atomic::AtomicUsize);
impl gf2_coding::traits::block::BlockCode for PartitionFailures {
    type Symbol = gf2_core::gfp::Fp<2>;
    type Symbols = gf2_core::BitVec;
    fn symbol_zero(&self) -> Self::Symbol {
        gf2_core::gfp::Fp::new(0)
    }
    fn k(&self) -> usize {
        8
    }
    fn n(&self) -> usize {
        8
    }
}
impl gf2_coding::traits::block::BatchEncoder for PartitionFailures {
    type EncodeWorkspace = bool;
    type EncodeError = gf2_coding::CodeError;
    fn encode_workspace(&self) -> Result<bool, Self::EncodeError> {
        Ok(true)
    }
    fn encode_batch_into(
        &self,
        messages: &[gf2_core::BitVec],
        valid: &mut bool,
        outputs: &mut [gf2_core::BitVec],
    ) -> Result<(), Self::EncodeError> {
        use gf2_coding::CodeError;
        if !*valid
            || messages.len() != outputs.len()
            || messages.iter().any(|m| m.len() != 8)
            || outputs.iter().any(|o| o.len() != 8)
        {
            return Err(CodeError::BufferLengthMismatch {
                expected: 8,
                actual: 0,
            });
        }
        if let Some(first) = messages.first() {
            outputs[0].write_bits(0, first.words(), 8);
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Err(CodeError::IndexOutOfBounds {
                index: first.words()[0] as usize,
                length: 0,
            });
        }
        Ok(())
    }
}

#[test]
fn parallel_errors_finish_all_partitions_in_input_order_without_allocating() {
    use gf2_coding::traits::block::BatchEncoder;
    use gf2_core::BitVec;
    use std::sync::atomic::Ordering;
    let code = PartitionFailures(std::sync::atomic::AtomicUsize::new(0));
    let messages: Vec<_> = (0..65).map(|i| BitVec::from_words(vec![i], 8)).collect();
    let mut outputs = vec![BitVec::zeros(8); messages.len()];
    let mut scratch = [true; 3];
    let measure = || {
        let _ = code.encode_batch_parallel_into(&messages, &mut scratch, &mut outputs);
        code.0.store(0, Ordering::SeqCst);
        thread_allocations::count(|| {
            code.encode_batch_parallel_into(&messages, &mut scratch, &mut outputs)
        })
    };
    // All partitions and error stores must execute on the counted thread.
    #[cfg(feature = "parallel")]
    let (result, allocations) = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap()
        .install(measure);
    #[cfg(not(feature = "parallel"))]
    let (result, allocations) = {
        let mut measure = measure;
        measure()
    };
    assert!(allocations.is_zero(), "{allocations:?}");
    assert_eq!(code.0.load(Ordering::SeqCst), 3);
    assert_eq!(
        result,
        Err(gf2_coding::CodeError::IndexOutOfBounds {
            index: 0,
            length: 0
        })
    );
    let mut invalid_messages = messages.clone();
    invalid_messages.last_mut().unwrap().push_bit(false);
    let unchanged = outputs.clone();
    code.0.store(0, Ordering::SeqCst);
    assert!(code
        .encode_batch_parallel_into(&invalid_messages, &mut scratch, &mut outputs)
        .is_err());
    assert_eq!(outputs, unchanged);
    assert_eq!(code.0.load(Ordering::SeqCst), 0);
    let mut excess = [true; 66];
    excess[65] = false;
    assert!(code
        .encode_batch_parallel_into(&[], &mut excess, &mut [])
        .is_err());
    assert!(code.encode_batch_into(&[], &mut false, &mut []).is_err());
    assert!(code
        .encode_batch_parallel_into(&[], &mut [], &mut [])
        .is_err());
    assert!(code
        .encode_batch_into(&[], &mut scratch[0], &mut [])
        .is_ok());
}

#[test]
fn cache_capacity_profiles_construct_bounded_scratch_and_allocate_nothing() {
    for family in [EncodeFamily::TableRemainder, EncodeFamily::ClmulFold] {
        for admission in [
            fresh::TileAdmission::Closed,
            fresh::TileAdmission::AtCap,
            fresh::TileAdmission::AboveCap,
        ] {
            let result = fresh::fresh_tuning_process(fresh::FreshProcessCase::TileCapacity(
                family, admission,
            ))
            .unwrap();
            assert_eq!(result["capacity_contract"], true);
        }
    }
}
