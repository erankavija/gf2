// Seeded FFLAS reference harness; smoke mode checks polynomial identities.

#include <algorithm>
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <iostream>
#include <random>
#include <string>
#include <type_traits>
#include <utility>
#include <vector>

#include <givaro/modular.h>
#include <givaro/modular-balanced.h>
#include <givaro/givpoly1.h>
#include <fflas-ffpack/fflas/fflas.h>
#include <fflas-ffpack/ffpack/ffpack.h>

#include "dense_cell_args.h"
#include "rect_gemm.h"
#include "seed_helpers.h"

namespace {

// ----- determinism helpers -----------------------------------------------
//
// SplitMix64 + tag-keyed seed derivation are factored into the shared C
// header `seed_helpers.h` so the C and C++ harnesses can never drift.
// We expose thin C++-flavoured wrappers (pass-by-reference on the state
// argument) for ergonomic call-sites elsewhere in this file.

static inline uint64_t splitmix64(uint64_t& state) {
    return gf2_bench_splitmix64(&state);
}

static inline uint64_t derive_seed(uint64_t master,
                                   const char* tag,
                                   uint64_t op_idx,
                                   uint64_t size_idx,
                                   uint64_t regime_idx) {
    return gf2_bench_derive_seed(master, tag, op_idx, size_idx, regime_idx);
}

// Time-cap for any single benchmark cell. Larger sizes (n=4096) are
// guarded behind this so a slow host degrades gracefully instead of
// stalling the harness for minutes. Wall-clock budget is conservative —
// at -O3 -march=native a modern host should clear n=4096 fgemm in well
// under 30 s for every reference field we ship.
static const uint64_t kCellBudgetNs = reference_cell_budget_ns();

// CSV row emitter. Throughput is in "useful operations per second"; for
// dense linear algebra we report 2*m*k*n / wall_ns scaled to 1e9, which
// is the conventional GF(p) "GFOps/s" yardstick. For factorizations we
// use n^3 as the dominant-term op count; for charpoly, we use n^3 too.
static void emit_csv(const char* lib,
                     const char* op,
                     const char* field,
                     size_t m, size_t k, size_t n,
                     const char* rank_regime,
                     uint64_t seed,
                     uint64_t wall_ns,
                     double throughput_ops) {
    std::printf("%s,%s,%s,%zu,%zu,%zu,%s,%llu,%llu,%.6e\n",
                lib, op, field, m, k, n, rank_regime,
                static_cast<unsigned long long>(seed),
                static_cast<unsigned long long>(wall_ns),
                throughput_ops);
    std::fflush(stdout);
}

// Stderr warning emitter for early-exit cases (cell budget exceeded).
// The CSV row is still emitted with whatever measurement we did manage
// to take so downstream tooling sees an entry; readers must consult
// stderr for the early-exit annotation.
static void warn_early_exit(const char* op,
                            const char* field,
                            size_t n,
                            const char* regime,
                            uint64_t observed_ns) {
    std::fprintf(stderr,
                 "[fflas_bench] WARN early_exit op=%s field=%s n=%zu "
                 "regime=%s observed=%llu_ns budget=%llu_ns\n",
                 op, field, n, regime,
                 static_cast<unsigned long long>(observed_ns),
                 static_cast<unsigned long long>(kCellBudgetNs));
}

// Convenience: chrono → ns counter.
static uint64_t monotonic_ns() {
    auto t = std::chrono::steady_clock::now().time_since_epoch();
    return static_cast<uint64_t>(
        std::chrono::duration_cast<std::chrono::nanoseconds>(t).count());
}

// ----- matrix generators -------------------------------------------------

// Fill an array with deterministic random elements drawn from a Field's
// canonical [0, p) range. The RNG state is a SplitMix64 keyed by `seed`.
template <typename Field>
static void fill_uniform(const Field& F,
                         typename Field::Element_ptr A,
                         size_t len,
                         uint64_t seed) {
    uint64_t st = seed;
    typename Field::Residu_t card = F.cardinality();
    for (size_t i = 0; i < len; ++i) {
        uint64_t r = splitmix64(st);
        // Reduce into the field's canonical range. card is small enough
        // that a simple modular reduction is bias-free at this resolution.
        typename Field::Element x;
        F.init(x, static_cast<int64_t>(r % static_cast<uint64_t>(card)));
        A[i] = x;
    }
}

// Make a matrix with rank exactly `rank` (rank-deficient when rank < n)
// by sampling two random rank-`rank` factors and multiplying them.
//
// A = L * R   with L: m×rank, R: rank×n, both uniform.
template <typename Field>
static void fill_rank_deficient(const Field& F,
                                typename Field::Element_ptr A,
                                size_t m, size_t n, size_t rank,
                                uint64_t seed) {
    typename Field::Element_ptr L = FFLAS::fflas_new(F, m * rank);
    typename Field::Element_ptr R = FFLAS::fflas_new(F, rank * n);
    fill_uniform(F, L, m * rank, seed ^ 0xA5A5A5A5A5A5A5A5ULL);
    fill_uniform(F, R, rank * n, seed ^ 0x5A5A5A5A5A5A5A5AULL);
    FFLAS::fgemm(F, FFLAS::FflasNoTrans, FFLAS::FflasNoTrans,
                 m, n, rank,
                 F.one,
                 L, rank,
                 R, n,
                 F.zero,
                 A, n);
    FFLAS::fflas_delete(L);
    FFLAS::fflas_delete(R);
}

// ----- per-operation timers ----------------------------------------------

enum class RectProduct { Auto, AutoUninitialized, Classical, Parallel, Winograd, IntegerGemm };

template <typename Field>
static void rect_multiply(const Field& F, GemmCell cell, typename Field::ConstElement_ptr A,
                         typename Field::ConstElement_ptr B, typename Field::Element_ptr C,
                         RectProduct product, int depth) {
    const size_t m = cell.m, k = cell.k, n = cell.n;
    auto gemm = [&](auto&& helper) {
        FFLAS::fgemm(F, FFLAS::FflasNoTrans, FFLAS::FflasNoTrans,
                     m, n, k, F.one, A, k, B, n, F.zero, C, n, helper);
    };
    using Mode = typename FFLAS::ModeTraits<Field>::value;
    if (product == RectProduct::Classical) {
        if constexpr (std::is_same_v<Mode, FFLAS::ModeCategories::DelayedTag>) {
            FFLAS::MMHelper<Field, FFLAS::MMHelperAlgo::Classic, FFLAS::ModeCategories::LazyTag> helper(F, 0);
            gemm(helper);
            FFLAS::freduce(F, m * n, C, 1);
        } else {
            FFLAS::MMHelper<Field, FFLAS::MMHelperAlgo::Classic, FFLAS::ModeCategories::DefaultTag> helper(F, 0);
            gemm(helper);
        }
    } else if (product == RectProduct::Parallel) {
        gemm(FFLAS::ParSeqHelper::Parallel<>(1));
    } else if (product == RectProduct::Winograd) {
        if constexpr (std::is_floating_point_v<typename Field::Element>) {
            // The regular reduced qualification shape may take fewer levels.
            const size_t smallest = std::min({m, k, n});
            while ((size_t(1) << depth) > smallest) --depth;
            FFLAS::MMHelper<Field, FFLAS::MMHelperAlgo::Winograd> helper(F, depth);
            gemm(helper);
        }
    } else if (product == RectProduct::IntegerGemm) {
        if constexpr (std::is_same_v<typename Field::Element, int64_t>) {
            const Givaro::ZRing<int64_t> integers;
            FFLAS::MMHelper<Givaro::ZRing<int64_t>, FFLAS::MMHelperAlgo::Classic> helper(integers, 0);
            FFLAS::fgemm(integers, FFLAS::FflasNoTrans, FFLAS::FflasNoTrans,
                         m, n, k, 1, A, k, B, n, 0, C, n, helper);
            FFLAS::freduce(F, m * n, C, 1);
        }
    } else {
        FFLAS::fgemm(F, FFLAS::FflasNoTrans, FFLAS::FflasNoTrans,
                     m, n, k, F.one, A, k, B, n, F.zero, C, n);
    }
}

template <typename Field>
static void bench_fgemm(const Field& F, const char* field_label,
                        GemmCell cell, int warmup, int iters,
                        bool paired = false, bool dump = false,
                        RectProduct product = RectProduct::Auto, int depth = 0) {
    const size_t m = cell.m, k = cell.k, n = cell.n;
    auto A = FFLAS::fflas_new(F, m * k);
    auto B = FFLAS::fflas_new(F, k * n);
    fill_uniform(F, A, m * k, cell.seed_a);
    fill_uniform(F, B, k * n, cell.seed_b);

    auto allocate_output = [&]() {
        auto C = FFLAS::fflas_new(F, m * n);
        if (product != RectProduct::AutoUninitialized) FFLAS::fzero(F, m * n, C, 1);
        return C;
    };
    auto multiply = [&](auto C) { rect_multiply(F, cell, A, B, C, product, depth); };
    if (dump) {
        auto C = allocate_output();
        multiply(C);
        for (const auto& matrix : {std::make_pair(A, m * k),
                                   std::make_pair(B, k * n),
                                   std::make_pair(C, m * n)}) {
            for (size_t i = 0; i < matrix.second; ++i) {
                const auto p = static_cast<int64_t>(F.cardinality());
                const auto value = static_cast<int64_t>(matrix.first[i]);
                rect_gemm_print_residue(value < 0 ? value + p : value, i == 0);
            }
            std::puts("");
        }
        FFLAS::fflas_delete(A);
        FFLAS::fflas_delete(B);
        FFLAS::fflas_delete(C);
        return;
    }

    // The paired cell includes output allocation and release like gf2's
    // owning gemm. The existing square sweep reuses its output buffer.
    auto reusable = paired ? nullptr : allocate_output();
    auto run_once = [&]() {
        auto C = paired ? allocate_output() : reusable;
        multiply(C);
        if (paired) FFLAS::fflas_delete(C);
    };
    for (int i = 0; i < warmup; ++i) run_once();

    uint64_t total_ns = 0;
    int actual_iters = 0;
    for (int i = 0; i < iters; ++i) {
        uint64_t t0 = monotonic_ns();
        run_once();
        total_ns += monotonic_ns() - t0;
        ++actual_iters;
        if (total_ns >= kCellBudgetNs) break;
    }
    uint64_t mean_ns = total_ns / static_cast<uint64_t>(actual_iters);
    double tput = (2.0 * static_cast<double>(m) * static_cast<double>(k)
                   * static_cast<double>(n))
                  / (static_cast<double>(mean_ns) * 1.0e-9);

    const char* regime = paired ? "uniform_rect_owned" : "uniform";
    if (total_ns >= kCellBudgetNs) {
        warn_early_exit("fgemm", field_label, n, regime, total_ns);
    }
    emit_csv("fflas-ffpack", "fgemm", field_label, m, k, n,
             regime, cell.seed_a, mean_ns, tput);

    FFLAS::fflas_delete(A);
    FFLAS::fflas_delete(B);
    if (reusable) FFLAS::fflas_delete(reusable);
}

template <typename Field>
static void bench_pluq(const Field& F,
                       const char* field_label,
                       size_t n,
                       const char* regime,
                       uint64_t seed,
                       int warmup, int iters) {
    size_t rank_target = (std::strcmp(regime, "deficient") == 0) ? n / 2 : n;

    typename Field::Element_ptr A0 = FFLAS::fflas_new(F, n * n);
    typename Field::Element_ptr A  = FFLAS::fflas_new(F, n * n);
    if (rank_target == n) {
        fill_uniform(F, A0, n * n, seed);
    } else {
        fill_rank_deficient(F, A0, n, n, rank_target, seed);
    }

    std::vector<size_t> P(n), Q(n);

    auto run_once = [&]() {
        FFLAS::fassign(F, n, n, A0, n, A, n);
        for (size_t i = 0; i < n; ++i) { P[i] = 0; Q[i] = 0; }
        FFPACK::PLUQ(F, FFLAS::FflasNonUnit, n, n, A, n, P.data(), Q.data());
    };

    for (int i = 0; i < warmup; ++i) run_once();

    uint64_t total_ns = 0;
    int actual_iters = 0;
    bool early_exit = false;
    for (int i = 0; i < iters; ++i) {
        uint64_t t0 = monotonic_ns();
        run_once();
        total_ns += monotonic_ns() - t0;
        ++actual_iters;
        if (total_ns >= kCellBudgetNs) {
            early_exit = true;
            break;
        }
    }
    uint64_t mean_ns = total_ns / static_cast<uint64_t>(actual_iters);
    // Conventional op count: 2/3 n^3 for full-rank PLUQ; we report the
    // dominant n^3 term so the throughput column is comparable across
    // operations.
    double tput = (static_cast<double>(n) * static_cast<double>(n)
                   * static_cast<double>(n))
                  / (static_cast<double>(mean_ns) * 1.0e-9);

    if (early_exit) {
        warn_early_exit("pluq", field_label, n, regime, total_ns);
    }
    emit_csv("fflas-ffpack", "pluq", field_label, n, n, n,
             regime, seed, mean_ns, tput);

    FFLAS::fflas_delete(A0);
    FFLAS::fflas_delete(A);
}

template <typename Field>
static void bench_echelon(const Field& F,
                          const char* field_label,
                          size_t n,
                          const char* regime,
                          uint64_t seed,
                          int warmup, int iters) {
    size_t rank_target = (std::strcmp(regime, "deficient") == 0) ? n / 2 : n;

    typename Field::Element_ptr A0 = FFLAS::fflas_new(F, n * n);
    typename Field::Element_ptr A  = FFLAS::fflas_new(F, n * n);
    if (rank_target == n) {
        fill_uniform(F, A0, n * n, seed);
    } else {
        fill_rank_deficient(F, A0, n, n, rank_target, seed);
    }

    std::vector<size_t> P(n), Q(n);

    auto run_once = [&]() {
        FFLAS::fassign(F, n, n, A0, n, A, n);
        for (size_t i = 0; i < n; ++i) { P[i] = 0; Q[i] = 0; }
        // RowEchelonForm reduces (in place) and writes the rank into the
        // returned size_t. We discard the rank — the timer is what we
        // care about. transform=true so it matches fflas-ffpack's
        // canonical "echelon" benchmark surface.
        (void)FFPACK::RowEchelonForm(F, n, n, A, n, P.data(), Q.data(),
                                     /*transform=*/true);
    };

    for (int i = 0; i < warmup; ++i) run_once();

    uint64_t total_ns = 0;
    int actual_iters = 0;
    bool early_exit = false;
    for (int i = 0; i < iters; ++i) {
        uint64_t t0 = monotonic_ns();
        run_once();
        total_ns += monotonic_ns() - t0;
        ++actual_iters;
        if (total_ns >= kCellBudgetNs) {
            early_exit = true;
            break;
        }
    }
    uint64_t mean_ns = total_ns / static_cast<uint64_t>(actual_iters);
    double tput = (static_cast<double>(n) * static_cast<double>(n)
                   * static_cast<double>(n))
                  / (static_cast<double>(mean_ns) * 1.0e-9);

    if (early_exit) {
        warn_early_exit("echelon", field_label, n, regime, total_ns);
    }
    emit_csv("fflas-ffpack", "echelon", field_label, n, n, n,
             regime, seed, mean_ns, tput);

    FFLAS::fflas_delete(A0);
    FFLAS::fflas_delete(A);
}

template <typename Field>
static void bench_invert(const Field& F,
                         const char* field_label,
                         size_t n,
                         const char* regime,
                         uint64_t seed,
                         int warmup, int iters) {
    // In the `uniform` regime we sample i.i.d. — over a finite field,
    // a random n×n matrix is invertible with probability ~1, so we
    // accept the negligible singularity risk.
    //
    // In the `deficient` regime we deliberately generate a rank=n/2
    // matrix as L·R. Invert is *expected* to report nullity > 0 here;
    // we still time the call (the cost of detecting singularity is
    // dominated by the same PLUQ pass that would compute the inverse).
    // The CSV column documents the regime so consumers know not to
    // compare the two cells naively.
    const size_t rank_target = (std::strcmp(regime, "deficient") == 0)
                                   ? n / 2 : n;

    typename Field::Element_ptr A0   = FFLAS::fflas_new(F, n * n);
    typename Field::Element_ptr A    = FFLAS::fflas_new(F, n * n);
    typename Field::Element_ptr Ainv = FFLAS::fflas_new(F, n * n);
    if (rank_target == n) {
        fill_uniform(F, A0, n * n, seed);
    } else {
        fill_rank_deficient(F, A0, n, n, rank_target, seed);
    }

    int nullity = 0;

    auto run_once = [&]() {
        FFLAS::fassign(F, n, n, A0, n, A, n);
        nullity = 0;
        FFPACK::Invert(F, n, A, n, Ainv, n, nullity);
    };

    for (int i = 0; i < warmup; ++i) run_once();

    uint64_t total_ns = 0;
    int actual_iters = 0;
    bool early_exit = false;
    for (int i = 0; i < iters; ++i) {
        uint64_t t0 = monotonic_ns();
        run_once();
        total_ns += monotonic_ns() - t0;
        ++actual_iters;
        if (total_ns >= kCellBudgetNs) {
            early_exit = true;
            break;
        }
    }
    uint64_t mean_ns = total_ns / static_cast<uint64_t>(actual_iters);
    double tput = (static_cast<double>(n) * static_cast<double>(n)
                   * static_cast<double>(n))
                  / (static_cast<double>(mean_ns) * 1.0e-9);

    if (early_exit) {
        warn_early_exit("invert", field_label, n, regime, total_ns);
    }
    if (rank_target != n && nullity == 0) {
        // Sanity check: a deliberately rank-deficient input must report
        // nullity > 0 from FFPACK::Invert. Stash a stderr breadcrumb so
        // a corrupt run is auditable.
        std::fprintf(stderr,
                     "[fflas_bench] WARN deficient invert reported "
                     "nullity=0 (expected >0) field=%s n=%zu\n",
                     field_label, n);
    }
    emit_csv("fflas-ffpack", "invert", field_label, n, n, n,
             regime, seed, mean_ns, tput);

    FFLAS::fflas_delete(A0);
    FFLAS::fflas_delete(A);
    FFLAS::fflas_delete(Ainv);
}

template <typename Field>
static void bench_solve(const Field& F,
                        const char* field_label,
                        size_t n,
                        const char* regime,
                        uint64_t seed,
                        int warmup, int iters) {
    // The legacy deficient case times singularity detection. In the pinned
    // FFPACK implementation Solve returns x without writing a solution.
    const size_t rank_target = (std::strcmp(regime, "deficient") == 0)
                                   ? n / 2 : n;

    typename Field::Element_ptr A0 = FFLAS::fflas_new(F, n * n);
    typename Field::Element_ptr A  = FFLAS::fflas_new(F, n * n);
    typename Field::Element_ptr B  = FFLAS::fflas_new(F, n);
    typename Field::Element_ptr x  = FFLAS::fflas_new(F, n);
    if (rank_target == n) {
        fill_uniform(F, A0, n * n, seed);
    } else {
        fill_rank_deficient(F, A0, n, n, rank_target, seed);
    }
    fill_uniform(F, B,  n,     seed ^ 0xDEADBEEFCAFEBABEULL);

    auto run_once = [&]() {
        // Solve consumes A in place (overwrites with PLUQ factors) and
        // writes the solution into x; B is read-only. We restore A from
        // A0 each iteration so every measurement runs against the same
        // input matrix. Solve(F, M, A, lda, x, incx, B, incb) is the
        // canonical signature exercised by fflas-ffpack's test-solve.C.
        FFLAS::fassign(F, n, n, A0, n, A, n);
        FFPACK::Solve(F, n, A, n, x, 1,
                      static_cast<typename Field::ConstElement_ptr>(B), 1);
    };

    for (int i = 0; i < warmup; ++i) run_once();

    uint64_t total_ns = 0;
    int actual_iters = 0;
    bool early_exit = false;
    for (int i = 0; i < iters; ++i) {
        uint64_t t0 = monotonic_ns();
        run_once();
        total_ns += monotonic_ns() - t0;
        ++actual_iters;
        if (total_ns >= kCellBudgetNs) {
            early_exit = true;
            break;
        }
    }
    uint64_t mean_ns = total_ns / static_cast<uint64_t>(actual_iters);
    double tput = (static_cast<double>(n) * static_cast<double>(n)
                   * static_cast<double>(n))
                  / (static_cast<double>(mean_ns) * 1.0e-9);

    if (early_exit) {
        warn_early_exit("solve", field_label, n, regime, total_ns);
    }
    emit_csv("fflas-ffpack", "solve", field_label, n, n, n,
             regime, seed, mean_ns, tput);

    FFLAS::fflas_delete(A0);
    FFLAS::fflas_delete(A);
    FFLAS::fflas_delete(B);
    FFLAS::fflas_delete(x);
}

template <typename Field>
static void dump_dense(const Field& F, const typename Field::Element* entries, size_t count) {
    const auto p = static_cast<int64_t>(F.cardinality());
    for (size_t i = 0; i < count; ++i) {
        const auto value = static_cast<int64_t>(entries[i]);
        rect_gemm_print_residue(value < 0 ? value + p : value, i == 0);
    }
    std::puts("");
}

template <typename Field>
static void bench_charpoly(const Field& F,
                           const char* field_label,
                           size_t n,
                           uint64_t seed,
                           int warmup, int iters, bool dense_cell_mode = false, bool dump = false) {
    typename Field::Element_ptr A0 = FFLAS::fflas_new(F, n * n);
    typename Field::Element_ptr A  = FFLAS::fflas_new(F, n * n);
    fill_uniform(F, A0, n * n, seed);

    using PolRing = Givaro::Poly1Dom<Field>;
    using Polynomial = typename PolRing::Element;
    PolRing R(F);
    // Seed Givaro's RandIter from the per-cell SplitMix64 state instead
    // of OS entropy so CharPoly's internal Las-Vegas / Schwartz-Zippel
    // randomness is reproducible across reruns. Without this seed the
    // reproducibility contract documented in benchmarks/README.md only
    // applies to the input matrix, not to CharPoly's iteration count or
    // wall-clock measurements.
    // Givaro reserves zero for a nondeterministic iterator seed.
    typename Field::RandIter G(F, dense_cell_mode && seed == 0 ? 1 : seed);

    auto run_once = [&]() {
        FFLAS::fassign(F, n, n, A0, n, A, n);
        Polynomial charp(n + 1);
        // FfpackAuto picks the algorithmic variant fflas-ffpack
        // considers best for the (field, n) pair — matches the
        // canonical test-charpoly.C usage.
        FFPACK::CharPoly(R, charp, n, A, n, G, FFPACK::FfpackAuto);
        if (dump) dump_dense(F, charp.data(), charp.size());
    };

    if (dump) {
        dump_dense(F, A0, n * n);
        run_once();
        FFLAS::fflas_delete(A0);
        FFLAS::fflas_delete(A);
        return;
    }
    for (int i = 0; i < warmup; ++i) run_once();

    uint64_t total_ns = 0;
    int actual_iters = 0;
    bool early_exit = false;
    for (int i = 0; i < iters; ++i) {
        uint64_t t0 = monotonic_ns();
        run_once();
        total_ns += monotonic_ns() - t0;
        ++actual_iters;
        if (total_ns >= kCellBudgetNs) {
            early_exit = true;
            break;
        }
    }
    uint64_t mean_ns = total_ns / static_cast<uint64_t>(actual_iters);
    double tput = (static_cast<double>(n) * static_cast<double>(n)
                   * static_cast<double>(n))
                  / (static_cast<double>(mean_ns) * 1.0e-9);

    if (early_exit) {
        warn_early_exit("charpoly", field_label, n, "uniform", total_ns);
    }
    emit_csv("fflas-ffpack", "charpoly", field_label, n, n, n,
             "uniform", seed, mean_ns, tput);

    FFLAS::fflas_delete(A0);
    FFLAS::fflas_delete(A);
}

// Alternative carriers use the same canonical inputs and report signed
// representatives as residues. Forced recursion is limited by all dimensions.
static const char* const rect_configs[] = {
    "auto", "classical", "parallel",
    "f32-uninitialized", "f32-winograd-1", "f32-winograd-2", "f32-winograd-3",
    "f32-winograd-4", "f32-winograd-5",
    "balanced-f32-auto", "balanced-f32-uninitialized", "balanced-f32-classical",
    "balanced-f32-parallel", "balanced-f32-winograd-1", "balanced-f32-winograd-2",
    "balanced-f32-winograd-3", "balanced-f32-winograd-4", "balanced-f32-winograd-5",
    "f64-auto", "f64-uninitialized", "f64-classical", "f64-parallel",
    "f64-winograd-1", "f64-winograd-2", "f64-winograd-3", "f64-winograd-4", "f64-winograd-5",
    "balanced-f64-auto", "balanced-f64-uninitialized", "balanced-f64-classical",
    "balanced-f64-parallel", "balanced-f64-winograd-1", "balanced-f64-winograd-2",
    "balanced-f64-winograd-3", "balanced-f64-winograd-4", "balanced-f64-winograd-5",
    "int64-auto", "int64-classical", "int64-parallel", "int64-igemm", "int32-classical",
};

template <typename Field>
static int run_rectangle(const Field& F, const char* label, RectGemm rect, int warmup, int iters) {
    auto run = [&](const auto& native, RectProduct product, int depth = 0) {
        bench_fgemm(native, label, rect.cell, warmup, iters, true, rect.dump, product, depth);
    };
    const int index = rect_gemm_config(&rect, rect_configs, sizeof(rect_configs) / sizeof(*rect_configs));
    if (index < 0 || (index >= 3 && rect.field != 251)) return 2;
    if (index < 3) {
        constexpr RectProduct products[] = {RectProduct::Auto, RectProduct::Classical, RectProduct::Parallel};
        run(F, products[index]);
        return 0;
    }

    const std::string name(rect_configs[index]);
    const auto depth_pos = name.find("-winograd-");
    int depth = 0;
    auto product = RectProduct::Auto;
    if (depth_pos != std::string::npos) {
        product = RectProduct::Winograd;
        depth = name.back() - '0';
    } else if (name.find("-uninitialized") != std::string::npos) {
        product = RectProduct::AutoUninitialized;
    } else if (name.find("-classical") != std::string::npos) {
        product = RectProduct::Classical;
    } else if (name.find("-parallel") != std::string::npos) {
        product = RectProduct::Parallel;
    } else if (name == "int64-igemm") {
        if (rect.cell.k > INT64_MAX / (250 * 250)) return 2;
        product = RectProduct::IntegerGemm;
    }
    if (name.rfind("balanced-f32-", 0) == 0)
        run(Givaro::ModularBalanced<float>(251), product, depth);
    else if (name.rfind("balanced-f64-", 0) == 0)
        run(Givaro::ModularBalanced<double>(251), product, depth);
    else if (name.rfind("f32-", 0) == 0)
        run(Givaro::Modular<float>(251), product, depth);
    else if (name.rfind("f64-", 0) == 0)
        run(Givaro::Modular<double>(251), product, depth);
    else if (name == "int32-classical")
        run(Givaro::Modular<int32_t>(251), product, depth);
    else
        run(Givaro::Modular<int64_t>(251), product, depth);
    return 0;
}

// ----- minpoly (issue 5dea7457) ------------------------------------------
//
// Times fflas-ffpack's MinPoly via the `MatVecMinPoly`-backed Krylov
// path (see `ffpack_minpoly.inl`). The polynomial returned is monic,
// in canonical [0,p) form for GF(p), with coefficients in ascending
// degree order and length `deg(minpoly)+1`.
//
// Conventional throughput op-count: `n^4` (LCM-merge sweep over n
// Krylov passes) — matches the README CSV-schema rationale.
template <typename Field>
static void bench_minpoly(const Field& F,
                          const char* field_label,
                          size_t n,
                          uint64_t seed,
                          int warmup, int iters) {
    typename Field::Element_ptr A0 = FFLAS::fflas_new(F, n * n);
    typename Field::Element_ptr A  = FFLAS::fflas_new(F, n * n);
    fill_uniform(F, A0, n * n, seed);

    using PolRing = Givaro::Poly1Dom<Field>;
    using Polynomial = typename PolRing::Element;
    PolRing R(F);
    // Same RandIter-seeding approach as bench_charpoly: derive the
    // randomness from the per-cell SplitMix64 stream so the wall-clock
    // measurement is reproducible. fflas-ffpack's MinPoly uses a
    // random non-zero starting vector for the Krylov chain.
    typename Field::RandIter G(F, /*seed*/ static_cast<uint64_t>(seed));

    auto run_once = [&]() {
        FFLAS::fassign(F, n, n, A0, n, A, n);
        Polynomial minP;
        FFPACK::MinPoly(F, minP, n, A, n, G);
    };

    for (int i = 0; i < warmup; ++i) run_once();

    uint64_t total_ns = 0;
    int actual_iters = 0;
    bool early_exit = false;
    for (int i = 0; i < iters; ++i) {
        uint64_t t0 = monotonic_ns();
        run_once();
        total_ns += monotonic_ns() - t0;
        ++actual_iters;
        if (total_ns >= kCellBudgetNs) {
            early_exit = true;
            break;
        }
    }
    uint64_t mean_ns = total_ns / static_cast<uint64_t>(actual_iters);
    // n^4 dominant-term op-count per benchmarks/README.md § CSV schema.
    double tput = (static_cast<double>(n) * static_cast<double>(n)
                   * static_cast<double>(n) * static_cast<double>(n))
                  / (static_cast<double>(mean_ns) * 1.0e-9);

    if (early_exit) {
        warn_early_exit("minpoly", field_label, n, "uniform", total_ns);
    }
    emit_csv("fflas-ffpack", "minpoly", field_label, n, n, n,
             "uniform", seed, mean_ns, tput);

    FFLAS::fflas_delete(A0);
    FFLAS::fflas_delete(A);
}

// Smoke equality oracle for minpoly (issue 5dea7457): per the comparable-semantics requirement (issue 1d6043e8)
// the per-operation contract is: minpoly is monic and is a divisor of
// charpoly. We compute both polynomials on the same fixed-seeded n=16
// input, verify monicity (leading coefficient == 1), and verify that
// `charpoly mod minpoly == 0` via Givaro's Poly1Dom::divmod. A failed
// invariant raises a hard exit(1).
template <typename Field>
static int smoke_minpoly_equality(const Field& F,
                                  const char* field_label,
                                  uint64_t seed) {
    constexpr size_t n = 16;
    typename Field::Element_ptr A  = FFLAS::fflas_new(F, n * n);
    typename Field::Element_ptr A2 = FFLAS::fflas_new(F, n * n);
    fill_uniform(F, A,  n * n, seed);
    fill_uniform(F, A2, n * n, seed);  // identical seeded copy

    using PolRing = Givaro::Poly1Dom<Field>;
    using Polynomial = typename PolRing::Element;
    PolRing R(F);
    typename Field::RandIter G(F, /*seed*/ static_cast<uint64_t>(seed));

    Polynomial charP(n + 1);
    typename Field::Element_ptr A_for_char = FFLAS::fflas_new(F, n * n);
    FFLAS::fassign(F, n, n, A2, n, A_for_char, n);
    FFPACK::CharPoly(R, charP, n, A_for_char, n, G, FFPACK::FfpackAuto);

    Polynomial minP;
    typename Field::Element_ptr A_for_min = FFLAS::fflas_new(F, n * n);
    FFLAS::fassign(F, n, n, A, n, A_for_min, n);
    FFPACK::MinPoly(F, minP, n, A_for_min, n, G);

    // Monicity check: leading coefficient of minP equals F.one.
    if (minP.size() == 0) {
        std::fprintf(stderr,
                     "[fflas_bench] SMOKE FAIL minpoly empty field=%s\n",
                     field_label);
        FFLAS::fflas_delete(A);
        FFLAS::fflas_delete(A2);
        FFLAS::fflas_delete(A_for_char);
        FFLAS::fflas_delete(A_for_min);
        return 1;
    }
    typename Field::Element lead = minP[minP.size() - 1];
    if (!F.isOne(lead)) {
        std::fprintf(stderr,
                     "[fflas_bench] SMOKE FAIL minpoly not monic "
                     "field=%s leading_coef!=1\n",
                     field_label);
        FFLAS::fflas_delete(A);
        FFLAS::fflas_delete(A2);
        FFLAS::fflas_delete(A_for_char);
        FFLAS::fflas_delete(A_for_min);
        return 1;
    }

    // Divisibility check: charpoly mod minpoly == 0.
    Polynomial q, rem;
    R.divmod(q, rem, charP, minP);
    bool rem_is_zero = true;
    for (size_t i = 0; i < rem.size(); ++i) {
        if (!F.isZero(rem[i])) { rem_is_zero = false; break; }
    }
    if (!rem_is_zero) {
        std::fprintf(stderr,
                     "[fflas_bench] SMOKE FAIL minpoly does not divide "
                     "charpoly field=%s\n",
                     field_label);
        FFLAS::fflas_delete(A);
        FFLAS::fflas_delete(A2);
        FFLAS::fflas_delete(A_for_char);
        FFLAS::fflas_delete(A_for_min);
        return 1;
    }

    std::fprintf(stderr,
                 "[fflas_bench] SMOKE OK minpoly field=%s "
                 "deg=%zu charpoly_deg=%zu\n",
                 field_label,
                 minP.size() ? minP.size() - 1 : 0,
                 charP.size() ? charP.size() - 1 : 0);

    FFLAS::fflas_delete(A);
    FFLAS::fflas_delete(A2);
    FFLAS::fflas_delete(A_for_char);
    FFLAS::fflas_delete(A_for_min);
    return 0;
}

// The pinned MinPoly computes a random-vector annihilator. Divisibility by
// CharPoly does not certify the matrix minimal polynomial, so it is omitted.
static const char* const dense_ops[] = {"pluq", "ref", "rref", "invert", "solve", "charpoly"};

template <typename Field>
static int dense_cell(const Field& F, const char* label, const char* op,
                      size_t n, uint64_t seed, bool dump) {
    if (std::strcmp(op, "pluq") == 0) {
        if (dump) return 2;
        bench_pluq(F, label, n, "uniform", seed, 0, 1);
        return 0;
    }
    if (std::strcmp(op, "charpoly") == 0) {
        bench_charpoly(F, label, n, seed, 0, 1, true, dump);
        return 0;
    }
    using Element = typename Field::Element;
    std::vector<Element> a(n * n);
    fill_uniform(F, a.data(), a.size(), seed);
    if (dump) dump_dense(F, a.data(), a.size());
    uint64_t ns;
    if (std::strcmp(op, "invert") == 0) {
        std::vector<Element> inverse(n * n);
        int nullity = 0;
        const uint64_t start = monotonic_ns();
        // Invert2 restores both pivot orders on the GF(7) permutation
        // witness of @/issue/720f5f74.
        FFPACK::Invert2(F, n, a.data(), n, inverse.data(), n, nullity);
        ns = monotonic_ns() - start;
        if (nullity != 0) {
            std::fprintf(stderr, "singular matrix for dense inversion\n");
            return 3;
        }
        if (dump) dump_dense(F, inverse.data(), inverse.size());
    } else if (std::strcmp(op, "solve") == 0) {
        std::vector<Element> rhs(n);
        fill_uniform(F, rhs.data(), n, seed ^ 0xDEADBEEFCAFEBABEULL);
        if (dump) dump_dense(F, rhs.data(), n);
        // Square fgesv solves A*x=b in place and reports rank. Solve's
        // return pointer is the same even when its singular branch exits.
        int info = 0;
        const uint64_t start = monotonic_ns();
        size_t rank = FFPACK::fgesv(F, FFLAS::FflasLeft, n, 1, a.data(), n,
                                    rhs.data(), 1, &info);
        ns = monotonic_ns() - start;
        if (rank < n || info != 0) {
            std::fprintf(stderr, "singular matrix for dense solve\n");
            return 3;
        }
        if (dump) dump_dense(F, rhs.data(), n);
    } else {
        std::vector<size_t> p(n), q(n);
        const uint64_t start = monotonic_ns();
        if (std::strcmp(op, "ref") == 0) {
            const size_t rank = FFPACK::RowEchelonForm(F, n, n, a.data(), n, p.data(), q.data(), false);
            FFPACK::getEchelonForm(F, FFLAS::FflasUpper, FFLAS::FflasUnit,
                                   n, n, rank, q.data(), a.data(), n);
        } else {
            const size_t rank = FFPACK::ReducedRowEchelonForm(F, n, n, a.data(), n, p.data(), q.data(), false);
            FFPACK::getReducedEchelonForm(F, FFLAS::FflasUpper, n, n, rank, q.data(), a.data(), n);
        }
        ns = monotonic_ns() - start;
        if (dump) dump_dense(F, a.data(), a.size());
    }
    if (!dump) emit_csv("fflas-ffpack", op, label, n, n, n, "uniform", seed, ns,
                        static_cast<double>(n) * n * n * 1e9 / ns);
    return 0;
}

// ----- per-field driver --------------------------------------------------

// A single field driver runs the full op suite at the configured sizes
// across both rank regimes (uniform + deficient) for every op that has
// a meaningful deficient-rank semantics: PLUQ, RowEchelonForm, Invert
// (expected nullity > 0), Solve (singular system).
//
// Charpoly uses uniform inputs only — a charpoly of a rank-deficient
// matrix factors trivially through x^(n-rank) and is not a useful
// timing comparison.
//
// `dense_sizes`     drives fgemm / pluq / echelon / invert / solve.
// `charpoly_sizes`  drives charpoly only (smaller because the algorithm
//                    superlinearly grows with n on these inputs).
// `minpoly_sizes`   drives minpoly only (issue 5dea7457). Matches the
//                    dense-sweep range {64, 256, 1024} per the issue
//                    contract; n=4096 deferred to T2.
template <typename Field>
static void run_field(const Field& F,
                      const char* field_label,
                      uint64_t master_seed,
                      int warmup, int iters,
                      const std::vector<size_t>& dense_sizes,
                      const std::vector<size_t>& charpoly_sizes,
                      const std::vector<size_t>& minpoly_sizes,
                      bool fgemm_only_at_max) {
    std::fprintf(stderr, "[fflas_bench] field=%s dense_sizes=", field_label);
    for (size_t n : dense_sizes) std::fprintf(stderr, "%zu ", n);
    std::fprintf(stderr, "charpoly_sizes=");
    for (size_t n : charpoly_sizes) std::fprintf(stderr, "%zu ", n);
    std::fprintf(stderr, "minpoly_sizes=");
    for (size_t n : minpoly_sizes) std::fprintf(stderr, "%zu ", n);
    std::fprintf(stderr, "\n");

    // The story budget caps factorization wall-clock at a few seconds
    // per cell on n=4096 — cheaper to skip the heavy non-fgemm ops at
    // the largest size on every field rather than wait through ~10
    // minutes of PLUQ/charpoly. fgemm at 4096 is the cheapest of the
    // group (BLAS3 with peak microarchitecture utilisation) and gives
    // the most representative throughput number for the largest cell.
    const size_t fgemm_only_threshold =
        fgemm_only_at_max ? std::size_t{4096} : std::size_t{0};

    for (size_t si = 0; si < dense_sizes.size(); ++si) {
        size_t n = dense_sizes[si];
        bool fgemm_only = fgemm_only_at_max && (n >= fgemm_only_threshold);

        uint64_t seed = derive_seed(master_seed, "fgemm", 0, si, 0);
        bench_fgemm(F, field_label,
                    {n, n, n, seed, seed ^ 0x1111111111111111ULL},
                    warmup, iters);

        if (fgemm_only) continue;

        bench_pluq(F, field_label, n, "uniform",
                   derive_seed(master_seed, "pluq", 1, si, 0),
                   warmup, iters);
        bench_pluq(F, field_label, n, "deficient",
                   derive_seed(master_seed, "pluq", 1, si, 1),
                   warmup, iters);

        bench_echelon(F, field_label, n, "uniform",
                      derive_seed(master_seed, "echelon", 2, si, 0),
                      warmup, iters);
        bench_echelon(F, field_label, n, "deficient",
                      derive_seed(master_seed, "echelon", 2, si, 1),
                      warmup, iters);

        bench_invert(F, field_label, n, "uniform",
                     derive_seed(master_seed, "invert", 3, si, 0),
                     warmup, iters);
        bench_invert(F, field_label, n, "deficient",
                     derive_seed(master_seed, "invert", 3, si, 1),
                     warmup, iters);

        bench_solve(F, field_label, n, "uniform",
                    derive_seed(master_seed, "solve", 4, si, 0),
                    warmup, iters);
        bench_solve(F, field_label, n, "deficient",
                    derive_seed(master_seed, "solve", 4, si, 1),
                    warmup, iters);
    }

    // Charpoly is its own size sweep; smaller because it dominates the
    // wall-clock budget at n=1024+ on our reference hosts.
    for (size_t ci = 0; ci < charpoly_sizes.size(); ++ci) {
        bench_charpoly(F, field_label, charpoly_sizes[ci],
                       derive_seed(master_seed, "charpoly", 5, ci, 0),
                       warmup, iters);
    }

    // Minpoly (issue 5dea7457): own size sweep matching the dense-op
    // range. The kCellBudgetNs cap shields any host where n=1024
    // exceeds the per-cell budget on this field.
    for (size_t mi = 0; mi < minpoly_sizes.size(); ++mi) {
        bench_minpoly(F, field_label, minpoly_sizes[mi],
                      derive_seed(master_seed, "minpoly", 6, mi, 0),
                      warmup, iters);
    }
}

}  // namespace

int main(int argc, char** argv) {
    if (argc == 2 && std::strcmp(argv[1], "--rect-config-list") == 0) {
        for (auto config : rect_configs) std::puts(config);
        return 0;
    }

    RectGemm rect{};
    uint64_t master_seed = 0x6F73AC91D31E4A7CULL;
    int warmup = 3;
    int iters  = 5;
    bool smoke = false;

    bool dense_list = false, dense_dump = false;
    const char* dense_op = nullptr;
    uint64_t dense_field = 0;
    size_t order = 0;
    uint64_t dense_seed = DENSE_CELL_DEFAULT_SEED;
    int dense_rc = 2;
    bool legacy_counts = false, seed_seen = false, valid_seed = true;
    auto dense_usage = [] {
        std::fprintf(stderr, "expected --dense-list or --dense-cell|--dense-smoke OP FIELD_ID N [--seed UINT64]\n");
        return 2;
    };
    for (int i = 1; i < argc; ++i) {
        if (std::strcmp(argv[i], "--dense-list") == 0) {
            if (argc != 2) return dense_usage();
            dense_list = true;
        } else if (std::strcmp(argv[i], "--dense-cell") == 0 || std::strcmp(argv[i], "--dense-smoke") == 0) {
            dense_dump = std::strcmp(argv[i], "--dense-smoke") == 0;
            if (dense_op || argc - i < 4 ||
                !dense_cell_parse(argv[i + 2], argv[i + 3], &dense_field, &order)) return dense_usage();
            for (auto op : dense_ops) {
                if (std::strcmp(argv[i + 1], op) == 0) dense_op = op;
            }
            if (!dense_op) return dense_usage();
            i += 3;
        } else if (std::strcmp(argv[i], "--seed") == 0 && i + 1 < argc) {
            const char* value = argv[++i];
            valid_seed = !seed_seen && dense_cell_seed_parse(value, &dense_seed);
            master_seed = std::strtoull(value, nullptr, 0);
            seed_seen = true;
        } else if (std::strcmp(argv[i], "--warmup") == 0 && i + 1 < argc) {
            legacy_counts = true;
            warmup = static_cast<int>(std::strtol(argv[++i], nullptr, 10));
        } else if (std::strcmp(argv[i], "--iters") == 0 && i + 1 < argc) {
            legacy_counts = true;
            iters = static_cast<int>(std::strtol(argv[++i], nullptr, 10));
        } else if (std::strcmp(argv[i], "--smoke") == 0) {
            smoke = true;
        } else {
            int parsed = rect_gemm_parse(&rect, argc, argv, &i);
            if (parsed > 0) continue;
            if (parsed < 0) return 2;
            std::fprintf(stderr,
                         "usage: fflas_bench [--seed N] [--warmup K] [--iters K] "
                         "[--smoke] " GF2_RECT_GEMM_USAGE " | --dense-list | --dense-cell OP FIELD_ID N [--seed N]\n");
            return 2;
        }
    }

    if (rect.config && !rect.field) return 2;
    if (dense_op && (!valid_seed || legacy_counts || smoke || rect.field != 0)) return dense_usage();
    if (rect.binary || warmup < 0 || iters < 1 || (smoke && rect.field != 0)) {
        std::fprintf(stderr, "invalid warmup, iterations, or conflicting smoke modes\n");
        return 2;
    }

    // CSV header is emitted by run.sh; this binary only emits rows so it
    // can be concatenated with the m4ri output.
    if (!dense_list && !dense_op) {
        std::fprintf(stderr,
                 "[fflas_bench] master_seed=0x%llx warmup=%d iters=%d smoke=%d\n",
                 static_cast<unsigned long long>(master_seed), warmup, iters,
                 smoke ? 1 : 0);
    }

    // Smoke-mode equality oracle for new operations (issue 5dea7457).
    // Per the comparable-semantics requirement the per-operation correctness contract is enforced
    // at n=16 against a fixed seeded input. For minpoly: monic + divides
    // charpoly. We exit non-zero on any failure so smoke.sh fails fast.
    if (smoke) {
        int rc = 0;
        {
            using Field = Givaro::Modular<int64_t>;
            Field F((1LL << 31) - 1);
            rc |= smoke_minpoly_equality(F, "GF(2^31-1)",
                                         derive_seed(master_seed, "minpoly_smoke", 6, 0, 0));
        }
        {
            using Field = Givaro::Modular<int64_t>;
            Field F(65521);
            rc |= smoke_minpoly_equality(F, "GF(65521)",
                                         derive_seed(master_seed ^ 0x11ULL, "minpoly_smoke", 6, 0, 0));
        }
        {
            using Field = Givaro::Modular<float>;
            Field F(251.0f);
            rc |= smoke_minpoly_equality(F, "GF(251)",
                                         derive_seed(master_seed ^ 0x22ULL, "minpoly_smoke", 6, 0, 0));
        }
        {
            using Field = Givaro::Modular<int64_t>;
            Field F(7);
            rc |= smoke_minpoly_equality(F, "GF(7)",
                                         derive_seed(master_seed ^ 0x33ULL, "minpoly_smoke", 6, 0, 0));
        }
        if (rc != 0) {
            std::fprintf(stderr, "[fflas_bench] smoke failed (rc=%d)\n", rc);
            return 1;
        }
        std::fprintf(stderr, "[fflas_bench] smoke OK\n");
        return 0;
    }

    // Dense sizes for T1. The story matrix specifies
    //   n in {64, 256, 1024, 4096} for fgemm/pluq/echelon/invert/solve,
    //   n in {64, 256}             for charpoly,
    //   n in {64, 256, 1024}       for minpoly (issue 5dea7457; 4096 deferred),
    // across all four GF(p) reference fields.
    //
    // We honour 4096 for fgemm (the cheapest at that size) on every
    // field; for the heavier non-fgemm ops, the per-cell time-cap
    // (`kCellBudgetNs`, 30 s) keeps the harness from running away on
    // hosts where 4096 lands above the budget. The cap signals
    // `early_exit` on stderr and emits a row with whatever measurement
    // it managed to take, so consumers can downstream-filter.
    const std::vector<size_t> dense_sizes    = {64, 256, 1024, 4096};
    const std::vector<size_t> charpoly_sizes = {64, 256};
    const std::vector<size_t> minpoly_sizes  = {64, 256, 1024};

    bool matched_rect = false;
    int rect_rc = 0;
    auto run = [&](const auto& F, const char* label, uint64_t salt) {
        if (dense_list) {
            for (auto op : dense_ops)
                std::printf("%s,%llu,%d\n", op, static_cast<unsigned long long>(F.cardinality()), DENSE_CELL_MAX_ORDER);
        } else if (dense_op) {
            if (dense_field == static_cast<uint64_t>(F.cardinality()))
                dense_rc = dense_cell(F, label, dense_op, order, dense_seed, dense_dump);
        } else if (rect.field == 0) {
            run_field(F, label, master_seed ^ salt, warmup, iters,
                      dense_sizes, charpoly_sizes, minpoly_sizes,
                      /*fgemm_only_at_max=*/true);
        } else if (rect.field == static_cast<uint64_t>(F.cardinality())) {
            matched_rect = true;
            rect_rc = run_rectangle(F, label, rect, warmup, iters);
        }
    };

    // ---- GF(2^31 - 1): the canonical Mersenne field for fflas-ffpack ----
    {
        using Field = Givaro::Modular<int64_t>;
        Field F((1LL << 31) - 1);
        run(F, "GF(2^31-1)", 0);
    }

    // ---- GF(65521): largest prime <2^16, well-suited to delayed reduction ----
    {
        using Field = Givaro::Modular<int64_t>;
        Field F(65521);
        run(F, "GF(65521)", 0x11ULL);
    }

    // ---- GF(251): 8-bit prime, Modular<float> path ----
    {
        using Field = Givaro::Modular<float>;
        Field F(251.0f);
        run(F, "GF(251)", 0x22ULL);
    }

    // ---- GF(7): tiny prime — exercises bitslicing-friendly small p ----
    {
        using Field = Givaro::Modular<int64_t>;
        Field F(7);
        run(F, "GF(7)", 0x33ULL);
    }

    // ---- GF(31): 5-bit prime — bridge between GF(7) tiny-prime and
    //              GF(251) byte families. Added 2026-05-04 per issue
    //              609855d9 to close the prime-family classification. ----
    {
        using Field = Givaro::Modular<int64_t>;
        Field F(31);
        run(F, "GF(31)", 0x44ULL);
    }

    if (dense_op) {
        if (dense_rc == 2) std::fprintf(stderr, "unsupported FFLAS dense field\n");
        return dense_rc;
    }
    if (rect.field != 0 && !matched_rect) {
        std::fprintf(stderr, "prime unsupported by this FFLAS harness\n");
        return 2;
    }
    return rect_rc;
}
