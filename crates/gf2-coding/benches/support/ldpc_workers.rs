use gf2_coding::{ldpc::LdpcCode, Llr};
use rand::{rngs::StdRng, Rng, SeedableRng};
use std::{
    sync::Barrier,
    time::{Duration, Instant},
};
const EB_N0_DB: f64 = 1.2;

pub fn frames(code: &LdpcCode, count: usize) -> Vec<Vec<Llr>> {
    let rate = code.k() as f64 / code.n() as f64;
    let sigma2 = 1.0 / (2.0 * rate * 10f64.powf(EB_N0_DB / 10.0));
    let mut rng = StdRng::seed_from_u64(0x0d31_1215);
    (0..count)
        .map(|_| {
            (0..code.n())
                .map(|_| {
                    // Box-Muller.
                    let u: f64 = 1.0 - rng.gen_range(0.0..1.0);
                    let v: f64 = rng.gen_range(0.0..1.0);
                    let noise = (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos();
                    let y = 1.0 + sigma2.sqrt() * noise;
                    Llr::new((2.0 * y / sigma2) as f32)
                })
                .collect()
        })
        .collect()
}

pub fn run_rounds<S: Send>(
    states: &mut [S],
    rounds: u64,
    decode: impl Fn(&mut S) + Sync,
) -> Duration {
    let start_line = Barrier::new(states.len() + 1);
    let end_line = Barrier::new(states.len() + 1);
    std::thread::scope(|scope| {
        let decode = &decode;
        for state in states.iter_mut() {
            let (start_line, end_line) = (&start_line, &end_line);
            scope.spawn(move || {
                start_line.wait();
                start_line.wait();
                for _ in 0..rounds {
                    decode(state);
                }
                end_line.wait();
            });
        }
        // Start after every worker has reached the barrier.
        start_line.wait();
        let start = Instant::now();
        start_line.wait();
        end_line.wait();
        start.elapsed()
    })
}
