//! Workload W1, large-batch systematic BCH encoding, over every encode path
//! the canonical model exposes. Every path of a row and batch is checked to
//! write the same codewords before it is timed; the `W6` cells need the
//! `parallel` feature and `RAYON_NUM_THREADS=6`.

mod bch_workloads;

use gf2_coding::traits::block::BatchEncoder;
use std::any::type_name;
use std::collections::HashMap;
use std::num::NonZeroUsize;

use bch_workloads::{
    binary_messages, build, full_id, record, OutputDigest, BATCHES, BINARY_ROWS, PARALLEL_WORKERS,
};
use criterion::measurement::WallTime;
use criterion::{
    black_box, criterion_group, BenchmarkGroup, BenchmarkId, Criterion, SamplingMode, Throughput,
};
use gf2_coding::bch::dvb_t2::{dvb_t2_bch_code, FrameSize};
use gf2_coding::bch::encode::{max_parallel_batch_workers, EncodeFamily, SystematicKernel};
use gf2_coding::bch::matrix::MatrixFill;
use gf2_coding::bch::spec::BchCode;
use gf2_coding::test_support::{
    bch_base_order, bch_corpus_dense_twin, bch_corpus_element, force_scalar_encode_kernels,
    selected_encode_kernel, visit_bch_corpus, BchCorpusRow, BchCorpusVisitor, BCH_CORPUS_SEED,
};
use gf2_coding::traits::block::BlockCode;
use gf2_coding::transform::ShortenedDerivation;
use gf2_coding::CodeRate;
use gf2_core::field::extension::FieldExtension;
use gf2_core::field::FieldVec;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use serde_json::json;

const GROUP: &str = "bch_encode_w1";

/// Whether `family` runs the `gf2_kernels_simd::bch_encode` kernel bundle,
/// as the `gf2_coding::bch::encode` module documentation states for the
/// bit-sliced and fold families.
fn runs_kernel_bundle(family: EncodeFamily) -> bool {
    matches!(
        family,
        EncodeFamily::BitsliceInterleaved | EncodeFamily::ClmulFold
    )
}

/// The `<path>` segment of a benchmark ID.
fn path_label(selection: &str, family: EncodeFamily, kernel: Option<&str>) -> String {
    match kernel {
        Some(kernel) => format!("{selection}={family}[{kernel}]"),
        None => format!("{selection}={family}"),
    }
}

fn configure(group: &mut BenchmarkGroup<'_, WallTime>, large: bool) {
    if large {
        group.sample_size(10);
        group.sampling_mode(SamplingMode::Flat);
    } else {
        group.sample_size(100);
        group.sampling_mode(SamplingMode::Auto);
    }
}

/// The facts one cell records beside its Criterion ID.
struct Cell<'a> {
    row: &'a str,
    batch: usize,
    workers: usize,
    cache: &'a str,
    entry: &'a str,
    selection: &'a str,
    family: EncodeFamily,
    kernel: Option<&'a str>,
}

/// Output digests per row and batch; every path must agree.
#[derive(Default)]
struct Agreement(HashMap<(String, usize), u64>);

impl Agreement {
    fn check(&mut self, row: &str, batch: usize, id: &str, digest: u64) {
        let expected = *self.0.entry((row.to_owned(), batch)).or_insert(digest);
        assert_eq!(
            digest, expected,
            "{id} writes different codewords from the other paths of its row and batch"
        );
    }
}

/// Appends the record line of `cell` and returns its Criterion ID parts.
fn register(
    agreement: &mut Agreement,
    cell: &Cell<'_>,
    symbols: &str,
    n: usize,
    k: usize,
    digest: u64,
) -> (String, String) {
    let function = format!(
        "{}/W{}/{}",
        path_label(cell.selection, cell.family, cell.kernel),
        cell.workers,
        cell.cache
    );
    let parameter = format!("{}/B={}", cell.row, cell.batch);
    let id = full_id(GROUP, &function, &parameter);
    agreement.check(cell.row, cell.batch, &id, digest);
    record(&json!({
        "id": id,
        "workload": "W1",
        "row": cell.row,
        "n": n,
        "k": k,
        "batch": cell.batch,
        "workers": cell.workers,
        "cache": cell.cache,
        "entry": cell.entry,
        "selection": cell.selection,
        "family": cell.family.name(),
        "kernel": cell.kernel,
        "symbols": symbols,
        "rayon_pool_width": max_parallel_batch_workers().get(),
        "output_fnv1a": format!("{digest:016x}"),
    }));
    (function, parameter)
}

fn encode_cells<C>(
    group: &mut BenchmarkGroup<'_, WallTime>,
    agreement: &mut Agreement,
    row: &str,
    code: &C,
    messages: &[C::Symbols],
) where
    C: BatchEncoder,
    C::Symbols: OutputDigest,
{
    use gf2_coding::traits::block::SymbolSequence;
    let (n, k) = (code.n(), code.k());
    let symbols = type_name::<C::Symbols>();
    let family = active_family();
    let kernel = runs_kernel_bundle(family).then(selected_encode_kernel);
    for &batch in &BATCHES {
        let messages = &messages[..batch];
        group.throughput(Throughput::Elements((batch * k) as u64));
        let mut workspace = code.encode_workspace().expect("workspace preparation");
        let mut outputs = vec![C::Symbols::zeroed(n, &code.symbol_zero()); batch];
        code.encode_batch_into(messages, &mut workspace, &mut outputs)
            .expect("encode");
        let expected = code.encode_batch(messages).expect("encode");
        assert_eq!(outputs, expected);
        for (cache, entry) in [
            ("warm-reuse", "BatchEncoder::encode_batch_into"),
            ("fresh-alloc", "BatchEncoder::encode_batch"),
        ] {
            let cell = Cell {
                row,
                batch,
                workers: 1,
                cache,
                entry,
                selection: "profile",
                family,
                kernel,
            };
            let (function, parameter) = register(
                agreement,
                &cell,
                symbols,
                n,
                k,
                C::Symbols::digest(&outputs),
            );
            group.bench_function(BenchmarkId::new(function, parameter), |b| {
                if cache == "warm-reuse" {
                    b.iter(|| {
                        code.encode_batch_into(black_box(messages), &mut workspace, &mut outputs)
                            .expect("encode")
                    });
                } else {
                    b.iter(|| black_box(code.encode_batch(black_box(messages)).expect("encode")));
                }
            });
        }
    }
}

fn parallel_cells<C>(
    group: &mut BenchmarkGroup<'_, WallTime>,
    agreement: &mut Agreement,
    row: &str,
    code: &C,
    messages: &[C::Symbols],
) where
    C: BatchEncoder + Sync,
    C::Symbol: Send + Sync,
    C::Symbols: OutputDigest + Send + Sync,
    C::EncodeWorkspace: Send,
    C::EncodeError: Send,
{
    use gf2_coding::traits::block::SymbolSequence;
    if !cfg!(feature = "parallel") {
        return;
    }
    let (n, k) = (code.n(), code.k());
    let family = active_family();
    let kernel = runs_kernel_bundle(family).then(selected_encode_kernel);
    let workers = NonZeroUsize::new(PARALLEL_WORKERS).unwrap();
    let mut workspaces = code
        .encode_workspaces(workers)
        .expect("workspace preparation");
    for &batch in &BATCHES {
        let messages = &messages[..batch];
        let mut outputs = vec![C::Symbols::zeroed(n, &code.symbol_zero()); batch];
        code.encode_batch_parallel_into(messages, &mut workspaces, &mut outputs)
            .expect("encode");
        assert_eq!(outputs, code.encode_batch(messages).expect("encode"));
        group.throughput(Throughput::Elements((batch * k) as u64));
        for (cache, entry) in [
            ("warm-reuse", "BatchEncoder::encode_batch_parallel_into"),
            ("fresh-alloc", "BatchEncoder::encode_batch_parallel"),
        ] {
            let cell = Cell {
                row,
                batch,
                workers: workers.get(),
                cache,
                entry,
                selection: "profile",
                family,
                kernel,
            };
            let (function, parameter) = register(
                agreement,
                &cell,
                type_name::<C::Symbols>(),
                n,
                k,
                C::Symbols::digest(&outputs),
            );
            group.bench_function(BenchmarkId::new(function, parameter), |b| {
                if cache == "warm-reuse" {
                    b.iter(|| {
                        code.encode_batch_parallel_into(
                            black_box(messages),
                            &mut workspaces,
                            &mut outputs,
                        )
                        .expect("encode")
                    });
                } else {
                    b.iter(|| {
                        black_box(
                            code.encode_batch_parallel(black_box(messages), workers)
                                .expect("encode"),
                        )
                    });
                }
            });
        }
    }
}

fn active_family() -> EncodeFamily {
    EncodeFamily::from_name(&std::env::var("GF2_W1_FAMILY").expect("family process"))
        .expect("registered family")
}

fn binary_rows(c: &mut Criterion) {
    let mut group = c.benchmark_group(GROUP);
    let mut agreement = Agreement::default();
    let largest = *BATCHES.last().expect("a batch ladder");
    for row in BINARY_ROWS {
        let code = build(row);
        if !code.encode_family_available(active_family()) {
            continue;
        }
        let messages = binary_messages(code.k(), largest);
        configure(&mut group, row.large);
        encode_cells(&mut group, &mut agreement, row.name, &code, &messages);
        parallel_cells(&mut group, &mut agreement, row.name, &code, &messages);
    }
    group.finish();
}

/// The DVB-T2 rows at their shortened lengths, through the shipped encoder.
fn shortened_rows(c: &mut Criterion) {
    let mut group = c.benchmark_group(GROUP);
    let mut agreement = Agreement::default();
    let largest = *BATCHES.last().expect("a batch ladder");
    configure(&mut group, true);
    for (row, frame) in [("T2S", FrameSize::Short), ("T2N", FrameSize::Normal)] {
        let code = dvb_t2_bch_code(frame, CodeRate::Rate1_2).expect("the DVB-T2 rate-1/2 code");
        let derivation = code.derivation();
        assert_eq!(derivation, ShortenedDerivation::SystematicRestriction);
        let k = code.k();
        let messages = binary_messages(k, largest);
        if !code.mother().encode_family_available(active_family()) {
            continue;
        }
        encode_cells(&mut group, &mut agreement, row, &code, &messages);
        parallel_cells(&mut group, &mut agreement, row, &code, &messages);
    }
    group.finish();
}

fn nonbinary_messages<X, S, M>(code: &BchCode<X, S, M>) -> Vec<FieldVec<X::Base>>
where
    X: FieldExtension,
    X::Base: 'static,
    S: SystematicKernel<X::Base>,
    M: MatrixFill<X::Base>,
{
    let (k, zero) = (code.k(), code.extension().base_zero());
    let order = u128::from(bch_base_order(code));
    let mut rng = StdRng::seed_from_u64(BCH_CORPUS_SEED);
    let largest = *BATCHES.last().expect("a batch ladder");
    (0..largest)
        .map(|_| {
            let mut message = FieldVec::zeros_from(k, &zero);
            for index in 0..k {
                message.set(index, bch_corpus_element(&zero, rng.gen_range(0..order)));
            }
            message
        })
        .collect()
}

/// Registers the field-generic cells of the corpus's nonbinary rows.
struct NonbinaryRows<'g, 'c> {
    group: &'g mut BenchmarkGroup<'c, WallTime>,
    agreement: Agreement,
}

impl BchCorpusVisitor for NonbinaryRows<'_, '_> {
    fn visit<X, S, M>(&mut self, row: &BchCorpusRow, code: &BchCode<X, S, M>)
    where
        X: FieldExtension,
        X::Base: Send + Sync + 'static,
        S: SystematicKernel<X::Base>,
        M: MatrixFill<X::Base> + Send + Sync,
    {
        if !row.id.starts_with('N') || active_family() != EncodeFamily::REFERENCE {
            return;
        }
        // The corpus declares every nonbinary row field-generic; the twin
        // names that representation in the type system.
        let code = bch_corpus_dense_twin(row, code);
        let messages = nonbinary_messages(&code);
        encode_cells(self.group, &mut self.agreement, row.id, &code, &messages);
    }

    fn visit_parallel<X, S, M>(&mut self, row: &BchCorpusRow, code: &BchCode<X, S, M>)
    where
        X: FieldExtension + Sync,
        X::Ext: Sync,
        X::Base: Send + Sync + 'static,
        S: SystematicKernel<X::Base> + Send + Sync,
        S::Word: Send,
        M: MatrixFill<X::Base> + Send + Sync,
    {
        if !row.id.starts_with('N') || active_family() != EncodeFamily::REFERENCE {
            return;
        }
        let code = bch_corpus_dense_twin(row, code);
        let messages = nonbinary_messages(&code);
        parallel_cells(self.group, &mut self.agreement, row.id, &code, &messages);
    }
}

fn nonbinary_rows(c: &mut Criterion) {
    let mut group = c.benchmark_group(GROUP);
    configure(&mut group, false);
    let mut rows = NonbinaryRows {
        group: &mut group,
        agreement: Agreement::default(),
    };
    visit_bch_corpus(&mut rows);
    group.finish();
}

criterion_group!(benches, binary_rows, shortened_rows, nonbinary_rows);
fn main() {
    if std::env::var_os("GF2_W1_FAMILY").is_none() {
        let executable = std::env::current_exe().expect("benchmark executable");
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        for &family in EncodeFamily::REGISTERED {
            for scalar in [false, true] {
                if scalar && (!runs_kernel_bundle(family) || selected_encode_kernel() == "scalar") {
                    continue;
                }
                let status = std::process::Command::new(&executable)
                    .args(&args)
                    .env("GF2_W1_FAMILY", family.name())
                    .env("GF2_W1_SCALAR", scalar.to_string())
                    .status()
                    .expect("family benchmark process");
                assert!(status.success(), "family benchmark failed: {family}");
            }
        }
        return;
    }
    use gf2_coding::tuning::{CodingSelectors, CodingTuning, EncodeSelectors};
    use gf2_core::tuning::{CompiledProfileProvenance, PreparedEnvelope, ProfileId};
    let closed = usize::MAX;
    let encode = match active_family() {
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
    force_scalar_encode_kernels(std::env::var("GF2_W1_SCALAR").is_ok_and(|value| value == "true"));
    benches();
    Criterion::default().configure_from_args().final_summary();
}
