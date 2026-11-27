#include "protocol.h"
#include <flint/fq_nmod.h>
#include <flint/fq_nmod_mat.h>
#include <flint/nmod_poly.h>
#include <limits.h>

extern void openblas_set_num_threads(int) __attribute__((weak));
extern int openblas_get_num_threads(void) __attribute__((weak));

int main(int argc, char **argv) {
    arm_args a = parse_args(argc, argv);
    if (!operation_is(&a, ARM_SPARSE_RREF))
        return ineligible(&a, "dense FLINT fallback is only eligible for sparse rref");
    if (a.rows > LONG_MAX || a.cols > LONG_MAX || a.degree > LONG_MAX || a.p > UWORD_MAX)
        return ineligible(&a, "FLINT fq_nmod dimensions or characteristic exceed limb bounds");
    flint_set_num_threads(a.workers);
    if (openblas_set_num_threads)
        openblas_set_num_threads(a.workers);
    int workers = flint_get_num_threads();
    if (openblas_get_num_threads && openblas_get_num_threads() != workers)
        die("OpenBLAS thread count differs from FLINT's");
    nmod_poly_t modulus, polynomial;
    nmod_poly_init(modulus, a.p);
    nmod_poly_init(polynomial, a.p);
    for (size_t k = 0; k <= a.degree; ++k)
        nmod_poly_set_coeff_ui(modulus, (slong)k, a.modulus[k]);
    fq_nmod_ctx_t ctx;
    fq_nmod_ctx_init_modulus(ctx, modulus, "t");
    arm_csr input = read_csr(&a, "A", a.rows, a.cols);
    // Import field elements into native sparse storage before timing.
    fq_nmod_struct *values = (fq_nmod_struct *)arm_alloc(input.nnz, sizeof(fq_nmod_struct));
    for (size_t i = 0; i < input.nnz; ++i) {
        fq_nmod_init(values + i, ctx);
        nmod_poly_zero(polynomial);
        for (size_t k = 0; k < a.degree; ++k)
            nmod_poly_set_coeff_ui(polynomial, (slong)k, input.values[i * a.degree + k]);
        fq_nmod_set_nmod_poly(values + i, polynomial, ctx);
    }
    uint64_t total = 0, calls = 0;
    do {
        uint64_t start = now_ns();
        fq_nmod_mat_t dense, reduced;
        fq_nmod_mat_init(dense, (slong)a.rows, (slong)a.cols, ctx);
        fq_nmod_mat_init(reduced, (slong)a.rows, (slong)a.cols, ctx);
        for (size_t r = 0; r < a.rows; ++r)
            for (size_t i = input.offsets[r]; i < input.offsets[r + 1]; ++i)
                fq_nmod_set(fq_nmod_mat_entry(dense, r, input.columns[i]), values + i, ctx);
        fq_nmod_mat_rref(reduced, dense, ctx);
        arm_csr result = {a.rows, a.cols, 0, NULL, NULL, NULL};
        result.offsets = (uint64_t *)arm_alloc(a.rows + 1, sizeof(uint64_t));
        for (size_t r = 0; r < a.rows; ++r) {
            for (size_t c = 0; c < a.cols; ++c)
                result.nnz += !fq_nmod_is_zero(fq_nmod_mat_entry(reduced, r, c), ctx);
            result.offsets[r + 1] = result.nnz;
        }
        result.columns = (uint64_t *)arm_alloc(result.nnz, sizeof(uint64_t));
        result.values = (uint64_t *)arm_alloc(result.nnz * a.degree, sizeof(uint64_t));
        size_t i = 0;
        for (size_t r = 0; r < a.rows; ++r)
            for (size_t c = 0; c < a.cols; ++c) {
                const fq_nmod_struct *entry = fq_nmod_mat_entry(reduced, r, c);
                if (fq_nmod_is_zero(entry, ctx))
                    continue;
                result.columns[i] = c;
                fq_nmod_get_nmod_poly(polynomial, entry, ctx);
                for (size_t k = 0; k < a.degree; ++k)
                    result.values[i * a.degree + k] = nmod_poly_get_coeff_ui(polynomial, (slong)k);
                ++i;
            }
        uint64_t elapsed = now_ns() - start;
        total += elapsed ? elapsed : 1;
        if (++calls == 1) {
            output_dir(&a);
            write_csr(&a, "R", &result);
        }
        free_csr(&result);
        fq_nmod_mat_clear(reduced, ctx);
        fq_nmod_mat_clear(dense, ctx);
    } while (total < a.minimum_ns);
    reply(&a, calls, total, workers);
    for (size_t i = 0; i < input.nnz; ++i)
        fq_nmod_clear(values + i, ctx);
    free(values);
    free_csr(&input);
    fq_nmod_ctx_clear(ctx);
    nmod_poly_clear(polynomial);
    nmod_poly_clear(modulus);
    free(a.modulus);
    flint_cleanup();
    return 0;
}
