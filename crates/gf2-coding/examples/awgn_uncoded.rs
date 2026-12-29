//! Uncoded BPSK over AWGN: the BER at each Eb/N0 point beside the BI-AWGN
//! capacity, and the Shannon limits of several coded rates.

use gf2_coding::info_theory::{bi_awgn_capacity, shannon_limit_eb_n0_db};
use gf2_coding::simulation::{SimulationConfig, SimulationRunner};
use gf2_coding::EbN0Db;

fn main() -> Result<(), gf2_coding::simulation::SimulationError> {
    println!("=== Uncoded BPSK Transmission over AWGN ===\n");

    let config = SimulationConfig {
        eb_n0_points_db: vec![
            EbN0Db(0.0),
            EbN0Db(1.0),
            EbN0Db(2.0),
            EbN0Db(3.0),
            EbN0Db(4.0),
            EbN0Db(5.0),
            EbN0Db(6.0),
            EbN0Db(7.0),
            EbN0Db(8.0),
            EbN0Db(9.0),
            EbN0Db(10.0),
        ],
        min_errors: 500,
        max_frames: 1_000_000,
        max_decoder_iterations: 1,
        link: None,
        rng_seed: None,
        output_path: None,
        checkpoint_dir: None,
        tracing_log_path: None,
        heartbeat_every_frames: None,
        interrupt: Default::default(),
    };

    println!(
        "Simulating {} errors minimum per Eb/N0 point",
        config.min_errors
    );
    println!("Maximum {} frames per point\n", config.max_frames);

    let results = SimulationRunner::run_uncoded_ber(&config)?;

    let code_rate = 1.0; // uncoded: Es/N0 = Eb/N0

    println!("┌──────────┬─────────────┬────────────────┐");
    println!("│ Eb/N0 dB │     BER     │ Capacity (bit) │");
    println!("├──────────┼─────────────┼────────────────┤");

    for result in &results {
        let capacity = bi_awgn_capacity(result.eb_n0_db.to_es_n0_db(1, code_rate));

        println!(
            "│   {:5.1}  │  {:9.6}  │     {:6.4}     │",
            result.eb_n0_db, result.ber, capacity
        );
    }

    println!("└──────────┴─────────────┴────────────────┘\n");

    let csv = SimulationRunner::results_to_csv(&results, true);
    println!("CSV Output (copy to file for plotting):");
    println!("{}", csv);

    println!("\nNotes:");
    println!("- Capacity: BI-AWGN capacity at Es/N0 = Eb/N0 (rate 1)");
    println!("- Rate 1 has no finite Shannon limit: capacity < 1 bit at every SNR");
    for rate in [1.0 / 3.0, 0.5, 0.75, 0.9] {
        println!(
            "- Shannon limit for rate {:.3} is {:.2} dB Eb/N0",
            rate,
            shannon_limit_eb_n0_db(rate)
        );
    }
    println!("- Coded systems trade rate for operation closer to these limits");
    Ok(())
}
