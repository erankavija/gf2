//! Run a short DVB-T2 Es/N0 sweep with the standard preset's defaults.
//! Run with `cargo run -p gf2-sim --example dvb_t2_quickstart --release`.

use gf2_coding::ldpc::dvb_t2::bit_interleaver::DvbT2Modulation;
use gf2_coding::CodeRate;
use gf2_sim::presets::dvb_t2::{Channel, Modcod};
use gf2_sim::Pipeline;

pub(crate) fn main() -> Result<(), Box<dyn std::error::Error>> {
    // README snippet start
    let sim = Pipeline::dvb_t2()
        .modcod(Modcod::normal(CodeRate::Rate1_2, DvbT2Modulation::Qam16))
        .channel(Channel::awgn(8.0))
        .esn0_db_points([8.0, 9.0])
        .build()?;
    println!("FER at 8 dB = {}", sim.run()?.per_point[0].fer);
    // README snippet end
    Ok(())
}
