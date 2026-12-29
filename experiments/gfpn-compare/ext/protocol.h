#ifndef GFPN_ARM_PROTOCOL_H
#define GFPN_ARM_PROTOCOL_H
#define _POSIX_C_SOURCE 200809L
#include <ctype.h>
#include <errno.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>

/* Only the fixture descriptor is JSON; field coordinates never pass through
   floating point. Object lookup skips nested values rather than matching text. */
static void die(const char *message) {
    fprintf(stderr, "%s\n", message);
    exit(1);
}
static const char *space(const char *s) {
    while (isspace((unsigned char)*s))
        ++s;
    return s;
}
static const char *skip_json(const char *s) {
    s = space(s);
    if (*s == '"') {
        for (++s; *s && *s != '"'; ++s)
            if (*s == '\\' && s[1])
                ++s;
        if (!*s)
            die("unterminated JSON string");
        return s + 1;
    }
    if (*s == '{' || *s == '[') {
        char end = *s++ == '{' ? '}' : ']';
        while (*(s = space(s)) != end) {
            if (!*s)
                die("unterminated JSON container");
            if (*s == ',' || *s == ':')
                ++s;
            else
                s = skip_json(s);
        }
        return s + 1;
    }
    const char *start = s;
    while (*s && !strchr(",]} \n\r\t", *s))
        ++s;
    if (start == s)
        die("invalid JSON value");
    return s;
}
static const char *member(const char *obj, const char *key) {
    const char *s = space(obj);
    if (*s++ != '{')
        die("expected JSON object");
    while (*(s = space(s)) != '}') {
        if (*s == ',')
            s = space(s + 1);
        const char *end = skip_json(s);
        int match =
            *s == '"' && (size_t)(end - s) == strlen(key) + 2 && !strncmp(s + 1, key, strlen(key));
        s = space(end);
        if (*s++ != ':')
            die("expected JSON colon");
        s = space(s);
        if (match)
            return s;
        s = skip_json(s);
    }
    die("missing fixture member");
    return NULL;
}
static uint64_t integer(const char *s) {
    char *end;
    errno = 0;
    if (!isdigit((unsigned char)*s))
        die("expected unsigned integer");
    uint64_t n = strtoull(s, &end, 10);
    if (errno || end == s)
        die("invalid integer");
    return n;
}
static FILE *file_at(const char *dir, const char *name, const char *mode) {
    size_t len = strlen(dir) + strlen(name) + 2;
    char *path = (char *)malloc(len);
    if (!path)
        die("allocation failed");
    snprintf(path, len, "%s/%s", dir, name);
    FILE *f = fopen(path, mode);
    free(path);
    if (!f)
        die("cannot open payload or fixture");
    return f;
}
static uint64_t read_word(FILE *f) {
    unsigned char b[8];
    if (fread(b, 1, 8, f) != 8)
        die("short payload");
    uint64_t n = 0;
    for (int i = 0; i < 8; ++i)
        n |= (uint64_t)b[i] << (8 * i);
    return n;
}
static void write_word(FILE *f, uint64_t n) {
    unsigned char b[8];
    for (int i = 0; i < 8; ++i)
        b[i] = (unsigned char)(n >> (8 * i));
    if (fwrite(b, 1, 8, f) != 8)
        die("payload write failed");
}
static void close_file(FILE *f) {
    if (fclose(f))
        die("file close failed");
}
static void json_string(const char *s) {
    putchar('"');
    for (; *s; ++s) {
        if (*s == '"' || *s == '\\')
            putchar('\\');
        if ((unsigned char)*s < 32)
            printf("\\u%04x", (unsigned char)*s);
        else
            putchar(*s);
    }
    putchar('"');
}
#define ARM_OPERATIONS(X)                                                                          \
    X(GEMM, "gemm")                                                                                \
    X(PLE, "ple") X(RREF, "rref") X(INV, "inv") X(SOLVE, "solve") X(CHARPOLY, "charpoly")          \
        X(MINPOLY, "minpoly") X(SPARSE_MATVEC, "sparse-matvec") X(SPARSE_MATMAT, "sparse-matmat")  \
            X(SPARSE_MATMUL, "sparse-matmul") X(SPARSE_RREF, "sparse-rref")
#define ARM_ENUM(tag, name) ARM_##tag,
typedef enum { ARM_OPERATIONS(ARM_ENUM) ARM_OPERATION_COUNT } arm_operation;
#undef ARM_ENUM
static arm_operation parse_operation(const char *s, size_t length) {
#define ARM_PARSE(tag, name)                                                                       \
    if (length == strlen(name) && !strncmp(s, name, length))                                       \
        return ARM_##tag;
    ARM_OPERATIONS(ARM_PARSE)
#undef ARM_PARSE
    die("unknown operation");
    return ARM_OPERATION_COUNT;
}
#undef ARM_OPERATIONS

typedef struct {
    const char *cell, *fixture, *out, *repr, *mul, *type;
    uint64_t p, *modulus, minimum_ns;
    size_t degree, rows, cols;
    int workers, warmup;
    arm_operation operation;
} arm_args;

static inline uint64_t field_order_at_most(const arm_args *a, uint64_t bound) {
    uint64_t order = 1;
    for (size_t i = 0; i < a->degree; ++i) {
        if (a->p > bound / order)
            return 0;
        order *= a->p;
    }
    return order;
}

#define FIELD_TABLE_BUDGET (UINT64_C(1) << 30)

/* Bytes of setup tables with order_bytes per field element and prime_bytes per
   prime-field residue, saturating at UINT64_MAX. */
static inline uint64_t field_table_bytes(uint64_t order, uint64_t prime, size_t order_bytes,
                                         size_t prime_bytes) {
    if (order > UINT64_MAX / order_bytes || prime > UINT64_MAX / prime_bytes ||
        order * order_bytes > UINT64_MAX - prime * prime_bytes)
        return UINT64_MAX;
    return order * order_bytes + prime * prime_bytes;
}
static arm_args parse_args(int argc, char **argv) {
    arm_args a;
    memset(&a, 0, sizeof(a));
    a.workers = 1;
    a.mul = "auto";
    for (int i = 1; i < argc; i += 2) {
        if (i + 1 == argc)
            die("missing argument value");
        const char *k = argv[i], *v = argv[i + 1];
        if (!strcmp(k, "--cell"))
            a.cell = v;
        else if (!strcmp(k, "--fixture"))
            a.fixture = v;
        else if (!strcmp(k, "--out"))
            a.out = v;
        else if (!strcmp(k, "--repr"))
            a.repr = v;
        else if (!strcmp(k, "--mul"))
            a.mul = v;
        else if (!strcmp(k, "--type"))
            a.type = v;
        else if (!strcmp(k, "--workers")) {
            uint64_t n = integer(v);
            if (!n || n > INT32_MAX)
                die("invalid workers");
            a.workers = (int)n;
        } else if (!strcmp(k, "--warmup")) {
            if (integer(v) != 1)
                die("expected --warmup 1");
            a.warmup = 1;
        } else if (!strcmp(k, "--min-sample-ms")) {
            uint64_t n = integer(v);
            if (n > UINT64_MAX / 1000000)
                die("sample too large");
            a.minimum_ns = n * 1000000;
        } else
            die("unknown argument");
    }
    if (!a.cell || !a.fixture || !a.out)
        die("missing cell, fixture or out");
    if (a.warmup && !a.minimum_ns)
        die("--warmup needs a positive --min-sample-ms");
    const char *op = strchr(a.cell, '/');
    if (!op)
        die("invalid cell");
    ++op;
    const char *end = strchr(op, '/');
    if (!end)
        die("invalid operation");
    a.operation = parse_operation(op, (size_t)(end - op));
    FILE *f = file_at(a.fixture, "fixture.json", "rb");
    if (fseek(f, 0, SEEK_END))
        die("fixture seek failed");
    long len = ftell(f);
    if (len < 0)
        die("fixture length failed");
    rewind(f);
    char *json = (char *)malloc((size_t)len + 1);
    if (!json)
        die("allocation failed");
    if (fread(json, 1, (size_t)len, f) != (size_t)len)
        die("fixture read failed");
    json[len] = 0;
    close_file(f);
    const char *id = member(json, "cell");
    if (*id != '"' || strncmp(id + 1, a.cell, strlen(a.cell)) || id[strlen(a.cell) + 1] != '"')
        die("fixture cell differs");
    const char *field = member(json, "field");
    a.p = integer(member(field, "p"));
    a.degree = (size_t)integer(member(field, "degree"));
    a.modulus = (uint64_t *)calloc(a.degree + 1, sizeof(uint64_t));
    if (!a.modulus)
        die("allocation failed");
    const char *s = space(member(field, "modulus"));
    if (*s++ != '[')
        die("expected modulus array");
    for (size_t i = 0; i <= a.degree; ++i) {
        s = space(s);
        a.modulus[i] = integer(s);
        s = space(skip_json(s));
        if (*s++ != (i == a.degree ? ']' : ','))
            die("modulus length differs");
    }
    const char *operands = space(member(json, "operands"));
    if (*operands++ != '[')
        die("expected operands array");
    a.rows = (size_t)integer(member(operands, "rows"));
    a.cols = (size_t)integer(member(operands, "cols"));
    free(json);
    return a;
}
static int operation_is(const arm_args *a, arm_operation op) { return a->operation == op; }
static int ineligible(const arm_args *a, const char *reason) {
    printf("{\"cell\":");
    json_string(a->cell);
    printf(",\"ineligible\":");
    json_string(reason);
    puts("}");
    return 0;
}
/* Reports an arm whose setup tables exceed FIELD_TABLE_BUDGET, with the size it needs. */
static inline int table_budget_ineligible(const arm_args *a, const char *tables, uint64_t order,
                                          uint64_t prime, size_t order_bytes, size_t prime_bytes) {
    char reason[192];
    long double bytes = (long double)order * order_bytes + (long double)prime * prime_bytes;
    snprintf(reason, sizeof reason,
             "%s setup tables need %.0Lf bytes, above the %" PRIu64
             "-byte reference allocation budget",
             tables, bytes, FIELD_TABLE_BUDGET);
    return ineligible(a, reason);
}
static uint64_t now_ns(void) {
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC, &t))
        die("clock failed");
    return (uint64_t)t.tv_sec * 1000000000 + (uint64_t)t.tv_nsec;
}
static inline int forward_sparse(const arm_args *a) {
    return operation_is(a, ARM_SPARSE_MATVEC) || operation_is(a, ARM_SPARSE_MATMAT);
}
static inline void reply_timing(const arm_args *a, uint64_t calls, uint64_t ns,
                                int workers, uint64_t cold_ns, const char *cold_scope) {
    printf("{\"cell\":");
    json_string(a->cell);
    if (cold_ns)
        printf(",\"cold_ns\":%" PRIu64, cold_ns);
    if (cold_scope) {
        printf(",\"cold_scope\":");
        json_string(cold_scope);
    }
    printf(",\"calls\":%" PRIu64 ",\"total_ns\":%" PRIu64
           ",\"ns_per_call\":%.17g,\"workers\":%d}\n",
           calls, ns, (double)ns / (double)calls, workers);
}
static inline void reply_with_first_use(const arm_args *a, uint64_t calls, uint64_t ns,
                                        int workers, uint64_t cold_ns) {
    reply_timing(a, calls, ns, workers, cold_ns, NULL);
}
static inline void reply(const arm_args *a, uint64_t calls, uint64_t ns, int workers) {
    reply_with_first_use(a, calls, ns, workers, 0);
}
typedef struct {
    uint64_t calls, total_ns, cold_ns;
} arm_sample;

/* Returns whether this is the call whose output the client writes. The first call of a warm-up
   or of a forward sparse product is kept apart in cold_ns; with a positive floor it stays out of
   the mean. A client repeats while total_ns is below the floor. */
static inline int record_call(const arm_args *a, arm_sample *sample, uint64_t elapsed) {
    int first = sample->calls == 0 && sample->cold_ns == 0;
    elapsed = elapsed ? elapsed : 1;
    if (first && (a->warmup || forward_sparse(a))) {
        sample->cold_ns = elapsed;
        if (a->minimum_ns)
            return first;
    }
    ++sample->calls;
    sample->total_ns += elapsed;
    return first;
}
#ifdef __cplusplus
static inline void reply_sparse_product(const arm_args &a, const arm_sample &sample, int workers) {
    reply_timing(&a, sample.calls, sample.total_ns, workers, sample.cold_ns, "compressed-rows");
}

template<class Build, class Product, class Clock = decltype(&now_ns)>
static bool sparse_product_call(const arm_args &a, arm_sample &sample, Build build,
                                Product product, Clock clock = now_ns) {
    uint64_t start = clock();
    if (!sample.cold_ns)
        build();
    product();
    return record_call(&a, &sample, clock() - start);
}
#endif
static void output_dir(const arm_args *a) {
    if (mkdir(a->out, 0777) && errno != EEXIST)
        die("cannot create output directory");
}
/* Library-neutral CSR payloads. Values retain polynomial-basis coordinates. */
typedef struct {
    size_t rows, cols, nnz;
    uint64_t *offsets, *columns, *values;
} arm_csr;
static inline void *arm_alloc(size_t count, size_t width) {
    if (width && count > SIZE_MAX / width)
        die("payload allocation overflow");
    void *p = calloc(count ? count : 1, width);
    if (!p)
        die("allocation failed");
    return p;
}
static inline FILE *csr_file(const char *dir, const char *name, const char *part, const char *mode) {
    char path[128];
    if (snprintf(path, sizeof(path), "%s.%s.bin", name, part) >= (int)sizeof(path))
        die("CSR name too long");
    return file_at(dir, path, mode);
}
static inline void payload_end(FILE *f) {
    if (fgetc(f) != EOF)
        die("long payload");
    close_file(f);
}
static inline arm_csr read_csr(const arm_args *a, const char *name, size_t rows, size_t cols) {
    arm_csr m;
    memset(&m, 0, sizeof(m));
    m.rows = rows;
    m.cols = cols;
    m.offsets = (uint64_t *)arm_alloc(rows + 1, sizeof(uint64_t));
    FILE *f = csr_file(a->fixture, name, "offsets", "rb");
    for (size_t i = 0; i <= rows; ++i) {
        m.offsets[i] = read_word(f);
        if ((!i && m.offsets[i]) || (i && m.offsets[i] < m.offsets[i - 1]))
            die("noncanonical CSR offsets");
    }
    payload_end(f);
    if (m.offsets[rows] > SIZE_MAX / a->degree)
        die("CSR value count overflow");
    m.nnz = (size_t)m.offsets[rows];
    m.columns = (uint64_t *)arm_alloc(m.nnz, sizeof(uint64_t));
    m.values = (uint64_t *)arm_alloc(m.nnz * a->degree, sizeof(uint64_t));
    f = csr_file(a->fixture, name, "cols", "rb");
    for (size_t r = 0; r < rows; ++r)
        for (size_t k = m.offsets[r]; k < m.offsets[r + 1]; ++k) {
            m.columns[k] = read_word(f);
            if (m.columns[k] >= cols || (k > m.offsets[r] && m.columns[k] <= m.columns[k - 1]))
                die("noncanonical CSR columns");
        }
    payload_end(f);
    f = csr_file(a->fixture, name, "vals", "rb");
    for (size_t k = 0; k < m.nnz; ++k) {
        int nonzero = 0;
        for (size_t j = 0; j < a->degree; ++j) {
            uint64_t v = read_word(f);
            if (v >= a->p)
                die("noncanonical coordinate");
            nonzero |= v != 0;
            m.values[k * a->degree + j] = v;
        }
        if (!nonzero)
            die("stored CSR zero");
    }
    payload_end(f);
    return m;
}
static inline void free_csr(arm_csr *m) {
    free(m->offsets);
    free(m->columns);
    free(m->values);
}
static inline void write_csr(const arm_args *a, const char *name, const arm_csr *m) {
    FILE *f = csr_file(a->out, name, "offsets", "wb");
    for (size_t i = 0; i <= m->rows; ++i)
        write_word(f, m->offsets[i]);
    close_file(f);
    f = csr_file(a->out, name, "cols", "wb");
    for (size_t i = 0; i < m->nnz; ++i)
        write_word(f, m->columns[i]);
    close_file(f);
    f = csr_file(a->out, name, "vals", "wb");
    for (size_t i = 0; i < m->nnz * a->degree; ++i)
        write_word(f, m->values[i]);
    close_file(f);
}
#endif
