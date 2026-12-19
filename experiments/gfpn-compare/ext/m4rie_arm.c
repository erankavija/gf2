#include "protocol.h"
#include "../../../benchmarks/reference/m4rie_map.h"

static mzd_slice_t *read_slices(const arm_args *a, const gf2e *field, const char *name) {
    FILE *f = file_at(a->fixture, name, "rb");
    mzed_t *packed = mzed_init(field, a->rows, a->cols);
    for (rci_t i = 0; i < packed->nrows; ++i)
        for (rci_t j = 0; j < packed->ncols; ++j) {
            word value = 0;
            for (size_t k = 0; k < a->degree; ++k) {
                uint64_t bit = read_word(f);
                if (bit > 1)
                    die("noncanonical binary coordinate");
                value |= bit << k;
            }
            mzed_write_elem(packed, i, j, value);
        }
    payload_end(f);
    mzd_slice_t *slices = mzed_slice(NULL, packed);
    mzed_free(packed);
    return slices;
}

int main(int argc, char **argv) {
    arm_args a = parse_args(argc, argv);
    if (!operation_is(&a, ARM_GEMM) || a.p != 2 || a.degree < 2 || a.degree > 16)
        return ineligible(&a, "M4RIE GEMM requires binary degree 2 through 16");
    if (a.workers != 1)
        return ineligible(&a, "M4RIE is single threaded");
    word polynomial = 0;
    for (size_t k = 0; k <= a.degree; ++k)
        polynomial |= a.modulus[k] << k;
    gf2e *field = gf2e_init(polynomial);
    mzd_slice_t *left = read_slices(&a, field, "A.bin");
    mzd_slice_t *right = read_slices(&a, field, "B.bin");
    blm_t *map = NULL;
    if (!strcmp(a.mul, "blm")) {
        int degrees[M4RIE_MAX_DEGREE + 1] = {0};
        degrees[a.degree] = 1;
        map = blm_init_crt(field, a.degree, a.degree, degrees, 0);
    } else if (strcmp(a.mul, "karatsuba"))
        die("expected --mul karatsuba|blm");

    uint64_t calls = 0, total = 0;
    do {
        uint64_t start = now_ns();
        mzd_slice_t *product = map ? mzd_slice_mul_blm(NULL, left, right, map)
                                   : mzd_slice_mul_karatsuba(NULL, left, right);
        uint64_t elapsed = now_ns() - start;
        total += elapsed ? elapsed : 1;
        if (++calls == 1) {
            output_dir(&a);
            FILE *f = file_at(a.out, "C.bin", "wb");
            mzed_t *packed = mzed_cling(NULL, product);
            for (rci_t i = 0; i < packed->nrows; ++i)
                for (rci_t j = 0; j < packed->ncols; ++j) {
                    word value = mzed_read_elem(packed, i, j);
                    for (size_t k = 0; k < a.degree; ++k)
                        write_word(f, (value >> k) & 1);
                }
            close_file(f);
            mzed_free(packed);
        }
        mzd_slice_free(product);
    } while (total < a.minimum_ns);
    reply(&a, calls, total, 1);
    free_m4rie_map(map);
    mzd_slice_free(left);
    mzd_slice_free(right);
    gf2e_free(field);
    free(a.modulus);
    return 0;
}
