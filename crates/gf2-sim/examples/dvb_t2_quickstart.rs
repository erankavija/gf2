//! Estimate DVB-T2 frame error rates over a seeded AWGN sweep.
//! Run with `cargo run -p gf2-sim --example dvb_t2_quickstart --release`.

pub(crate) fn main() -> Result<(), Box<dyn std::error::Error>> {
    use gf2_coding::ldpc::dvb_t2::bit_interleaver::DvbT2Modulation;
    use gf2_coding::CodeRate;
    use gf2_sim::presets::{dvb_t2::Modcod, Channel};
    use gf2_sim::{EsN0Db, Pipeline};

    let points = [EsN0Db(5.5), EsN0Db(6.0), EsN0Db(6.5)];
    let sim = Pipeline::dvb_t2()
        .modcod(Modcod::normal(CodeRate::Rate1_2, DvbT2Modulation::Qam16))
        .channel(Channel::awgn(points[0]))
        .es_n0_points_db(points)
        .target_errors(10)
        .max_frames(100)
        .seed(42)
        .build()?;

    for point in sim.run()?.per_point {
        println!("{} dB: FER = {}", point.es_n0_db, point.fer);
    }
    Ok(())
}
