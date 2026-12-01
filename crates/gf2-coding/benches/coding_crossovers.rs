//! Bounded, warmed public-API comparison of BCH families and LDPC batch routes.

#[path = "support/bch_family.rs"]
mod bch_family;
mod bch_workloads;
#[path = "support/ldpc_workers.rs"]
mod ldpc_workers;

use std::hint::black_box;
use std::num::NonZeroUsize;
use std::process::Command;
use std::time::{Duration, Instant};

use bch_workloads::{binary_messages, build, BINARY_ROWS};
use gf2_coding::bch::encode::{EncodeFamily, SystematicKernel};
use gf2_coding::ldpc::{
    BatchRoute, DecodedWord, DecoderAlgorithm, DecoderConfig, LdpcBatchDecoder, LdpcCode,
    LdpcDecoder, QcRouteBounds, QuasiCyclicLdpc,
};
use gf2_coding::traits::{block::BatchEncoder, BatchSoftDecoder, DecodeOutcome};
use gf2_coding::tuning::DecodeSelectors;
use gf2_coding::{CodeRate, Llr};
use gf2_core::BitVec;

const SAMPLE_COUNT: usize = 9;

fn report_samples(
    cell: std::fmt::Arguments<'_>,
    rounds: u64,
    mut measure: impl FnMut() -> Duration,
) {
    let samples: [Duration; SAMPLE_COUNT] = std::array::from_fn(|_| measure());
    let mut sorted = samples;
    sorted.sort_unstable();
    let ns_per_round = |duration: Duration| duration.as_secs_f64() * 1e9 / rounds as f64;
    let lower = ns_per_round(sorted[0]);
    let median = ns_per_round(sorted[SAMPLE_COUNT / 2]);
    let upper = ns_per_round(sorted[SAMPLE_COUNT - 1]);
    print!("{cell}\t{rounds}\t{median:.2}\t{lower:.2}\t{upper:.2}");
    for (index, sample) in samples.into_iter().enumerate() {
        let delimiter = if index == 0 { '\t' } else { ',' };
        print!("{delimiter}{}", sample.as_nanos());
    }
    println!();
}

fn bch(family: EncodeFamily, check: bool) {
    bch_family::install_family(family);
    let mut admitted = false;
    for row in BINARY_ROWS.iter().filter(|row| !row.large) {
        let code = build(row);
        if !code.encode_family_available(family) {
            eprintln!("# {family} unavailable for {}", row.name);
            continue;
        }
        admitted = true;
        let plan = code.systematic_plan(Default::default());
        let messages = binary_messages(code.k(), 65);
        let mut registers = BitVec::registers(&plan);
        let expected: Vec<_> = messages
            .iter()
            .map(|message| {
                let mut word = BitVec::zeros(code.n());
                BitVec::encode_systematic_family(
                    EncodeFamily::REFERENCE,
                    &plan,
                    message,
                    &mut registers,
                    &mut word,
                )
                .unwrap();
                word
            })
            .collect();
        let mut workspace = code.encode_workspace().unwrap();
        for batch in [1, 16, 63, 64, 65] {
            assert_eq!(code.selected_encode_family(batch), family);
            let mut words = vec![BitVec::zeros(code.n()); batch];
            let mut encode = |words: &mut [BitVec]| {
                code.encode_batch_into(black_box(&messages[..batch]), &mut workspace, words)
                    .unwrap();
            };
            encode(&mut words);
            assert_eq!(words, expected[..batch]);
            if !check {
                let rounds = 65536_u64.div_ceil(batch as u64);
                report_samples(
                    format_args!(
                        "BCH\t{}\t{}\t{}\t1\t{}",
                        row.name,
                        code.n() - code.k(),
                        batch,
                        family.name()
                    ),
                    rounds,
                    || {
                        let start = Instant::now();
                        for _ in 0..rounds {
                            encode(black_box(&mut words));
                        }
                        start.elapsed()
                    },
                );
            }
        }
    }
    assert!(admitted, "no eligible row for {family}");
}

struct State {
    decoder: LdpcBatchDecoder,
    words: Vec<BitVec>,
    outcomes: Vec<DecodeOutcome>,
}

impl State {
    fn decode(&mut self, frames: &[&[Llr]], width: NonZeroUsize) {
        self.decoder
            .decode_batch_with_workers(frames, &mut self.words, &mut self.outcomes, width);
    }
}

fn ldpc(check: bool) {
    let config = DecoderConfig::new(DecoderAlgorithm::NormalizedMinSum(0.75), true);
    let lane = DecodeSelectors::try_new(1, usize::MAX, usize::MAX, 1)
        .unwrap()
        .with_qc_route(QcRouteBounds::CLOSED);
    for (name, code) in [
        (
            "nr-bg2-z16",
            LdpcCode::from_quasi_cyclic(&QuasiCyclicLdpc::nr_5g(2, 16)),
        ),
        (
            "dvb-t2-short-r12",
            LdpcCode::dvb_t2_short(CodeRate::Rate1_2),
        ),
    ] {
        let edges = LdpcDecoder::with_config(code.clone(), config)
            .edge_layout()
            .edges();
        let frames = ldpc_workers::frames(&code, 8);
        for batch in [1, 2, 8] {
            let views: Vec<_> = frames[..batch].iter().map(Vec::as_slice).collect();
            for width in [1, 6].map(|n| NonZeroUsize::new(n).unwrap()) {
                let mut reference = None;
                for (arm, selectors) in [("default", None), ("lane", Some(&lane))] {
                    let decoder = || match selectors {
                        None => {
                            LdpcBatchDecoder::new(code.clone(), config, 10, DecodedWord::Codeword)
                        }
                        Some(selectors) => LdpcBatchDecoder::with_selectors(
                            code.clone(),
                            config,
                            10,
                            DecodedWord::Codeword,
                            selectors.clone(),
                        ),
                    };
                    let mut states: Vec<_> = (0..width.get())
                        .map(|_| State {
                            decoder: decoder(),
                            words: vec![BitVec::new(); batch],
                            outcomes: vec![DecodeOutcome::default(); batch],
                        })
                        .collect();
                    let route = states[0].decoder.batch_route_with_workers(batch, width);
                    if arm == "lane" {
                        assert!(
                            matches!(route, BatchRoute::Lane(_)),
                            "forced lane selected {route:?}"
                        );
                    }
                    for state in &mut states {
                        state.decode(&views, width);
                        match &reference {
                            None => reference = Some((state.words.clone(), state.outcomes.clone())),
                            Some((words, outcomes)) => {
                                assert_eq!(&state.words, words);
                                assert_eq!(&state.outcomes, outcomes);
                            }
                        }
                    }
                    if !check {
                        let rounds = 8;
                        report_samples(
                            format_args!(
                                "LDPC\t{name}\t{edges}\t{batch}\t{width}\t{arm}/{route:?}"
                            ),
                            rounds,
                            || {
                                ldpc_workers::run_rounds(&mut states, rounds, |state| {
                                    state.decode(&views, width)
                                })
                            },
                        );
                    }
                }
            }
        }
    }
}

fn main() {
    let check = !std::env::args().any(|arg| arg == "--measure");
    assert!(
        check || std::env::var("GF2_BENCH_WINDOW").as_deref() == Ok("1"),
        "timings require a benchmark window"
    );
    if let Some(name) = std::env::args()
        .skip_while(|arg| arg != "--bch-family")
        .nth(1)
    {
        bch(
            EncodeFamily::from_name(&name).expect("registered family"),
            check,
        );
        return;
    }
    if !check {
        println!(
            "workload\tcode\tredundancy_or_edges\tframes_per_worker\tworkers\tarm\trounds_per_sample\tmedian_ns_per_round\tmin_ns_per_round\tmax_ns_per_round\tsample_total_ns"
        );
    }
    for family in EncodeFamily::REGISTERED {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--bch-family", family.name()]);
        if !check {
            command.arg("--measure");
        }
        assert!(
            command.status().unwrap().success(),
            "BCH family {family} failed"
        );
    }
    ldpc(check);
}
