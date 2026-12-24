//! Registered families through installed profiles and the canonical batch trait.
#[path = "support/fresh_tuning_process.rs"]
mod fresh;
use gf2_coding::bch::encode::EncodeFamily;

fn check(family: EncodeFamily) {
    for scalar in [false, true] {
        let result =
            fresh::fresh_tuning_process(fresh::FreshProcessCase::FamilyContract(family, scalar))
                .unwrap();
        assert_eq!(result["contract"], true);
    }
}
#[test]
fn reference_batch_contract() {
    check(EncodeFamily::REFERENCE);
}
#[test]
fn table_batch_contract() {
    check(EncodeFamily::TableRemainder);
}
#[test]
fn bitslice_batch_contract() {
    check(EncodeFamily::BitsliceInterleaved);
}
#[test]
fn fold_batch_contract() {
    check(EncodeFamily::ClmulFold);
}
