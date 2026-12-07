//! Allocation witness for the field-generic and packed encoders: from the
//! first call over a freshly built workspace, `encode_systematic_with` and the
//! workspace `encode_batch_into` reach no allocator, validation included, over
//! every symbol-field representation of the shared conformance roster that
//! can carry a BCH code. A failure names the first allocating call site.

use gf2_coding::bch::encode::{SystematicKernel, SystematicLayout};
use gf2_coding::bch::spec::{
    BchCode, BchLength, BinaryBchCode, DenseBchCode, DesignedDistance, RootExponent,
};
use gf2_coding::traits::block::{BatchEncoder, BlockCode, SymbolMatrix};
use gf2_core::field::extension::{BinaryPrimeExt, FieldExtension, TrivialExt};
use gf2_core::field::modulus_select::{select_modulus, SelectExtension};
use gf2_core::field::{ConstField, FieldVec};
use gf2_core::gf2m::{Gf2mElement, Gf2mField, Gf2mWide, Poly11d};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{
    ConstQuotient, ConstQuotientConfig, CubicExt, ExtConfig, QuadraticExt, QuotientElement,
    QuotientField,
};
use gf2_core::BitVec;
use thread_allocations::{count, count_traced, CountingAllocator, Counts};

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
fn field_messages<F: Clone + gf2_core::field::extension::FieldIdentity>(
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

/// The requests of one measured call and the backtrace of its first.
struct Measured {
    counts: Counts,
    site: Option<String>,
}

/// Measures the first `encode_systematic_with` and the first workspace
/// `encode_batch_into` over freshly built workspaces, then checks both against
/// the allocating paths on messages `make` builds afresh, so the measured
/// calls run on inputs whose identities nothing has queried.
fn measure_first_encodes<X, S, M>(
    name: &str,
    code: &BchCode<X, S, M>,
    make: impl Fn() -> Vec<S>,
) -> (Measured, Measured)
where
    X: FieldExtension,
    S: SystematicKernel<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    let layout = SystematicLayout::default();
    let zero = BlockCode::symbol_zero(code);
    let messages = make();
    let mut single_workspace = code.encode_workspace().expect("a workspace");
    let mut batch_workspace = code.encode_workspace().expect("a workspace");
    let mut codeword = S::zeroed(code.n(), &zero);
    let mut codewords = vec![S::zeroed(code.n(), &zero); messages.len()];

    let (result, counts, site) = count_traced(|| {
        code.encode_systematic_with(&messages[1], layout, &mut single_workspace, &mut codeword)
    });
    result.expect("single encode");
    let single = Measured { counts, site };
    let (result, counts, site) =
        count_traced(|| code.encode_batch_into(&messages, &mut batch_workspace, &mut codewords));
    result.expect("batch encode");
    let batch = Measured { counts, site };

    let expected: Vec<S> = make()
        .iter()
        .map(|message| code.encode_systematic(message, layout).expect("encodes"))
        .collect();
    assert_eq!(codeword, expected[1], "{name}: single codeword");
    assert_eq!(codewords, expected, "{name}: batch codewords");
    (single, batch)
}

/// Asserts that both measured calls of [`measure_first_encodes`] reached no
/// allocator, naming the first allocating call site otherwise.
fn assert_first_encodes_allocation_free<X, S, M>(
    name: &str,
    code: &BchCode<X, S, M>,
    make: impl Fn() -> Vec<S>,
) where
    X: FieldExtension,
    S: SystematicKernel<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    let (single, batch) = measure_first_encodes(name, code, make);
    for (method, measured) in [
        ("encode_systematic_with", single),
        ("encode_batch_into", batch),
    ] {
        assert!(
            measured.counts.is_zero(),
            "{name}: {method} requested {:?}, first at\n{}",
            measured.counts,
            call_site(measured.site)
        );
    }
}

/// The workspace frames of a first-request backtrace.
fn call_site(trace: Option<String>) -> String {
    trace
        .map(|trace| {
            trace
                .lines()
                .filter(|line| line.contains("gf2_"))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// GF(9) as GF(3)[x]/(x^2 + 1), a compile-time quotient.
struct Gf9QuotientCfg;

impl ConstQuotientConfig<2> for Gf9QuotientCfg {
    type BaseField = Fp<3>;
    const MODULUS: [Fp<3>; 2] = [Fp::<3>::new(1), Fp::<3>::new(0)];
}

/// GF(81) as GF(9)[z]/(z^2 - (1 + y)), a compile-time tower over [`Gf9Cfg`].
struct Gf81Cfg;

impl ExtConfig for Gf81Cfg {
    type BaseField = QuadraticExt<Gf9Cfg>;
    const NON_RESIDUE: QuadraticExt<Gf9Cfg> = QuadraticExt::new(Fp::<3>::new(1), Fp::<3>::new(1));
}

/// GF(9) as GF(3)[y]/(y^2 - 2).
struct Gf9Cfg;

impl ExtConfig for Gf9Cfg {
    type BaseField = Fp<3>;
    const NON_RESIDUE: Fp<3> = Fp::<3>::new(2);
}

/// GF(343) as GF(7)[y]/(y^3 - 3).
struct Gf343Cfg;

impl ExtConfig for Gf343Cfg {
    type BaseField = Fp<7>;
    const NON_RESIDUE: Fp<7> = Fp::<7>::new(3);
}

/// Reed-Solomon parameters over a compile-time field: the splitting field
/// is the symbol field.
fn const_rs<F>(designed: u64) -> DenseBchCode<TrivialExt<F>>
where
    F: ConstField + gf2_core::field::extension::FieldIdentity,
{
    DenseBchCode::<TrivialExt<F>>::primitive_narrow_sense(
        TrivialExt::new(F::zero()),
        distance(designed),
    )
    .expect("a Reed-Solomon code")
}

/// [`assert_first_encodes_allocation_free`] over [`const_rs`].
fn assert_const_rs<F>(name: &str, alphabet: impl Fn() -> Vec<F>, designed: u64)
where
    F: ConstField + gf2_core::field::extension::FieldIdentity,
{
    let code = const_rs::<F>(designed);
    let k = code.k();
    assert_first_encodes_allocation_free(name, &code, || field_messages(&alphabet(), k));
}

#[test]
fn workspace_encodes_reach_no_allocator_over_every_base_field() {
    // GF(2), packed.
    let extension = <BinaryPrimeExt as SelectExtension>::select(Fp::<2>::zero(), 6)
        .expect("a GF(64) selection");
    let binary = BinaryBchCode::primitive_narrow_sense(extension, distance(7)).expect("BCH(63)");
    let k = binary.k();
    assert_first_encodes_allocation_free("GF(2)", &binary, || {
        (0..MESSAGES as u64)
            .map(|seed| BitVec::random_seeded(k, seed))
            .collect()
    });

    // A prime field, GF(5).
    let prime = DenseBchCode::<QuotientField<Fp<5>>>::consecutive_roots_auto(
        Fp::<5>::zero(),
        3,
        length(31),
        RootExponent::from(1),
        distance(4),
    )
    .expect("a GF(5) code");
    let k = prime.k();
    assert_first_encodes_allocation_free("GF(5)", &prime, || {
        field_messages(&(0..5).map(Fp::<5>::new).collect::<Vec<_>>(), k)
    });

    // Compile-time extension fields as symbol fields.
    assert_const_rs::<Gf2mWide<1, Poly11d>>(
        "Gf2mWide GF(2^8)",
        || (0..256).map(Gf2mWide::<1, Poly11d>::from_u64).collect(),
        17,
    );
    assert_const_rs::<ConstQuotient<2, Gf9QuotientCfg>>(
        "ConstQuotient GF(9)",
        || {
            (0..9)
                .map(|v| ConstQuotient::new([Fp::<3>::new(v % 3), Fp::<3>::new(v / 3)]))
                .collect()
        },
        3,
    );
    assert_const_rs::<QuadraticExt<Gf81Cfg>>(
        "QuadraticExt GF(81) over QuadraticExt GF(9)",
        || {
            (0..81)
                .map(|v| {
                    let digit = |d: u32| Fp::<3>::new(v / 3u64.pow(d) % 3);
                    QuadraticExt::new(
                        QuadraticExt::new(digit(0), digit(1)),
                        QuadraticExt::new(digit(2), digit(3)),
                    )
                })
                .collect()
        },
        5,
    );
    assert_const_rs::<QuadraticExt<Gf9Cfg>>(
        "QuadraticExt GF(9)",
        || {
            (0..9)
                .map(|v| QuadraticExt::new(Fp::<3>::new(v % 3), Fp::<3>::new(v / 3)))
                .collect()
        },
        3,
    );
    assert_const_rs::<CubicExt<Gf343Cfg>>(
        "CubicExt GF(343)",
        || {
            (0..343)
                .map(|v| {
                    CubicExt::new(
                        Fp::<7>::new(v % 7),
                        Fp::<7>::new(v / 7 % 7),
                        Fp::<7>::new(v / 49),
                    )
                })
                .collect()
        },
        5,
    );

    // GF(2^8) as a runtime field, with messages from the code's descriptor
    // and from a separately constructed one whose identity nothing queried.
    let gf256 = <BinaryPrimeExt as SelectExtension>::select(Fp::<2>::zero(), 8)
        .expect("a GF(2^8) selection");
    let poly = (1 << 8) | gf256.field().modulus_tail();
    let rs = DenseBchCode::<TrivialExt<Gf2mElement>>::primitive_narrow_sense(
        TrivialExt::new(gf256.field().zero()),
        distance(17),
    )
    .expect("a GF(2^8) code");
    let k = rs.k();
    let field = rs.symbol_zero().field();
    assert_first_encodes_allocation_free("GF(2^8)", &rs, || {
        field_messages(&(0..256).map(|v| field.element(v)).collect::<Vec<_>>(), k)
    });
    assert_first_encodes_allocation_free("GF(2^8), separate descriptor", &rs, || {
        let separate = Gf2mField::new(8, poly);
        field_messages(
            &(0..256).map(|v| separate.element(v)).collect::<Vec<_>>(),
            k,
        )
    });

    // GF(9), a runtime quotient field, through the code's descriptor and a
    // separately constructed one.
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
    let k = quotient.k();
    let own = quotient.symbol_zero().field();
    assert_first_encodes_allocation_free("GF(9)", &quotient, || {
        field_messages(&own.elements().expect("GF(9) enumerates"), k)
    });
    assert_first_encodes_allocation_free("GF(9), separate descriptor", &quotient, || {
        let separate =
            QuotientField::new(Fp::<3>::zero(), gf9_modulus.clone()).expect("GF(9) again");
        field_messages(&separate.elements().expect("GF(9) enumerates"), k)
    });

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
    let k = tower.k();
    let own = tower.symbol_zero().field();
    assert_first_encodes_allocation_free("GF(81) over GF(9)", &tower, || {
        field_messages(&own.elements().expect("GF(81) enumerates"), k)
    });

    // GF(16) over a runtime GF(4), through the code's descriptor and through
    // a GF(16) over a second, separately constructed GF(4).
    let gf16_over = |gf4: &Gf2mField| {
        let modulus = select_modulus(&gf4.zero(), 2).expect("a GF(16) modulus over GF(4)");
        QuotientField::new(gf4.zero(), modulus).expect("GF(16) over GF(4)")
    };
    let gf16 = gf16_over(&Gf2mField::new(2, 0b111));
    let binary_tower =
        DenseBchCode::<QuotientField<QuotientElement<Gf2mElement>>>::consecutive_roots_auto(
            gf16.ext_zero(),
            2,
            length(17),
            RootExponent::from(1),
            distance(3),
        )
        .expect("a GF(16)-over-GF(4) code");
    let k = binary_tower.k();
    let own = binary_tower.symbol_zero().field();
    assert_first_encodes_allocation_free("GF(16) over GF(4)", &binary_tower, || {
        field_messages(&own.elements().expect("GF(16) enumerates"), k)
    });
    assert_first_encodes_allocation_free("GF(16) over a separate GF(4)", &binary_tower, || {
        let separate = gf16_over(&Gf2mField::new(2, 0b111));
        field_messages(&separate.elements().expect("GF(16) enumerates"), k)
    });
}

/// The entry points without a workspace keep nothing on their thread, and a warm
/// code's clone prepares nothing again: on a fresh thread every request is freed.
fn assert_retains_nothing<X, S, M>(code: &BchCode<X, S, M>, messages: &[S])
where
    X: FieldExtension,
    S: SystematicKernel<X::Base> + Send + Sync,
    M: SymbolMatrix<X::Base>,
    BchCode<X, S, M>: Sync,
{
    let layout = SystematicLayout::default();
    let mut codeword = code.encode_systematic(&messages[0], layout).unwrap();
    code.encode_batch(messages).unwrap();
    let code = &code.clone();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let single = count(|| code.encode_systematic_into(&messages[0], layout, &mut codeword));
            let batch = count(|| code.encode_batch(messages).map(drop));
            for counts in [single.1, batch.1] {
                assert_eq!(counts.allocations, counts.deallocations, "{counts:?}");
            }
        });
    });
}

#[test]
fn workspace_free_encodes_retain_nothing_on_their_thread() {
    let extension = <BinaryPrimeExt as SelectExtension>::select(Fp::<2>::zero(), 6).unwrap();
    let binary = BinaryBchCode::primitive_narrow_sense(extension, distance(7)).unwrap();
    let messages = [0, 1].map(|seed| BitVec::random_seeded(binary.k(), seed));
    assert_retains_nothing(&binary, &messages);
    let prime = DenseBchCode::<QuotientField<Fp<5>>>::consecutive_roots_auto(
        Fp::<5>::zero(),
        3,
        length(31),
        RootExponent::from(1),
        distance(4),
    )
    .unwrap();
    assert_retains_nothing(
        &prime,
        &field_messages(&(0..5).map(Fp::<5>::new).collect::<Vec<_>>(), prime.k()),
    );
}

#[test]
fn a_workspace_serves_a_clone_held_on_the_other_bundle() {
    let extension = <BinaryPrimeExt as SelectExtension>::select(Fp::<2>::zero(), 8).unwrap();
    let code = BinaryBchCode::primitive_narrow_sense(extension, distance(3)).unwrap();
    let portable = gf2_coding::test_support::force_scalar_encode_kernels(code.clone(), true);
    let messages: Vec<_> = (0..64)
        .map(|seed| BitVec::random_seeded(code.k(), seed))
        .collect();
    let mut codewords = vec![BitVec::zeros(code.n()); messages.len()];
    for (built, reused) in [(&portable, &code), (&code, &portable)] {
        let mut workspace = built.encode_workspace().unwrap();
        let mut encode = || reused.encode_batch_into(&messages, &mut workspace, &mut codewords);
        encode().unwrap();
        assert!(count(&mut encode).1.is_zero());
    }
}
