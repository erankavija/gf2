#include "protocol.h"
#include <flint/fq.h>
#include <flint/fq_nmod.h>
#include <flint/fq_zech.h>
#include <flint/fmpz_mod.h>
#include <flint/fq_mat.h>
#include <flint/fq_nmod_mat.h>
#include <flint/fq_zech_mat.h>
#include <flint/fq_poly.h>
#include <flint/fq_nmod_poly.h>
#include <flint/fq_zech_poly.h>
#include <flint/fmpz_mod_poly.h>
#include <flint/fmpz_poly.h>
#include <flint/nmod_poly.h>

#define DEFINE_IO(T, BASE, INIT)                                                                   \
    static void T##_read(T##_mat_t m, const char *name, const arm_args *a, T##_ctx_t ctx) {        \
        FILE *f = file_at(a->fixture, name, "rb");                                                 \
        BASE##_t p;                                                                                \
        INIT;                                                                                      \
        for (slong i = 0; i < m->r; ++i)                                                           \
            for (slong j = 0; j < m->c; ++j) {                                                     \
                BASE##_zero(p);                                                                    \
                for (size_t k = 0; k < a->degree; ++k) {                                           \
                    uint64_t v = read_word(f);                                                     \
                    if (v >= a->p)                                                                 \
                        die("noncanonical coordinate");                                            \
                    BASE##_set_coeff_ui(p, (slong)k, v);                                           \
                }                                                                                  \
                T##_set_##BASE(T##_mat_entry(m, i, j), p, ctx);                                    \
            }                                                                                      \
        if (fgetc(f) != EOF)                                                                       \
            die("long payload");                                                                   \
        close_file(f);                                                                             \
        BASE##_clear(p);                                                                           \
    }                                                                                              \
    static void T##_write_element(FILE *f, const T##_t e, const arm_args *a, T##_ctx_t ctx) {      \
        BASE##_t p;                                                                                \
        INIT;                                                                                      \
        BASE##_zero(p);                                                                            \
        T##_get_##BASE(p, e, ctx);                                                                 \
        for (size_t k = 0; k < a->degree; ++k)                                                     \
            write_word(f, BASE##_get_coeff_ui(p, (slong)k));                                       \
        BASE##_clear(p);                                                                           \
    }                                                                                              \
    static void T##_write(T##_mat_t m, const char *name, const arm_args *a, T##_ctx_t ctx) {       \
        FILE *f = file_at(a->out, name, "wb");                                                     \
        for (slong i = 0; i < m->r; ++i)                                                           \
            for (slong j = 0; j < m->c; ++j)                                                       \
                T##_write_element(f, T##_mat_entry(m, i, j), a, ctx);                              \
        close_file(f);                                                                             \
    }
DEFINE_IO(fq_nmod, nmod_poly, nmod_poly_init(p, a->p))
DEFINE_IO(fq_zech, nmod_poly, nmod_poly_init(p, a->p))
DEFINE_IO(fq, fmpz_poly, fmpz_poly_init(p))

/* FLINT's dense products call the BLAS it was built with; OpenBLAS keeps its
   own thread pool, so its count is set with FLINT's. Weak, because a build
   against another BLAS lacks these symbols. */
extern void openblas_set_num_threads(int) __attribute__((weak));
extern int openblas_get_num_threads(void) __attribute__((weak));

static int applied_workers(void) {
    int workers = flint_get_num_threads();
    if (openblas_get_num_threads && openblas_get_num_threads() != workers)
        die("OpenBLAS thread count differs from FLINT's");
    return workers;
}

typedef enum { PRODUCT_AUTO, PRODUCT_KS, PRODUCT_CLASSICAL } product;

#define DEFINE_ARM(T)                                                                              \
    static int T##_run(const arm_args *a, T##_ctx_t ctx, product algorithm) {                      \
        slong m = (slong)a->rows, n = (slong)a->cols, rank = 0;                                    \
        int solve = operation_is(a, ARM_SOLVE), ple = operation_is(a, ARM_PLE);                    \
        T##_mat_t A, B, R, W, L, E;                                                                \
        T##_mat_init(A, m, n, ctx);                                                                \
        T##_mat_init(B, n, solve ? 1 : n, ctx);                                                    \
        T##_mat_init(R, m, solve ? 1 : n, ctx);                                                    \
        T##_mat_init(W, m, n, ctx);                                                                \
        T##_read(A, "A.bin", a, ctx);                                                              \
        if (operation_is(a, ARM_GEMM) || solve)                                                    \
            T##_read(B, solve ? "b.bin" : "B.bin", a, ctx);                                        \
        T##_poly_t poly;                                                                           \
        T##_poly_init(poly, ctx);                                                                  \
        T##_t coeff;                                                                               \
        T##_init(coeff, ctx);                                                                      \
        slong *perm = (slong *)flint_malloc(sizeof(slong) * m);                                    \
        uint64_t *inverse = (uint64_t *)flint_malloc(sizeof(uint64_t) * m);                        \
        arm_sample sample = {0, 0, 0};                                                             \
        char *last_dir = (char *)arm_alloc(strlen(a->out) + sizeof "/last", 1);                    \
        sprintf(last_dir, "%s/last", a->out);                                                      \
        arm_args last = *a;                                                                        \
        last.out = last_dir;                                                                       \
        do {                                                                                       \
            if (ple || operation_is(a, ARM_RREF))                                                  \
                T##_mat_set(W, A, ctx);                                                            \
            uint64_t start = now_ns();                                                             \
            if (operation_is(a, ARM_GEMM)) {                                                       \
                if (algorithm == PRODUCT_KS)                                                       \
                    T##_mat_mul_KS(R, A, B, ctx);                                                  \
                else if (algorithm == PRODUCT_CLASSICAL)                                           \
                    T##_mat_mul_classical(R, A, B, ctx);                                           \
                else                                                                               \
                    T##_mat_mul(R, A, B, ctx);                                                     \
            } else if (ple) {                                                                      \
                rank = T##_mat_lu(perm, W, 0, ctx);                                                \
                T##_mat_init(L, m, rank, ctx);                                                     \
                T##_mat_init(E, rank, n, ctx);                                                     \
                for (slong i = 0; i < m; ++i) {                                                    \
                    /* LU permutes A; P in A = P L E is its inverse. */                            \
                    inverse[perm[i]] = (uint64_t)i;                                                \
                    for (slong j = 0; j < rank; ++j) {                                             \
                        if (i == j)                                                                \
                            T##_one(T##_mat_entry(L, i, j), ctx);                                  \
                        else if (i > j)                                                            \
                            T##_set(T##_mat_entry(L, i, j), T##_mat_entry(W, i, j), ctx);          \
                    }                                                                              \
                }                                                                                  \
                for (slong i = 0; i < rank; ++i)                                                   \
                    for (slong j = i; j < n; ++j)                                                  \
                        T##_set(T##_mat_entry(E, i, j), T##_mat_entry(W, i, j), ctx);              \
            } else if (operation_is(a, ARM_RREF))                                                  \
                T##_mat_rref(R, W, ctx);                                                           \
            else if (operation_is(a, ARM_INV)) {                                                   \
                if (!T##_mat_inv(R, A, ctx))                                                       \
                    die("singular inverse");                                                       \
            } else if (solve) {                                                                    \
                if (!T##_mat_solve(R, A, B, ctx))                                                  \
                    die("singular solve");                                                         \
            } else if (operation_is(a, ARM_CHARPOLY))                                              \
                T##_mat_charpoly(poly, A, ctx);                                                    \
            else                                                                                   \
                T##_mat_minpoly(poly, A, ctx);                                                     \
            uint64_t elapsed = now_ns() - start;                                                   \
            int first = record_call(a, &sample, elapsed);                                          \
            /* A warm-up sample also writes its last output, for comparison with the first. */     \
            if (first || (a->warmup && sample.total_ns >= a->minimum_ns)) {                        \
                const arm_args *to = first ? a : &last;                                            \
                output_dir(to);                                                                    \
                if (ple) {                                                                         \
                    FILE *f = file_at(to->out, "rank.txt", "w");                                   \
                    fprintf(f, "%ld\n", rank);                                                     \
                    close_file(f);                                                                 \
                    f = file_at(to->out, "P.bin", "wb");                                           \
                    for (slong i = 0; i < m; ++i)                                                  \
                        write_word(f, inverse[i]);                                                 \
                    close_file(f);                                                                 \
                    T##_write(L, "L.bin", to, ctx);                                                \
                    T##_write(E, "E.bin", to, ctx);                                                \
                } else if (operation_is(a, ARM_CHARPOLY) || operation_is(a, ARM_MINPOLY)) {        \
                    FILE *f = file_at(to->out, "coefficients.bin", "wb");                          \
                    for (slong i = 0; i < T##_poly_length(poly, ctx); ++i) {                       \
                        T##_poly_get_coeff(coeff, poly, i, ctx);                                   \
                        T##_write_element(f, coeff, a, ctx);                                       \
                    }                                                                              \
                    close_file(f);                                                                 \
                } else                                                                             \
                    T##_write(R,                                                                   \
                              operation_is(a, ARM_GEMM)  ? "C.bin"                                 \
                              : solve                    ? "x.bin"                                 \
                              : operation_is(a, ARM_INV) ? "inverse.bin"                           \
                                                         : "R.bin",                                \
                              to, ctx);                                                            \
            }                                                                                      \
            if (ple) {                                                                             \
                T##_mat_clear(L, ctx);                                                             \
                T##_mat_clear(E, ctx);                                                             \
            }                                                                                      \
        } while (sample.total_ns < a->minimum_ns);                                                 \
        reply_with_first_use(a, sample.calls, sample.total_ns, applied_workers(), sample.cold_ns); \
        free(last_dir);                                                                            \
        T##_clear(coeff, ctx);                                                                     \
        T##_poly_clear(poly, ctx);                                                                 \
        flint_free(perm);                                                                          \
        flint_free(inverse);                                                                       \
        T##_mat_clear(A, ctx);                                                                     \
        T##_mat_clear(B, ctx);                                                                     \
        T##_mat_clear(R, ctx);                                                                     \
        T##_mat_clear(W, ctx);                                                                     \
        return 0;                                                                                  \
    }
DEFINE_ARM(fq_nmod)
DEFINE_ARM(fq_zech)
DEFINE_ARM(fq)

int main(int argc, char **argv) {
    arm_args a = parse_args(argc, argv);
    if (!a.repr || (strcmp(a.repr, "nmod") && strcmp(a.repr, "zech") && strcmp(a.repr, "fq")))
        die("expected --repr nmod|zech|fq");
    if (strcmp(a.mul, "auto") && strcmp(a.mul, "ks") && strcmp(a.mul, "classical"))
        die("expected --mul auto|ks|classical");
    product algorithm = !strcmp(a.mul, "auto") ? PRODUCT_AUTO
                        : !strcmp(a.mul, "ks") ? PRODUCT_KS
                                               : PRODUCT_CLASSICAL;
    if (algorithm != PRODUCT_AUTO && !operation_is(&a, ARM_GEMM))
        return ineligible(&a, "forced product applies to gemm only");
    if (!operation_is(&a, ARM_GEMM) && !operation_is(&a, ARM_PLE) && !operation_is(&a, ARM_RREF) &&
        !operation_is(&a, ARM_INV) && !operation_is(&a, ARM_SOLVE) &&
        !operation_is(&a, ARM_CHARPOLY) && !operation_is(&a, ARM_MINPOLY))
        return ineligible(&a, "not provided natively");
    flint_set_num_threads(a.workers);
    if (openblas_set_num_threads)
        openblas_set_num_threads(a.workers);
    int result;
    if (!strcmp(a.repr, "fq")) {
        fmpz_mod_ctx_t prime;
        fmpz_mod_ctx_init_ui(prime, a.p);
        fmpz_mod_poly_t mod;
        fmpz_mod_poly_init(mod, prime);
        for (size_t k = 0; k <= a.degree; ++k)
            fmpz_mod_poly_set_coeff_ui(mod, (slong)k, a.modulus[k], prime);
        fq_ctx_t ctx;
        fq_ctx_init_modulus(ctx, mod, prime, "t");
        result = fq_run(&a, ctx, algorithm);
        fq_ctx_clear(ctx);
        fmpz_mod_poly_clear(mod, prime);
        fmpz_mod_ctx_clear(prime);
    } else {
        nmod_poly_t mod;
        nmod_poly_init(mod, a.p);
        for (size_t k = 0; k <= a.degree; ++k)
            nmod_poly_set_coeff_ui(mod, (slong)k, a.modulus[k]);
        if (!strcmp(a.repr, "zech")) {
            /* The checking initializer tests primitivity, but throws on order
               overflow and cannot check the table allocation's size overflow. */
            uint64_t q = field_order_at_most(&a, UWORD_MAX);
            if (!q)
                return ineligible(&a, "Zech order exceeds FLINT limb bound");
            if (a.p > SIZE_MAX / sizeof(ulong) || q > (SIZE_MAX / sizeof(ulong) - a.p) / 2)
                return ineligible(&a, "Zech tables exceed allocation size bound");
            if (field_table_bytes(q, a.p, 3 * sizeof(ulong), sizeof(ulong)) > FIELD_TABLE_BUDGET)
                return table_budget_ineligible(&a, "Zech", q, a.p, 3 * sizeof(ulong), sizeof(ulong));
            fq_zech_ctx_t ctx;
            if (!fq_zech_ctx_init_modulus_check(ctx, mod, "t"))
                return ineligible(&a, "Zech context rejected nonprimitive modulus");
            result = fq_zech_run(&a, ctx, algorithm);
            fq_zech_ctx_clear(ctx);
        } else {
            fq_nmod_ctx_t ctx;
            fq_nmod_ctx_init_modulus(ctx, mod, "t");
            result = fq_nmod_run(&a, ctx, algorithm);
            fq_nmod_ctx_clear(ctx);
        }
        nmod_poly_clear(mod);
    }
    free(a.modulus);
    flint_cleanup();
    return result;
}
