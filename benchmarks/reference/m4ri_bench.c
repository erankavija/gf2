/* Seeded M4RI reference harness; smoke mode checks PLUQ reconstruction, inversion, and solving. */


/* Need _POSIX_C_SOURCE >= 199309L for clock_gettime / CLOCK_MONOTONIC under
 * the strict c11 + glibc combination the container's gcc-12 ships with. */
#define _POSIX_C_SOURCE 200809L

#include <dirent.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#include <time.h>

#include <m4ri/m4ri.h>
#include <m4ri/djb.h>
#include <m4ri/mp.h>

#include "dense_cell_args.h"
#include "rect_gemm.h"
#include "seed_helpers.h"

/* Local thin wrappers around the shared helpers (so call-sites read
 * naturally and the inlined definitions don't blow up the diff). */
static inline uint64_t splitmix64(uint64_t* state) {
    return gf2_bench_splitmix64(state);
}

static inline uint64_t derive_seed(uint64_t master, const char* tag,
                                   uint64_t op_idx, uint64_t size_idx,
                                   uint64_t regime_idx) {
    return gf2_bench_derive_seed(master, tag, op_idx, size_idx, regime_idx);
}

/* Fill an m×n GF(2) matrix with deterministic random bits. */
static void fill_uniform_gf2(mzd_t* A, uint64_t seed) {
    rci_t m = A->nrows;
    rci_t n = A->ncols;
    uint64_t st = seed;
    for (rci_t r = 0; r < m; ++r) {
        for (rci_t c = 0; c < n; ++c) {
            uint64_t v = splitmix64(&st);
            mzd_write_bit(A, r, c, (v & 1ULL));
        }
    }
}

/* Build a rank-`rank` m×n GF(2) matrix as L*R where L is m×rank and
 * R is rank×n, both uniform. mzd_mul defaults to "k=0" auto-tuning. */
static mzd_t* alloc_rank_deficient(rci_t m, rci_t n, rci_t rank,
                                   uint64_t seed) {
    mzd_t* L = mzd_init(m, rank);
    mzd_t* R = mzd_init(rank, n);
    fill_uniform_gf2(L, seed ^ 0xA5A5A5A5A5A5A5A5ULL);
    fill_uniform_gf2(R, seed ^ 0x5A5A5A5A5A5A5A5AULL);
    mzd_t* A = mzd_init(m, n);
    mzd_mul(A, L, R, 0);
    mzd_free(L);
    mzd_free(R);
    return A;
}

static uint64_t monotonic_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

/* Scheduler run time of each thread of this process, from its schedstat. */
typedef struct {
    long tid;
    unsigned long long ns;
} ThreadTime;
enum { MAX_THREADS = 1024 };

/* The kernel brings a thread's schedstat up to date when it blocks, so the
 * caller first sleeps past the spin of idle OpenMP workers and blocks itself. */
static int thread_times(ThreadTime* out) {
    nanosleep(&(struct timespec){.tv_nsec = 50000000}, NULL);
    DIR* tasks = opendir("/proc/self/task");
    if (!tasks) return -1;
    int count = 0;
    for (struct dirent* entry; (entry = readdir(tasks));) {
        if (entry->d_name[0] == '.') continue;
        char path[64];
        snprintf(path, sizeof path, "/proc/self/task/%s/schedstat", entry->d_name);
        FILE* stat = fopen(path, "r");
        if (!stat) continue; /* The thread exited. */
        const int read = count < MAX_THREADS && fscanf(stat, "%llu", &out[count].ns) == 1;
        fclose(stat);
        if (!read) {
            count = -1;
            break;
        }
        out[count++].tid = strtol(entry->d_name, NULL, 10);
    }
    closedir(tasks);
    return count;
}

/* Prints the number of threads, the caller included, whose run time advanced
 * after `before`; a thread started since then counts once it has run. */
static int report_threads(const ThreadTime* before, int count) {
    ThreadTime* after = malloc(MAX_THREADS * sizeof *after);
    const int observed = after ? thread_times(after) : -1;
    if (count < 0 || observed < 0) {
        free(after);
        fprintf(stderr, "cannot read the scheduler run time of this process's threads\n");
        return 1;
    }
    int ran = 0;
    for (int i = 0; i < observed; ++i) {
        unsigned long long start = 0;
        for (int j = 0; j < count; ++j)
            if (before[j].tid == after[i].tid) start = before[j].ns;
        ran += after[i].ns > start;
    }
    free(after);
    printf("threads active=%d\n", ran);
    fflush(stdout);
    return 0;
}

/* Row-major hash of a matrix's bits, 64 columns per little-endian word; the
 * gf2 driver hashes BitMatrix the same way. */
static uint64_t matrix_digest(const mzd_t* M) {
    uint64_t h = 0x6a09e667f3bcc909ULL;
    for (rci_t r = 0; r < M->nrows; ++r) {
        for (rci_t c0 = 0; c0 < M->ncols; c0 += 64) {
            uint64_t word = 0;
            for (rci_t c = c0; c < M->ncols && c < c0 + 64; ++c)
                word |= (uint64_t)mzd_read_bit(M, r, c) << (c - c0);
            h = (h ^ word) * 0x9e3779b97f4a7c15ULL;
            h ^= h >> 32;
        }
    }
    return h;
}

static void emit_csv(const char* op,
                     size_t m, size_t k, size_t n,
                     const char* regime,
                     uint64_t seed,
                     uint64_t wall_ns,
                     double throughput_ops) {
    printf("m4ri,%s,GF(2),%zu,%zu,%zu,%s,%llu,%llu,%.6e\n",
           op, m, k, n, regime,
           (unsigned long long)seed,
           (unsigned long long)wall_ns,
           throughput_ops);
    fflush(stdout);
}

static void dump_matrix(const mzd_t* A) {
    for (rci_t i = 0; i < A->nrows; ++i)
        for (rci_t j = 0; j < A->ncols; ++j)
            rect_gemm_print_residue(mzd_read_bit(A, i, j), i == 0 && j == 0);
    puts("");
}

enum rect_product {
    AUTO, M4RM, NAIVE, M4RM_CLEAR, M4RM_ACCUMULATE, ADD_AUTO, ADD_M4RM,
    ADD_NAIVE, PRETRANSPOSED, PRETRANSPOSED_ADD, VECTOR_ROWS,
    VECTOR_ROWS_ADD, DJB, DJB_TRANSPOSED, AUTO_TRANSPOSED, M4RM_TRANSPOSED, NAIVE_TRANSPOSED, MP,
};

static const char* const rect_configs[] = {
    "auto", "m4rm", "naive", "m4rm-clear", "m4rm-accumulate", "add-auto", "add-m4rm",
    "add-naive", "pretransposed", "pretransposed-add", "vector-rows",
    "vector-rows-add", "djb", "djb-transposed", "auto-transposed", "m4rm-transposed", "naive-transposed",
#if __M4RI_HAVE_OPENMP
    /* The four-section OpenMP product of m4ri/mp.c, in builds configured with --enable-openmp. */
    "mp",
#endif
};

static mzd_t* rect_product(enum rect_product config, const mzd_t* A, const mzd_t* B,
                           const mzd_t* At, const mzd_t* Bt, djb_t* map, int cutoff) {
    switch (config) {
        case AUTO: return mzd_mul(NULL, A, B, cutoff);
        case M4RM: return mzd_mul_m4rm(NULL, A, B, 0);
        case NAIVE: return mzd_mul_naive(NULL, A, B);
#if __M4RI_HAVE_OPENMP
        case MP: return mzd_mul_mp(NULL, A, B, cutoff);
#endif
        case AUTO_TRANSPOSED:
        case M4RM_TRANSPOSED:
        case NAIVE_TRANSPOSED:
        case DJB_TRANSPOSED: {
            mzd_t* transposed;
            if (config == DJB_TRANSPOSED) {
                transposed = mzd_init(Bt->nrows, At->ncols);
                djb_apply_mzd(map, transposed, At);
            } else if (config == M4RM_TRANSPOSED) {
                transposed = mzd_mul_m4rm(NULL, Bt, At, 0);
            } else if (config == NAIVE_TRANSPOSED) {
                transposed = mzd_mul_naive(NULL, Bt, At);
            } else {
                transposed = mzd_mul(NULL, Bt, At, 0);
            }
            mzd_t* result = mzd_transpose(NULL, transposed);
            mzd_free(transposed);
            return result;
        }
        default: break;
    }
    mzd_t* C = mzd_init(A->nrows, B->ncols);
    switch (config) {
        case M4RM_CLEAR: _mzd_mul_m4rm(C, A, B, 0, 1); break;
        case M4RM_ACCUMULATE: _mzd_mul_m4rm(C, A, B, 0, 0); break;
        case ADD_AUTO: mzd_addmul(C, A, B, 0); break;
        case ADD_M4RM: mzd_addmul_m4rm(C, A, B, 0); break;
        case ADD_NAIVE: mzd_addmul_naive(C, A, B); break;
        case PRETRANSPOSED: _mzd_mul_naive(C, A, Bt, 1); break;
        case PRETRANSPOSED_ADD: _mzd_mul_naive(C, A, Bt, 0); break;
        case VECTOR_ROWS: _mzd_mul_va(C, A, B, 1); break;
        case VECTOR_ROWS_ADD: _mzd_mul_va(C, A, B, 0); break;
        case DJB: djb_apply_mzd(map, C, B); break;
        default: abort();
    }
    return C;
}

static void mul_sample(mzd_t* C, enum rect_product config, const mzd_t* A, const mzd_t* B,
                       const mzd_t* At, const mzd_t* Bt, djb_t* map, int cutoff) {
    if (C) mzd_mul(C, A, B, 0);
    else mzd_free(rect_product(config, A, B, At, Bt, map, cutoff));
}

/* `report` adds the thread line to the timing row; `digest` replaces the
 * timing with one product and prints the digests of A, B and C and the
 * threads that ran for it. */
static int bench_product(GemmCell cell, const char* regime, int warmup, int iters, int paired, int dump,
                         enum rect_product config, int cutoff, int report, int digest) {
    const rci_t m = (rci_t)cell.m, k = (rci_t)cell.k, n = (rci_t)cell.n;
    mzd_t* A;
    if (strcmp(regime, "deficient") == 0 && n > 1) {
        A = alloc_rank_deficient(n, n, n / 2, cell.seed_a);
    } else {
        A = mzd_init(m, k);
        fill_uniform_gf2(A, cell.seed_a);
    }
    mzd_t* B = mzd_init(k, n);
    mzd_t* C = paired ? NULL : mzd_init(m, n);
    fill_uniform_gf2(B, cell.seed_b);

    const int transposed = config >= DJB_TRANSPOSED && config <= NAIVE_TRANSPOSED;
    mzd_t* At = transposed ? mzd_transpose(NULL, A) : NULL;
    mzd_t* Bt = (transposed || config == PRETRANSPOSED || config == PRETRANSPOSED_ADD)
        ? mzd_transpose(NULL, B) : NULL;
    djb_t* map = NULL;
    if (config == DJB || config == DJB_TRANSPOSED) {
        mzd_t* copy = mzd_copy(NULL, transposed ? Bt : A);
        map = djb_compile(copy);
        mzd_free(copy);
    }

    int status = 0;
    ThreadTime* before = report || digest ? malloc(MAX_THREADS * sizeof *before) : NULL;
    int threads = -1;
    if (dump) {
        C = rect_product(config, A, B, At, Bt, map, cutoff);
        dump_matrix(A);
        dump_matrix(B);
        dump_matrix(C);
    } else if (digest) {
        if (before) threads = thread_times(before);
        C = rect_product(config, A, B, At, Bt, map, cutoff);
        printf("digest %016llx %016llx %016llx\n", (unsigned long long)matrix_digest(A),
               (unsigned long long)matrix_digest(B), (unsigned long long)matrix_digest(C));
        status = report_threads(before, threads);
    } else {
        for (int i = 0; i < warmup; ++i) mul_sample(C, config, A, B, At, Bt, map, cutoff);
        if (before) threads = thread_times(before);
        uint64_t total_ns = 0;
        for (int i = 0; i < iters; ++i) {
            uint64_t start = monotonic_ns();
            mul_sample(C, config, A, B, At, Bt, map, cutoff);
            total_ns += monotonic_ns() - start;
        }
        uint64_t mean_ns = total_ns / (uint64_t)iters;
        double tput = 2.0 * (double)m * (double)k * (double)n
                      / ((double)mean_ns * 1.0e-9);
        emit_csv("matmul", m, k, n, regime, cell.seed_a, mean_ns, tput);
        if (report) status = report_threads(before, threads);
    }

    free(before);
    if (map) djb_free(map);
    if (At) mzd_free(At);
    if (Bt) mzd_free(Bt);
    mzd_free(A);
    mzd_free(B);
    if (C) mzd_free(C);
    return status;
}

static void bench_matmul(rci_t n, const char* regime, uint64_t seed,
                         int warmup, int iters) {
    const GemmCell cell = {n, n, n, seed, seed ^ 0x1111111111111111ULL};
    bench_product(cell, regime, warmup, iters, 0, 0, AUTO, 0, 0, 0);
}

/* PLUQ benchmark (issue 5dea7457).
 *
 * `mzd_pluq(A, P, Q, 0)` factors A in place: L (unit lower) below the
 * diagonal, U (upper, including the diagonal) on/above. P and Q are
 * row/column permutations in LAPACK swap-list format. We restore A
 * from the unmodified A0 each iteration so warmup runs cannot pollute
 * subsequent timings.
 *
 * Conventional dominant-term op count: n^3.
 */
static void bench_pluq(rci_t n, const char* regime, uint64_t seed,
                       int warmup, int iters) {
    rci_t rank_target = (strcmp(regime, "deficient") == 0) ? n / 2 : n;

    mzd_t* A0 = (rank_target == n) ? mzd_init(n, n)
                                   : alloc_rank_deficient(n, n, rank_target, seed);
    if (rank_target == n) fill_uniform_gf2(A0, seed);
    mzd_t* A = mzd_init(n, n);
    mzp_t* P = mzp_init(n);
    mzp_t* Q = mzp_init(n);

    for (int i = 0; i < warmup; ++i) {
        mzd_copy(A, A0);
        mzp_set_ui(P, 1);
        mzp_set_ui(Q, 1);
        (void)mzd_pluq(A, P, Q, 0);
    }

    uint64_t total_ns = 0;
    for (int i = 0; i < iters; ++i) {
        mzd_copy(A, A0);
        mzp_set_ui(P, 1);
        mzp_set_ui(Q, 1);
        uint64_t t0 = monotonic_ns();
        (void)mzd_pluq(A, P, Q, 0);
        total_ns += monotonic_ns() - t0;
    }
    uint64_t mean_ns = total_ns / (uint64_t)iters;
    double tput = (double)n * (double)n * (double)n
                  / ((double)mean_ns * 1.0e-9);

    emit_csv("pluq", n, n, n, regime, seed, mean_ns, tput);

    mzp_free(P);
    mzp_free(Q);
    mzd_free(A0);
    mzd_free(A);
}

/* Invert benchmark (issue 5dea7457).
 *
 * `mzd_inv_m4ri(NULL, A, 0)` returns a freshly-allocated inverse matrix.
 * In the deficient regime the input is singular; mzd_inv_m4ri may
 * return NULL or an undefined matrix. We treat both as the timed
 * outcome -- the timing reflects the cost of the (Konrod) inversion
 * pass plus the singularity-detection branch. When the result is
 * non-NULL we free it; when NULL we record that fact via the
 * SINGULAR stderr breadcrumb.
 *
 * Conventional dominant-term op count: n^3.
 */
static int bench_invert(rci_t n, const char* regime, uint64_t seed,
                        int warmup, int iters, int require_invertible) {
    rci_t rank_target = (strcmp(regime, "deficient") == 0) ? n / 2 : n;

    mzd_t* A0 = (rank_target == n) ? mzd_init(n, n)
                                   : alloc_rank_deficient(n, n, rank_target, seed);
    if (rank_target == n) fill_uniform_gf2(A0, seed);

    for (int i = 0; i < warmup; ++i) {
        mzd_t* inv = mzd_inv_m4ri(NULL, A0, 0);
        if (inv != NULL) mzd_free(inv);
    }

    uint64_t total_ns = 0;
    int singular_count = 0;
    for (int i = 0; i < iters; ++i) {
        uint64_t t0 = monotonic_ns();
        mzd_t* inv = mzd_inv_m4ri(NULL, A0, 0);
        total_ns += monotonic_ns() - t0;
        if (inv == NULL) {
            ++singular_count;
        } else {
            mzd_free(inv);
        }
    }
    uint64_t mean_ns = total_ns / (uint64_t)iters;
    double tput = (double)n * (double)n * (double)n
                  / ((double)mean_ns * 1.0e-9);

    if (rank_target != n && singular_count == 0) {
        fprintf(stderr,
                "[m4ri_bench] WARN deficient invert returned non-NULL "
                "all iterations field=GF(2) n=%d (expected SINGULAR)\n",
                (int)n);
    }
    if (singular_count > 0) {
        fprintf(stderr,
                "[m4ri_bench] SINGULAR invert n=%d regime=%s singular_iters=%d/%d\n",
                (int)n, regime, singular_count, iters);
    }

    /* M4RI guarantees the inverse only for full-rank input. Check the
     * disposable original after timing, including when inv was non-NULL. */
    int singular = require_invertible && (singular_count || mzd_echelonize(A0, 0) != n);
    if (!singular) emit_csv("invert", n, n, n, regime, seed, mean_ns, tput);

    mzd_free(A0);
    return singular ? 3 : 0;
}

/* Solve benchmark (issue 5dea7457).
 *
 * `mzd_solve_left(A, B, 0, 0)` solves A * X = B in place on B. We use
 * a single RHS column (B is n x 1) to match the fflas-ffpack solve
 * cell shape. Both A and B are overwritten by the call so we restore
 * them from frozen copies each iteration.
 *
 * Conventional dominant-term op count: n^3.
 */
static int bench_solve(rci_t n, const char* regime, uint64_t seed,
                       int warmup, int iters, int require_invertible) {
    rci_t rank_target = (strcmp(regime, "deficient") == 0) ? n / 2 : n;

    mzd_t* A0 = (rank_target == n) ? mzd_init(n, n)
                                   : alloc_rank_deficient(n, n, rank_target, seed);
    if (rank_target == n) fill_uniform_gf2(A0, seed);
    mzd_t* B0 = mzd_init(n, 1);
    fill_uniform_gf2(B0, seed ^ 0xDEADBEEFCAFEBABEULL);

    mzd_t* A = mzd_init(n, n);
    mzd_t* B = mzd_init(n, 1);

    for (int i = 0; i < warmup; ++i) {
        mzd_copy(A, A0);
        mzd_copy(B, B0);
        (void)mzd_solve_left(A, B, 0, 1);
    }

    uint64_t total_ns = 0;
    int inconsistent_count = 0;
    for (int i = 0; i < iters; ++i) {
        mzd_copy(A, A0);
        mzd_copy(B, B0);
        uint64_t t0 = monotonic_ns();
        int rc = mzd_solve_left(A, B, 0, 1);
        total_ns += monotonic_ns() - t0;
        if (rc != 0) ++inconsistent_count;
    }
    uint64_t mean_ns = total_ns / (uint64_t)iters;
    double tput = (double)n * (double)n * (double)n
                  / ((double)mean_ns * 1.0e-9);

    if (inconsistent_count > 0) {
        fprintf(stderr,
                "[m4ri_bench] INCONSISTENT solve n=%d regime=%s iters=%d/%d\n",
                (int)n, regime, inconsistent_count, iters);
    }

    /* A consistent singular system also returns success from mzd_solve_left. */
    int singular = require_invertible && (inconsistent_count || mzd_echelonize(A0, 0) != n);
    if (!singular) emit_csv("solve", n, n, n, regime, seed, mean_ns, tput);

    mzd_free(A0);
    mzd_free(B0);
    mzd_free(A);
    mzd_free(B);
    return singular ? 3 : 0;
}

static int smoke_pluq(uint64_t seed) {
    const rci_t n = 16;
    mzd_t* A0 = mzd_init(n, n);
    fill_uniform_gf2(A0, seed);

    /* Decompose. */
    mzd_t* A = mzd_init(n, n);
    mzd_copy(A, A0);
    mzp_t* P = mzp_init(n);
    mzp_t* Q = mzp_init(n);
    mzp_set_ui(P, 1);
    mzp_set_ui(Q, 1);
    rci_t rank_pluq = mzd_pluq(A, P, Q, 0);

    /* Independent rank check via reduced row-echelon form. */
    mzd_t* Ae = mzd_init(n, n);
    mzd_copy(Ae, A0);
    rci_t rank_echelon = mzd_echelonize_m4ri(Ae, 1, 0);
    mzd_free(Ae);

    if (rank_pluq != rank_echelon) {
        fprintf(stderr,
                "[m4ri_bench] SMOKE FAIL pluq rank mismatch "
                "n=%d pluq=%d echelon=%d\n",
                (int)n, (int)rank_pluq, (int)rank_echelon);
        mzp_free(P); mzp_free(Q); mzd_free(A); mzd_free(A0);
        return 1;
    }

    /* Reconstruct P*L*U*Q and compare with A0. M4RI's mzp_t is a
     * LAPACK-style swap-list, and the documented identity is
     * "PLUQ = A". Empirically (and consistent with linbox's pluq
     * test fixture), the reconstruction sequence is:
     *   apply_p_left_trans(LU, P) ; apply_p_right(LU, Q)
     * which yields P_mat * (L*U) * Q_mat == A0 where P_mat / Q_mat
     * are the permutation matrices that the swap-lists represent. */
    mzd_t* L  = mzd_extract_l(NULL, A);
    mzd_t* U  = mzd_extract_u(NULL, A);
    mzd_t* LU = mzd_mul(NULL, L, U, 0);
    mzd_apply_p_left_trans(LU, P);
    mzd_apply_p_right(LU, Q);

    int eq = mzd_equal(LU, A0);
    mzd_free(L); mzd_free(U); mzd_free(LU);
    mzp_free(P); mzp_free(Q); mzd_free(A); mzd_free(A0);

    if (!eq) {
        fprintf(stderr,
                "[m4ri_bench] SMOKE FAIL pluq P*L*U != A n=%d\n",
                (int)n);
        return 1;
    }
    fprintf(stderr,
            "[m4ri_bench] SMOKE OK pluq n=%d rank=%d\n",
            (int)n, (int)rank_pluq);
    return 0;
}

/* Build an invertible n x n GF(2) matrix from a seed. We construct
 * A = L * U where L is unit-lower-triangular with random strict-lower
 * entries and U is unit-upper-triangular with random strict-upper
 * entries. Both L and U are invertible by construction (det = 1 over
 * GF(2)) so A = L*U is invertible. This avoids the ~71% singular rate
 * of i.i.d. random GF(2) matrices that would otherwise flake the smoke
 * gate. */
static mzd_t* alloc_invertible_gf2(rci_t n, uint64_t seed) {
    mzd_t* L = mzd_init(n, n);
    mzd_t* U = mzd_init(n, n);
    /* Identity diagonals. */
    for (rci_t i = 0; i < n; ++i) {
        mzd_write_bit(L, i, i, 1);
        mzd_write_bit(U, i, i, 1);
    }
    /* Random strict-lower / strict-upper bits. */
    uint64_t st = seed;
    for (rci_t r = 0; r < n; ++r) {
        for (rci_t c = 0; c < r; ++c) {
            uint64_t v = splitmix64(&st);
            mzd_write_bit(L, r, c, (v & 1ULL));
        }
    }
    for (rci_t r = 0; r < n; ++r) {
        for (rci_t c = r + 1; c < n; ++c) {
            uint64_t v = splitmix64(&st);
            mzd_write_bit(U, r, c, (v & 1ULL));
        }
    }
    mzd_t* A = mzd_mul(NULL, L, U, 0);
    mzd_free(L);
    mzd_free(U);
    return A;
}

static int smoke_invert(uint64_t seed) {
    const rci_t n = 16;
    /* Constructed-invertible input avoids the ~71% singular rate of
     * a random GF(2) matrix at this size. */
    mzd_t* A = alloc_invertible_gf2(n, seed);

    mzd_t* inv = mzd_inv_m4ri(NULL, A, 0);
    if (inv == NULL) {
        fprintf(stderr,
                "[m4ri_bench] SMOKE FAIL invert returned NULL on uniform "
                "seed=0x%llx (singular outcome at n=16)\n",
                (unsigned long long)seed);
        mzd_free(A);
        return 1;
    }

    /* A * A^{-1} == I check. */
    mzd_t* prod = mzd_mul(NULL, A, inv, 0);
    mzd_t* I = mzd_init(n, n);
    mzd_set_ui(I, 1);  /* identity */
    int eq = mzd_equal(prod, I);
    mzd_free(prod); mzd_free(I); mzd_free(inv); mzd_free(A);

    if (!eq) {
        fprintf(stderr, "[m4ri_bench] SMOKE FAIL invert A*Ainv != I n=%d\n",
                (int)n);
        return 1;
    }
    fprintf(stderr, "[m4ri_bench] SMOKE OK invert n=%d\n", (int)n);
    return 0;
}

static int smoke_solve(uint64_t seed) {
    const rci_t n = 16;
    /* Constructed-invertible A so the smoke check measures the
     * solver's correctness on a guaranteed-consistent square system. */
    mzd_t* A0 = alloc_invertible_gf2(n, seed);
    mzd_t* b0 = mzd_init(n, 1);
    fill_uniform_gf2(b0, seed ^ 0xDEADBEEFCAFEBABEULL);

    mzd_t* A = mzd_init(n, n);
    mzd_t* x = mzd_init(n, 1);
    mzd_copy(A, A0);
    mzd_copy(x, b0);

    int rc = mzd_solve_left(A, x, 0, 1);
    if (rc != 0) {
        fprintf(stderr,
                "[m4ri_bench] SMOKE FAIL solve reported inconsistent "
                "system seed=0x%llx (singular at n=16)\n",
                (unsigned long long)seed);
        mzd_free(A); mzd_free(x); mzd_free(A0); mzd_free(b0);
        return 1;
    }

    /* A0 * x == b0 check. */
    mzd_t* prod = mzd_mul(NULL, A0, x, 0);
    int eq = mzd_equal(prod, b0);
    mzd_free(prod); mzd_free(A); mzd_free(x); mzd_free(A0); mzd_free(b0);

    if (!eq) {
        fprintf(stderr, "[m4ri_bench] SMOKE FAIL solve A*x != b n=%d\n",
                (int)n);
        return 1;
    }
    fprintf(stderr, "[m4ri_bench] SMOKE OK solve n=%d\n", (int)n);
    return 0;
}

static void bench_echelonize(rci_t n, const char* regime, uint64_t seed,
                             int warmup, int iters) {
    rci_t rank = (strcmp(regime, "deficient") == 0) ? n / 2 : n;

    mzd_t* A0 = (rank == n) ? mzd_init(n, n)
                            : alloc_rank_deficient(n, n, rank, seed);
    if (rank == n) fill_uniform_gf2(A0, seed);
    mzd_t* A = mzd_init(n, n);

    for (int i = 0; i < warmup; ++i) {
        mzd_copy(A, A0);
        /* full=1 -> reduced row-echelon form. */
        (void)mzd_echelonize_m4ri(A, 1, 0);
    }

    uint64_t total_ns = 0;
    for (int i = 0; i < iters; ++i) {
        mzd_copy(A, A0);
        uint64_t t0 = monotonic_ns();
        (void)mzd_echelonize_m4ri(A, 1, 0);
        total_ns += monotonic_ns() - t0;
    }
    uint64_t mean_ns = total_ns / (uint64_t)iters;
    double tput = (double)n * (double)n * (double)n
                  / ((double)mean_ns * 1.0e-9);

    emit_csv("echelon", n, n, n, regime, seed, mean_ns, tput);

    mzd_free(A0);
    mzd_free(A);
}

/* M4RI exposes no native matrix characteristic- or minimal-polynomial API. */
enum { RREF, PLUQ, INVERT, SOLVE };
static const char* const dense_ops[] = {
    [RREF] = "rref", [PLUQ] = "pluq", [INVERT] = "invert", [SOLVE] = "solve",
};

static int dump_dense(int op, rci_t n, uint64_t seed) {
    if (op == PLUQ) return 2;
    mzd_t* A = mzd_init(n, n);
    fill_uniform_gf2(A, seed);
    dump_matrix(A);
    int status = 0;
    if (op == RREF) {
        mzd_echelonize_m4ri(A, 1, 0);
        dump_matrix(A);
    } else if (op == INVERT) {
        mzd_t* inverse = mzd_inv_m4ri(NULL, A, 0);
        if (inverse) {
            dump_matrix(inverse);
            mzd_free(inverse);
        } else status = 3;
    } else {
        mzd_t* rhs = mzd_init(n, 1);
        fill_uniform_gf2(rhs, seed ^ 0xDEADBEEFCAFEBABEULL);
        dump_matrix(rhs);
        if (mzd_solve_left(A, rhs, 0, 1) == 0) dump_matrix(rhs);
        else status = 3;
        mzd_free(rhs);
    }
    mzd_free(A);
    return status;
}

static int dense_usage(void) {
    fprintf(stderr, "usage: m4ri_bench --dense-list | --dense-cell|--dense-smoke OP FIELD_ID N [--seed N]\n");
    return 2;
}

static int dense_main(int argc, char** argv, int option) {
    if (strcmp(argv[option], "--dense-list") == 0) {
        if (argc != 2) return dense_usage();
        for (size_t i = RREF; i < sizeof(dense_ops) / sizeof(dense_ops[0]); ++i)
            printf("%s,2,%d\n", dense_ops[i], DENSE_CELL_MAX_ORDER);
        return 0;
    }

    if (argc != 5 && argc != 7) return dense_usage();
    if (option != 1 && !(option == 3 && argc == 7)) return dense_usage();
    uint64_t seed = DENSE_CELL_DEFAULT_SEED;
    if (argc == 7) {
        char** option_seed = argv + (option == 1 ? 5 : 1);
        if (strcmp(option_seed[0], "--seed") != 0 ||
            !dense_cell_seed_parse(option_seed[1], &seed))
            return dense_usage();
    }

    uint64_t field;
    size_t order;
    if (!dense_cell_parse(argv[option + 2], argv[option + 3], &field, &order) || field != 2)
        return dense_usage();

    for (size_t i = RREF; i < sizeof(dense_ops) / sizeof(dense_ops[0]); ++i) {
        if (strcmp(argv[option + 1], dense_ops[i]) != 0) continue;
        rci_t n = (rci_t)order;
        if (strcmp(argv[option], "--dense-smoke") == 0) return dump_dense((int)i, n, seed);
        switch (i) {
            case RREF: bench_echelonize(n, "uniform", seed, 0, 1); return 0;
            case PLUQ: bench_pluq(n, "uniform", seed, 0, 1); return 0;
            case INVERT: return bench_invert(n, "uniform", seed, 0, 1, 1);
            case SOLVE: return bench_solve(n, "uniform", seed, 0, 1, 1);
        }
    }
    return dense_usage();
}

int main(int argc, char** argv) {
    if (argc == 2 && strcmp(argv[1], "--rect-config-list") == 0) {
        for (size_t i = 0; i < sizeof(rect_configs) / sizeof(*rect_configs); ++i)
            puts(rect_configs[i]);
        return 0;
    }

    RectGemm rect = {0};
    uint64_t cutoff = 0;
    uint64_t master_seed = 0x6F73AC91D31E4A7CULL;
    int warmup = 3;
    int iters  = 5;
    int smoke  = 0;
    int report = 0;
    int digest = 0;

    for (int i = 1; i < argc; ++i) {
        if (strcmp(argv[i], "--dense-list") == 0 || strcmp(argv[i], "--dense-cell") == 0 ||
            strcmp(argv[i], "--dense-smoke") == 0)
            return dense_main(argc, argv, i);
    }

    for (int i = 1; i < argc; ++i) {
        if (strcmp(argv[i], "--seed") == 0 && i + 1 < argc) {
            master_seed = strtoull(argv[++i], NULL, 0);
        } else if (strcmp(argv[i], "--warmup") == 0 && i + 1 < argc) {
            warmup = (int)strtol(argv[++i], NULL, 10);
        } else if (strcmp(argv[i], "--iters") == 0 && i + 1 < argc) {
            iters = (int)strtol(argv[++i], NULL, 10);
        } else if (strcmp(argv[i], "--cutoff") == 0) {
            if (cutoff || i + 1 >= argc || !cell_arg_u64(argv[++i], &cutoff) ||
                !cutoff || cutoff > INT_MAX) return 2;
        } else if (strcmp(argv[i], "--smoke") == 0) {
            smoke = 1;
        } else if (strcmp(argv[i], "--report-threads") == 0) {
            report = 1;
        } else if (strcmp(argv[i], "--digest") == 0) {
            digest = 1;
        } else {
            int parsed = rect_gemm_parse(&rect, argc, argv, &i);
            if (parsed > 0) continue;
            if (parsed < 0) return 2;
            fprintf(stderr,
                    "usage: m4ri_bench [--seed N] [--warmup K] [--iters K] [--smoke] "
                    GF2_RECT_BINARY_GEMM_USAGE " [--cutoff N for auto or mp] [--report-threads | --digest]\n");
            return 2;
        }
    }

    if ((rect.config || cutoff || report || digest) && !rect.field) return 2;
    if (rect.field != 0) {
        const int config = rect_gemm_config(&rect, rect_configs, sizeof(rect_configs) / sizeof(*rect_configs));
        if (config < 0 || (cutoff && config != AUTO && config != MP)) return 2;
        if (!rect.binary || rect.field != 2 || smoke || warmup < 0 || iters < 1 || (report && digest) ||
            ((report || digest) && rect.dump) ||
            rect.cell.m > INT_MAX || rect.cell.k > INT_MAX || rect.cell.n > INT_MAX) {
            fprintf(stderr, "unsupported GF(2) rectangle descriptor or options\n");
            return 2;
        }
        return bench_product(rect.cell, "uniform_rect_owned", warmup, iters, 1, rect.dump,
                             (enum rect_product)config, (int)cutoff, report, digest);
    }

    fprintf(stderr,
            "[m4ri_bench] master_seed=0x%llx warmup=%d iters=%d smoke=%d\n",
            (unsigned long long)master_seed, warmup, iters, smoke);


    if (smoke) {
        int rc = 0;
        rc |= smoke_pluq  (derive_seed(master_seed, "pluq_smoke",   2, 0, 0));
        rc |= smoke_invert(derive_seed(master_seed, "invert_smoke", 3, 0, 0));
        rc |= smoke_solve (derive_seed(master_seed, "solve_smoke",  4, 0, 0));
        if (rc != 0) {
            fprintf(stderr, "[m4ri_bench] smoke failed (rc=%d)\n", rc);
            return 1;
        }
        fprintf(stderr, "[m4ri_bench] smoke OK\n");
        return 0;
    }

    /* Matmul includes 4096; the other dense operations end at 1024. */
    static const rci_t MATMUL_SIZES[]   = {64, 256, 1024, 4096};
    static const rci_t ECHELON_SIZES[]  = {64, 256, 1024};
    /* PLUQ / Invert / Solve sizes (issue 5dea7457). */
    static const rci_t PLUQ_SIZES[]     = {64, 256, 1024};
    static const rci_t INVERT_SIZES[]   = {64, 256, 1024};
    static const rci_t SOLVE_SIZES[]    = {64, 256, 1024};

    for (size_t si = 0; si < sizeof(MATMUL_SIZES) / sizeof(MATMUL_SIZES[0]); ++si) {
        rci_t n = MATMUL_SIZES[si];
        bench_matmul(n, "uniform",
                     derive_seed(master_seed, "matmul", 0, (uint64_t)si, 0),
                     warmup, iters);
        bench_matmul(n, "deficient",
                     derive_seed(master_seed, "matmul", 0, (uint64_t)si, 1),
                     warmup, iters);
    }

    for (size_t si = 0; si < sizeof(ECHELON_SIZES) / sizeof(ECHELON_SIZES[0]); ++si) {
        rci_t n = ECHELON_SIZES[si];
        bench_echelonize(n, "uniform",
                         derive_seed(master_seed, "echelon", 1, (uint64_t)si, 0),
                         warmup, iters);
        bench_echelonize(n, "deficient",
                         derive_seed(master_seed, "echelon", 1, (uint64_t)si, 1),
                         warmup, iters);
    }

    /* New operations (issue 5dea7457). */
    for (size_t si = 0; si < sizeof(PLUQ_SIZES) / sizeof(PLUQ_SIZES[0]); ++si) {
        rci_t n = PLUQ_SIZES[si];
        bench_pluq(n, "uniform",
                   derive_seed(master_seed, "pluq", 2, (uint64_t)si, 0),
                   warmup, iters);
        bench_pluq(n, "deficient",
                   derive_seed(master_seed, "pluq", 2, (uint64_t)si, 1),
                   warmup, iters);
    }

    for (size_t si = 0; si < sizeof(INVERT_SIZES) / sizeof(INVERT_SIZES[0]); ++si) {
        rci_t n = INVERT_SIZES[si];
        bench_invert(n, "uniform",
                     derive_seed(master_seed, "invert", 3, (uint64_t)si, 0),
                     warmup, iters, 0);
        bench_invert(n, "deficient",
                     derive_seed(master_seed, "invert", 3, (uint64_t)si, 1),
                     warmup, iters, 0);
    }

    for (size_t si = 0; si < sizeof(SOLVE_SIZES) / sizeof(SOLVE_SIZES[0]); ++si) {
        rci_t n = SOLVE_SIZES[si];
        bench_solve(n, "uniform",
                    derive_seed(master_seed, "solve", 4, (uint64_t)si, 0),
                    warmup, iters, 0);
        bench_solve(n, "deficient",
                    derive_seed(master_seed, "solve", 4, (uint64_t)si, 1),
                    warmup, iters, 0);
    }

    return 0;
}
