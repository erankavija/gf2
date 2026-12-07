//! Allocation witness: `generator_matrix_into` and `parity_check_matrix_into`
//! reach no allocator given a correctly sized buffer.

use gf2_coding::bch::spec::{BchSpec, BinaryBchCode, DenseBchCode, DesignedDistance};
use gf2_coding::bch::{LayoutView, SystematicLayout};
use gf2_coding::traits::block::{
    BlockCode, GeneratorMatrixAccess, ParityCheckMatrixAccess, SymbolMatrix,
};
use gf2_coding::transform::{Punctured, Shortened};
use gf2_core::field::extension::BinaryPrimeExt;
use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::{ConstField, FieldPoly};
use gf2_core::gf2m::Gf2mField;
use gf2_core::gfp::Fp;
use gf2_core::gfpn::QuotientField;
use gf2_core::BitMatrix;
use thread_allocations::{count, CountingAllocator};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// The workload contract's B3 row, $255 \times 223$ over `GF(2^8)`.
fn packed_code() -> BinaryBchCode {
    let extension = BinaryPrimeExt::new(Gf2mField::new(8, 0b1_0001_1101))
        .expect("the contract's prim column is a primitive polynomial");
    BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
        extension,
        designed_distance: DesignedDistance::try_from(9).expect("a positive designed distance"),
    })
    .expect("the B3 row constructs")
}

/// A field-generic code over `GF(5)`, whose symbols carry no heap storage of
/// their own, so the materialization is the only possible allocator.
fn field_generic_code() -> DenseBchCode<QuotientField<Fp<5>>> {
    let modulus = FieldPoly::new(vec![Fp::<5>::new(1), Fp::new(1), Fp::new(1)]);
    let extension = QuotientField::new(Fp::<5>::zero(), modulus).expect("a valid GF(25)");
    DenseBchCode::construct(BchSpec::PrimitiveNarrowSense {
        extension,
        designed_distance: DesignedDistance::try_from(5).expect("a positive designed distance"),
    })
    .expect("a valid GF(5) BCH code")
}

#[test]
fn caller_buffer_materialization_reaches_no_allocator() {
    let packed = packed_code();
    let expected_generator = packed.generator_matrix().expect("allocating generator");
    let expected_parity = packed
        .parity_check_matrix()
        .expect("allocating parity check");
    let mut generator = BitMatrix::zeros(packed.k(), packed.n());
    let mut parity = BitMatrix::zeros(packed.redundancy(), packed.n());

    let ((), generator_requests) = count(|| {
        packed
            .generator_matrix_into(&mut generator)
            .expect("caller generator buffer");
    });
    let ((), parity_requests) = count(|| {
        packed
            .parity_check_matrix_into(&mut parity)
            .expect("caller parity buffer");
    });
    assert!(
        generator_requests.is_zero(),
        "packed generator materialization requested {generator_requests:?}"
    );
    assert!(
        parity_requests.is_zero(),
        "packed parity materialization requested {parity_requests:?}"
    );
    assert_eq!(generator, expected_generator);
    assert_eq!(parity, expected_parity);

    let view = LayoutView::new(packed, SystematicLayout::MessageParityDescending);
    let reversed = |i: usize| {
        if i < view.k() {
            view.k() - 1 - i
        } else {
            view.n() - 1 - (i - view.k())
        }
    };
    let ((), requests) = count(|| {
        view.generator_matrix_into(&mut generator).unwrap();
        view.parity_check_matrix_into(&mut parity).unwrap();
    });
    assert!(requests.is_zero());
    for col in 0..view.n() {
        for row in 0..view.k() {
            assert_eq!(
                generator.get(row, col),
                expected_generator.get(reversed(row), reversed(col))
            );
        }
        for row in 0..view.redundancy() {
            assert_eq!(
                parity.get(row, col),
                expected_parity.get(view.redundancy() - 1 - row, reversed(col))
            );
        }
    }
    for k in [0, 1, 63, 64, 65] {
        let removed = view.k() - k;
        let code = Shortened::shorten_first(view.clone(), removed).unwrap();
        let mut restricted = BitMatrix::ones(k, code.n());
        let ((), requests) = count(|| code.generator_matrix_into(&mut restricted).unwrap());
        assert!(
            requests.is_zero(),
            "retaining {k} rows allocated {requests:?}"
        );
        for row in 0..k {
            for col in 0..code.n() {
                assert_eq!(
                    restricted.get(row, col),
                    generator.get(removed + row, removed + col)
                );
            }
        }
    }

    let punctured = Punctured::new(view.clone(), [view.n() - 1]).unwrap();
    let shortened = Shortened::new(view.clone(), [view.n() - 1]).unwrap();
    // The derived storage alone fits below even one unpacked generator.
    let (_, mother_clone) = count(|| view.clone());
    let (_, punctured_clone) = count(|| punctured.clone());
    let (_, shortened_clone) = count(|| shortened.clone());
    for (k, n, bytes) in [
        (punctured.k(), punctured.n(), punctured_clone.bytes),
        (shortened.k(), shortened.n(), shortened_clone.bytes),
    ] {
        assert!(
            bytes < mother_clone.bytes + (k * n * size_of::<Fp<2>>()) as u64,
            "cloning the packed wrapper requested {bytes} bytes"
        );
    }

    let dense = field_generic_code();
    let expected_generator = dense.generator_matrix().expect("allocating generator");
    let expected_parity = dense
        .parity_check_matrix()
        .expect("allocating parity check");
    let zero = dense.symbol_zero();
    let mut generator = FieldMatrix::zeroed(dense.k(), dense.n(), &zero);
    let mut parity = FieldMatrix::zeroed(dense.redundancy(), dense.n(), &zero);

    let ((), generator_requests) = count(|| {
        dense
            .generator_matrix_into(&mut generator)
            .expect("caller generator buffer");
    });
    let ((), parity_requests) = count(|| {
        dense
            .parity_check_matrix_into(&mut parity)
            .expect("caller parity buffer");
    });
    assert!(
        generator_requests.is_zero(),
        "field-generic generator materialization requested {generator_requests:?}"
    );
    assert!(
        parity_requests.is_zero(),
        "field-generic parity materialization requested {parity_requests:?}"
    );
    assert_eq!(generator, expected_generator);
    assert_eq!(parity, expected_parity);
}
