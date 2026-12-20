/* Answers the fixture on stdin with FLINT nmod_poly; see ../README.md. */
#include <flint/nmod_poly.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void die(const char *what) {
    fprintf(stderr, "flint_arm: %s\n", what);
    exit(1);
}

static ulong *read_vec(slong *len) {
    if (scanf("%ld", len) != 1 || *len < 0)
        die("bad vector length");
    ulong *v = malloc(sizeof(ulong) * (size_t)(*len + 1));
    for (slong i = 0; i < *len; i++)
        if (scanf("%lu", &v[i]) != 1)
            die("bad coefficient");
    return v;
}

static void read_poly(nmod_poly_t f) {
    slong len;
    ulong *v = read_vec(&len);
    for (slong i = 0; i < len; i++)
        nmod_poly_set_coeff_ui(f, i, v[i]);
    free(v);
}

static void write_poly(const nmod_poly_t f) {
    slong len = nmod_poly_length(f);
    printf(" %ld", len);
    for (slong i = 0; i < len; i++)
        printf(" %lu", nmod_poly_get_coeff_ui(f, i));
}

int main(void) {
    char id[64], op[16];
    ulong p;
    while (scanf("%63s %lu %15s", id, &p, op) == 3) {
        nmod_poly_t a, b, q, r;
        nmod_poly_init(a, p);
        nmod_poly_init(b, p);
        nmod_poly_init(q, p);
        nmod_poly_init(r, p);
        printf("%s", id);
        if (!strcmp(op, "mul")) {
            read_poly(a);
            read_poly(b);
            nmod_poly_mul(q, a, b);
            write_poly(q);
        } else if (!strcmp(op, "divrem")) {
            read_poly(a);
            read_poly(b);
            nmod_poly_divrem(q, r, a, b);
            write_poly(q);
            write_poly(r);
        } else if (!strcmp(op, "eval")) {
            slong n;
            read_poly(a);
            ulong *xs = read_vec(&n);
            printf(" %ld", n);
            for (slong i = 0; i < n; i++)
                printf(" %lu", nmod_poly_evaluate_nmod(a, xs[i]));
            free(xs);
        } else if (!strcmp(op, "invser")) {
            slong one;
            read_poly(a);
            ulong *k = read_vec(&one);
            if (one != 1)
                die("bad precision");
            if (k[0] > 0)
                nmod_poly_inv_series(q, a, (slong)k[0]);
            write_poly(q);
            free(k);
        } else if (!strcmp(op, "interp")) {
            slong n, m;
            ulong *xs = read_vec(&n);
            ulong *ys = read_vec(&m);
            if (n != m)
                die("point count mismatch");
            if (n > 0)
                nmod_poly_interpolate_nmod_vec(q, xs, ys, n);
            write_poly(q);
            free(xs);
            free(ys);
        } else {
            die("unknown operation");
        }
        printf("\n");
        nmod_poly_clear(a);
        nmod_poly_clear(b);
        nmod_poly_clear(q);
        nmod_poly_clear(r);
    }
    return 0;
}
