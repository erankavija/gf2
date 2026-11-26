//! Allocation witness: after workspace warm-up, `encode_systematic_with` and
//! the workspace `encode_batch_into` reach no allocator over every supported
//! base-field representation.

use gf2_coding::bch::encode::{SystematicKernel, SystematicLayout};
use gf2_coding::bch::spec::{
    BchCode, BchLength, BinaryBchCode, DenseBchCode, DesignedDistance, RootExponent,
};
use gf2_coding::traits::block::{BatchEncoder, BlockCode, SymbolMatrix};
use gf2_core::field::extension::{BinaryPrimeExt, FieldExtension, TrivialExt};
use gf2_core::field::modulus_select::{select_modulus, SelectExtension};
use gf2_core::field::{ConstField, FieldVec};
use gf2_core::gf2m::{Gf2mElement, Gf2mField};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{QuotientElement, QuotientField};
use gf2_core::BitVec;
use thread_allocations::{count, CountingAllocator};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

const MESSAGES: usize = 4;

fn distance(value: u64) -> DesignedDistance {
    DesignedDistance::try_from(value).expect("a positive designed distance")
}

fn length(value: u64) -> BchLength {
    BchLength::try_from(value).expect("a positive length")
}

/// Field-generic messages drawn from `alphabet`, seeded per message.
fn field_messages<F: Clone + gf2_core::field::extension::FieldIdentity + 'static>(
    alphabet: &[F],
    k: usize,
) -> Vec<FieldVec<F>> {
    (0..MESSAGES)
        .map(|seed| {
            let mut state = 0x9e37_79b9_7f4a_7c15_u64 ^ seed as u64;
            let mut message = FieldVec::with_capacity(k);
            for _ in 0..k {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                message.push(alphabet[(state >> 33) as usize % alphabet.len()].clone());
            }
            message
        })
        .collect()
}

/// Warms a workspace, then counts one `encode_systematic_with` and one
/// workspace `encode_batch_into`, checking both against the allocating paths.
fn assert_reuse_allocation_free<X, S, M>(name: &str, code: &BchCode<X, S, M>, messages: &[S])
where
    X: FieldExtension,
    S: SystematicKernel<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    let layout = SystematicLayout::default();
    let zero = BlockCode::symbol_zero(code);
    let expected: Vec<S> = messages
        .iter()
        .map(|message| code.encode_systematic(message, layout).expect("encodes"))
        .collect();
    let mut workspace = code.encode_workspace().expect("a workspace");
    let mut codeword = S::zeroed(code.n(), &zero);
    let mut codewords = vec![S::zeroed(code.n(), &zero); messages.len()];

    code.encode_systematic_with(&messages[0], layout, &mut workspace, &mut codeword)
        .expect("warm-up single encode");
    code.encode_batch_into(messages, &mut workspace, &mut codewords)
        .expect("warm-up batch encode");

    let (result, single) =
        count(|| code.encode_systematic_with(&messages[1], layout, &mut workspace, &mut codeword));
    result.expect("single encode");
    let (result, batch) =
        count(|| code.encode_batch_into(messages, &mut workspace, &mut codewords));
    result.expect("batch encode");

    assert!(
        single.is_zero(),
        "{name}: encode_systematic_with requested {single:?}"
    );
    assert!(
        batch.is_zero(),
        "{name}: encode_batch_into requested {batch:?}"
    );
    assert_eq!(codeword, expected[1], "{name}: single codeword");
    assert_eq!(codewords, expected, "{name}: batch codewords");
}

#[test]
fn workspace_encodes_reach_no_allocator_over_every_base_field() {
    // GF(2), packed.
    let extension = <BinaryPrimeExt as SelectExtension>::select(Fp::<2>::zero(), 6)
        .expect("a GF(64) selection");
    let binary = BinaryBchCode::primitive_narrow_sense(extension, distance(7)).expect("BCH(63)");
    let messages: Vec<BitVec> = (0..MESSAGES as u64)
        .map(|seed| BitVec::random_seeded(binary.k(), seed))
        .collect();
    assert_reuse_allocation_free("GF(2)", &binary, &messages);

    // A prime field, GF(5).
    let prime = DenseBchCode::<QuotientField<Fp<5>>>::consecutive_roots_auto(
        Fp::<5>::zero(),
        3,
        length(31),
        RootExponent::from(1),
        distance(4),
    )
    .expect("a GF(5) code");
    let alphabet: Vec<Fp<5>> = (0..5).map(Fp::new).collect();
    let messages = field_messages(&alphabet, prime.k());
    assert_reuse_allocation_free("GF(5)", &prime, &messages);

    // GF(2^8), Reed-Solomon parameters.
    let gf256 = <BinaryPrimeExt as SelectExtension>::select(Fp::<2>::zero(), 8)
        .expect("a GF(2^8) selection");
    let rs = DenseBchCode::<TrivialExt<Gf2mElement>>::primitive_narrow_sense(
        TrivialExt::new(gf256.field().zero()),
        distance(17),
    )
    .expect("a GF(2^8) code");
    let field = rs.symbol_zero().field();
    let alphabet: Vec<Gf2mElement> = (0..256).map(|value| field.element(value)).collect();
    let messages = field_messages(&alphabet, rs.k());
    assert_reuse_allocation_free("GF(2^8)", &rs, &messages);

    // GF(9), a runtime quotient field, with messages built through the
    // code's own symbol-field descriptor.
    let gf9_modulus = select_modulus(&Fp::<3>::zero(), 2).expect("a GF(9) modulus");
    let gf9 = QuotientField::new(Fp::<3>::zero(), gf9_modulus.clone()).expect("GF(9)");
    let quotient = DenseBchCode::<QuotientField<QuotientElement<Fp<3>>>>::consecutive_roots_auto(
        gf9.ext_zero(),
        2,
        length(10),
        RootExponent::from(1),
        distance(3),
    )
    .expect("a GF(9) code");
    let alphabet = quotient
        .symbol_zero()
        .field()
        .elements()
        .expect("GF(9) enumerates");
    let messages = field_messages(&alphabet, quotient.k());
    assert_reuse_allocation_free("GF(9)", &quotient, &messages);

    // Messages built through a separately constructed descriptor of the same
    // field encode allocation-free to the same codewords.
    let separate = QuotientField::new(Fp::<3>::zero(), gf9_modulus).expect("GF(9) again");
    let foreign_alphabet = separate.elements().expect("GF(9) enumerates");
    assert_eq!(foreign_alphabet, alphabet, "one identity, one enumeration");
    let foreign = field_messages(&foreign_alphabet, quotient.k());
    assert_eq!(foreign, messages, "the same messages by value");
    assert_reuse_allocation_free("GF(9), separate descriptor", &quotient, &foreign);

    // GF(81) over the runtime GF(9): a quotient whose base owns heap storage.
    let gf81_modulus = select_modulus(&gf9.ext_zero(), 2).expect("a GF(81) modulus over GF(9)");
    let gf81 = QuotientField::new(gf9.ext_zero(), gf81_modulus).expect("GF(81) over GF(9)");
    let tower =
        DenseBchCode::<QuotientField<QuotientElement<QuotientElement<Fp<3>>>>>::consecutive_roots_auto(
            gf81.ext_zero(),
            2,
            length(41),
            RootExponent::from(1),
            distance(3),
        )
        .expect("a GF(81)-over-GF(9) code");
    let alphabet = tower
        .symbol_zero()
        .field()
        .elements()
        .expect("GF(81) enumerates");
    let messages = field_messages(&alphabet, tower.k());
    assert_reuse_allocation_free("GF(81) over GF(9)", &tower, &messages);

    // GF(16) over a runtime GF(4), with messages built through a GF(16) over
    // a second, separately constructed GF(4).
    let gf16_over = |gf4: &Gf2mField| {
        let modulus = select_modulus(&gf4.zero(), 2).expect("a GF(16) modulus over GF(4)");
        QuotientField::new(gf4.zero(), modulus).expect("GF(16) over GF(4)")
    };
    let gf16 = gf16_over(&Gf2mField::new(2, 0b111));
    let separate = gf16_over(&Gf2mField::new(2, 0b111));
    let binary_tower =
        DenseBchCode::<QuotientField<QuotientElement<Gf2mElement>>>::consecutive_roots_auto(
            gf16.ext_zero(),
            2,
            length(17),
            RootExponent::from(1),
            distance(3),
        )
        .expect("a GF(16)-over-GF(4) code");
    let own = field_messages(
        &binary_tower
            .symbol_zero()
            .field()
            .elements()
            .expect("GF(16) enumerates"),
        binary_tower.k(),
    );
    let foreign = field_messages(
        &separate.elements().expect("GF(16) enumerates"),
        binary_tower.k(),
    );
    assert_eq!(foreign, own, "the same messages by value");
    assert_reuse_allocation_free("GF(16) over GF(4)", &binary_tower, &own);
    assert_reuse_allocation_free("GF(16) over a separate GF(4)", &binary_tower, &foreign);
}
