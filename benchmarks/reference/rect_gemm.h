#ifndef GF2_BENCH_RECT_GEMM_H
#define GF2_BENCH_RECT_GEMM_H

#include <errno.h>
#include <limits.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define GF2_RECT_GEMM_USAGE "[--rect[-smoke] P M K N SEED_A SEED_B]"

typedef struct {
    size_t m, k, n;
    uint64_t seed_a, seed_b;
} GemmCell;

typedef struct {
    uint64_t prime;
    GemmCell cell;
    int dump;
} RectGemm;

/* Prime-field descriptor emitted by the Rust benchmark's --rect-list.
 * Return 0 for another option, 1 on success, or -1 for malformed arguments. */
static inline int rect_gemm_parse(RectGemm* rect, int argc, char** argv, int* i) {
    const int dump = strcmp(argv[*i], "--rect-smoke") == 0;
    if (!dump && strcmp(argv[*i], "--rect") != 0) return 0;
    if (argc - *i <= 6 || rect->prime != 0) {
        fprintf(stderr, "expected one rectangle with six unsigned arguments\n");
        return -1;
    }

    uint64_t args[6];
    for (size_t j = 0; j < 6; ++j) {
        const char* input = argv[++*i];
        char* end = NULL;
        errno = 0;
        args[j] = strtoull(input, &end, 10);
        if (*input < '0' || *input > '9' || *end || errno) {
            fprintf(stderr, "invalid unsigned rectangle argument: %s\n", input);
            return -1;
        }
    }
    const uint64_t m = args[1], k = args[2], n = args[3];
    if (!args[0] || !m || !k || !n ||
        m > LONG_MAX || k > LONG_MAX || n > LONG_MAX ||
        m > SIZE_MAX / k || k > SIZE_MAX / n || m > SIZE_MAX / n) {
        fprintf(stderr, "invalid prime or rectangle dimensions\n");
        return -1;
    }
    rect->prime = args[0];
    rect->cell.m = (size_t)m;
    rect->cell.k = (size_t)k;
    rect->cell.n = (size_t)n;
    rect->cell.seed_a = args[4];
    rect->cell.seed_b = args[5];
    rect->dump = dump;
    return 1;
}

static inline const char* rect_gemm_prime_label(uint64_t prime) {
    switch (prime) {
        case 7: return "GF(7)";
        case 251: return "GF(251)";
        case 65521: return "GF(65521)";
        case 2147483647: return "GF(2^31-1)";
        default: return NULL;
    }
}

/* Smoke mode prints one line per row-major matrix, in A, B, C order. */
static inline void rect_gemm_print_residue(uint64_t value, int first) {
    printf("%s%llu", first ? "" : " ", (unsigned long long)value);
}

#endif
