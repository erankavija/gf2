//! Public policy ordering and field identity across marker changes.

use gf2_core::field::resources::{Prepare, Prohibit, Rebound, ResourcePolicy};
use gf2_core::field::{convert_element, FieldError};
use gf2_core::gf2m::{Gf2mWide, Poly11b, Poly11d};

#[test]
fn restriction_wins_in_both_orders() {
    use ResourcePolicy::*;
    let choices = [Prepare, Ordinary, Prohibit];
    assert_eq!(ResourcePolicy::default(), Ordinary);
    for (i, left) in choices.into_iter().enumerate() {
        for (j, right) in choices.into_iter().enumerate() {
            assert_eq!(left.meet(right), choices[i.max(j)]);
        }
    }
}

#[test]
fn conversion_checks_identity_across_policies() {
    type F = Gf2mWide<1, Poly11d>;
    let ordinary = F::from_u64(2);
    let a = <F as Rebound<Prepare>>::rebound(ordinary);
    assert_eq!(convert_element(&ordinary, &a).unwrap(), a);
    assert_eq!(convert_element(&a, &ordinary).unwrap(), ordinary);
    let foreign = Gf2mWide::<1, Poly11b, Prohibit>::zero();
    assert!(matches!(
        convert_element(&a, &foreign),
        Err(FieldError::IdentityMismatch { .. })
    ));
    assert!(matches!(
        convert_element(&foreign, &a),
        Err(FieldError::IdentityMismatch { .. })
    ));
}
