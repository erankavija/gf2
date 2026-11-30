// Seeded NTL reference harness with canonical polynomial-residue bit indexing.

#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

#include <NTL/BasicThreadPool.h>
#include <NTL/lzz_p.h>
#include <NTL/lzz_pX.h>
#include <NTL/mat_lzz_p.h>
#include <NTL/mat_poly_lzz_p.h>
#include <NTL/vec_lzz_p.h>
#include <NTL/ZZ.h>

// GF(2^32) extension lane includes (jit:b13799ac).
#include <NTL/GF2E.h>
#include <NTL/GF2X.h>
#include <NTL/GF2XFactoring.h>
#include <NTL/mat_GF2E.h>

#include "dense_cell_args.h"
#include "gf2pow32_constants.h"
#include "rect_gemm.h"
#include "seed_helpers.h"

namespace {

using NTL::zz_p;
using NTL::zz_pX;
using NTL::mat_zz_p;
using NTL::vec_zz_p;
using NTL::to_zz_p;
using NTL::rep;

// ----- determinism helpers ------------------------------------------------
static inline uint64_t splitmix64(uint64_t& state) {
    return gf2_bench_splitmix64(&state);
}

static inline uint64_t derive_seed(uint64_t master, const char* tag,
                                   uint64_t op_idx, uint64_t size_idx,
                                   uint64_t regime_idx) {
    return gf2_bench_derive_seed(master, tag, op_idx, size_idx, regime_idx);
}

// Per-cell time budget. NTL's `mul` for `zz_p` is roughly an order of
// magnitude slower than fflas-ffpack's BLAS-backed fgemm on small
// primes, so we keep the budget tight. CharPoly is materially slower —
// ~ n^3 with a large constant — so even n=256 can take seconds.
static const uint64_t kCellBudgetNs = reference_cell_budget_ns();

static uint64_t monotonic_ns() {
    auto t = std::chrono::steady_clock::now().time_since_epoch();
    return static_cast<uint64_t>(
        std::chrono::duration_cast<std::chrono::nanoseconds>(t).count());
}

static void emit_csv(const char* op, const char* field,
                     size_t m, size_t k, size_t n,
                     const char* rank_regime,
                     uint64_t seed,
                     uint64_t wall_ns,
                     double throughput_ops) {
    std::printf("ntl,%s,%s,%zu,%zu,%zu,%s,%llu,%llu,%.6e\n",
                op, field, m, k, n, rank_regime,
                static_cast<unsigned long long>(seed),
                static_cast<unsigned long long>(wall_ns),
                throughput_ops);
    std::fflush(stdout);
}

static void warn_early_exit(const char* op, const char* field,
                            size_t n, const char* regime,
                            uint64_t observed_ns) {
    std::fprintf(stderr,
                 "[ntl_bench] WARN early_exit op=%s field=%s n=%zu "
                 "regime=%s observed=%llu_ns budget=%llu_ns\n",
                 op, field, n, regime,
                 static_cast<unsigned long long>(observed_ns),
                 static_cast<unsigned long long>(kCellBudgetNs));
}

// ----- matrix generators --------------------------------------------------

// Fill a rectangular NTL mat_zz_p with deterministic uniform entries reduced
// to canonical [0, p). The current zz_p modulus must be set before
// calling this.
static void fill_uniform(mat_zz_p& A, long rows, long cols, uint64_t seed) {
    A.SetDims(rows, cols);
    uint64_t st = seed;
    long p = zz_p::modulus();
    for (long i = 0; i < rows; ++i)
        for (long j = 0; j < cols; ++j) {
            uint64_t r = splitmix64(st);
            // r % p is bias-free at the range (zz_p modulus is at most
            // ~2^60 in NTL, so 64-bit r has many full periods of p).
            A[i][j] = to_zz_p(static_cast<long>(r % static_cast<uint64_t>(p)));
        }
}

static void fill_uniform_vec(vec_zz_p& v, long n, uint64_t seed) {
    v.SetLength(n);
    uint64_t st = seed;
    long p = zz_p::modulus();
    for (long i = 0; i < n; ++i) {
        uint64_t r = splitmix64(st);
        v[i] = to_zz_p(static_cast<long>(r % static_cast<uint64_t>(p)));
    }
}

// ----- per-operation timers -----------------------------------------------

static void dump_matrix(const mat_zz_p& A) {
    for (long i = 0; i < A.NumRows(); ++i)
        for (long j = 0; j < A.NumCols(); ++j)
            rect_gemm_print_residue(rep(A[i][j]), i == 0 && j == 0);
    std::puts("");
}


// ----- GF(2^32) extension lane (jit:b13799ac) -----------------------------
//
// The Conway polynomial bits are pulled from the shared SSOT header
// `gf2pow32_constants.h` so that this harness, `ntl_gf2pow32_smoke.cpp`,
// and any future m=32 lane (m4rie/flint extension) all consume the same
// constant. The header is drift-checked against
// `crates/gf2-core/src/primitive_polys.rs::standard(32)` by
// `crates/gf2-core/tests/gf2pow32_constant_drift.rs`.
//
// Drift on either side is caught at smoke time by
// `ntl_gf2pow32_smoke.cpp`'s direct gf2-core ↔ NTL oracle (R2): the
// gf2-core ground-truth file's embedded Conway constant must match
// `kGf2coreConwayM32` here, and the polynomial-bits-as-modulus check
// runs on every smoke invocation.
//
// Using the byte-level protocol described in `ntl_gf2pow32_smoke.cpp`:
// each GF(2^32) element is a polynomial of degree < 32 stored little-
// endian as a `u32`; NTL's `GF2XFromBytes(buf, 4)` consumes exactly that
// 4-byte payload. No basis-change matrix is required because gf2-core
// uses the same polynomial.
// kGf2coreConwayM32 lives in `gf2pow32_constants.h` (SSOT) — pull it into
// this TU's namespace for the existing call sites below.
using gf2_bench::kGf2coreConwayM32;

// Initialise NTL's `GF2E` modulus to GF(2^32) defined by the Conway
// polynomial. Aborts if the polynomial is reducible (catch a
// constant-drift bug before the bench loop runs).
static void init_gf2pow32() {
    NTL::GF2X p;
    for (long i = 0; i <= 32; ++i) {
        if ((kGf2coreConwayM32 >> i) & 1ULL) {
            NTL::SetCoeff(p, i);
        }
    }
    if (NTL::deg(p) != 32 || !NTL::IterIrredTest(p)) {
        std::fprintf(stderr,
                     "[ntl_bench] FATAL: GF(2^32) Conway polynomial 0x%llx "
                     "is not irreducible — primitive_polys.rs::standard(32) "
                     "drift?\n",
                     (unsigned long long)kGf2coreConwayM32);
        std::exit(1);
    }
    NTL::GF2E::init(p);
}

// Promote a 32-bit packed element (low 32 bits significant) to NTL
// `GF2E` via the byte-level protocol. Mirrors `gf2e_from_u32` in the
// smoke harness so the two binaries cannot disagree on encoding.
static NTL::GF2E gf2e_from_u32(uint32_t v) {
    unsigned char buf[4];
    buf[0] = (unsigned char)(v & 0xFFu);
    buf[1] = (unsigned char)((v >> 8) & 0xFFu);
    buf[2] = (unsigned char)((v >> 16) & 0xFFu);
    buf[3] = (unsigned char)((v >> 24) & 0xFFu);
    NTL::GF2X x;
    NTL::GF2XFromBytes(x, buf, 4);
    return NTL::to_GF2E(x);
}

// Fill a rectangular NTL `mat_GF2E` with deterministic uniform GF(2^32)
// entries. Each draw consumes one full SplitMix64 step; the high 32
// bits of the draw are discarded. `GF2E::init` must already have been
// called.
static void fill_uniform(NTL::mat_GF2E& A, long rows, long cols, uint64_t seed) {
    A.SetDims(rows, cols);
    uint64_t st = seed;
    for (long i = 0; i < rows; ++i)
        for (long j = 0; j < cols; ++j)
            A[i][j] = gf2e_from_u32(static_cast<uint32_t>(splitmix64(st)));
}

static void dump_matrix(const NTL::mat_GF2E& A) {
    for (long i = 0; i < A.NumRows(); ++i) {
        for (long j = 0; j < A.NumCols(); ++j) {
            unsigned char bytes[4];
            NTL::BytesFromGF2X(bytes, NTL::rep(A[i][j]), 4);
            uint64_t value = 0;
            for (unsigned b = 0; b < 4; ++b)
                value |= static_cast<uint64_t>(bytes[b]) << (8 * b);
            rect_gemm_print_residue(value, i == 0 && j == 0);
        }
    }
    std::puts("");
}

static void fill_uniform_vec(NTL::vec_GF2E& v, long n, uint64_t seed) {
    v.SetLength(n);
    for (long i = 0; i < n; ++i)
        v[i] = gf2e_from_u32(static_cast<uint32_t>(splitmix64(seed)));
}

template <typename Run, typename Valid>
static int bench_square(const char* op, const char* field, long n, uint64_t seed,
                        int warmup, int iters, Run run, Valid valid) {
    for (int i = 0; i < warmup; ++i) run();
    uint64_t total_ns = 0;
    int actual_iters = 0;
    for (int i = 0; i < iters; ++i) {
        const uint64_t start = monotonic_ns();
        run();
        total_ns += monotonic_ns() - start;
        if (!valid()) return 3;
        ++actual_iters;
        if (total_ns >= kCellBudgetNs) {
            warn_early_exit(op, field, n, "uniform", total_ns);
            break;
        }
    }
    const uint64_t mean_ns = total_ns / static_cast<uint64_t>(actual_iters);
    const double work = static_cast<double>(n) * n * n;
    emit_csv(op, field, n, n, n, "uniform", seed, mean_ns, work / (mean_ns * 1.0e-9));
    return 0;
}

template <typename Matrix>
static int bench_inv(const char* field, long n, uint64_t seed, int warmup, int iters,
                     bool report_singular = false) {
    Matrix a, result;
    fill_uniform(a, n, n, seed);
    typename Matrix::value_type det;
    return bench_square("invert", field, n, seed, warmup, iters,
                        [&] {
                            if (report_singular) inv(det, result, a);
                            else inv(result, a);
                        }, [&] { return !report_singular || !IsZero(det); });
}

template <typename Matrix>
static int bench_solve(const char* field, long n, uint64_t seed, int warmup, int iters,
                       bool report_singular = false) {
    Matrix a;
    NTL::Vec<typename Matrix::value_type> rhs, x;
    fill_uniform(a, n, n, seed);
    fill_uniform_vec(rhs, n, seed ^ 0xDEADBEEFCAFEBABEULL);
    typename Matrix::value_type det;
    // This overload solves A*x = rhs. NTL also provides a row-vector solve.
    return bench_square("solve", field, n, seed, warmup, iters,
                        [&] { solve(det, a, x, rhs); },
                        [&] { return !report_singular || !IsZero(det); });
}

static int bench_charpoly(const char* field, long n, uint64_t seed, int warmup, int iters) {
    mat_zz_p a;
    fill_uniform(a, n, n, seed);
    zz_pX poly;
    NTL::SetSeed(NTL::ZZ(static_cast<long>(seed)));
    return bench_square("charpoly", field, n, seed, warmup, iters,
                        [&] { CharPoly(poly, a); }, [] { return true; });
}

template <typename Matrix>
static int bench_ref(const char* field, long n, uint64_t seed) {
    Matrix a;
    fill_uniform(a, n, n, seed);
    // gauss overwrites its input with row echelon form and returns its rank.
    return bench_square("ref", field, n, seed, 0, 1,
                        [&] { gauss(a); }, [] { return true; });
}

enum class RectProduct { Auto, Transposed, Rows, Columns };
static const char* const rect_configs[] = {"auto", "transposed", "rows", "columns"};

template <typename Matrix>
static void bench_mul(const char* op, const char* field_label, GemmCell cell, int warmup, int iters,
                      bool paired = false, bool dump = false,
                      RectProduct config = RectProduct::Auto) {
    const size_t m = cell.m, k = cell.k, n = cell.n;
    Matrix A, B, C;
    fill_uniform(A, static_cast<long>(m), static_cast<long>(k), cell.seed_a);
    fill_uniform(B, static_cast<long>(k), static_cast<long>(n), cell.seed_b);

    Matrix At, Bt;
    if (config == RectProduct::Transposed) transpose(At, A);
    if (config == RectProduct::Transposed || config == RectProduct::Columns) transpose(Bt, B);
    auto product = [&](Matrix& result) {
        switch (config) {
            case RectProduct::Auto: mul(result, A, B); break;
            case RectProduct::Transposed: {
                Matrix transposed;
                mul(transposed, Bt, At);
                transpose(result, transposed);
                break;
            }
            case RectProduct::Rows:
                result.SetDims(m, n);
                for (size_t i = 0; i < m; ++i) mul(result[i], A[i], B);
                break;
            case RectProduct::Columns: {
                result.SetDims(m, n);
                NTL::Vec<typename Matrix::value_type> column;
                for (size_t j = 0; j < n; ++j) {
                    mul(column, A, Bt[j]);
                    for (size_t i = 0; i < m; ++i) result[i][j] = column[i];
                }
                break;
            }
        }
    };
    if (dump) {
        product(C);
        dump_matrix(A);
        dump_matrix(B);
        dump_matrix(C);
        return;
    }
    auto run_once = [&]() {
        if (paired) {
            Matrix result;
            product(result);
        } else {
            product(C);
        }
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
    double tput = (2.0 * static_cast<double>(m)
                   * static_cast<double>(k) * static_cast<double>(n))
                  / (static_cast<double>(mean_ns) * 1.0e-9);

    const char* regime = paired ? "uniform_rect_owned" : "uniform";
    if (total_ns >= kCellBudgetNs) warn_early_exit(op, field_label, n, regime, total_ns);
    emit_csv(op, field_label, m, k, n, regime, cell.seed_a, mean_ns, tput);
}

static void run_gf2pow32(uint64_t master_seed,
                         int warmup, int iters,
                         const std::vector<long>& dense_sizes) {
    init_gf2pow32();
    std::fprintf(stderr,
                 "[ntl_bench] field=GF(2^32) Conway=0x%llx dense_sizes=",
                 (unsigned long long)kGf2coreConwayM32);
    for (long n : dense_sizes) std::fprintf(stderr, "%ld ", n);
    std::fprintf(stderr, "\n");
    for (size_t si = 0; si < dense_sizes.size(); ++si) {
        long n = dense_sizes[si];
        size_t order = static_cast<size_t>(n);
        uint64_t seed = derive_seed(master_seed, "matmul", 0, si, 0);
        bench_mul<NTL::mat_GF2E>("matmul", "GF(2^32)",
                                {order, order, order, seed, seed ^ 0x1111111111111111ULL},
                                warmup, iters);
    }
}

// ----- per-field driver ---------------------------------------------------

static void run_field(long p, const char* field_label,
                      uint64_t master_seed,
                      int warmup, int iters,
                      const std::vector<long>& dense_sizes,
                      const std::vector<long>& charpoly_sizes) {
    zz_p::init(p);
    std::fprintf(stderr, "[ntl_bench] field=%s p=%ld dense_sizes=", field_label, p);
    for (long n : dense_sizes) std::fprintf(stderr, "%ld ", n);
    std::fprintf(stderr, "charpoly_sizes=");
    for (long n : charpoly_sizes) std::fprintf(stderr, "%ld ", n);
    std::fprintf(stderr, "\n");

    for (size_t si = 0; si < dense_sizes.size(); ++si) {
        long n = dense_sizes[si];
        size_t order = static_cast<size_t>(n);
        uint64_t seed = derive_seed(master_seed, "fgemm", 0, si, 0);
        bench_mul<mat_zz_p>("fgemm", field_label, {order, order, order, seed, seed ^ 0x1111111111111111ULL},
                  warmup, iters);
        bench_inv<mat_zz_p>(field_label, n,
                  derive_seed(master_seed, "invert", 3, si, 0),
                  warmup, iters);
        bench_solve<mat_zz_p>(field_label, n,
                    derive_seed(master_seed, "solve", 4, si, 0),
                    warmup, iters);
    }
    for (size_t ci = 0; ci < charpoly_sizes.size(); ++ci) {
        bench_charpoly(field_label, charpoly_sizes[ci],
                       derive_seed(master_seed, "charpoly", 5, ci, 0),
                       warmup, iters);
    }
}

// Of these two carriers, only mat_zz_p has native CharPoly. Neither exports PLUQ or
// a matrix minimal polynomial; MinPolyMod acts on quotient polynomials.
enum class DenseOp { Ref, Invert, Solve, Charpoly };
struct DenseOperation {
    DenseOp op;
    const char* name;
};
static constexpr DenseOperation dense_operations[] = {
    {DenseOp::Ref, "ref"},
    {DenseOp::Invert, "invert"},
    {DenseOp::Solve, "solve"},
    {DenseOp::Charpoly, "charpoly"},
};
static constexpr uint64_t dense_fields[] = {7, 251, 65521, 2147483647, kGf2coreConwayM32};

static bool dense_supported(DenseOp op, uint64_t field) {
    return rect_gemm_prime_label(field) ||
           (field == kGf2coreConwayM32 && op != DenseOp::Charpoly);
}

template <typename Matrix>
static int run_linear_cell(DenseOp op, const char* field, long n, uint64_t seed) {
    switch (op) {
        case DenseOp::Ref: return bench_ref<Matrix>(field, n, seed);
        case DenseOp::Invert: return bench_inv<Matrix>(field, n, seed, 0, 1, true);
        case DenseOp::Solve: return bench_solve<Matrix>(field, n, seed, 0, 1, true);
        default: return 2;
    }
}

static int dump_dense(DenseOp op, long n, uint64_t seed) {
    NTL::mat_GF2E a, result;
    fill_uniform(a, n, n, seed);
    dump_matrix(a);
    if (op == DenseOp::Ref) {
        gauss(a);
        dump_matrix(a);
        return 0;
    }
    NTL::GF2E det;
    if (op == DenseOp::Invert) {
        inv(det, result, a);
    } else {
        NTL::vec_GF2E b, x;
        fill_uniform_vec(b, n, seed ^ 0xDEADBEEFCAFEBABEULL);
        result.SetDims(1, n);
        result[0] = b;
        dump_matrix(result);
        solve(det, a, x, b);
        if (!IsZero(det)) result[0] = x;
    }
    if (IsZero(det)) return 3;
    dump_matrix(result);
    return 0;
}

static int run_dense_cell(const char* name, uint64_t field, size_t n, uint64_t seed, bool dump) {
    for (const auto& entry : dense_operations) {
        if (std::strcmp(name, entry.name) || !dense_supported(entry.op, field)) continue;
        if (field == kGf2coreConwayM32) {
            init_gf2pow32();
            if (dump) return dump_dense(entry.op, n, seed);
            return run_linear_cell<NTL::mat_GF2E>(entry.op, "GF(2^32)", n, seed);
        }
        if (dump) return 2;
        zz_p::init(static_cast<long>(field));
        const char* label = rect_gemm_prime_label(field);
        if (entry.op == DenseOp::Charpoly) return bench_charpoly(label, n, seed, 0, 1);
        return run_linear_cell<mat_zz_p>(entry.op, label, n, seed);
    }
    return 2;
}

}  // namespace

int main(int argc, char** argv) {
    NTL::SetNumThreads(1);
    if (argc == 2 && std::strcmp(argv[1], "--rect-config-list") == 0) {
        for (auto config : rect_configs) std::puts(config);
        return 0;
    }

    RectGemm rect{};
    bool dense_list = false, dense_dump = false, legacy_counts = false, seed_seen = false, valid_dense_seed = true;
    const char* dense_op = nullptr;
    uint64_t dense_field = 0;
    size_t dense_order = 0;
    uint64_t master_seed = 0x6F73AC91D31E4A7CULL;
    int warmup = 3;
    int iters  = 5;
    bool smoke = false;
    bool large = false;
    bool gf2pow32_only = false;

    for (int i = 1; i < argc; ++i) {
        if (std::strcmp(argv[i], "--seed") == 0 && i + 1 < argc) {
            const char* input = argv[++i];
            char* end = nullptr;
            errno = 0;
            master_seed = std::strtoull(input, &end, 0);
            valid_dense_seed = !seed_seen && *input >= '0' && *input <= '9' && !*end && !errno;
            seed_seen = true;
        } else if (std::strcmp(argv[i], "--dense-list") == 0) {
            if (dense_list) return 2;
            dense_list = true;
        } else if (std::strcmp(argv[i], "--dense-cell") == 0 || std::strcmp(argv[i], "--dense-smoke") == 0) {
            dense_dump = std::strcmp(argv[i], "--dense-smoke") == 0;
            if (dense_op || argc - i < 4 ||
                !dense_cell_parse(argv[i + 2], argv[i + 3], &dense_field, &dense_order)) return 2;
            dense_op = argv[i + 1];
            i += 3;
        } else if (std::strcmp(argv[i], "--warmup") == 0 && i + 1 < argc) {
            legacy_counts = true;
            warmup = static_cast<int>(std::strtol(argv[++i], nullptr, 10));
        } else if (std::strcmp(argv[i], "--iters") == 0 && i + 1 < argc) {
            legacy_counts = true;
            iters = static_cast<int>(std::strtol(argv[++i], nullptr, 10));
        } else if (std::strcmp(argv[i], "--smoke") == 0) {
            smoke = true;
        } else if (std::strcmp(argv[i], "--large") == 0) {
            large = true;
        } else if (std::strcmp(argv[i], "--gf2pow32-only") == 0) {
            // Skip the GF(p) lanes — used by the post-PPC GF(2^m)
            // measurement (jit:a1172cea) to capture matmul × GF(2^32)
            // rows at n={64,256,1024} without depending on the GF(p)
            // lanes. The GF(p) lanes have a latent invert/charpoly
            // failure at n=256 GF(7) on this image which we don't need
            // to fix to obtain GF(2^32) numbers.
            gf2pow32_only = true;
        } else {
            int parsed = rect_gemm_parse(&rect, argc, argv, &i);
            if (parsed > 0) continue;
            if (parsed < 0) return 2;
            std::fprintf(stderr,
                         "usage: ntl_bench [--seed N] [--warmup K] [--iters K] "
                         "[--smoke] [--large] [--gf2pow32-only] " GF2_RECT_GEMM_USAGE " "
                         GF2_RECT_BINARY_GEMM_USAGE " [--dense-list | --dense-cell|--dense-smoke OP FIELD_ID N]\n");
            return 2;
        }
    }

    if (dense_list || dense_op) {
        if (dense_list && argc != 2) return 2;
        if (!valid_dense_seed || legacy_counts || smoke || large || gf2pow32_only || rect.field || rect.config) return 2;
        if (dense_list) {
            for (auto field : dense_fields)
                for (const auto& entry : dense_operations)
                    if (dense_supported(entry.op, field))
                        std::printf("%s,%llu,%d\n", entry.name,
                                    static_cast<unsigned long long>(field), DENSE_CELL_MAX_ORDER);
            return 0;
        }
        const int status = run_dense_cell(
            dense_op, dense_field, dense_order, seed_seen ? master_seed : DENSE_CELL_DEFAULT_SEED, dense_dump);
        if (status == 2) std::fprintf(stderr, "unsupported NTL dense cell\n");
        if (status == 3) std::fprintf(stderr, "seeded uniform input is singular\n");
        return status;
    }

    if (rect.config && !rect.field) return 2;
    if (rect.field != 0) {
        const int config = rect_gemm_config(&rect, rect_configs, sizeof(rect_configs) / sizeof(*rect_configs));
        if (config < 0) return 2;
        const char* label = rect.binary
            ? (rect.field == kGf2coreConwayM32 ? "GF(2^32)" : nullptr)
            : rect_gemm_prime_label(rect.field);
        if (!label || smoke || large || gf2pow32_only || warmup < 0 || iters < 1) {
            std::fprintf(stderr, "unsupported field or conflicting rectangle options\n");
            return 2;
        }
        if (rect.binary) {
            init_gf2pow32();
            bench_mul<NTL::mat_GF2E>("matmul", label, rect.cell, warmup, iters, true, rect.dump, static_cast<RectProduct>(config));
        } else {
            zz_p::init(static_cast<long>(rect.field));
            bench_mul<mat_zz_p>("fgemm", label, rect.cell, warmup, iters, true, rect.dump, static_cast<RectProduct>(config));
        }
        return 0;
    }

    std::fprintf(stderr,
                 "[ntl_bench] master_seed=0x%llx warmup=%d iters=%d smoke=%d large=%d\n",
                 static_cast<unsigned long long>(master_seed),
                 warmup, iters, (int)smoke, (int)large);

    // Size sets:
    //   smoke   — only n=16 (correctness oracle, 1 iter / 0 warmup forced)
    //   default — n=64 (cheap enough for an in-CI sanity sweep)
    //   --large — n=64,256, plus n=1024 for the cheaper non-charpoly ops
    std::vector<long> dense_sizes;
    std::vector<long> charpoly_sizes;
    if (smoke) {
        dense_sizes = {16};
        charpoly_sizes = {16};
        warmup = 0;
        iters  = 1;
    } else if (large) {
        dense_sizes = {64, 256, 1024};
        charpoly_sizes = {64, 256};
    } else {
        dense_sizes = {64};
        charpoly_sizes = {64};
    }

    // Four GF(p) reference fields aligned with the fflas-ffpack harness.
    if (!gf2pow32_only) {
        run_field(7,            "GF(7)",        master_seed ^ 0x33ULL,
                  warmup, iters, dense_sizes, charpoly_sizes);
        run_field(251,          "GF(251)",      master_seed ^ 0x22ULL,
                  warmup, iters, dense_sizes, charpoly_sizes);
        run_field(65521,        "GF(65521)",    master_seed ^ 0x11ULL,
                  warmup, iters, dense_sizes, charpoly_sizes);
        run_field((1L << 31)-1, "GF(2^31-1)",   master_seed,
                  warmup, iters, dense_sizes, charpoly_sizes);
    }

    // GF(2^32) extension lane (jit:b13799ac) — matmul only. Salt the
    // master seed so the GF(2^32) stream is disjoint from every GF(p)
    // stream above. The salt mirrors the `^0x33`/`^0x22`/`^0x11`
    // pattern with a fresh nibble outside the existing run_field
    // alphabet so future GF(p) cells can claim 0x44.../0x55... etc.
    run_gf2pow32(master_seed ^ 0x77ULL, warmup, iters, dense_sizes);

    return 0;
}
