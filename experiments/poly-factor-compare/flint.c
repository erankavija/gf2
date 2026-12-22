// One executable per FLINT coefficient representation. The same compiled
// factor-and-sort path serves both validation and measurement.
#define _POSIX_C_SOURCE 200809L
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include <flint/flint.h>
#include <flint/nmod_poly.h>
#include <flint/nmod_poly_factor.h>
#include <flint/fq_nmod.h>
#include <flint/fq_zech.h>
#include <flint/fq_nmod_poly.h>
#include <flint/fq_nmod_poly_factor.h>
#include <flint/fq_zech_poly.h>
#include <flint/fq_zech_poly_factor.h>

#if __BYTE_ORDER__ != __ORDER_LITTLE_ENDIAN__
#error The corpus requires a little-endian host
#endif

#if defined(PRIME)
#define F(name) nmod_##name
#define CTX
typedef ulong element;
#define FACTORS(f) ((f)->p)
#else
#ifdef ZECH
#define F(name) fq_zech_##name
#else
#define F(name) fq_nmod_##name
#endif
static F(ctx_t) ctx;
#define CTX , ctx
typedef F(struct) element;
#define FACTORS(f) ((f)->poly)
#endif

static ulong m;
static F(poly_t) inputs[4];
static __typeof__(&F(poly_factor)) factor;

static uint64_t read_word(void) {
    uint64_t word;
    if (fread(&word, sizeof word, 1, stdin) != 1) exit(2);
    return word;
}

static void emit(uint64_t word) {
    if (fwrite(&word, sizeof word, 1, stdout) != 1) exit(2);
}

static ulong coordinate(const element *x, ulong i) {
#ifdef PRIME
    (void)i;
    return *x;
#elif defined(ZECH)
    // FLINT stores polynomial-basis digits packed in base p.
    return (ctx->eval_table[x->value] >> i) & 1;
#else
    return nmod_poly_get_coeff_ui(x, i);
#endif
}

typedef struct {
    const F(poly_struct) *poly;
    slong exponent;
} term;

static int compare(const void *left, const void *right) {
    const F(poly_struct) *a = ((const term *)left)->poly;
    const F(poly_struct) *b = ((const term *)right)->poly;
    if (a->length != b->length) return a->length < b->length ? -1 : 1;
    for (slong j = 0; j < a->length; j++) {
        for (ulong i = 0; i < m; i++) {
            ulong x = coordinate(a->coeffs + j, i);
            ulong y = coordinate(b->coeffs + j, i);
            if (x != y) return x < y ? -1 : 1;
        }
    }
    return 0;
}

static uint64_t now(void) {
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC, &t)) exit(2);
    return (uint64_t)t.tv_sec * 1000000000 + t.tv_nsec;
}

// Checks return the call's time without output or destruction.
static uint64_t complete(const F(poly_t) input, int check) {
    uint64_t start = check ? now() : 0, elapsed = 0;
    F(poly_factor_t) result;
    F(poly_factor_init)(result CTX);
#ifdef PRIME
    element unit = factor(result, input);
#else
    element unit;
    F(init)(&unit, ctx);
    factor(result, &unit, input, ctx);
#endif
    if (result->num <= 0) exit(2);
    term ordered[result->num];
    for (slong j = 0; j < result->num; j++)
        ordered[j] = (term){FACTORS(result) + j, result->exp[j]};
    qsort(ordered, result->num, sizeof(term), compare);
    __asm__ volatile("" : : "r"(&unit), "r"(ordered) : "memory");
    if (check) {
        elapsed = now() - start;
        for (ulong i = 0; i < m; i++) emit(coordinate(&unit, i));
        emit(result->num);
        for (slong j = 0; j < result->num; j++) {
            const F(poly_struct) *poly = ordered[j].poly;
            emit(poly->length);
            emit(ordered[j].exponent);
            for (slong k = 0; k < poly->length; k++)
                for (ulong i = 0; i < m; i++) emit(coordinate(poly->coeffs + k, i));
        }
    }
#ifndef PRIME
    F(clear)(&unit, ctx);
#endif
    F(poly_factor_clear)(result CTX);
    return elapsed;
}

static void import(void) {
    ulong p = read_word();
    m = read_word();
    ulong modulus = read_word();
    ulong n = read_word();
    if (n < 1 || n > 512) exit(2);
#ifdef PRIME
    if (m != 1 || modulus != 0 || p < 2) exit(2);
#else
    if (p != 2 || (m != 8 && m != 16 && m != 32)) exit(2);
    nmod_poly_t digits;
    nmod_poly_init(digits, p);
    for (ulong j = 0; j <= m; j++)
        nmod_poly_set_coeff_ui(digits, j, (modulus >> j) & 1);
#ifdef ZECH
    if (m > 16 || !fq_zech_ctx_init_modulus_check(ctx, digits, "a")) exit(3);
#else
    fq_nmod_ctx_init_modulus(ctx, digits, "a");
#endif
    element x;
    F(init)(&x, ctx);
#endif
    for (int k = 0; k < 4; k++) {
#ifdef PRIME
        nmod_poly_init(inputs[k], p);
        for (ulong i = 0; i <= n; i++) nmod_poly_set_coeff_ui(inputs[k], i, read_word());
#else
        F(poly_init)(inputs[k], ctx);
        for (ulong i = 0; i <= n; i++) {
            nmod_poly_zero(digits);
            for (ulong j = 0; j < m; j++) nmod_poly_set_coeff_ui(digits, j, read_word());
            F(set_nmod_poly)(&x, digits, ctx);
            F(poly_set_coeff)(inputs[k], i, &x, ctx);
        }
#endif
        if (inputs[k]->length != (slong)n + 1) exit(2);
    }
#ifndef PRIME
    F(clear)(&x, ctx);
    nmod_poly_clear(digits);
#endif
}

int main(int argc, char **argv) {
    if (argc != 3 || strcmp(flint_version, "3.6.0") || strcmp(FLINT_VERSION, flint_version))
        return 2;
    if (!strcmp(argv[1], "default")) factor = F(poly_factor);
    else if (!strcmp(argv[1], "berlekamp")) factor = F(poly_factor_with_berlekamp);
    else if (!strcmp(argv[1], "cantor_zassenhaus")) factor = F(poly_factor_with_cantor_zassenhaus);
    else if (!strcmp(argv[1], "kaltofen_shoup")) factor = F(poly_factor_with_kaltofen_shoup);
    else return 2;
    flint_set_num_threads(1);
    if (flint_get_num_threads() != 1) return 2;
    import();
    uint64_t target = strtoull(argv[2], NULL, 10);
    if (target == 0) {
        uint64_t elapsed = 0;
        for (int i = 0; i < 4; i++) elapsed += complete(inputs[i], 1);
        emit(elapsed);
    } else {
        for (int warm = 1; warm >= 0; warm--) {
            uint64_t count = 0, elapsed, start = now();
            do {
                for (int i = 0; i < 4; i++) complete(inputs[i], 0);
                count += 4;
                elapsed = now() - start;
            } while (elapsed < target || (warm && count < 8));
            if (!warm) {
                emit(elapsed);
                emit(count);
            }
        }
    }
    for (int k = 0; k < 4; k++) F(poly_clear)(inputs[k] CTX);
#ifndef PRIME
    F(ctx_clear)(ctx);
#endif
    return 0;
}
