//! Guarded fresh-process witness that `AlgebraTuningCodec` installs a
//! three-subset chunk and the production permanent callee observes it.

#[path = "support/fresh_tuning_process.rs"]
mod fresh;

#[test]
fn installed_small_chunk_reaches_the_production_callee() {
    let result = fresh::fresh_tuning_process(fresh::FreshProcessCase::Chunk3).unwrap();
    assert_eq!(result["chunk"], 3);
    assert_eq!(result["resolution"], "installed");
}
