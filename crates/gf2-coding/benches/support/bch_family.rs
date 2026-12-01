use gf2_coding::bch::encode::EncodeFamily;

pub fn install_family(family: EncodeFamily) {
    use gf2_coding::tuning::{CodingSelectors, CodingTuning, EncodeSelectors};
    use gf2_core::tuning::{CompiledProfileProvenance, PreparedEnvelope, ProfileId};
    let closed = usize::MAX;
    let encode = match family {
        EncodeFamily::REFERENCE => EncodeSelectors::try_new(closed, closed, closed, closed),
        EncodeFamily::TableRemainder => EncodeSelectors::try_new(0, 0, closed, closed),
        EncodeFamily::BitsliceInterleaved => EncodeSelectors::try_new(closed, closed, 0, closed),
        EncodeFamily::ClmulFold => EncodeSelectors::try_new(closed, closed, closed, 0),
        _ => unreachable!("registered family"),
    }
    .expect("family selectors");
    let id = ProfileId::parse("w1-family").unwrap();
    gf2_core::tuning::install(
        PreparedEnvelope::compiled(id.clone(), CompiledProfileProvenance { artifact_id: id })
            .insert(CodingTuning::from_selectors(CodingSelectors {
                encode,
                ..CodingSelectors::CONSERVATIVE
            }))
            .unwrap()
            .build()
            .unwrap(),
    )
    .expect("install before construction");
}
