/*
 * benchmarks/reference/flint_bench.c
 *
 * Reference reproducibility harness for FLINT 3.5.0
 * (https://flintlib.org). Emits CSV rows on stdout in the schema
 * shared with fflas_bench / m4ri_bench / ntl_bench:
 *
 *   lib,operation,field,m,k,n,rank_regime,seed,wall_ns,throughput_ops
 *
 * Scope of this harness — keeps `nmod_mat` (single-word modular
 * matrices) ops aligned with gf2-core's in-scope cells:
 *
 *   * Fields: the shared configured comparison primes.
 *   * Operations:
 *       - nmod_mat_mul         → CSV `fgemm`
 *       - nmod_mat_lu          → CSV `pluq`  (LU with row pivoting)
 *       - nmod_mat_rref        → CSV `echelon`
 *       - nmod_mat_inv         → CSV `invert`
 *       - nmod_mat_solve       → CSV `solve`  (full-rank A only)
 *       - nmod_mat_charpoly    → CSV `charpoly`
 *       - nmod_mat_minpoly     → CSV `minpoly`
 *   * Sizes: n=16 (smoke), n=64 (default sanity), and on --large
 *     n in {64, 256, 1024} (charpoly/minpoly capped at 256).
 *
 * Determinism: nmod_mat ops are deterministic. Matrices are filled
 * from the shared SplitMix64 stream (seed_helpers.h) so this harness
 * agrees byte-for-byte with fflas_bench / ntl_bench / gf2-side
 * criterion benches at the same master seed.
 *
 * Build:
 *   cc -O3 -march=native -std=c11 flint_bench.c -lflint -lgmp -lmpfr -lm
 *
 * The container Makefile compiles this with the same flags.
 *
 * CLI:
 *   flint_bench [--seed N] [--warmup K] [--iters K] [--smoke] [--large]
 */

#define _POSIX_C_SOURCE 200809L

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#include <time.h>

#include <flint/flint.h>
#include <flint/fmpz.h>
#include <flint/fmpz_mod.h>
#include <flint/fmpz_mod_mat.h>
#include <flint/fq_nmod.h>
#include <flint/fq_nmod_mat.h>
#include <flint/gr.h>
#include <flint/gr_mat.h>
#include <flint/nmod.h>
#include <flint/nmod_mat.h>
#include <flint/nmod_poly.h>
#include <flint/nmod_vec.h>

#include "dense_cell_args.h"
#include "rect_gemm.h"
#include "seed_helpers.h"

static inline uint64_t splitmix64(uint64_t* state) {
    return gf2_bench_splitmix64(state);
}

static inline uint64_t derive_seed(uint64_t master, const char* tag,
                                   uint64_t op_idx, uint64_t size_idx,
                                   uint64_t regime_idx) {
    return gf2_bench_derive_seed(master, tag, op_idx, size_idx, regime_idx);
}

/* Per-cell wall-clock budget. */
static uint64_t kCellBudgetNs;

static uint64_t monotonic_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

static void emit_csv(const char* op, const char* field,
                     size_t m, size_t k, size_t n,
                     const char* rank_regime,
                     uint64_t seed,
                     uint64_t wall_ns,
                     double throughput_ops) {
    printf("flint,%s,%s,%zu,%zu,%zu,%s,%llu,%llu,%.6e\n",
           op, field, m, k, n, rank_regime,
           (unsigned long long)seed,
           (unsigned long long)wall_ns,
           throughput_ops);
    fflush(stdout);
}

static void warn_early_exit(const char* op, const char* field, size_t n,
                            const char* regime, uint64_t observed_ns) {
    fprintf(stderr,
            "[flint_bench] WARN early_exit op=%s field=%s n=%zu "
            "regime=%s observed=%llu_ns budget=%llu_ns\n",
            op, field, n, regime,
            (unsigned long long)observed_ns,
            (unsigned long long)kCellBudgetNs);
}

/* Fill an nmod_mat with deterministic uniform entries reduced
 * to canonical [0, p). The modulus is read from `A->mod.n` (FLINT 3.x
 * exposes `nmod_t mod` directly on the matrix struct). */
static void fill_uniform(nmod_mat_t A, uint64_t seed) {
    uint64_t st = seed;
    ulong p = A->mod.n;
    for (slong i = 0; i < nmod_mat_nrows(A); ++i)
        for (slong j = 0; j < nmod_mat_ncols(A); ++j) {
            uint64_t r = splitmix64(&st);
            nmod_mat_set_entry(A, i, j, (ulong)(r % (uint64_t)p));
        }
}

static void fill_uniform_vec(ulong* v, slong n, ulong p, uint64_t seed) {
    uint64_t st = seed;
    for (slong i = 0; i < n; ++i) {
        uint64_t r = splitmix64(&st);
        v[i] = (ulong)(r % (uint64_t)p);
    }
}

/* ---------- per-operation timers ---------- */

static void dump_matrix(const nmod_mat_t A) {
    for (slong i = 0; i < nmod_mat_nrows(A); ++i)
        for (slong j = 0; j < nmod_mat_ncols(A); ++j)
            rect_gemm_print_residue(nmod_mat_get_entry(A, i, j), i == 0 && j == 0);
    puts("");
}

enum rect_product {
    AUTO, CLASSICAL, THREADED, STRASSEN, ADD,
};
static const char* const rect_configs[] = {
    "auto", "classical", "classical-threaded", "strassen", "add",
};

typedef int (*gr_product)(gr_mat_t, const gr_mat_t, const gr_mat_t, gr_ctx_t);
enum gr_carrier { GR_WORD, GR_U32, GR_INTEGER };
#define GR_PRODUCTS(NAME, CARRIER) \
    {"gr-" NAME "-auto", CARRIER, gr_mat_mul}, \
    {"gr-" NAME "-classical", CARRIER, gr_mat_mul_classical}, \
    {"gr-" NAME "-strassen", CARRIER, gr_mat_mul_strassen}, \
    {"gr-" NAME "-waksman", CARRIER, gr_mat_mul_waksman}
static const struct {
    const char* name;
    enum gr_carrier carrier;
    gr_product multiply;
} gr_configs[] = {
    GR_PRODUCTS("nmod", GR_WORD),
    GR_PRODUCTS("nmod32", GR_U32),
    {"gr-nmod-rosowski", GR_WORD, gr_mat_mul_rosowski},
    {"gr-nmod32-rosowski", GR_U32, gr_mat_mul_rosowski},
    {"gr-fmpz-mod", GR_INTEGER, gr_mat_mul},
};
#undef GR_PRODUCTS

static int rect_multiply(enum rect_product config, nmod_mat_t C, const nmod_mat_t A, const nmod_mat_t B) {
    switch (config) {
        case AUTO: nmod_mat_mul(C, A, B); break;
        case CLASSICAL: nmod_mat_mul_classical(C, A, B); break;
        case THREADED: nmod_mat_mul_classical_threaded(C, A, B); break;
        case STRASSEN: nmod_mat_mul_strassen(C, A, B); break;
        case ADD: nmod_mat_addmul(C, C, A, B); break;
    }
    return 0;
}

static int mul_sample(nmod_mat_t C, const nmod_mat_t A, const nmod_mat_t B, int owned,
                      enum rect_product config) {
    if (owned) nmod_mat_init(C, nmod_mat_nrows(A), nmod_mat_ncols(B), A->mod.n);
    int status = rect_multiply(config, C, A, B);
    if (owned) nmod_mat_clear(C);
    return status;
}

static int bench_mul(const char* field_label, GemmCell cell, ulong p,
                      int warmup, int iters, int paired, int dump, enum rect_product config) {
    const slong m = (slong)cell.m, k = (slong)cell.k, n = (slong)cell.n;
    nmod_mat_t A, B, C;
    nmod_mat_init(A, m, k, p);
    nmod_mat_init(B, k, n, p);
    fill_uniform(A, cell.seed_a);
    fill_uniform(B, cell.seed_b);

    const int owned = paired && !dump;
    if (!owned) nmod_mat_init(C, m, n, p);
    int status = 0;
    if (dump) {
        status = rect_multiply(config, C, A, B);
        if (!status) {
            dump_matrix(A);
            dump_matrix(B);
            dump_matrix(C);
        }
    } else {
        for (int i = 0; i < warmup && !status; ++i) status = mul_sample(C, A, B, owned, config);

        uint64_t total_ns = 0;
        int actual_iters = 0;
        for (int i = 0; i < iters && !status; ++i) {
            uint64_t t0 = monotonic_ns();
            status = mul_sample(C, A, B, owned, config);
            total_ns += monotonic_ns() - t0;
            ++actual_iters;
            if (total_ns >= kCellBudgetNs) break;
        }
        if (!status) {
            uint64_t mean_ns = total_ns / (uint64_t)actual_iters;
            double tput = (2.0 * (double)m * (double)k * (double)n)
                          / ((double)mean_ns * 1.0e-9);
            const char* regime = paired ? "uniform_rect_owned" : "uniform";
            if (total_ns >= kCellBudgetNs)
                warn_early_exit("fgemm", field_label, n, regime, total_ns);
            emit_csv("fgemm", field_label, m, k, n, regime, cell.seed_a, mean_ns, tput);
        }
    }

    nmod_mat_clear(A);
    nmod_mat_clear(B);
    if (!owned) nmod_mat_clear(C);
    return status;
}

static int fill_gr(gr_mat_t mat, ulong p, uint64_t seed, gr_ctx_t ctx) {
    int status = GR_SUCCESS;
    for (slong i = 0; i < mat->r; ++i)
        for (slong j = 0; j < mat->c; ++j)
            status |= gr_set_ui(gr_mat_entry_ptr(mat, i, j, ctx), splitmix64(&seed) % p, ctx);
    return status;
}

static int dump_gr(gr_mat_t mat, enum gr_carrier carrier, gr_ctx_t ctx) {
    fmpz_t integer;
    fmpz_init(integer);
    int status = GR_SUCCESS;
    for (slong i = 0; i < mat->r; ++i) {
        for (slong j = 0; j < mat->c; ++j) {
            gr_srcptr entry = gr_mat_entry_ptr(mat, i, j, ctx);
            /* The nmod32 context stores canonical uint32_t residues and
             * supplies no generic GET_FMPZ method. */
            ulong residue;
            if (carrier == GR_U32) {
                residue = *(const uint32_t*)entry;
            } else {
                status |= gr_get_fmpz(integer, entry, ctx);
                residue = fmpz_get_ui(integer);
            }
            rect_gemm_print_residue(residue, !i && !j);
        }
    }
    puts("");
    fmpz_clear(integer);
    return status;
}

static void emit_rect_mean(const char* field, GemmCell cell, uint64_t total, int iters) {
    const uint64_t mean = total / (uint64_t)iters;
    const double work = 2.0 * (double)cell.m * (double)cell.k * (double)cell.n;
    emit_csv("fgemm", field, cell.m, cell.k, cell.n, "uniform_rect_owned", cell.seed_a,
             mean, work / (mean * 1e-9));
}

static int bench_gr(const char* field, RectGemm rect, size_t config, int warmup, int iters) {
    GemmCell cell = rect.cell;
    const enum gr_carrier carrier = gr_configs[config].carrier;
    gr_ctx_t ctx;
    int status = GR_SUCCESS;
    if (carrier == GR_WORD) {
        status = gr_ctx_init_nmod(ctx, rect.field);
    } else if (carrier == GR_U32) {
        status = gr_ctx_init_nmod32(ctx, rect.field);
    } else {
        fmpz_t p;
        fmpz_init_set_ui(p, rect.field);
        gr_ctx_init_fmpz_mod(ctx, p);
        fmpz_clear(p);
    }
    if (status != GR_SUCCESS) return 4;

    gr_mat_t A, B;
    gr_mat_init(A, cell.m, cell.k, ctx);
    gr_mat_init(B, cell.k, cell.n, ctx);
    status = fill_gr(A, rect.field, cell.seed_a, ctx) | fill_gr(B, rect.field, cell.seed_b, ctx);
    uint64_t total = 0;
    for (int i = rect.dump ? 0 : -warmup; i < (rect.dump ? 1 : iters) && !status; ++i) {
        const uint64_t start = monotonic_ns();
        gr_mat_t C;
        gr_mat_init(C, cell.m, cell.n, ctx);
        status = gr_configs[config].multiply(C, A, B, ctx);
        if (rect.dump && !status) {
            status |= dump_gr(A, carrier, ctx);
            status |= dump_gr(B, carrier, ctx);
            status |= dump_gr(C, carrier, ctx);
        }
        gr_mat_clear(C, ctx);
        if (i >= 0) total += monotonic_ns() - start;
    }
    if (!rect.dump && !status) emit_rect_mean(field, cell, total, iters);
    gr_mat_clear(A, ctx);
    gr_mat_clear(B, ctx);
    gr_ctx_clear(ctx);
    return status == GR_SUCCESS ? 0 : 4;
}

static int bench_fmpz_mod(const char* field, RectGemm rect, int warmup, int iters) {
    GemmCell cell = rect.cell;
    fmpz_t p;
    fmpz_init_set_ui(p, rect.field);
    fmpz_mod_ctx_t ctx;
    fmpz_mod_ctx_init(ctx, p);
    fmpz_clear(p);

    fmpz_mod_mat_t A, B;
    fmpz_mod_mat_init(A, cell.m, cell.k, ctx);
    fmpz_mod_mat_init(B, cell.k, cell.n, ctx);
    fmpz_mod_mat_struct* inputs[] = {A, B};
    uint64_t seeds[] = {cell.seed_a, cell.seed_b};
    const slong rows[] = {cell.m, cell.k, cell.m};
    const slong cols[] = {cell.k, cell.n, cell.n};
    for (size_t t = 0; t < 2; ++t)
        for (slong i = 0; i < rows[t]; ++i)
            for (slong j = 0; j < cols[t]; ++j)
                fmpz_set_ui(fmpz_mod_mat_entry(inputs[t], i, j), splitmix64(&seeds[t]) % rect.field);

    uint64_t total = 0;
    for (int i = rect.dump ? 0 : -warmup; i < (rect.dump ? 1 : iters); ++i) {
        const uint64_t start = monotonic_ns();
        fmpz_mod_mat_t C;
        fmpz_mod_mat_init(C, cell.m, cell.n, ctx);
        fmpz_mod_mat_mul(C, A, B, ctx);
        if (rect.dump) {
            fmpz_mod_mat_struct* matrices[] = {A, B, C};
            for (size_t t = 0; t < 3; ++t) {
                for (slong row = 0; row < rows[t]; ++row)
                    for (slong col = 0; col < cols[t]; ++col)
                        rect_gemm_print_residue(fmpz_get_ui(fmpz_mod_mat_entry(matrices[t], row, col)),
                                                !row && !col);
                puts("");
            }
        }
        fmpz_mod_mat_clear(C, ctx);
        if (i >= 0) total += monotonic_ns() - start;
    }
    if (!rect.dump) emit_rect_mean(field, cell, total, iters);
    fmpz_mod_mat_clear(A, ctx);
    fmpz_mod_mat_clear(B, ctx);
    fmpz_mod_ctx_clear(ctx);
    return 0;
}

static int bench_fq_nmod(const char* field, RectGemm rect, int warmup, int iters) {
    GemmCell cell = rect.cell;
    nmod_poly_t linear;
    nmod_poly_init(linear, rect.field);
    nmod_poly_set_coeff_ui(linear, 0, 1);
    nmod_poly_set_coeff_ui(linear, 1, 1);
    fq_nmod_ctx_t ctx;
    fq_nmod_ctx_init_modulus(ctx, linear, "x");
    nmod_poly_clear(linear);

    fq_nmod_mat_t A, B;
    fq_nmod_mat_init(A, cell.m, cell.k, ctx);
    fq_nmod_mat_init(B, cell.k, cell.n, ctx);
    fq_nmod_mat_struct* inputs[] = {A, B};
    uint64_t seeds[] = {cell.seed_a, cell.seed_b};
    for (size_t t = 0; t < 2; ++t)
        for (slong i = 0; i < fq_nmod_mat_nrows(inputs[t], ctx); ++i)
            for (slong j = 0; j < fq_nmod_mat_ncols(inputs[t], ctx); ++j)
                fq_nmod_set_ui(fq_nmod_mat_entry(inputs[t], i, j),
                               splitmix64(&seeds[t]) % rect.field, ctx);

    uint64_t total = 0;
    for (int i = rect.dump ? 0 : -warmup; i < (rect.dump ? 1 : iters); ++i) {
        const uint64_t start = monotonic_ns();
        fq_nmod_mat_t C;
        fq_nmod_mat_init(C, cell.m, cell.n, ctx);
        fq_nmod_mat_mul(C, A, B, ctx);
        if (rect.dump) {
            fq_nmod_mat_struct* matrices[] = {A, B, C};
            for (size_t t = 0; t < 3; ++t) {
                for (slong row = 0; row < fq_nmod_mat_nrows(matrices[t], ctx); ++row)
                    for (slong col = 0; col < fq_nmod_mat_ncols(matrices[t], ctx); ++col)
                        rect_gemm_print_residue(nmod_poly_get_coeff_ui(fq_nmod_mat_entry(matrices[t], row, col), 0),
                                                !row && !col);
                puts("");
            }
        }
        fq_nmod_mat_clear(C, ctx);
        if (i >= 0) total += monotonic_ns() - start;
    }
    if (!rect.dump) emit_rect_mean(field, cell, total, iters);
    fq_nmod_mat_clear(A, ctx);
    fq_nmod_mat_clear(B, ctx);
    fq_nmod_ctx_clear(ctx);
    return 0;
}


static void bench_lu(const char* field_label, slong n, ulong p,
                     uint64_t seed, int warmup, int iters) {
    /* nmod_mat_lu mutates in place (writes the LU factors back), so
     * we copy from A0 each iteration. */
    nmod_mat_t A0, A;
    nmod_mat_init(A0, n, n, p);
    nmod_mat_init(A, n, n, p);
    fill_uniform(A0, seed);

    slong* P = (slong*)flint_malloc(sizeof(slong) * n);

    /* warmup */
    for (int i = 0; i < warmup; ++i) {
        nmod_mat_set(A, A0);
        (void)nmod_mat_lu(P, A, /*rank_check=*/0);
    }

    uint64_t total_ns = 0;
    int actual_iters = 0;
    int early_exit = 0;
    for (int i = 0; i < iters; ++i) {
        nmod_mat_set(A, A0);
        uint64_t t0 = monotonic_ns();
        (void)nmod_mat_lu(P, A, 0);
        total_ns += monotonic_ns() - t0;
        ++actual_iters;
        if (total_ns >= kCellBudgetNs) { early_exit = 1; break; }
    }
    uint64_t mean_ns = total_ns / (uint64_t)actual_iters;
    double tput = ((double)n * (double)n * (double)n)
                  / ((double)mean_ns * 1.0e-9);
    if (early_exit) warn_early_exit("pluq", field_label, n, "uniform", total_ns);
    emit_csv("pluq", field_label, n, n, n, "uniform", seed, mean_ns, tput);

    flint_free(P);
    nmod_mat_clear(A0);
    nmod_mat_clear(A);
}

static void bench_rref(const char* field_label, slong n, ulong p,
                       uint64_t seed, int warmup, int iters) {
    nmod_mat_t A0, A;
    nmod_mat_init(A0, n, n, p);
    nmod_mat_init(A, n, n, p);
    fill_uniform(A0, seed);

    for (int i = 0; i < warmup; ++i) {
        nmod_mat_set(A, A0);
        (void)nmod_mat_rref(A);
    }

    uint64_t total_ns = 0;
    int actual_iters = 0;
    int early_exit = 0;
    for (int i = 0; i < iters; ++i) {
        nmod_mat_set(A, A0);
        uint64_t t0 = monotonic_ns();
        (void)nmod_mat_rref(A);
        total_ns += monotonic_ns() - t0;
        ++actual_iters;
        if (total_ns >= kCellBudgetNs) { early_exit = 1; break; }
    }
    uint64_t mean_ns = total_ns / (uint64_t)actual_iters;
    double tput = ((double)n * (double)n * (double)n)
                  / ((double)mean_ns * 1.0e-9);
    if (early_exit) warn_early_exit("echelon", field_label, n, "uniform", total_ns);
    emit_csv("echelon", field_label, n, n, n, "uniform", seed, mean_ns, tput);

    nmod_mat_clear(A0);
    nmod_mat_clear(A);
}

static int bench_inv(const char* field_label, slong n, ulong p,
                      uint64_t seed, int warmup, int iters, int require_success) {
    nmod_mat_t A, X;
    nmod_mat_init(A, n, n, p);
    nmod_mat_init(X, n, n, p);
    fill_uniform(A, seed);

    for (int i = 0; i < warmup; ++i) (void)nmod_mat_inv(X, A);

    uint64_t total_ns = 0;
    int actual_iters = 0;
    int early_exit = 0;
    int success = 1;
    for (int i = 0; i < iters; ++i) {
        uint64_t t0 = monotonic_ns();
        success = nmod_mat_inv(X, A);
        total_ns += monotonic_ns() - t0;
        ++actual_iters;
        if (total_ns >= kCellBudgetNs) { early_exit = 1; break; }
    }
    uint64_t mean_ns = total_ns / (uint64_t)actual_iters;
    double tput = ((double)n * (double)n * (double)n)
                  / ((double)mean_ns * 1.0e-9);
    if (early_exit) warn_early_exit("invert", field_label, n, "uniform", total_ns);
    if (!require_success || success)
        emit_csv("invert", field_label, n, n, n, "uniform", seed, mean_ns, tput);

    nmod_mat_clear(A);
    nmod_mat_clear(X);
    return require_success && !success ? 3 : 0;
}

static int bench_solve(const char* field_label, slong n, ulong p,
                        uint64_t seed, int warmup, int iters, int require_success) {
    /* nmod_mat_solve takes A x = B as matrices; we run with B as a
     * single column so it matches the fflas-ffpack/NTL `solve(Ax=b)`
     * shape. */
    nmod_mat_t A, B, X;
    nmod_mat_init(A, n, n, p);
    nmod_mat_init(B, n, 1, p);
    nmod_mat_init(X, n, 1, p);
    fill_uniform(A, seed);

    /* fill B (n×1) deterministically */
    {
        uint64_t st = seed ^ 0xDEADBEEFCAFEBABEULL;
        for (slong i = 0; i < n; ++i)
            nmod_mat_set_entry(B, i, 0,
                (ulong)(splitmix64(&st) % (uint64_t)p));
    }

    for (int i = 0; i < warmup; ++i) (void)nmod_mat_solve(X, A, B);

    uint64_t total_ns = 0;
    int actual_iters = 0;
    int early_exit = 0;
    int success = 1;
    for (int i = 0; i < iters; ++i) {
        uint64_t t0 = monotonic_ns();
        success = nmod_mat_solve(X, A, B);
        total_ns += monotonic_ns() - t0;
        ++actual_iters;
        if (total_ns >= kCellBudgetNs) { early_exit = 1; break; }
    }
    uint64_t mean_ns = total_ns / (uint64_t)actual_iters;
    double tput = ((double)n * (double)n * (double)n)
                  / ((double)mean_ns * 1.0e-9);
    if (early_exit) warn_early_exit("solve", field_label, n, "uniform", total_ns);
    if (!require_success || success)
        emit_csv("solve", field_label, n, n, n, "uniform", seed, mean_ns, tput);

    nmod_mat_clear(A);
    nmod_mat_clear(B);
    nmod_mat_clear(X);
    return require_success && !success ? 3 : 0;
}

static void bench_charpoly(const char* field_label, slong n, ulong p,
                           uint64_t seed, int warmup, int iters) {
    nmod_mat_t A;
    nmod_mat_init(A, n, n, p);
    fill_uniform(A, seed);
    nmod_poly_t f;
    nmod_poly_init(f, p);

    for (int i = 0; i < warmup; ++i) nmod_mat_charpoly(f, A);

    uint64_t total_ns = 0;
    int actual_iters = 0;
    int early_exit = 0;
    for (int i = 0; i < iters; ++i) {
        uint64_t t0 = monotonic_ns();
        nmod_mat_charpoly(f, A);
        total_ns += monotonic_ns() - t0;
        ++actual_iters;
        if (total_ns >= kCellBudgetNs) { early_exit = 1; break; }
    }
    uint64_t mean_ns = total_ns / (uint64_t)actual_iters;
    double tput = ((double)n * (double)n * (double)n)
                  / ((double)mean_ns * 1.0e-9);
    if (early_exit) warn_early_exit("charpoly", field_label, n, "uniform", total_ns);
    emit_csv("charpoly", field_label, n, n, n, "uniform", seed, mean_ns, tput);

    nmod_poly_clear(f);
    nmod_mat_clear(A);
}

static void bench_minpoly(const char* field_label, slong n, ulong p,
                          uint64_t seed, int warmup, int iters, int dump) {
    nmod_mat_t A;
    nmod_mat_init(A, n, n, p);
    fill_uniform(A, seed);
    nmod_poly_t f;
    nmod_poly_init(f, p);
    if (dump) {
        nmod_mat_minpoly(f, A);
        dump_matrix(A);
        for (slong i = 0; i < nmod_poly_length(f); ++i)
            rect_gemm_print_residue(nmod_poly_get_coeff_ui(f, i), i == 0);
        puts("");
        nmod_poly_clear(f);
        nmod_mat_clear(A);
        return;
    }

    for (int i = 0; i < warmup; ++i) nmod_mat_minpoly(f, A);

    uint64_t total_ns = 0;
    int actual_iters = 0;
    int early_exit = 0;
    for (int i = 0; i < iters; ++i) {
        uint64_t t0 = monotonic_ns();
        nmod_mat_minpoly(f, A);
        total_ns += monotonic_ns() - t0;
        ++actual_iters;
        if (total_ns >= kCellBudgetNs) { early_exit = 1; break; }
    }
    uint64_t mean_ns = total_ns / (uint64_t)actual_iters;
    /* minpoly normalizer is n^4 per benchmarks/README.md schema. */
    double tput = ((double)n * (double)n * (double)n * (double)n)
                  / ((double)mean_ns * 1.0e-9);
    if (early_exit) warn_early_exit("minpoly", field_label, n, "uniform", total_ns);
    emit_csv("minpoly", field_label, n, n, n, "uniform", seed, mean_ns, tput);

    nmod_poly_clear(f);
    nmod_mat_clear(A);
}

/* ---------- per-field driver ---------- */

static void run_field(ulong p, const char* field_label,
                      uint64_t master_seed,
                      int warmup, int iters,
                      const slong* dense_sizes, size_t n_dense,
                      const slong* poly_sizes, size_t n_poly) {
    fprintf(stderr, "[flint_bench] field=%s p=%lu dense_sizes=", field_label, p);
    for (size_t i = 0; i < n_dense; ++i) fprintf(stderr, "%ld ", (long)dense_sizes[i]);
    fprintf(stderr, "poly_sizes=");
    for (size_t i = 0; i < n_poly; ++i) fprintf(stderr, "%ld ", (long)poly_sizes[i]);
    fprintf(stderr, "\n");

    for (size_t si = 0; si < n_dense; ++si) {
        slong n = dense_sizes[si];
        uint64_t seed = derive_seed(master_seed, "fgemm", 0, si, 0);
        bench_mul(field_label, (GemmCell){n, n, n, seed, seed ^ 0x1111111111111111ULL},
                  p, warmup, iters, 0, 0, AUTO);
        bench_lu(field_label, n, p,
                 derive_seed(master_seed, "pluq", 1, si, 0),
                 warmup, iters);
        bench_rref(field_label, n, p,
                   derive_seed(master_seed, "echelon", 2, si, 0),
                   warmup, iters);
        bench_inv(field_label, n, p,
                  derive_seed(master_seed, "invert", 3, si, 0),
                  warmup, iters, 0);
        bench_solve(field_label, n, p,
                    derive_seed(master_seed, "solve", 4, si, 0),
                    warmup, iters, 0);
    }
    for (size_t ci = 0; ci < n_poly; ++ci) {
        bench_charpoly(field_label, poly_sizes[ci], p,
                       derive_seed(master_seed, "charpoly", 5, ci, 0),
                       warmup, iters);
        bench_minpoly(field_label, poly_sizes[ci], p,
                      derive_seed(master_seed, "minpoly", 6, ci, 0),
                      warmup, iters, 0);
    }
}

static const char* DENSE_OPS[] = {"rref", "invert", "solve", "charpoly", "minpoly", "fgemm"};
/* The dense product cell covers the Mersenne prime 2^31-1 only. */
static const uint64_t DENSE_FGEMM_FIELD = UINT64_C(2147483647);

static int dense_op_supported(size_t op, uint64_t field_id) {
    return strcmp(DENSE_OPS[op], "fgemm") || field_id == DENSE_FGEMM_FIELD;
}

static int run_dense_cell(const char* op, const char* prime, const char* order,
                          uint64_t seed, int dump) {
    uint64_t field_id;
    size_t order_value;
    if (!dense_cell_parse(prime, order, &field_id, &order_value)) return 2;
    const char* label = rect_gemm_prime_label(field_id);
    if (!label) return 2;
    const ulong p = (ulong)field_id;
    const slong n = (slong)order_value;

    size_t index = 0;
    while (index < sizeof(DENSE_OPS) / sizeof(*DENSE_OPS) && strcmp(op, DENSE_OPS[index]))
        ++index;
    if (index == sizeof(DENSE_OPS) / sizeof(*DENSE_OPS) || !dense_op_supported(index, field_id)) return 2;
    if (dump && strcmp(op, "minpoly") && strcmp(op, "fgemm")) return 2;

    switch (index) {
        case 0: bench_rref(label, n, p, seed, 0, 1); break;
        case 1: return bench_inv(label, n, p, seed, 0, 1, 1);
        case 2: return bench_solve(label, n, p, seed, 0, 1, 1);
        case 3: bench_charpoly(label, n, p, seed, 0, 1); break;
        case 4: bench_minpoly(label, n, p, seed, 0, 1, dump); break;
        case 5: return bench_mul(label, (GemmCell){n, n, n, seed, seed ^ 0x1111111111111111ULL},
                                 p, 0, 1, 0, dump, AUTO);
    }
    return 0;
}

int main(int argc, char** argv) {
    kCellBudgetNs = reference_cell_budget_ns();
    if (argc == 2 && strcmp(argv[1], "--rect-config-list") == 0) {
        for (size_t i = 0; i < sizeof(rect_configs) / sizeof(*rect_configs); ++i)
            puts(rect_configs[i]);
        for (size_t i = 0; i < sizeof(gr_configs) / sizeof(*gr_configs); ++i)
            puts(gr_configs[i].name);
        puts("fmpz-mod");
        puts("fq-nmod");
        return 0;
    }

    RectGemm rect = {0};
    const char* dense_op = NULL;
    const char* dense_prime = NULL;
    const char* dense_order = NULL;
    const char* seed_arg = NULL;
    int dense_list = 0;
    int dense_dump = 0;
    uint64_t master_seed = 0x6F73AC91D31E4A7CULL;
    int warmup = 3;
    int iters  = 5;
    int smoke  = 0;
    int large  = 0;

    for (int i = 1; i < argc; ++i) {
        if (strcmp(argv[i], "--seed") == 0 && i + 1 < argc) {
            seed_arg = argv[++i];
            master_seed = (uint64_t)strtoull(seed_arg, NULL, 0);
        } else if (strcmp(argv[i], "--warmup") == 0 && i + 1 < argc) {
            warmup = (int)strtol(argv[++i], NULL, 10);
        } else if (strcmp(argv[i], "--iters") == 0 && i + 1 < argc) {
            iters  = (int)strtol(argv[++i], NULL, 10);
        } else if (strcmp(argv[i], "--dense-list") == 0) {
            dense_list = 1;
        } else if ((strcmp(argv[i], "--dense-cell") == 0 || strcmp(argv[i], "--dense-smoke") == 0)
                   && argc - i > 3 && !dense_op) {
            dense_dump = strcmp(argv[i], "--dense-smoke") == 0;
            dense_op = argv[++i];
            dense_prime = argv[++i];
            dense_order = argv[++i];
        } else if (strcmp(argv[i], "--smoke") == 0) {
            smoke = 1;
        } else if (strcmp(argv[i], "--large") == 0) {
            large = 1;
        } else {
            int parsed = rect_gemm_parse(&rect, argc, argv, &i);
            if (parsed > 0) continue;
            if (parsed < 0) return 2;
            fprintf(stderr,
                    "usage: flint_bench [--seed N] [--warmup K] [--iters K] "
                    "[--smoke] [--large] " GF2_RECT_GEMM_USAGE
                    " [--dense-list | --dense-cell|--dense-smoke OP P N]\n");
            return 2;
        }
    }

    /* Force single-thread to satisfy the single-thread requirement of the same-hardware requirement (@/issue/1d6043e8). */
    flint_set_num_threads(1);
    if (dense_list || dense_op) {
        if (rect.field || rect.config || smoke || large || (dense_list && dense_op)) {
            fprintf(stderr, "conflicting dense cell options\n");
            return 2;
        }
        if (dense_list) {
            for (size_t i = 0; i < COMPARISON_PRIME_COUNT; ++i) {
                const ComparisonPrime* field = &comparison_primes[i];
                if (!field->shared) continue;
                for (size_t op = 0; op < sizeof(DENSE_OPS) / sizeof(*DENSE_OPS); ++op)
                    if (dense_op_supported(op, field->modulus))
                        printf("%s,%lu,%d\n", DENSE_OPS[op], (ulong)field->modulus, DENSE_CELL_MAX_ORDER);
            }
            return 0;
        }
        uint64_t seed = DENSE_CELL_DEFAULT_SEED;
        if (seed_arg && !dense_cell_seed_parse(seed_arg, &seed)) {
            fprintf(stderr, "invalid dense cell seed\n");
            return 2;
        }
        int status = run_dense_cell(dense_op, dense_prime, dense_order, seed, dense_dump);
        if (status == 2) fprintf(stderr, "unsupported FLINT dense cell\n");
        if (status == 3) fprintf(stderr, "seeded uniform input is singular\n");
        flint_cleanup();
        return status;
    }
    if (rect.config && !rect.field) return 2;
    if (rect.field != 0) {
        const char* label = rect_gemm_prime_label(rect.field);
        if (rect.binary || !label || smoke || large || warmup < 0 || iters < 1) {
            fprintf(stderr, "unsupported prime or conflicting rectangle options\n");
            return 2;
        }
        int status = 2;
        const int config = rect_gemm_config(&rect, rect_configs, sizeof(rect_configs) / sizeof(*rect_configs));
        if (config >= 0) {
            status = bench_mul(label, rect.cell, rect.field, warmup, iters, 1, rect.dump,
                               (enum rect_product)config);
        } else if (!strcmp(rect.config, "fmpz-mod")) {
            status = bench_fmpz_mod(label, rect, warmup, iters);
        } else if (!strcmp(rect.config, "fq-nmod")) {
            status = bench_fq_nmod(label, rect, warmup, iters);
        } else {
            for (size_t i = 0; i < sizeof(gr_configs) / sizeof(*gr_configs); ++i)
                if (!strcmp(rect.config, gr_configs[i].name))
                    status = bench_gr(label, rect, i, warmup, iters);
        }
        flint_cleanup();
        return status;
    }

    fprintf(stderr,
            "[flint_bench] master_seed=0x%llx warmup=%d iters=%d "
            "smoke=%d large=%d threads=%d\n",
            (unsigned long long)master_seed, warmup, iters, smoke, large,
            flint_get_num_threads());

    static const slong dense_smoke[] = { 16 };
    static const slong dense_default[] = { 64 };
    static const slong dense_large[] = { 64, 256, 1024 };
    static const slong poly_smoke[] = { 16 };
    static const slong poly_default[] = { 64 };
    static const slong poly_large[] = { 64, 256 };

    const slong* dense_sizes;
    size_t n_dense;
    const slong* poly_sizes;
    size_t n_poly;

    if (smoke) {
        dense_sizes = dense_smoke; n_dense = 1;
        poly_sizes  = poly_smoke;  n_poly  = 1;
        warmup = 0;
        iters  = 1;
    } else if (large) {
        dense_sizes = dense_large; n_dense = 3;
        poly_sizes  = poly_large;  n_poly  = 2;
    } else {
        dense_sizes = dense_default; n_dense = 1;
        poly_sizes  = poly_default;  n_poly  = 1;
    }

    for (size_t i = 0; i < COMPARISON_PRIME_COUNT; ++i) {
        const ComparisonPrime* field = &comparison_primes[i];
        if (field->shared)
            run_field((ulong)field->modulus, field->label, master_seed ^ field->seed_salt,
                      warmup, iters, dense_sizes, n_dense, poly_sizes, n_poly);
    }

    flint_cleanup();
    return 0;
}
