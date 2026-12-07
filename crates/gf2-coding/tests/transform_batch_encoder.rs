//! The shared batch-encoder contract on `Extended<C>` and `Punctured<C>`:
//! batch output equals per-message `encode_into` over binary BCH, Hamming,
//! GF(5) and runtime GF(9) mothers, at packed word-boundary dimensions and
//! lengths 0, 1, 63, 64 and 65.

use gf2_coding::bch::spec::RootExponent;
use gf2_coding::bch::spec::{BchLength, BinaryBchCode, DenseBchCode, DesignedDistance};
use gf2_coding::test_support::bch_corpus_element;
use gf2_coding::traits::block::conformance::batch_encoder_contract;
use gf2_coding::traits::block::{BatchEncoder, BlockCode, BlockEncoder, SymbolSequence};
use gf2_coding::transform::{Extended, Punctured, Shortened};
use gf2_core::field::extension::{FieldExtension, FieldIdentity};
use gf2_core::field::{ConstField, FieldPoly};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{QuotientElement, QuotientField};

const PACKED_WORD_BOUNDARIES: [usize; 5] = [0, 1, 63, 64, 65];

fn binary_mother(degree: usize, designed_distance: u64) -> BinaryBchCode {
    BinaryBchCode::<u64>::primitive_narrow_sense_auto(
        degree,
        DesignedDistance::try_from(designed_distance).expect("a positive designed distance"),
    )
    .expect("a binary primitive narrow-sense mother")
}

/// A systematic BCH(255, 223) mother shortened to dimension `k`.
fn with_dimension(k: usize) -> Shortened<BinaryBchCode> {
    let mother = binary_mother(8, 9);
    Shortened::shorten_first(mother.clone(), mother.k() - k).expect("a dimension at most 223")
}

/// The same mother shortened to length `n`.
fn with_length(n: usize) -> Shortened<BinaryBchCode> {
    let mother = binary_mother(8, 9);
    Shortened::shorten_first(mother.clone(), mother.n() - n).expect("a length of at least 32")
}

fn message<C: BlockCode>(code: &C, index: usize) -> C::Symbols {
    let zero = code.symbol_zero();
    let identity = zero.field_id();
    let order = u128::from(identity.characteristic()).pow(identity.degree() as u32);
    let mut symbols = C::Symbols::zeroed(code.k(), &zero);
    for position in 0..code.k() {
        let draw = (index as u128 * 0x9E37 + position as u128 * 0x79B9 + 1) % order;
        symbols
            .set(position, bch_corpus_element(&zero, draw))
            .expect("a position below k");
    }
    symbols
}

fn assert_batch_contract<C>(
    code: &C,
    incompatible: C::EncodeWorkspace,
    foreign_zero: Option<C::Symbol>,
) where
    C: BatchEncoder + BlockEncoder + Sync,
    C::Symbol: Send + Sync,
    C::Symbols: Send + Sync,
    C::EncodeWorkspace: Send,
    C::EncodeError: Send,
{
    batch_encoder_contract(
        code,
        |index| message(code, index),
        |m| code.encode(m).expect("a per-message encode"),
        incompatible,
        foreign_zero,
    );
}

#[test]
fn extended_batches_equal_per_message_encodes_at_packed_boundaries() {
    for &boundary in &PACKED_WORD_BOUNDARIES {
        let code = Extended::new(with_dimension(boundary)).unwrap();
        assert_eq!(code.k(), boundary);
        let other = Extended::new(with_dimension(boundary + 1)).unwrap();
        assert_batch_contract(&code, other.encode_workspace().unwrap(), None);
    }
    for boundary in [63, 64, 65] {
        let code = Extended::new(with_length(boundary - 1)).unwrap();
        assert_eq!(code.n(), boundary);
        let other = Extended::new(with_length(boundary)).unwrap();
        assert_batch_contract(&code, other.encode_workspace().unwrap(), None);
    }
}

#[test]
fn extended_batches_equal_per_message_encodes_over_hamming_and_bch() {
    let hamming = Extended::new(binary_mother(4, 3)).unwrap();
    let bch = Extended::new(binary_mother(6, 5)).unwrap();
    assert_eq!((hamming.n(), hamming.k()), (16, 11));
    assert_eq!(bch.n(), 64);
    assert_batch_contract(&hamming, bch.encode_workspace().unwrap(), None);
    assert_batch_contract(&bch, hamming.encode_workspace().unwrap(), None);
}

#[test]
fn punctured_batches_equal_per_message_encodes_at_packed_boundaries() {
    for &boundary in &PACKED_WORD_BOUNDARIES {
        let mother = with_dimension(boundary);
        let last = mother.n() - 1;
        let code = Punctured::new(mother, [last]).unwrap();
        assert_eq!(code.k(), boundary);
        let other = Punctured::new(with_dimension(boundary + 1), [0]).unwrap();
        assert_batch_contract(&code, other.encode_workspace().unwrap(), None);
    }
    for &boundary in &PACKED_WORD_BOUNDARIES[2..] {
        let code = Punctured::new(with_length(boundary + 1), [0]).unwrap();
        assert_eq!(code.n(), boundary);
        let other = Punctured::new(with_length(boundary + 2), [0]).unwrap();
        assert_batch_contract(&code, other.encode_workspace().unwrap(), None);
    }
}

#[test]
fn punctured_batches_equal_per_message_encodes_over_hamming_and_bch() {
    let hamming = Punctured::new(binary_mother(4, 3), [0]).unwrap();
    let bch = Punctured::new(binary_mother(6, 5), [0, 62]).unwrap();
    assert_eq!((hamming.n(), hamming.k()), (14, 11));
    assert_batch_contract(&hamming, bch.encode_workspace().unwrap(), None);
    assert_batch_contract(&bch, hamming.encode_workspace().unwrap(), None);
}

#[test]
fn both_wrappers_batch_over_gf5() {
    let mother = |distance| {
        DenseBchCode::<QuotientField<Fp<5>>>::consecutive_roots_auto(
            Fp::<5>::zero(),
            3,
            BchLength::try_from(31).expect("a positive length"),
            RootExponent::from(1),
            DesignedDistance::try_from(distance).expect("a positive designed distance"),
        )
        .expect("a GF(5) BCH mother")
    };
    let extended = Extended::new(mother(4)).unwrap();
    let other = Extended::new(mother(3)).unwrap();
    assert_batch_contract(&extended, other.encode_workspace().unwrap(), None);
    let punctured = Punctured::new(mother(4), [1, 30]).unwrap();
    let other = Punctured::new(mother(4), [1]).unwrap();
    assert_batch_contract(&punctured, other.encode_workspace().unwrap(), None);
}

#[test]
fn both_wrappers_reject_foreign_runtime_fields() {
    let gf9 = |constant| {
        QuotientField::new(
            Fp::<3>::zero(),
            FieldPoly::new(vec![
                Fp::<3>::new(constant),
                Fp::<3>::new(u64::from(constant == 2)),
                Fp::<3>::new(1),
            ]),
        )
        .expect("an irreducible quadratic")
    };
    let mother = |field: QuotientField<Fp<3>>| {
        DenseBchCode::<QuotientField<QuotientElement<Fp<3>>>>::consecutive_roots_auto(
            field.ext_zero(),
            2,
            BchLength::try_from(10).expect("a positive length"),
            RootExponent::from(1),
            DesignedDistance::try_from(3).expect("a positive designed distance"),
        )
        .expect("a GF(9) BCH mother")
    };
    let extended = Extended::new(mother(gf9(2))).unwrap();
    let foreign = Extended::new(mother(gf9(1))).unwrap();
    assert_batch_contract(
        &extended,
        foreign.encode_workspace().unwrap(),
        Some(foreign.symbol_zero()),
    );
    let punctured = Punctured::new(mother(gf9(2)), [0]).unwrap();
    let foreign = Punctured::new(mother(gf9(1)), [0]).unwrap();
    assert_batch_contract(
        &punctured,
        foreign.encode_workspace().unwrap(),
        Some(foreign.symbol_zero()),
    );
}
