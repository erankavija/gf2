//! The frames of the DVB-T2 and layered FER binaries.

use gf2_coding::channel::AwgnChannel;
use gf2_coding::ldpc::LdpcEncoder;
use gf2_coding::llr::Llr;
use gf2_coding::traits::block::{BlockCode, BlockEncoder};
use gf2_core::BitVec;
use rand::{rngs::StdRng, SeedableRng};

/// Frames per chunk.
pub const CHUNK: usize = 64;

/// The noise variance `1 / (2 R Eb/N0)` of BPSK at code rate `rate`.
pub fn noise_variance(rate: f64, ebn0_db: f64) -> f64 {
    1.0 / (2.0 * rate * 10f64.powf(ebn0_db / 10.0))
}

/// The [`CHUNK`] frames of chunk `chunk`, drawn from
/// `StdRng::seed_from_u64(seed ^ (chunk << 20))`: the codeword of a random
/// message and the channel LLRs `2y/σ²` of its BPSK symbols, bit 0 sent as +1.
pub fn chunk_frames(
    encoder: &LdpcEncoder,
    variance: f64,
    seed: u64,
    chunk: usize,
) -> impl Iterator<Item = (BitVec, Vec<Llr>)> + '_ {
    let channel = AwgnChannel::from_variance(variance);
    let mut rng = StdRng::seed_from_u64(seed ^ ((chunk as u64) << 20));
    (0..CHUNK).map(move |_| {
        let message = BitVec::random(encoder.k(), &mut rng);
        let codeword = encoder.encode(&message).unwrap();
        let llrs = (0..codeword.len())
            .map(|i| {
                let symbol = if codeword.get(i) { -1.0 } else { 1.0 };
                let y = channel.transmit(symbol, &mut rng);
                Llr::new((2.0 * y / variance) as f32)
            })
            .collect();
        (codeword, llrs)
    })
}
