//! Matched fused-product, factorization and triangular-solve measurements.
use gf2_core::field::matrix::{
    gemm, gemm_axpy_route, last_gemm_axpy_dispatch_route, reset_last_gemm_axpy_dispatch_route,
    run_gemm_axpy_dispatch_for_test, run_gemm_axpy_quiet_for_test, FieldMatrix, GemmAxpyRoute,
};
use gf2_core::field::triangular::{
    last_effective_trsm_panel_rows, reset_last_effective_trsm_panel_rows, trsm_route, TrsmRoute,
};
use gf2_core::field::FiniteField;
use gf2_core::gf2m::{
    last_gf256_table_lane, take_last_gf256_gemm_route, with_gf256_classical_for_test,
    Gf256GemmRoute, Gf2mElement, Gf2mField, Gf2mWide, Gf2mWideConfig, Poly11b, Poly11d,
    GF256_TABLE_LANE,
};
use gf2_core::tuning::{
    self, CompiledProfileProvenance, CoreSelectors, CoreTuning, PleSelectors, PreparedEnvelope,
    ProfileId,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Carrier {
    Gf2mElement,
    Gf2mWide,
}

/// The reduction polynomial `x^8 + x^4 + x^3 + x + 1`, low eight bits.
const POLY_11B: u8 = 0x1b;

/// The reduction polynomial `x^8 + x^4 + x^3 + x^2 + 1`, low eight bits.
const POLY_11D: u8 = 0x1d;

const CLASSICAL_CHECK_ORDER: usize = 96;

const SWEEP_POLYNOMIALS: [u8; 2] = [POLY_11B, POLY_11D];

fn seeded_bytes(seed: u64, count: usize) -> Vec<u8> {
    let mut state = seed;
    (0..count)
        .map(|_| gf2_core::rng::splitmix64(&mut state) as u8)
        .collect()
}

fn element_field(reduction_low: u8) -> Gf2mField {
    Gf2mField::new(8, 0x100 | u64::from(reduction_low))
}

/// A `rows × cols` runtime-context matrix over `bytes` in row-major order.
fn element_matrix(
    field: &Gf2mField,
    rows: usize,
    cols: usize,
    bytes: &[u8],
) -> FieldMatrix<Gf2mElement> {
    let mut matrix = FieldMatrix::new(rows, cols, field.element(0));
    for i in 0..rows {
        for j in 0..cols {
            matrix.set(i, j, field.element(u64::from(bytes[i * cols + j])));
        }
    }
    matrix
}

fn wide_matrix<Cfg: Gf2mWideConfig<1>>(
    rows: usize,
    cols: usize,
    bytes: &[u8],
) -> FieldMatrix<Gf2mWide<1, Cfg>> {
    let mut matrix = FieldMatrix::new(rows, cols, Gf2mWide::<1, Cfg>::from_u64(0));
    for i in 0..rows {
        for j in 0..cols {
            matrix.set(
                i,
                j,
                Gf2mWide::<1, Cfg>::from_u64(u64::from(bytes[i * cols + j])),
            );
        }
    }
    matrix
}

/// Seven adjacent pairs on identical operands. Alternating the first arm
/// shares cache-order effects; setup and route assertions precede timing.
fn time_probe_pair<T>(
    cell: &str,
    output_cells: usize,
    routes: &[&str; 2],
    settings: [bool; 2],
    prepare: impl Fn() -> T,
    mut run: impl FnMut(usize, T),
) {
    let mut samples = [Vec::new(), Vec::new()];
    for pair in 0..7 {
        for arm in [pair % 2, 1 - pair % 2] {
            with_gf256_classical_for_test(settings[arm], || {
                let inputs: [T; 3] = std::array::from_fn(|_| prepare());
                let start = std::time::Instant::now();
                for input in inputs {
                    run(arm, input);
                }
                samples[arm].push(start.elapsed().as_secs_f64() * 1e9 / (3 * output_cells) as f64);
            });
        }
    }
    write_probe_samples(std::io::stdout().lock(), cell, routes, settings, &samples).unwrap();
}

fn write_probe_samples(
    mut output: impl std::io::Write,
    cell: &str,
    routes: &[&str; 2],
    settings: [bool; 2],
    samples: &[Vec<f64>; 2],
) -> std::io::Result<()> {
    for (pair, (&first, &second)) in samples[0].iter().zip(&samples[1]).enumerate() {
        let values = [first, second];
        for (position, arm) in [pair % 2, 1 - pair % 2].into_iter().enumerate() {
            writeln!(
                output,
                "sample=raw {cell} pair={pair} position={position} arm={arm} classical={} route={} ns_per_output_cell={}",
                settings[arm], routes[arm], values[arm]
            )?;
        }
    }
    for (i, samples) in samples.iter().enumerate() {
        let summary = tuning_campaign_support::statistics::empirical_summary(samples).unwrap();
        writeln!(
            output,
            "{cell} arm={i} classical={} route={} ns_per_output_cell={:.3} iqr=[{:.3},{:.3}]",
            settings[i], routes[i], summary.median, summary.iqr_low, summary.iqr_high
        )?;
    }
    Ok(())
}

fn check_probe_consumers<F: FiniteField>(
    n: usize,
    cols: usize,
    poly: u8,
    carrier: Carrier,
    host: Option<&str>,
    matrix: impl Fn(usize, usize, &[u8]) -> FieldMatrix<F>,
) {
    // Start with a unit upper triangle, then add each completed row to the
    // next. Both triangular factors participate and the result is invertible.
    let mut left = seeded_bytes(0x9eed_0011, n * n);
    for i in 0..n {
        left[i * n..i * n + i].fill(0);
        left[i * n + i] = 1;
        if i > 0 {
            for j in 0..n {
                left[i * n + j] ^= left[(i - 1) * n + j];
            }
        }
    }
    let x = seeded_bytes(0x9eed_0012, n * cols);
    let a = matrix(n, n, &left);
    let x = matrix(n, cols, &x);
    let b = with_gf256_classical_for_test(false, || gemm(&a, &x));
    let factors = with_gf256_classical_for_test(false, || a.clone().ple());
    assert_eq!(factors.rank(), n);
    let active = tuning::active();
    let triangular = active.triangular();
    let single_rhs_selectors = [usize::MAX, 0].map(|min_dim| {
        tuning::TriangularSelectors::try_new(
            min_dim,
            triangular.trsm_panel_rows(),
            triangular.base_case_max_dim(),
        )
        .unwrap()
    });
    let mut ple_routes = [None; 2];
    let mut fused_routes = [GemmAxpyRoute::PerCell; 2];
    let mut solve_panels = [None; 2];
    for enabled in [false, true] {
        with_gf256_classical_for_test(enabled, || {
            let cap =
                a.get(0, 0)
                    .gemm_capability_for(gf2_core::reference::Routes::AUTOMATIC, n, n, cols);
            assert!(!cap.panels);
            assert_eq!(cap.lane_width, 1);
            assert_eq!(cap.classical, enabled);
            reset_last_gemm_axpy_dispatch_route();
            let mut out = x.clone();
            run_gemm_axpy_dispatch_for_test(&a, &x, &mut out);
            assert_eq!(out, b);
            let route = if enabled {
                gemm_axpy_route(n, n, cols)
            } else {
                GemmAxpyRoute::PerCell
            };
            assert_eq!(last_gemm_axpy_dispatch_route(), Some(route));
            if route == GemmAxpyRoute::WholeGemm {
                assert_eq!(last_gf256_table_lane(), GF256_TABLE_LANE);
            }
            fused_routes[usize::from(enabled)] = route;
            take_last_gf256_gemm_route();
            assert_eq!(a.clone().ple(), factors);
            let ple_route = take_last_gf256_gemm_route();
            if n == CLASSICAL_CHECK_ORDER {
                assert_eq!(
                    ple_route.is_some(),
                    enabled,
                    "{carrier:?} polynomial {poly:#x}, {n} rows, {cols} RHS columns"
                );
            }
            ple_routes[usize::from(enabled)] = ple_route;
            reset_last_effective_trsm_panel_rows();
            assert_eq!(a.solve_batch(&b).as_ref(), Some(&x));
            let blocked = enabled
                && trsm_route(n) == TrsmRoute::Blocked
                && (carrier == Carrier::Gf2mWide || cols > 1);
            let panel = last_effective_trsm_panel_rows();
            assert_eq!(panel.is_some(), blocked);
            for observe in [true, false] {
                reset_last_effective_trsm_panel_rows();
                let solution = factors.solve_batch_with_selectors_for_test(&b, triangular, observe);
                assert_eq!(solution.as_ref(), Some(&x));
                assert_eq!(
                    last_effective_trsm_panel_rows(),
                    if observe { panel } else { None }
                );
            }
            solve_panels[usize::from(enabled)] = panel;
            out = x.clone();
            run_gemm_axpy_quiet_for_test(&a, &x, &mut out);
            assert_eq!(out, b);
            assert_eq!(a.solve_batch_quiet_for_test(&b).as_ref(), Some(&x));
        });
    }
    let single_rhs = cols == 1 && trsm_route(n) == TrsmRoute::Blocked;
    if single_rhs {
        for (arm, selectors) in single_rhs_selectors.iter().enumerate() {
            reset_last_effective_trsm_panel_rows();
            let solution = with_gf256_classical_for_test(true, || {
                factors.solve_batch_with_selectors_for_test(&b, selectors, true)
            });
            assert_eq!(last_effective_trsm_panel_rows().is_some(), arm == 1);
            assert_eq!(solution.as_ref(), Some(&x));
        }
    }
    if let Some(host) = host {
        let fused_routes = fused_routes.map(|route| match route {
            GemmAxpyRoute::PerCell => "per-cell",
            GemmAxpyRoute::WholeGemm => "classical-byte-product",
        });
        let ple_routes = ple_routes.map(|route| match route {
            Some(Gf256GemmRoute::Vector) => "vector-byte-product",
            Some(Gf256GemmRoute::Scalar) => "scalar-byte-product",
            Some(Gf256GemmRoute::PaddedVector) => "padded-byte-product",
            Some(Gf256GemmRoute::Karatsuba) => "bit-sliced-karatsuba",
            None => "no-byte-product",
        });
        let solve_routes = solve_panels.map(|panel| match panel {
            Some(rows) if n > rows => "multi-panel",
            Some(_) => "single-panel-recursive",
            None => "recursive",
        });
        let cell = format!(
            "host={host} field={carrier:?} poly={:#05x} n={n} rhs={cols}",
            0x100 | u16::from(poly)
        );
        time_probe_pair(
            &format!("{cell} consumer=fused"),
            n * cols,
            &fused_routes,
            [false, true],
            || x.clone(),
            |_, mut out| {
                run_gemm_axpy_quiet_for_test(&a, &x, &mut out);
                std::hint::black_box(out);
            },
        );
        time_probe_pair(
            &format!("{cell} consumer=ple route_scope=byte_product"),
            n * n,
            &ple_routes,
            [false, true],
            || a.clone(),
            |_, input| {
                std::hint::black_box(input.ple_quiet_for_test());
            },
        );
        time_probe_pair(
            &format!("{cell} consumer=solve_batch_including_ple route_scope=trsm"),
            n * cols,
            &solve_routes,
            [false, true],
            || (),
            |_, _| {
                std::hint::black_box(a.solve_batch_quiet_for_test(&b).unwrap());
            },
        );
        time_probe_pair(
            &format!("{cell} consumer=prefactored_solve_batch"),
            n * cols,
            &solve_routes,
            [false, true],
            || (),
            |_, ()| {
                std::hint::black_box(
                    factors
                        .solve_batch_with_selectors_for_test(&b, triangular, false)
                        .unwrap(),
                );
            },
        );
        if single_rhs {
            time_probe_pair(
                &format!("{cell} consumer=prefactored_solve_batch_single_rhs_policy"),
                n,
                &["forced-recursive", "forced-multi-panel"],
                [true, true],
                || (),
                |arm, ()| {
                    let selectors = &single_rhs_selectors[arm];
                    std::hint::black_box(
                        factors
                            .solve_batch_with_selectors_for_test(&b, selectors, false)
                            .unwrap(),
                    );
                },
            );
        }
    }
}

fn main() {
    let host = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [check] if check == "--check" => None,
        [window, host]
            if window == "--window" && std::env::var("GF2_BENCH_WINDOW").as_deref() == Ok("1") =>
        {
            Some(host.clone())
        }
        _ => panic!("expected --check or a benchmark-window invocation with --window HOST"),
    };
    // Send the check order through a recursive split with a classical Schur update.
    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.extension_field = selectors.extension_field.with_log_table_bytes(1);
    let panel_width = CLASSICAL_CHECK_ORDER / 2;
    selectors.ple = PleSelectors::try_new(
        Some(panel_width),
        selectors.ple.blocked_back_sub_min_dim(),
        selectors.ple.scalar_base_max_cols(),
        panel_width,
        selectors.ple.panel_u16_lane_max_cols(),
    )
    .unwrap();
    let profile = ProfileId::parse("gf256-classical-probe").unwrap();
    let envelope = PreparedEnvelope::compiled(
        profile.clone(),
        CompiledProfileProvenance {
            artifact_id: profile,
        },
    )
    .insert(CoreTuning::from_selectors(selectors))
    .unwrap()
    .build()
    .unwrap();
    tuning::install(envelope).unwrap();
    let active = tuning::active();
    let panel = active.triangular().trsm_panel_rows();
    assert_eq!(gemm_axpy_route(16, 16, 16), GemmAxpyRoute::WholeGemm);
    assert_eq!(trsm_route(CLASSICAL_CHECK_ORDER), TrsmRoute::Blocked);
    assert!(panel < CLASSICAL_CHECK_ORDER);
    // At 96×1 the full-rank PLE's 48³ trailing product admits the
    // classical route. Only the prefactored lower/upper solves isolate TRSM.
    assert_eq!(
        gemm_axpy_route(panel_width, panel_width, panel_width),
        GemmAxpyRoute::WholeGemm
    );
    assert_eq!(
        gemm_axpy_route(panel_width, panel_width, 1),
        GemmAxpyRoute::PerCell
    );
    assert_eq!(
        gemm_axpy_route(CLASSICAL_CHECK_ORDER - panel, panel, 1),
        GemmAxpyRoute::PerCell
    );
    if host.is_some() {
        assert!(
            element_field(POLY_11B)
                .element(1)
                .gemm_capability_for(gf2_core::reference::Routes::AUTOMATIC, 0, 0, 0)
                .classical,
            "the candidate requires a vector byte-product backend"
        );
        println!(
            "mode=window backend_classical={} panel_rows={panel} trsm_min_dim={} fused_min_volume={} packed_log_table_bytes={} ple_panel_width={panel_width} coefficient_panels=false matrix_witnesses=quiet gf256_lane_witness=thread_local",
            element_field(POLY_11B).element(1).gemm_capability_for(gf2_core::reference::Routes::AUTOMATIC,0,0,0).classical,
            active.triangular().trsm_blocked_min_dim(),
            active.gemm().axpy_fast_path_min_volume(),
            active.extension_field().log_table_bytes()
        );
    }
    for (n, cols) in [
        (12, 12),
        (16, 16),
        (32, 16),
        (64, 16),
        (CLASSICAL_CHECK_ORDER, 1),
        (CLASSICAL_CHECK_ORDER, 16),
        (128, 32),
    ] {
        for poly in SWEEP_POLYNOMIALS {
            let field = element_field(poly);
            check_probe_consumers(
                n,
                cols,
                poly,
                Carrier::Gf2mElement,
                host.as_deref(),
                |r, c, b| element_matrix(&field, r, c, b),
            );
        }
        check_probe_consumers(
            n,
            cols,
            POLY_11B,
            Carrier::Gf2mWide,
            host.as_deref(),
            wide_matrix::<Poly11b>,
        );
        check_probe_consumers(
            n,
            cols,
            POLY_11D,
            Carrier::Gf2mWide,
            host.as_deref(),
            wide_matrix::<Poly11d>,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::write_probe_samples;

    #[test]
    fn raw_pairs_reproduce_the_emitted_summaries() {
        let samples = [
            vec![8.125, 1.125, 64.125, 2.125, 32.125, 4.125, 16.125],
            vec![17.25, 5.25, 33.25, 3.25, 65.25, 2.25, 9.25],
        ];
        let mut bytes = Vec::new();
        write_probe_samples(
            &mut bytes,
            "synthetic",
            &["first", "second"],
            [false, true],
            &samples,
        )
        .unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        let mut lines = text.lines();
        let mut emitted = [Vec::new(), Vec::new()];
        for pair in 0..7 {
            for position in 0..2 {
                let arm = (pair + position) % 2;
                let raw = lines.next().unwrap();
                assert!(raw.starts_with(&format!(
                    "sample=raw synthetic pair={pair} position={position} arm={arm} "
                )));
                let (_, value) = raw.rsplit_once("ns_per_output_cell=").unwrap();
                let value: f64 = value.parse().unwrap();
                assert_eq!(value.to_bits(), samples[arm][pair].to_bits());
                emitted[arm].push(value);
            }
        }
        for (arm, values) in emitted.iter_mut().enumerate() {
            // With seven samples, nearest-rank quartiles and median are the
            // second, fourth and sixth sorted observations.
            values.sort_by(f64::total_cmp);
            let summary = lines.next().unwrap();
            assert!(summary.starts_with(&format!("synthetic arm={arm} ")));
            assert!(summary.ends_with(&format!(
                "ns_per_output_cell={:.3} iqr=[{:.3},{:.3}]",
                values[3], values[1], values[5]
            )));
        }
        assert!(lines.next().is_none());
    }
}
