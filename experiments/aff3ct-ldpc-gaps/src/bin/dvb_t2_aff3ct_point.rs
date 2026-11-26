use gf2_stats::intervals::wilson_interval;
use std::io::{self, Read};
use tuning_campaign_support::abtest::Z_95;

fn annotate(row: &str) -> Result<String, String> {
    if !row.trim_start().starts_with("||") {
        return Ok(row.to_owned());
    }
    let normalized = row.replace("||", "|");
    let cells: Vec<_> = normalized.split('|').map(str::trim).collect();
    let trials = cells
        .get(2)
        .ok_or_else(|| "AFF3CT row has no frame count".to_owned())?
        .parse::<u64>()
        .map_err(|error| format!("invalid AFF3CT frame count: {error}"))?;
    let errors = cells
        .get(4)
        .ok_or_else(|| "AFF3CT row has no frame error count".to_owned())?
        .parse::<u64>()
        .map_err(|error| format!("invalid AFF3CT frame error count: {error}"))?;
    if trials == 0 || errors > trials {
        return Err(format!("invalid AFF3CT counts: {errors}/{trials}"));
    }
    let (lower, upper) = wilson_interval(errors, trials, Z_95);
    Ok(format!("{row} fer_wilson95=[{lower:.3e},{upper:.3e}]"))
}

fn main() {
    let mut row = String::new();
    if let Err(error) = io::stdin().read_to_string(&mut row) {
        eprintln!("cannot read AFF3CT result row: {error}");
        std::process::exit(1);
    }
    let row = row.strip_suffix('\n').unwrap_or(&row);
    let row = row.strip_suffix('\r').unwrap_or(row);
    match annotate(row) {
        Ok(row) => println!("{row}"),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::annotate;
    use gf2_stats::intervals::wilson_interval;
    use tuning_campaign_support::abtest::Z_95;

    #[test]
    fn annotates_aff3ct_counts_with_the_shared_interval() {
        let row = "|| 1.2 | 1 | 1 | 0 | 0.00% ||";
        let annotated = annotate(row).unwrap();
        let (lower, upper) = wilson_interval(0, 1, Z_95);
        assert!(annotated.ends_with(&format!("fer_wilson95=[{lower:.3e},{upper:.3e}]")));
    }

    #[test]
    fn rejects_invalid_aff3ct_counts() {
        assert!(annotate("|| 1.2 | 1 | 1 | 2 | 200.00% ||").is_err());
    }

    #[test]
    fn passes_aff3ct_error_rows_through_unchanged() {
        let row = "(EE) AFF3CT error: decoder failed";
        assert_eq!(annotate(row).unwrap(), row);
    }
}
