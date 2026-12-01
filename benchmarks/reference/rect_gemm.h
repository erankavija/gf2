#ifndef GF2_BENCH_RECT_GEMM_H
#define GF2_BENCH_RECT_GEMM_H

#include <limits.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include "cell_args.h"

#define GF2_RECT_GEMM_USAGE "[--rect[-smoke] P M K N SEED_A SEED_B]"
#define GF2_RECT_BINARY_GEMM_USAGE "[--rect-binary[-smoke] POLY M K N SEED_A SEED_B]"

typedef struct {
    size_t m, k, n;
    uint64_t seed_a, seed_b;
} GemmCell;

typedef struct {
    uint64_t field;
    int binary;
    GemmCell cell;
    int dump;
    const char* config;
} RectGemm;

/* Field descriptor emitted by the Rust benchmark. Binary identifiers carry
 * the full modulus, including the leading bit.
 * Return 0 for another option, 1 on success, or -1 for malformed arguments. */
static inline int rect_gemm_parse(RectGemm* rect, int argc, char** argv, int* i) {
    const char* option = argv[*i];
    if (strcmp(option, "--rect-config") == 0) {
        if (rect->config || argc - *i < 2) return -1;
        rect->config = argv[++(*i)];
        return 1;
    }
    const int binary_dump = strcmp(option, "--rect-binary-smoke") == 0;
    const int binary = binary_dump || strcmp(option, "--rect-binary") == 0;
    const int dump = binary_dump || strcmp(option, "--rect-smoke") == 0;
    if (!binary && !dump && strcmp(option, "--rect") != 0) return 0;
    if (argc - *i <= 6 || rect->field != 0) {
        fprintf(stderr, "expected one rectangle with six unsigned arguments\n");
        return -1;
    }

    uint64_t args[6];
    for (size_t j = 0; j < 6; ++j) {
        ++(*i);
        const char* input = argv[*i];
        if (!cell_arg_u64(input, &args[j])) {
            fprintf(stderr, "invalid unsigned rectangle argument: %s\n", input);
            return -1;
        }
    }
    const uint64_t m = args[1], k = args[2], n = args[3];
    if (!args[0] || !m || !k || !n ||
        m > LONG_MAX || k > LONG_MAX || n > LONG_MAX ||
        m > SIZE_MAX / k || k > SIZE_MAX / n || m > SIZE_MAX / n) {
        fprintf(stderr, "invalid field or rectangle dimensions\n");
        return -1;
    }
    rect->field = args[0];
    rect->binary = binary;
    rect->cell.m = (size_t)m;
    rect->cell.k = (size_t)k;
    rect->cell.n = (size_t)n;
    rect->cell.seed_a = args[4];
    rect->cell.seed_b = args[5];
    rect->dump = dump;
    return 1;
}

typedef struct {
    uint64_t modulus;
    const char* label;
    uint64_t seed_salt;
    int shared;
} ComparisonPrime;

static const ComparisonPrime comparison_primes[] = {
#define PRIME(p, criterion, label, salt, shared) {p, label, salt, shared},
#include "comparison-primes.generated.h"
#undef PRIME
};
#define COMPARISON_PRIME_COUNT (sizeof(comparison_primes) / sizeof(*comparison_primes))

/* FFLAS also admits its explicitly selected, unshared fields. */
static inline const char* rect_gemm_prime_label(uint64_t modulus) {
    for (size_t i = 0; i < COMPARISON_PRIME_COUNT; ++i) {
        const ComparisonPrime* field = &comparison_primes[i];
        if (field->modulus == modulus && field->shared) return field->label;
    }
    return NULL;
}

/* Match a name advertised by --rect-config-list. */
static inline int rect_gemm_config(const RectGemm* rect, const char* const* names, size_t count) {
    if (!rect->config) return 0;
    for (size_t i = 0; i < count; ++i)
        if (strcmp(rect->config, names[i]) == 0) return (int)i;
    return -1;
}

/* Smoke mode prints one line per row-major matrix, in A, B, C order. */
static inline void rect_gemm_print_residue(uint64_t value, int first) {
    printf("%s%llu", first ? "" : " ", (unsigned long long)value);
}

#endif
