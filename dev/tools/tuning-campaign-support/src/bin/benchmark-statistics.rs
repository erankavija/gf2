//! Statistics over caller-supplied observations and a live campaign ledger.
use std::{env, fs, io};
use tuning_campaign_support::abtest::BootstrapRequest;
use tuning_campaign_support::protocol::SHARED_SETTINGS;
use tuning_campaign_support::receipt::MIN_TAIL_DRAWS;
use tuning_campaign_support::trial_ledger;
fn main() {
    let args: Vec<String> = env::args().collect();
    match args
        .iter()
        .skip(1)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["--bootstrap"] => bootstrap(),
        ["--next-attempt", ledger, family] => next_attempt(ledger, family),
        _ => usage(),
    }
}
fn bootstrap() -> ! {
    let printed = serde_json::from_reader::<_, BootstrapRequest>(io::stdin().lock())
        .map_err(|error| error.to_string())
        .and_then(|request| request.intervals().map_err(|error| error.to_string()))
        .and_then(|sized| serde_json::to_string_pretty(&sized).map_err(|error| error.to_string()));
    match printed {
        Ok(json) => {
            println!("{json}");
            std::process::exit(0);
        }
        Err(error) => {
            eprintln!("benchmark-statistics: {error}");
            std::process::exit(2);
        }
    }
}

fn next_attempt(ledger: &str, family: &str) -> ! {
    let printed = fs::read(ledger)
        .and_then(|bytes| trial_ledger::next_attempt(&bytes, family, &SHARED_SETTINGS))
        .map_err(|error| error.to_string())
        .and_then(|next| {
            serde_json::to_string_pretty(&serde_json::json!({
                "next_attempt": next,
                "family_alpha": SHARED_SETTINGS.family_alpha,
                "bootstrap_resamples": SHARED_SETTINGS.bootstrap_resamples,
                "min_tail_draws": MIN_TAIL_DRAWS,
            }))
            .map_err(|error| error.to_string())
        });
    match printed {
        Ok(json) => {
            println!("{json}");
            std::process::exit(0);
        }
        Err(error) => {
            eprintln!("benchmark-statistics: {error}");
            std::process::exit(2);
        }
    }
}

fn usage() -> ! {
    eprintln!(
        "usage: benchmark-statistics --bootstrap < request.json | \
         --next-attempt <ledger.jsonl> <family-id>"
    );
    std::process::exit(2);
}
