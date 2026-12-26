//! Coordinate availability across gf2-core's field carriers.

#[path = "support/tower_fields.rs"]
mod tower_fields;

use gf2_core::field::resources::ResourcePolicy;
use gf2_core::field::{ConstField, FieldIdentity, FiniteField, PresentationCoordinates};
use gf2_core::gf2m::{Gf256, Gf2mField, Gf2mWide, Gf2mWideConfig, Poly11d};
use gf2_core::gfp::{specialized::GoldilocksFp, Fp};
use gf2_core::gfpn::{ConstQuotient, ConstQuotientConfig, CubicExt, ExtConfig, QuadraticExt};

use gf2_core::{gfp, gfpn};
#[path = "support/quotient_fields.rs"]
#[allow(dead_code)]
mod test_fields;
type Quotient = ConstQuotient<3, test_fields::Gf125QuotientConfig>;

struct Binary128;
impl Gf2mWideConfig<2> for Binary128 {
    const M: usize = 128;
    const MODULUS: [u64; 2] = [0x87, 0];
}

struct GoldilocksBase;
impl ExtConfig for GoldilocksBase {
    type BaseField = GoldilocksFp;
    const NON_RESIDUE: GoldilocksFp = GoldilocksFp::new(7);
}

#[test]
fn carrier_answers() {
    fn answers<F: FieldIdentity>(witness: F) {
        let codec = witness.presentation_coordinates().unwrap();
        assert_eq!(codec.field_id(), witness.field_id());
        assert_eq!(codec.degree(), witness.extension_degree());
        assert_eq!(
            codec.small_order().map(u128::from),
            witness.field_id().order().filter(|&q| q <= 1 << 16)
        );
        let p = witness.characteristic();
        let coords: Vec<_> = (0..codec.degree()).map(|i| p - 1 - i as u64 % p).collect();
        let expected = witness.from_prime_coords(&coords).unwrap();
        let mut digits = vec![0; coords.len()];
        assert_eq!(codec.encode(&expected, &mut digits), Some(()));
        assert_eq!(digits, coords);
        digits.fill(u64::MAX);
        codec.encode_same_field_unchecked(&expected, &mut digits);
        assert_eq!(digits, coords);
        let mut rebuilt = witness.zero_like();
        codec.decode(&mut rebuilt, &coords);
        assert_eq!(rebuilt, expected);
    }
    fn declines<F: FiniteField>(value: F) {
        assert!(value.presentation_coordinates().is_none());
    }
    answers(Fp::<2>::one());
    answers(Fp::<3>::one());
    answers(Fp::<7>::one());
    answers(Fp::<2147483647>::one());
    answers(Quotient::one());
    answers(Quotient::runtime_field().unwrap().indeterminate());
    answers(tower_fields::Fq4Large::one());
    answers(tower_fields::Fq6Small::one());
    answers(Gf2mField::gf256().one());
    answers(Gf2mWide::<1, Poly11d>::one());
    answers(Gf256::<Poly11d>::one());
    answers(Gf2mWide::<2, Binary128>::one());
    declines(GoldilocksFp::one());
    declines(QuadraticExt::<GoldilocksBase>::one());
    declines(CubicExt::<GoldilocksBase>::one());
}

#[test]
fn runtime_binary_encoding_checks_the_modulus() {
    let witness = Gf2mField::new(4, 0x13).zero();
    let codec = witness.presentation_coordinates().unwrap();
    let same = Gf2mField::new(4, 0x13)
        .with_resources(ResourcePolicy::Prepare)
        .element(9);
    let other = Gf2mField::new(4, 0x19).element(9);
    let mut digits = [0; 4];
    assert_eq!(codec.encode(&same, &mut digits), Some(()));
    assert_eq!(digits, [1, 0, 0, 1]);
    assert_eq!(codec.encode_u16_unchecked(&same), Some(9));
    assert_eq!(codec.encode(&other, &mut digits), None);
    assert_eq!(codec.encode_u16_unchecked(&other), None);
}
