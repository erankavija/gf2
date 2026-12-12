// Compiled in the same translation unit as GUAVA's static wtdist kernels.
#include <time.h>
#include "code.h"

static void distribution(Code *c, unsigned factor, unsigned long *bins) {
    if (c->fieldSize > 2) c->field = buildField(c->fieldSize);
    reduceBasis(c);
    unsigned allocated = 0;
    if (factor == 0) {
        binaryWeightDist(c, UNKNOWN, FALSE, &allocated, bins, NULL);
    } else {
        unsigned entries = 1;
        for (unsigned i = 0; i < factor; ++i) entries *= c->fieldSize;
        if (entries > 0x7fff) abort();
        generalWeightDist(c, UNKNOWN, FALSE, factor, entries - 1,
                          (c->length + factor - 1) / factor, &allocated, bins, NULL);
    }
    free(c->infoSet);
    if (c->field) {
        Field *f = c->field;
        for (unsigned i = 0; i < c->fieldSize; ++i) {
            free(f->sum[i]);
            free(f->dif[i]);
            free(f->prod[i]);
        }
        free(f->sum);
        free(f->dif);
        free(f->prod);
        free(f->inv);
        freeField(f);
    }
}

static long long nanos(void) {
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC, &t)) abort();
    return t.tv_sec * 1000000000LL + t.tv_nsec;
}

int main(int argc, char **argv) {
    if (argc != 3 || strcmp(argv[2], "1") != 0) return 1;
    unsigned factor = 0;
    if (strcmp(argv[1], "leon-binary") != 0 &&
        (sscanf(argv[1], "leon-%u", &factor) != 1 || factor == 0 || factor > 14))
        return 1;
    puts("GUAVA 3.23 Leon");
    fflush(stdout);
    unsigned batch, q, n, k;
    while (scanf("%u%u%u%u", &batch, &q, &n, &k) == 4) {
        if (!batch || q < 2 || q > 5 || n > 128 || k > 32 || k > n ||
            (factor == 0 && (q != 2 || k <= 3))) return 1;
        // Leon numbers rows and columns from one.
        char (*rows)[n + 1] = calloc((size_t) batch * k, n + 1);
        char **basis = calloc((size_t) batch * (k + 1), sizeof(*basis));
        Code *inputs = calloc(batch, sizeof(*inputs));
        unsigned long (*outputs)[n + 1] = malloc(batch * sizeof(*outputs));
        if (!rows || !basis || !inputs || !outputs) abort();
        for (unsigned i = 0; i < k; ++i) {
            for (unsigned j = 1; j <= n; ++j) {
                unsigned v;
                if (scanf("%u", &v) != 1 || v >= q) return 1;
                rows[i][j] = (char)v;
            }
        }
        for (unsigned b = 0; b < batch; ++b) {
            Code *c = &inputs[b];
            c->basis = basis + b * (k + 1);
            c->length = n;
            c->dimension = k;
            c->fieldSize = q;
            for (unsigned i = 0; i < k; ++i) {
                c->basis[i+1] = rows[b*k+i];
                if (b) memcpy(c->basis[i+1], rows[i], n + 1);
            }
        }
        long long start = nanos();
        for (unsigned b = 0; b < batch; ++b) distribution(&inputs[b], factor, outputs[b]);
        long long elapsed = nanos() - start;
        for (unsigned b = 1; b < batch; ++b)
            if (memcmp(outputs[0], outputs[b], sizeof(*outputs))) return 2;
        printf("{\"ns\":%lld,\"bins\":[%lu", elapsed, outputs[0][0]);
        for (unsigned i = 1; i <= n; ++i) printf(",%lu", outputs[0][i]);
        puts("]}");
        fflush(stdout);
        free(outputs);
        free(inputs);
        free(basis);
        free(rows);
    }
}
