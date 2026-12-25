//! Turbo decoding of product codes on seeded noisy frames, with the SOGRAND
//! and the CPU BCJR component decoders.

// `criterion_group!` emits an undocumented public function.
#![allow(missing_docs)]

use std::time::Duration;

use criterion::{black_box, criterion_group, criterion_main, Criterion, Throughput};
use gf2_coding::llr::Llr;
use gf2_coding::product::{
    ComponentEngine, ExtendedBchComponent, ProductCode, TurboDecoder, TurboDecoderConfig,
};
use gf2_coding::simulation::{BpskAwgnChannel, ChannelModel};
use gf2_coding::EbN0Db;
use gf2_core::BitVec;
use rand::rngs::StdRng;
use rand::SeedableRng;

const FRAMES: usize = 8;

/// Low enough that frames take several half-iterations.
const EB_N0: EbN0Db = EbN0Db(2.5);

/// Bounds the time of one frame, and leaves the turbo loop a visible share of it.
const MAX_QUERIES: usize = 100;

fn noisy_frames(code: &ProductCode<ExtendedBchComponent>) -> Vec<Vec<Llr>> {
    let mut rng = StdRng::seed_from_u64(0x9E37_79B9_7F4A_7C15);
    (0..FRAMES)
        .map(|_| {
            let codeword = code.encode_product(&BitVec::random(code.k(), &mut rng));
            BpskAwgnChannel.transmit_and_demodulate(&codeword, EB_N0, code.rate(), &mut rng)
        })
        .collect()
}

fn bench_product_decode(c: &mut Criterion) {
    let sogrand = TurboDecoderConfig {
        max_iterations: 6,
        max_queries: MAX_QUERIES,
        ..TurboDecoderConfig::default()
    };
    let bcjr = TurboDecoderConfig {
        engine: ComponentEngine::Bcjr,
        ..sogrand.clone()
    };
    for (name, component) in [
        ("ebch_16_11", ExtendedBchComponent::ebch_16_11()),
        ("ebch_32_26", ExtendedBchComponent::ebch_32_26()),
    ] {
        let frames = noisy_frames(&ProductCode::new(component.clone()));
        let mut group = c.benchmark_group(format!("product_decode/{name}"));
        group
            .throughput(Throughput::Elements(FRAMES as u64))
            .sample_size(20)
            .warm_up_time(Duration::from_millis(500))
            .measurement_time(Duration::from_secs(2));
        for (engine, config) in [("sogrand", &sogrand), ("bcjr", &bcjr)] {
            let decoder = TurboDecoder::with_config(component.clone(), config.clone()).unwrap();
            group.bench_function(engine, |b| {
                b.iter(|| {
                    for frame in &frames {
                        black_box(decoder.decode(black_box(frame)));
                    }
                })
            });
        }
        group.finish();
    }
}

criterion_group!(benches, bench_product_decode);
criterion_main!(benches);
