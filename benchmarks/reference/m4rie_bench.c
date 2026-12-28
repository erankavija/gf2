/* Seeded M4RIE dense reference kernels with polynomial-residue bit indexing. */


/* Need _POSIX_C_SOURCE >= 199309L for clock_gettime / CLOCK_MONOTONIC under
 * the strict c11 + glibc combination the container's gcc-12 ships with. */
#define _POSIX_C_SOURCE 200809L

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#include <time.h>

#include <m4ri/m4ri.h>
#include "m4rie_map.h"

#include "dense_cell_args.h"
#include "rect_gemm.h"
#include "seed_helpers.h"

/* Local thin wrappers around the shared seed helpers. */
static inline uint64_t splitmix64(uint64_t* state) {
    return gf2_bench_splitmix64(state);
}

static inline uint64_t derive_seed(uint64_t master, const char* tag,
                                   uint64_t op_idx, uint64_t size_idx,
                                   uint64_t regime_idx) {
    return gf2_bench_derive_seed(master, tag, op_idx, size_idx, regime_idx);
}

/* ──────────────── gf2-core primitive polynomials ─────────────────────
 *
 * Hard-coded so the harness fails to compile if the values drift away
 * from `crates/gf2-core/src/primitive_polys.rs`. A semantics-changing
 * polynomial swap on the gf2-core side will break smoke before the
 * timing run starts.
 */
enum {
    kGf2corePoly_m04 = 0x13u,
    kGf2corePoly_m08 = 0x11du,
    kGf2corePoly_m16 = 0x1002du,
};

/* Reference (used for smoke only): scalar GF(2^m) multiply purely from
 * the polynomial bits. This is the canonical witness — NO calls into
 * M4RIE / M4RI. Schoolbook shift-and-reduce. */
static word ref_gf2m_mul(word a, word b, word minpoly, int m) {
    word mask = ((word)1 << m) - 1;
    word result = 0;
    a &= mask;
    b &= mask;
    for (int i = 0; i < m; ++i) {
        if (b & 1) result ^= a;
        word msb = a >> (m - 1);
        a = (a << 1) & mask;
        if (msb) a ^= (minpoly & mask);
        b >>= 1;
    }
    return result;
}

/* ──────────────── deterministic matrix fill ──────────────────────────
 *
 * Generate uniform random elements in [0, 2^m) using the shared
 * SplitMix64 stream. Each element consumes one full 64-bit splitmix
 * draw and is masked to m bits, mirroring how a Rust-side gf2-core
 * benchmark filling the same shape with the same seed would draw bits.
 */
static void fill_uniform_gf2m(mzed_t* A, int m, uint64_t seed) {
    word mask = ((word)1 << m) - 1;
    uint64_t st = seed;
    for (rci_t r = 0; r < A->nrows; ++r) {
        for (rci_t c = 0; c < A->ncols; ++c) {
            uint64_t v = splitmix64(&st);
            mzed_write_elem(A, r, c, (word)(v & mask));
        }
    }
}

/* Build a rank-`rank` n×n GF(2^m) matrix as L*R (L is n×rank, R is
 * rank×n, both uniform). mzed_mul then has rank exactly `rank`. */
static mzed_t* alloc_rank_deficient(const gf2e* ff, int m, rci_t n,
                                    rci_t rank, uint64_t seed) {
    mzed_t* L = mzed_init(ff, n, rank);
    mzed_t* R = mzed_init(ff, rank, n);
    fill_uniform_gf2m(L, m, seed ^ 0xA5A5A5A5A5A5A5A5ULL);
    fill_uniform_gf2m(R, m, seed ^ 0x5A5A5A5A5A5A5A5AULL);
    mzed_t* A = mzed_init(ff, n, n);
    mzed_mul(A, L, R);
    mzed_free(L);
    mzed_free(R);
    return A;
}

static uint64_t monotonic_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

static const char* field_tag_for_m(int m) {
    switch (m) {
        case 2:  return "GF(2^2)";
        case 3:  return "GF(2^3)";
        case 4:  return "GF(2^4)";
        case 5:  return "GF(2^5)";
        case 6:  return "GF(2^6)";
        case 7:  return "GF(2^7)";
        case 8:  return "GF(2^8)";
        case 16: return "GF(2^16)";
        default: return "GF(2^?)";
    }
}

static void print_row(const char* op, int m_field,
                     size_t mr, size_t k, size_t n,
                     const char* regime,
                     uint64_t seed,
                     uint64_t wall_ns,
                     double throughput_ops) {
    printf("m4rie,%s,%s,%zu,%zu,%zu,%s,%llu,%llu,%.6e",
           op, field_tag_for_m(m_field),
           mr, k, n, regime,
           (unsigned long long)seed,
           (unsigned long long)wall_ns,
           throughput_ops);
}

static void emit_csv(const char* op, int m_field, size_t mr, size_t k, size_t n,
                     const char* regime, uint64_t seed, uint64_t wall_ns, double throughput_ops) {
    print_row(op, m_field, mr, k, n, regime, seed, wall_ns, throughput_ops);
    putchar('\n');
    fflush(stdout);
}

/* ──────────────── timing benchmarks ──────────────────────────────────
 *
 * matmul: square A * B over GF(2^m). Throughput normalizer mirrors the
 * fflas-ffpack convention (2 * n^3 — see benchmarks/README.md § *CSV
 * schema*) so an n=1024 cell over GF(2^8) reports the same kind of
 * Gops/s number the existing fflas/M4RI rows do.
 */
static void dump_matrix(const mzed_t* A) {
    for (rci_t i = 0; i < A->nrows; ++i)
        for (rci_t j = 0; j < A->ncols; ++j)
            rect_gemm_print_residue(mzed_read_elem(A, i, j), i == 0 && j == 0);
    puts("");
}

enum rect_product {
    AUTO, ADD_AUTO, NJ, NJ_SINGLE, ADD_NJ, NAIVE, ADD_NAIVE, KARATSUBA,
    ADD_KARATSUBA, PACKED_BLM, ADD_PACKED_BLM,
    STRASSEN_BASE, STRASSEN_17, STRASSEN_9, STRASSEN_5,
    ADD_STRASSEN_BASE, ADD_STRASSEN_17, ADD_STRASSEN_9, ADD_STRASSEN_5,
    SLICED_KARATSUBA, SLICED_ADD_KARATSUBA, SLICED_NAIVE,
    SLICED_BLM_DJB, SLICED_BLM_DIRECT, SLICED_ADD_BLM_DJB, SLICED_ADD_BLM_DIRECT,
};
static const char* const rect_configs[] = {
    "auto", "add-auto", "newton-john", "newton-john-single", "add-newton-john",
    "naive", "add-naive", "packed-karatsuba", "add-packed-karatsuba",
    "packed-blm", "add-packed-blm",
    "strassen-base", "strassen-17", "strassen-9", "strassen-5",
    "add-strassen-base", "add-strassen-17", "add-strassen-9", "add-strassen-5",
    "sliced-karatsuba", "sliced-add-karatsuba", "sliced-naive",
    "sliced-blm-djb", "sliced-blm-direct", "sliced-add-blm-djb", "sliced-add-blm-direct",
};

static int strassen_cutoff(enum rect_product config, const mzed_t* A, const mzed_t* B) {
    switch (config) {
        case STRASSEN_BASE: case ADD_STRASSEN_BASE: return _mzed_strassen_cutoff(NULL, A, B);
        case STRASSEN_17: case ADD_STRASSEN_17: return 17;
        case STRASSEN_9: case ADD_STRASSEN_9: return 9;
        case STRASSEN_5: case ADD_STRASSEN_5: return 5;
        default: return 0;
    }
}

/* Each recursive split rounds half the dimension down to a packed word. */
static int legal_strassen(int cutoff, rci_t minimum, size_t slots) {
    while (cutoff && 4 * (int64_t)cutoff <= 3 * (int64_t)minimum) {
        if ((size_t)(minimum / 2) < slots) return 0;
        minimum = (rci_t)((minimum / 2) / slots * slots);
    }
    return 1;
}

static mzed_t* packed_product(enum rect_product config, const mzed_t* A, const mzed_t* B, int cutoff) {
    switch (config) {
        case AUTO: return mzed_mul(NULL, A, B);
        case NJ: return mzed_mul_newton_john(NULL, A, B);
        case NAIVE: return mzed_mul_naive(NULL, A, B);
        case KARATSUBA: return mzed_mul_karatsuba(NULL, A, B);
        case PACKED_BLM: return mzed_mul_blm(NULL, A, B);
        case STRASSEN_BASE: case STRASSEN_17: case STRASSEN_9: case STRASSEN_5:
            return mzed_mul_strassen(NULL, A, B, cutoff);
        default: break;
    }
    mzed_t* C = mzed_init(A->finite_field, A->nrows, B->ncols);
    switch (config) {
        case NJ_SINGLE: _mzed_mul_newton_john0(C, A, B); break;
        case ADD_AUTO: mzed_addmul(C, A, B); break;
        case ADD_NJ: mzed_addmul_newton_john(C, A, B); break;
        case ADD_NAIVE: mzed_addmul_naive(C, A, B); break;
        case ADD_KARATSUBA: mzed_addmul_karatsuba(C, A, B); break;
        case ADD_PACKED_BLM: mzed_addmul_blm(C, A, B); break;
        case ADD_STRASSEN_BASE: case ADD_STRASSEN_17: case ADD_STRASSEN_9: case ADD_STRASSEN_5:
            mzed_addmul_strassen(C, A, B, cutoff);
            break;
        default: abort();
    }
    return C;
}

static mzd_slice_t* sliced_product(enum rect_product config, const mzd_slice_t* A,
                                   const mzd_slice_t* B, blm_t* map) {
    switch (config) {
        case SLICED_KARATSUBA: return mzd_slice_mul_karatsuba(NULL, A, B);
        case SLICED_BLM_DJB: case SLICED_BLM_DIRECT: return mzd_slice_mul_blm(NULL, A, B, map);
        default: break;
    }
    mzd_slice_t* C = mzd_slice_init(A->finite_field, A->nrows, B->ncols);
    switch (config) {
        case SLICED_ADD_KARATSUBA: mzd_slice_addmul_karatsuba(C, A, B); break;
        case SLICED_NAIVE: _mzd_slice_addmul_naive(C, A, B); break;
        case SLICED_ADD_BLM_DJB: case SLICED_ADD_BLM_DIRECT: mzd_slice_addmul_blm(C, A, B, map); break;
        default: abort();
    }
    return C;
}

static void mul_sample(mzed_t* C, enum rect_product config, const mzed_t* A, const mzed_t* B,
                       const mzd_slice_t* As, const mzd_slice_t* Bs, blm_t* map, int cutoff) {
    if (C) mzed_mul(C, A, B);
    else if (As) mzd_slice_free(sliced_product(config, As, Bs, map));
    else mzed_free(packed_product(config, A, B, cutoff));
}

/* The native result of one call, kept until the next call of its sample. */
typedef struct {
    mzed_t* packed;
    mzd_slice_t* sliced;
    mzp_t *P, *Q;
    rci_t rank;
} call_result;

static void result_clear(call_result* r) {
    if (r->packed) mzed_free(r->packed);
    if (r->sliced) mzd_slice_free(r->sliced);
    if (r->P) mzp_free(r->P);
    if (r->Q) mzp_free(r->Q);
    memset(r, 0, sizeof(*r));
}

/* A packed copy that outlives the next call. */
static call_result result_copy(const call_result* r) {
    call_result copy = {0};
    copy.packed = r->sliced ? mzed_cling(NULL, r->sliced) : mzed_copy(NULL, r->packed);
    if (r->P) {
        copy.P = mzp_init(r->P->length);
        copy.Q = mzp_init(r->Q->length);
        memcpy(copy.P->values, r->P->values, sizeof(rci_t) * (size_t)r->P->length);
        memcpy(copy.Q->values, r->Q->values, sizeof(rci_t) * (size_t)r->Q->length);
    }
    copy.rank = r->rank;
    return copy;
}

static int result_equal(const call_result* a, const call_result* b) {
    if (a->rank != b->rank || mzed_cmp(a->packed, b->packed)) return 0;
    return !a->P || (!memcmp(a->P->values, b->P->values, sizeof(rci_t) * (size_t)a->P->length) &&
                     !memcmp(a->Q->values, b->Q->values, sizeof(rci_t) * (size_t)a->Q->length));
}

/* FNV-1a over the elements in row-major order, low byte first. */
static uint64_t checksum(const mzed_t* A) {
    uint64_t hash = UINT64_C(0xcbf29ce484222325);
    for (rci_t i = 0; i < A->nrows; ++i)
        for (rci_t j = 0; j < A->ncols; ++j) {
            word value = mzed_read_elem(A, i, j);
            for (int bit = 0; bit < A->finite_field->degree; bit += 8)
                hash = (hash ^ ((value >> bit) & 0xff)) * UINT64_C(0x100000001b3);
        }
    return hash;
}

/* Makes one call, replacing the previous result, and returns its timed nanoseconds. */
typedef uint64_t (*timed_call)(void* context, call_result* result);

typedef struct {
    uint64_t calls, total_ns, warmup_ns;
    call_result first;
} steady_sample;

/* One untimed warm-up call, then timed calls until their total reaches floor_ns, at least one.
 * Returns whether the last result equals the first. The caller clears sample->first. */
static int sample_steady(uint64_t floor_ns, timed_call call, void* context, steady_sample* sample) {
    call_result result = {0};
    sample->warmup_ns = call(context, &result);
    sample->first = result_copy(&result);
    sample->calls = sample->total_ns = 0;
    do {
        sample->total_ns += call(context, &result);
        ++sample->calls;
    } while (sample->total_ns < floor_ns);
    call_result last = result_copy(&result);
    const int same = result_equal(&sample->first, &last);
    result_clear(&last);
    result_clear(&result);
    return same;
}

/* The row of a steady-state sample; check is the rank for PLUQ, else the first result's checksum. */
static void emit_steady(const char* op, int m_field, size_t mr, size_t k, size_t n,
                        const char* regime, uint64_t seed, double work,
                        const steady_sample* sample) {
    const uint64_t mean_ns = sample->total_ns / sample->calls;
    print_row(op, m_field, mr, k, n, regime, seed, mean_ns, work / ((double)mean_ns * 1.0e-9));
    printf(",%llu,%llu,%llu\n", (unsigned long long)sample->calls,
           (unsigned long long)sample->warmup_ns,
           (unsigned long long)(sample->first.P ? (uint64_t)sample->first.rank
                                                : checksum(sample->first.packed)));
    fflush(stdout);
}

typedef struct {
    enum rect_product config;
    const mzed_t *A, *B;
    const mzd_slice_t *As, *Bs;
    blm_t* map;
    int cutoff;
} product_call;

/* Releasing the previous product is not timed, as in the gf2 arm. */
static uint64_t call_product(void* context, call_result* result) {
    const product_call* c = context;
    result_clear(result);
    const uint64_t start = monotonic_ns();
    if (c->As) result->sliced = sliced_product(c->config, c->As, c->Bs, c->map);
    else result->packed = packed_product(c->config, c->A, c->B, c->cutoff);
    return monotonic_ns() - start;
}

static int bench_product(const gf2e* ff, int m_field, GemmCell cell, const char* regime,
                          int warmup, int iters, int paired, int dump, enum rect_product config,
                          uint64_t floor_ns) {
    const rci_t m = (rci_t)cell.m, k = (rci_t)cell.k, n = (rci_t)cell.n;
    mzed_t* A;
    if (strcmp(regime, "deficient") == 0) {
        A = alloc_rank_deficient(ff, m_field, n, n / 2, cell.seed_a);
    } else {
        A = mzed_init(ff, m, k);
        fill_uniform_gf2m(A, m_field, cell.seed_a);
    }
    mzed_t* B = mzed_init(ff, k, n);
    mzed_t* C = paired ? NULL : mzed_init(ff, m, n);
    fill_uniform_gf2m(B, m_field, cell.seed_b);

    const int cutoff = strassen_cutoff(config, A, B);
    const rci_t minimum = m < k ? (m < n ? m : n) : (k < n ? k : n);
    if (!legal_strassen(cutoff, minimum, m4ri_radix / A->w)) {
        mzed_free(A);
        mzed_free(B);
        return 2;
    }
    mzd_slice_t* As = NULL;
    mzd_slice_t* Bs = NULL;
    blm_t* map = NULL;
    if (config >= SLICED_KARATSUBA) {
        As = mzed_slice(NULL, A);
        Bs = mzed_slice(NULL, B);
    }
    if (config >= SLICED_BLM_DJB) {
        int polynomial_degrees[M4RIE_MAX_DEGREE + 1] = {0};
        polynomial_degrees[m_field] = 1;
        const int djb = config == SLICED_BLM_DJB || config == SLICED_ADD_BLM_DJB;
        map = blm_init_crt(ff, m_field, m_field, polynomial_degrees, djb);
    }

    int status = 0;
    if (floor_ns) {
        product_call context = {config, A, B, As, Bs, map, cutoff};
        steady_sample sample;
        if (sample_steady(floor_ns, call_product, &context, &sample)) {
            emit_steady("matmul", m_field, m, k, n, regime, cell.seed_a,
                        2.0 * (double)m * (double)k * (double)n, &sample);
        } else {
            fprintf(stderr, "the last product differs from the first\n");
            status = 1;
        }
        result_clear(&sample.first);
    } else if (dump) {
        if (As) {
            mzd_slice_t* Cs = sliced_product(config, As, Bs, map);
            const mzd_slice_t* matrices[] = {As, Bs, Cs};
            for (size_t i = 0; i < sizeof(matrices) / sizeof(*matrices); ++i) {
                const mzd_slice_t* mat = matrices[i];
                for (rci_t row = 0; row < mat->nrows; ++row)
                    for (rci_t col = 0; col < mat->ncols; ++col)
                        rect_gemm_print_residue(mzd_slice_read_elem(mat, row, col), !row && !col);
                puts("");
            }
            mzd_slice_free(Cs);
        } else {
            C = packed_product(config, A, B, cutoff);
            dump_matrix(A);
            dump_matrix(B);
            dump_matrix(C);
        }
    } else {
        for (int i = 0; i < warmup; ++i) mul_sample(C, config, A, B, As, Bs, map, cutoff);
        uint64_t total_ns = 0;
        for (int i = 0; i < iters; ++i) {
            uint64_t start = monotonic_ns();
            mul_sample(C, config, A, B, As, Bs, map, cutoff);
            total_ns += monotonic_ns() - start;
        }
        uint64_t mean_ns = total_ns / (uint64_t)iters;
        double tput = 2.0 * (double)m * (double)k * (double)n
                      / ((double)mean_ns * 1.0e-9);
        emit_csv("matmul", m_field, m, k, n, regime, cell.seed_a, mean_ns, tput);
    }

    free_m4rie_map(map);
    if (As) mzd_slice_free(As);
    if (Bs) mzd_slice_free(Bs);
    mzed_free(A);
    mzed_free(B);
    if (C) mzed_free(C);
    return status;
}

static void bench_matmul(const gf2e* ff, int m_field, rci_t n, const char* regime, uint64_t seed,
                         int warmup, int iters) {
    const GemmCell cell = {n, n, n, seed, seed ^ 0x1111111111111111ULL};
    bench_product(ff, m_field, cell, regime, warmup, iters, 0, 0, AUTO, 0);
}

/* M4RIE has triangular solves but no complete dense-system solve entry
 * point. It exposes neither a characteristic- nor a matrix-minimal-polynomial
 * routine. The sliced PLUQ, packed RREF and Newton-John inverse below operate
 * on prepared native matrices. */
enum dense_operation { PLUQ, RREF, INVERT };
static const char* const dense_ops[] = {"pluq", "rref", "invert"};
static const struct {
    int m;
    word minpoly;
} fields[] = {
    {4, kGf2corePoly_m04}, {8, kGf2corePoly_m08}, {16, kGf2corePoly_m16}
};

static int matrix_matches(const mzed_t* A, const word* expected) {
    for (rci_t i = 0; i < A->nrows; ++i)
        for (rci_t j = 0; j < A->ncols; ++j)
            if (mzed_read_elem(A, i, j) != expected[i * A->ncols + j]) return 0;
    return 1;
}

/* Checks P A Q^T = L U. The compact factors store the pivots on L's diagonal;
 * U has unit diagonal. */
static int check_pluq(const mzed_t* A, const mzed_t* factors, const mzp_t* P, const mzp_t* Q,
                      rci_t rank) {
    if (rank < 1) return 0;
    mzed_t* L = mzed_init(A->finite_field, A->nrows, rank);
    mzed_t* U = mzed_init(A->finite_field, rank, A->ncols);
    for (rci_t i = 0; i < A->nrows; ++i)
        for (rci_t j = 0; j < rank && j <= i; ++j)
            mzed_write_elem(L, i, j, mzed_read_elem(factors, i, j));
    for (rci_t i = 0; i < rank; ++i) {
        mzed_write_elem(U, i, i, 1);
        for (rci_t j = i + 1; j < A->ncols; ++j)
            mzed_write_elem(U, i, j, mzed_read_elem(factors, i, j));
    }
    mzed_t* product = mzed_mul(NULL, L, U);
    mzed_t* permuted = mzed_copy(NULL, A);
    mzed_apply_p_left(permuted, P);
    mzed_apply_p_right_trans(permuted, Q);
    const int ok = mzed_cmp(product, permuted) == 0;
    mzed_free(permuted);
    mzed_free(product);
    mzed_free(U);
    mzed_free(L);
    return ok;
}

enum dense_output { TIME, CHECK_FIXTURE, DUMP };

/* Newton-John inversion aborts on singular input. */
static int full_rank(const mzed_t* A) {
    mzed_t* work = mzed_copy(NULL, A);
    rci_t rank = mzed_echelonize(work, 0);
    mzed_free(work);
    return rank == A->nrows;
}

/* With `keep`, PLUQ and inversion move their result there in place of freeing it, and the caller
 * has made the rank preflight. */
static int dense_sample(enum dense_operation op, mzed_t* A, uint64_t* ns, enum dense_output output,
                        call_result* keep) {
    const rci_t n = A->nrows;
    uint64_t start;
    int ok = 1;
    if (op == PLUQ) {
        mzd_slice_t* sliced = mzed_slice(NULL, A);
        mzp_t *P = mzp_init(n), *Q = mzp_init(n);
        start = monotonic_ns();
        rci_t rank = mzd_slice_pluq(sliced, P, Q);
        *ns = monotonic_ns() - start;
        if (output == CHECK_FIXTURE) {
            mzed_t* factors = mzed_cling(NULL, sliced);
            ok = rank == 2 && check_pluq(A, factors, P, Q, rank);
            mzed_free(factors);
        }
        if (keep) {
            *keep = (call_result){.sliced = sliced, .P = P, .Q = Q, .rank = rank};
        } else {
            mzp_free(P);
            mzp_free(Q);
            mzd_slice_free(sliced);
        }
    } else if (op == RREF) {
        start = monotonic_ns();
        rci_t rank = mzed_echelonize(A, 1);
        *ns = monotonic_ns() - start;
        static const word expected[] = {1,2,0, 0,0,1, 0,0,0};
        if (output == CHECK_FIXTURE) ok = rank == 2 && matrix_matches(A, expected);
        if (output == DUMP) dump_matrix(A);
    } else {
        /* Keep the native rank preflight outside the inverse timer and preserve
         * the input. */
        if (!keep && !full_rank(A)) return 3;
        start = monotonic_ns();
        mzed_t* inverse = mzed_invert_newton_john(NULL, A);
        *ns = monotonic_ns() - start;
        static const word expected[] = {5,2, 2,1};
        if (output == CHECK_FIXTURE) ok = matrix_matches(inverse, expected);
        if (output == DUMP) dump_matrix(inverse);
        if (keep) keep->packed = inverse;
        else mzed_free(inverse);
    }
    return ok ? 0 : 1;
}

typedef struct {
    enum dense_operation op;
    mzed_t* A;
} dense_call;

static uint64_t call_dense(void* context, call_result* result) {
    const dense_call* c = context;
    uint64_t ns;
    result_clear(result);
    dense_sample(c->op, c->A, &ns, TIME, result);
    return ns;
}

/* A call of scripted durations whose result is a 1x1 matrix holding `value` of that call. */
typedef struct {
    const gf2e* ff;
    const uint64_t* ns;
    const word* values;
    size_t calls;
} scripted_call;

static uint64_t call_scripted(void* context, call_result* result) {
    scripted_call* c = context;
    result_clear(result);
    result->packed = mzed_init(c->ff, 1, 1);
    mzed_write_elem(result->packed, 0, 0, c->values[c->calls]);
    return c->ns[c->calls++];
}

/* The call rule under a floor of 10, with a warm-up in no total. */
static int smoke_steady(const gf2e* ff) {
    static const struct {
        uint64_t ns[4];
        word values[4];
        uint64_t calls, total;
        int same;
    } cases[] = {
        {{100, 4, 4, 4}, {1, 1, 1, 1}, 3, 12, 1},
        {{100, 50}, {1, 1}, 1, 50, 1},
        {{1, 10}, {1, 2}, 1, 10, 0},
    };
    int failed = 0;
    for (size_t i = 0; i < sizeof(cases) / sizeof(*cases); ++i) {
        scripted_call context = {ff, cases[i].ns, cases[i].values, 0};
        steady_sample sample;
        const int same = sample_steady(10, call_scripted, &context, &sample);
        failed |= same != cases[i].same || context.calls != cases[i].calls + 1 ||
                  sample.calls != cases[i].calls || sample.total_ns != cases[i].total ||
                  sample.warmup_ns != cases[i].ns[0];
        result_clear(&sample.first);
    }
    return failed;
}

static int smoke_dense(const gf2e* ff) {
    static const word singular[] = {0,0,2, 0,0,4, 2,4,6};
    static const word invertible[] = {1,2, 2,5};
    uint64_t ns;
    mzed_t* A = mzed_init(ff, 3, 3);
    for (int i = 0; i < 9; ++i) mzed_write_elem(A, i / 3, i % 3, singular[i]);
    int failed = dense_sample(PLUQ, A, &ns, CHECK_FIXTURE, NULL) ||
                 dense_sample(INVERT, A, &ns, CHECK_FIXTURE, NULL) != 3 ||
                 dense_sample(RREF, A, &ns, CHECK_FIXTURE, NULL);
    mzed_free(A);
    A = mzed_init(ff, 2, 2);
    for (int i = 0; i < 4; ++i) mzed_write_elem(A, i / 2, i % 2, invertible[i]);
    failed |= dense_sample(INVERT, A, &ns, CHECK_FIXTURE, NULL);
    mzed_free(A);
    return failed;
}

/* ──────────────── smoke equality contract ───────────────────────────
 *
 * Per the comparable-semantics requirement (@/issue/1d6043e8): every claimed cell at n=16 must match a canonical
 * reference computed bit-identically. We pin n=16, regime=uniform,
 * operation=matmul; for each m we:
 *
 *   1. Build A, B as deterministic n×n matrices via fill_uniform_gf2m.
 *   2. Compute C_m4rie = mzed_mul(A, B).
 *   3. Compute C_ref[i][j] = sum_k ref_gf2m_mul(A[i][k], B[k][j])
 *      using a tiny scalar reference that knows nothing about M4RIE.
 *   4. Assert C_m4rie[i][j] == C_ref[i][j] for all (i, j).
 *
 * Returns 0 on success, 1 on any mismatch. Diagnostics go to stderr.
 */
static int smoke_one_field(int m_field, word minpoly, uint64_t master_seed) {
    const rci_t n = 16;
    const char* tag = field_tag_for_m(m_field);
    fprintf(stderr, "[m4rie_bench --smoke] %s (minpoly=0x%llx) ...\n",
            tag, (unsigned long long)minpoly);

    gf2e* ff = gf2e_init(minpoly);
    if (ff->degree != m_field) {
        fprintf(stderr,
                "[m4rie_bench --smoke] gf2e_init returned degree %d for "
                "minpoly 0x%llx (expected %d)\n",
                ff->degree, (unsigned long long)minpoly, m_field);
        gf2e_free(ff);
        return 1;
    }

    /* Seed mirrors a real promotion run's matmul/n=16/uniform cell so
     * the smoke and the timing harness agree on which row of input
     * this n=16 cell would consume in the wider sweep. We use op_idx=0
     * (matmul), size_idx=0 (the first/smallest size in the smoke
     * protocol), regime_idx=0 (uniform). */
    uint64_t row_seed = derive_seed(master_seed, "matmul", 0, 0, 0);
    /* Mix in m_field so different fields get disjoint streams even at
     * the same (op, size, regime) tuple. */
    row_seed ^= ((uint64_t)m_field) * 0x9E3779B97F4A7C15ULL;

    mzed_t* A = mzed_init(ff, n, n);
    mzed_t* B = mzed_init(ff, n, n);
    mzed_t* C = mzed_init(ff, n, n);
    fill_uniform_gf2m(A, m_field, row_seed);
    fill_uniform_gf2m(B, m_field, row_seed ^ 0x1111111111111111ULL);

    mzed_mul(C, A, B);

    /* Independent scalar reference using ref_gf2m_mul. */
    int errors = 0;
    for (rci_t i = 0; i < n; ++i) {
        for (rci_t j = 0; j < n; ++j) {
            word acc = 0;
            for (rci_t k = 0; k < n; ++k) {
                word a_ik = mzed_read_elem(A, i, k);
                word b_kj = mzed_read_elem(B, k, j);
                acc ^= ref_gf2m_mul(a_ik, b_kj, minpoly, m_field);
            }
            word got = mzed_read_elem(C, i, j);
            if (got != acc) {
                if (errors < 5) {
                    fprintf(stderr,
                            "[m4rie_bench --smoke] mismatch at (%d,%d) %s: "
                            "mzed_mul=0x%llx ref=0x%llx\n",
                            (int)i, (int)j, tag,
                            (unsigned long long)got, (unsigned long long)acc);
                }
                ++errors;
            }
        }
    }

    /* Also cross-check against M4RIE's own gf2e_mul (the scalar ground
     * truth M4RIE itself uses to populate Newton-John tables). This
     * guards against the case where ref_gf2m_mul agrees with mzed_mul
     * but disagrees with M4RIE's internal scalar — that would mean
     * we are computing the wrong product but consistently wrong. */
    int internal_errors = 0;
    for (rci_t i = 0; i < n && internal_errors < 5; ++i) {
        for (rci_t j = 0; j < n && internal_errors < 5; ++j) {
            word acc = 0;
            for (rci_t k = 0; k < n; ++k) {
                word a_ik = mzed_read_elem(A, i, k);
                word b_kj = mzed_read_elem(B, k, j);
                acc ^= ff->mul(ff, a_ik, b_kj);
            }
            word ref_acc = 0;
            for (rci_t k = 0; k < n; ++k) {
                word a_ik = mzed_read_elem(A, i, k);
                word b_kj = mzed_read_elem(B, k, j);
                ref_acc ^= ref_gf2m_mul(a_ik, b_kj, minpoly, m_field);
            }
            if (acc != ref_acc) {
                fprintf(stderr,
                        "[m4rie_bench --smoke] internal disagreement at "
                        "(%d,%d) %s: m4rie scalar=0x%llx ref=0x%llx\n",
                        (int)i, (int)j, tag,
                        (unsigned long long)acc,
                        (unsigned long long)ref_acc);
                ++internal_errors;
            }
        }
    }

    mzed_free(A);
    mzed_free(B);
    mzed_free(C);
    errors += smoke_dense(ff);
    errors += smoke_steady(ff);
    gf2e_free(ff);

    if (errors || internal_errors) {
        fprintf(stderr,
                "[m4rie_bench --smoke] %s FAIL: %d cell mismatches, "
                "%d internal disagreements\n",
                tag, errors, internal_errors);
        return 1;
    }
    fprintf(stderr, "[m4rie_bench --smoke] %s OK\n", tag);
    return 0;
}

static int run_smoke(uint64_t master_seed) {
    int rc = 0;
    for (size_t i = 0; i < sizeof(fields) / sizeof(*fields); ++i)
        rc |= smoke_one_field(fields[i].m, fields[i].minpoly, master_seed);
    return rc;
}

/* ──────────────── main: argument parsing + sweep ───────────────────── */

static int dense_main(int argc, char** argv, int option, uint64_t floor_ns) {
    uint64_t seed = DENSE_CELL_DEFAULT_SEED;
    if (strcmp(argv[option], "--dense-list") == 0) {
        if (argc != 2) return 2;
        for (size_t i = 0; i < sizeof(fields) / sizeof(*fields); ++i)
            for (size_t j = 0; j < sizeof(dense_ops) / sizeof(*dense_ops); ++j)
                printf("%s,%llu,%d\n", dense_ops[j], (unsigned long long)fields[i].minpoly,
                       DENSE_CELL_MAX_ORDER);
        return 0;
    }
    if (argc != 5 && argc != 7) return 2;
    if (option != 1 && !(argc == 7 && option == 3)) return 2;
    if (argc == 7) {
        char** arg = argv + (option == 1 ? 5 : 1);
        if (strcmp(arg[0], "--seed") || !dense_cell_seed_parse(arg[1], &seed)) return 2;
    }
    uint64_t field;
    size_t n;
    if (!dense_cell_parse(argv[option + 2], argv[option + 3], &field, &n)) return 2;
    const int dump = strcmp(argv[option], "--dense-smoke") == 0;
    for (size_t i = 0; i < sizeof(fields) / sizeof(*fields); ++i) {
        if (field != fields[i].minpoly) continue;
        for (size_t j = 0; j < sizeof(dense_ops) / sizeof(*dense_ops); ++j) {
            if (strcmp(argv[option + 1], dense_ops[j])) continue;
            if (dump && j == PLUQ) return 2;
            if (floor_ns && (dump || j == RREF)) return 2;
            gf2e* ff = gf2e_init(fields[i].minpoly);
            mzed_t* A = mzed_init(ff, (rci_t)n, (rci_t)n);
            fill_uniform_gf2m(A, ff->degree, seed);
            uint64_t ns;
            if (dump) dump_matrix(A);
            int status;
            if (floor_ns) {
                dense_call context = {(enum dense_operation)j, A};
                steady_sample sample;
                status = j == INVERT && !full_rank(A) ? 3 : 0;
                if (!status) {
                    const int same = sample_steady(floor_ns, call_dense, &context, &sample);
                    const call_result* first = &sample.first;
                    if (same && (j != PLUQ || check_pluq(A, first->packed, first->P, first->Q,
                                                         first->rank))) {
                        emit_steady(dense_ops[j], ff->degree, n, n, n, "uniform", seed,
                                    (double)n * n * n, &sample);
                    } else {
                        fputs(same ? "the factors do not reconstruct the input\n"
                                   : "the last result differs from the first\n", stderr);
                        status = 1;
                    }
                    result_clear(&sample.first);
                }
            } else {
                status = dense_sample((enum dense_operation)j, A, &ns, dump ? DUMP : TIME, NULL);
            }
            if (status == 0 && !dump && !floor_ns)
                emit_csv(dense_ops[j], ff->degree, n, n, n, "uniform", seed, ns,
                         (double)n * n * n / ((double)ns * 1.0e-9));
            else if (status == 3)
                fprintf(stderr, "seeded uniform input is singular\n");
            mzed_free(A);
            gf2e_free(ff);
            return status;
        }
    }
    return 2;
}

int main(int argc, char** argv) {
    if (argc == 2 && strcmp(argv[1], "--rect-config-list") == 0) {
        for (size_t i = 0; i < sizeof(rect_configs) / sizeof(*rect_configs); ++i)
            puts(rect_configs[i]);
        return 0;
    }

    RectGemm rect = {0};
    uint64_t master_seed = 0x6F73AC91D31E4A7CULL;
    int warmup = 3;
    int iters  = 5;
    int smoke_only = 0;

    /* --steady-ms F is removed before the other arguments are parsed. */
    uint64_t floor_ns = 0;
    for (int i = 1; i + 1 < argc; ++i) {
        if (strcmp(argv[i], "--steady-ms")) continue;
        uint64_t ms;
        if (!cell_arg_u64(argv[i + 1], &ms) || !ms || ms > UINT64_MAX / 1000000) return 2;
        floor_ns = ms * 1000000;
        memmove(argv + i, argv + i + 2, sizeof(*argv) * (size_t)(argc - i - 1));
        argc -= 2;
        break;
    }

    for (int i = 1; i < argc; ++i) {
        if (strcmp(argv[i], "--dense-cell") == 0 || strcmp(argv[i], "--dense-list") == 0 ||
            strcmp(argv[i], "--dense-smoke") == 0) {
            int rc = dense_main(argc, argv, i, floor_ns);
            if (rc == 2) fprintf(stderr, "usage: m4rie_bench --dense-list | --dense-cell|--dense-smoke OP FIELD_ID N [--seed N]\n");
            return rc;
        }
    }

    for (int i = 1; i < argc; ++i) {
        if (strcmp(argv[i], "--seed") == 0 && i + 1 < argc) {
            master_seed = strtoull(argv[++i], NULL, 0);
        } else if (strcmp(argv[i], "--warmup") == 0 && i + 1 < argc) {
            warmup = (int)strtol(argv[++i], NULL, 10);
        } else if (strcmp(argv[i], "--iters") == 0 && i + 1 < argc) {
            iters = (int)strtol(argv[++i], NULL, 10);
        } else if (strcmp(argv[i], "--smoke") == 0) {
            smoke_only = 1;
        } else {
            int parsed = rect_gemm_parse(&rect, argc, argv, &i);
            if (parsed > 0) continue;
            if (parsed < 0) return 2;
            fprintf(stderr,
                    "usage: m4rie_bench [--seed N] [--warmup K] [--iters K]\n"
                    "                   [--smoke] " GF2_RECT_BINARY_GEMM_USAGE "\n");
            return 2;
        }
    }

    if ((rect.config && !rect.field) || (floor_ns && (!rect.field || rect.dump))) return 2;
    if (rect.field != 0) {
        const int config = rect_gemm_config(&rect, rect_configs, sizeof(rect_configs) / sizeof(*rect_configs));
        if (config < 0) return 2;
        int degree;
        switch (rect.field) {
            case 0x7: degree = 2; break;
            case 0xb: degree = 3; break;
            case kGf2corePoly_m04: degree = 4; break;
            case 0x25: degree = 5; break;
            case 0x43: degree = 6; break;
            case 0x83: degree = 7; break;
            case kGf2corePoly_m08: degree = 8; break;
            case kGf2corePoly_m16: degree = 16; break;
            default: degree = 0; break;
        }
        if (!rect.binary || !degree || smoke_only || warmup < 0 || iters < 1 ||
            rect.cell.m > INT_MAX || rect.cell.k > INT_MAX || rect.cell.n > INT_MAX) {
            fprintf(stderr, "unsupported M4RIE rectangle modulus or options\n");
            return 2;
        }
        gf2e* ff = gf2e_init((word)rect.field);
        int status = bench_product(ff, degree, rect.cell, "uniform_rect_owned", warmup, iters,
                                   1, rect.dump, (enum rect_product)config, floor_ns);
        gf2e_free(ff);
        return status;
    }

    if (smoke_only) {
        return run_smoke(master_seed);
    }

    fprintf(stderr,
            "[m4rie_bench] master_seed=0x%llx warmup=%d iters=%d\n",
            (unsigned long long)master_seed, warmup, iters);

    /* Sweep configuration:
     *
     * For each m in {4, 8, 16}:
     *   * matmul at n in {64, 256, 1024} × {uniform, deficient}
     *
     * Dense single-cell operations are listed by --dense-list.
     */
    static const rci_t SIZES[] = {64, 256, 1024};
    static const char* REGIMES[2] = {"uniform", "deficient"};

    for (size_t fi = 0; fi < sizeof(fields) / sizeof(fields[0]); ++fi) {
        int m_field = fields[fi].m;
        gf2e* ff = gf2e_init(fields[fi].minpoly);

        for (size_t si = 0; si < sizeof(SIZES) / sizeof(SIZES[0]); ++si) {
            rci_t n = SIZES[si];
            for (size_t ri = 0; ri < 2; ++ri) {
                bench_matmul(ff, m_field, n, REGIMES[ri],
                             derive_seed(master_seed, "matmul",
                                         (uint64_t)fi,
                                         (uint64_t)si,
                                         (uint64_t)ri),
                             warmup, iters);
            }
        }

        gf2e_free(ff);
    }

    return 0;
}
