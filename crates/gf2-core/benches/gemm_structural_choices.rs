#[path = "common/seed.rs"]
mod seed;

use criterion::{black_box, BenchmarkId, Criterion, SamplingMode};
use gf2_core::field::matrix::{
    gemm_axpy_into_view_with_panel_threshold, last_gemm_axpy_dispatch_route,
    reset_last_gemm_axpy_dispatch_route, FieldMatrix, GemmAxpyRoute, GemmTilePair,
};
use gf2_core::field::panel_gemm::PanelThreshold;
use gf2_core::gfp::Fp;
use gf2_core::tuning::{
    self, CompiledProfileProvenance, CoreSelectors, CoreTuning, GemmSelectors, PreparedEnvelope,
    ProfileId,
};
use seed::{derive_seed, fp_matrix_from_seed, MASTER_SEED};

const M31: u64 = 2_147_483_647;
const AXPY_ARMS: [(&str, GemmAxpyRoute); 2] = [
    ("whole", GemmAxpyRoute::WholeGemm),
    ("per_cell", GemmAxpyRoute::PerCell),
];
const SKINNY_SHAPES: [(usize, usize, usize); 7] = [
    (64, 64, 1),
    (256, 256, 1),
    (1024, 1024, 1),
    (256, 256, 2),
    (1024, 1024, 2),
    (256, 4, 256),
    (1024, 4, 1024),
];
const SMALL_SKINNY_SHAPES: [(usize, usize, usize); 9] = [
    (16, 16, 1),
    (32, 32, 1),
    (16, 16, 2),
    (32, 32, 2),
    (16, 4, 16),
    (16, 1, 16),
    (32, 1, 32),
    (1, 16, 16),
    (1, 32, 32),
];

fn install_axpy_arm() -> Option<GemmAxpyRoute> {
    let value = match std::env::var("GF2_AXPY_ARM") {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => return None,
        Err(error) => panic!("cannot read GF2_AXPY_ARM: {error}"),
    };
    let (_, arm) = AXPY_ARMS
        .into_iter()
        .find(|(name, _)| *name == value)
        .expect("GF2_AXPY_ARM must be whole or per_cell");
    let threshold = match arm {
        GemmAxpyRoute::WholeGemm => 0,
        GemmAxpyRoute::PerCell => usize::MAX,
    };
    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.gemm = GemmSelectors::try_new(threshold, selectors.gemm.winograd_min_dim()).unwrap();
    let id = ProfileId::parse("gemm-structural-choices").unwrap();
    let prepared =
        PreparedEnvelope::compiled(id.clone(), CompiledProfileProvenance { artifact_id: id })
            .insert(CoreTuning::from_selectors(selectors))
            .unwrap()
            .build()
            .unwrap();
    tuning::install(prepared).unwrap();
    Some(arm)
}

fn bench_axpy_field<const P: u64>(
    c: &mut Criterion,
    field: &str,
    squares: &[usize],
    installed_arm: Option<GemmAxpyRoute>,
) {
    let mut group = c.benchmark_group(format!("axpy_forced/{field}"));
    let shapes = SKINNY_SHAPES
        .into_iter()
        .chain(squares.iter().map(|&d| (d, d, d)))
        .chain(SMALL_SKINNY_SHAPES);
    let one = Fp::<P>::new(1);
    for (index, (m, k, n)) in shapes.enumerate() {
        let shape = format!("{m}x{k}x{n}");
        for (arm, expected) in AXPY_ARMS {
            let mut matrices = None;
            group.bench_function(BenchmarkId::new(arm, &shape), |bench| {
                let (a, b, out) = matrices.get_or_insert_with(|| {
                    installed_arm.expect("set GF2_AXPY_ARM to whole or per_cell");
                    let seed =
                        |operand| derive_seed(MASTER_SEED, "axpy_forced", operand, index as u64, 0);
                    let a = fp_matrix_from_seed::<P>(m, k, seed(0));
                    let b = fp_matrix_from_seed::<P>(k, n, seed(1));
                    let mut out = FieldMatrix::zeros(m, n);
                    reset_last_gemm_axpy_dispatch_route();
                    gemm_axpy_into_view_with_panel_threshold(
                        -one,
                        &a.submat(.., ..),
                        &b.submat(.., ..),
                        one,
                        out.submat_mut(.., ..),
                        PanelThreshold::Structural,
                    );
                    assert_eq!(
                        last_gemm_axpy_dispatch_route(),
                        Some(expected),
                        "axpy_forced/{field}/{arm}/{shape} dispatched to the wrong route"
                    );
                    (a, b, out)
                });
                let (a, b) = (a.submat(.., ..), b.submat(.., ..));
                bench.iter(|| {
                    gemm_axpy_into_view_with_panel_threshold(
                        -one,
                        black_box(&a),
                        black_box(&b),
                        one,
                        black_box(out.submat_mut(.., ..)),
                        PanelThreshold::Structural,
                    );
                });
            });
        }
    }
    group.finish();
}

fn bench_tiles(c: &mut Criterion, installed_arm: Option<GemmAxpyRoute>) {
    use GemmTilePair::{R16C32, R32C64, R64C128};

    let mut group = c.benchmark_group("tile_forced/Fp_M31");
    group.sampling_mode(SamplingMode::Flat);
    let one = Fp::<M31>::new(1);
    let shapes = [
        ((128, 1024, 512), [R16C32, R32C64, R64C128].as_slice()),
        ((1024, 64, 1024), [R32C64, R64C128].as_slice()),
    ];
    for (index, ((m, k, n), pairs)) in shapes.into_iter().enumerate() {
        let shape = format!("{m}x{k}x{n}");
        for &pair in pairs {
            let (rows, cols) = pair.extents();
            let name = format!("R{rows}C{cols}");
            let gemm_axpy = pair.gemm_axpy_fn::<Fp<M31>>();
            let mut matrices = None;
            group.bench_function(BenchmarkId::new(&name, &shape), |bench| {
                let (a, b, out) = matrices.get_or_insert_with(|| {
                    assert_eq!(
                        installed_arm,
                        Some(GemmAxpyRoute::PerCell),
                        "set GF2_AXPY_ARM=per_cell"
                    );
                    let seed =
                        |operand| derive_seed(MASTER_SEED, "tile_forced", operand, index as u64, 0);
                    let a = fp_matrix_from_seed::<M31>(m, k, seed(0));
                    let b = fp_matrix_from_seed::<M31>(k, n, seed(1));
                    let mut out = FieldMatrix::zeros(m, n);
                    reset_last_gemm_axpy_dispatch_route();
                    gemm_axpy(-one, &a, &b, one, &mut out);
                    assert_eq!(
                        last_gemm_axpy_dispatch_route(),
                        Some(GemmAxpyRoute::PerCell),
                        "tile_forced/Fp_M31/{name}/{shape} dispatched to the wrong route"
                    );
                    (a, b, out)
                });
                bench.iter(|| {
                    gemm_axpy(
                        -one,
                        black_box(&*a),
                        black_box(&*b),
                        one,
                        black_box(&mut *out),
                    )
                });
            });
        }
    }
    group.finish();
}

fn main() {
    let installed_arm = install_axpy_arm();
    let mut criterion = Criterion::default().configure_from_args();
    bench_axpy_field::<251>(&mut criterion, "Fp_251", &[4, 6, 8, 12, 15], installed_arm);
    bench_axpy_field::<M31>(
        &mut criterion,
        "Fp_M31",
        &[4, 5, 6, 8, 12, 16],
        installed_arm,
    );
    bench_tiles(&mut criterion, installed_arm);
    criterion.final_summary();
}
