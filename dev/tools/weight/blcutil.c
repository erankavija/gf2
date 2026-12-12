#define _POSIX_C_SOURCE 200809L
#include <inttypes.h>
#include <omp.h>
#include <string.h>
#include <time.h>

#include "project.h"
#include BLC_POPCOUNT
#include "blcutil-core.h"

static int has_bit(const INTEGER *row, int column)
{
    return (row->uint64[column / 64] >> (column % 64)) & 1;
}

static int basis_rank(INTEGER *matrix, int length, int rows)
{
    const uint64_t prefix = (UINT64_C(1) << rows) - 1;
    int row = 0;
    while (row < rows && (matrix[row].uint64[0] & prefix) == (UINT64_C(1) << row)) {
        ++row;
    }
    if (row == rows) {
        return rows;
    }

    int rank = 0;
    for (int column = 0; column < length && rank < rows; ++column) {
        int pivot = rank;
        while (pivot < rows && !has_bit(&matrix[pivot], column)) {
            ++pivot;
        }
        if (pivot == rows) {
            continue;
        }
        const INTEGER swap = matrix[rank];
        matrix[rank] = matrix[pivot];
        matrix[pivot] = swap;
        for (row = rank + 1; row < rows; ++row) {
            if (has_bit(&matrix[row], column)) {
                xorInteger(&matrix[row], &matrix[rank], &matrix[row], MAXBITS);
            }
        }
        ++rank;
    }
    return rank;
}

static void *allocate(size_t bytes)
{
    void *buffer;
    if (posix_memalign(&buffer, INTEGER_ALIGNMENT, bytes) != 0) {
        fputs("cannot allocate aligned blcutil storage\n", stderr);
        exit(EXIT_FAILURE);
    }
    return buffer;
}

static uint64_t split(uint64_t groups, unsigned index, unsigned team)
{
    const uint64_t remainder = groups % team;
    return groups / team * index + (index < remainder ? index : remainder);
}

static void distribution_parallel(INTEGER *matrix, uint64_t words, int length, int threads,
                                  INTEGER *lookup0, INTEGER *lookup1, int count0, int count1,
                                  uint64_t *bins)
{
    const size_t alignment = INTEGER_ALIGNMENT / sizeof *bins;
    const size_t stride = ((size_t)length + alignment) / alignment * alignment;
    uint64_t *subtotals = allocate((size_t)threads * stride * sizeof *subtotals);
    const uint64_t group_size = (uint64_t)count0 * count1;
    const uint64_t groups = words / group_size;
    int actual_threads = 0;
#pragma omp parallel num_threads(threads)
    {
        const unsigned id = omp_get_thread_num();
        const unsigned team = omp_get_num_threads();
        if (id == 0) {
            actual_threads = (int)team;
        }
        uint64_t *local = subtotals + id * stride;
        memset(local, 0, (size_t)(length + 1) * sizeof *local);
        const uint64_t begin = split(groups, id, team) * group_size;
        const uint64_t end = split(groups, id + 1, team) * group_size;
        weightDistributionCore(matrix, begin, end, local, lookup0, lookup1,
                               count0, count1, MAXBITS);
    }
    if (actual_threads != threads) {
        fputs("requested OpenMP team size is unavailable\n", stderr);
        exit(EXIT_FAILURE);
    }
    for (int thread = 0; thread < threads; ++thread) {
        const uint64_t *local = subtotals + thread * stride;
        for (int weight = 0; weight <= length; ++weight) {
            bins[weight] += local[weight];
        }
    }
    free(subtotals);
}

static void histogram(INTEGER *matrix, int length, int rows, int low, int mid,
                      int threads, uint64_t *bins)
{
    const int rank = basis_rank(matrix, length, rows);
    const uint64_t words = UINT64_C(1) << rank;
    if (low == 0 || low + mid > rank) {
        INTEGER zero = {0};
        for (uint64_t selector = 0; selector < words; ++selector) {
            INTEGER word;
            generatecodeword(matrix, &word, selector, MAXBITS);
            ++bins[popCntIntegerPair(&word, &zero, MAXBITS)];
        }
        return;
    }

    const int count0 = 1 << low;
    const int count1 = 1 << mid;
    INTEGER *lookup0 = allocate((size_t)count0 * sizeof *lookup0);
    INTEGER *lookup1 = allocate((size_t)count1 * sizeof *lookup1);
    for (int i = 0; i < count0; ++i) {
        generatecodeword(matrix, &lookup0[i], i, MAXBITS);
    }
    for (int i = 0; i < count1; ++i) {
        generatecodeword(matrix, &lookup1[i], (uint64_t)i << low, MAXBITS);
    }
    if (threads == 1) {
        weightDistributionCore(matrix, 0, words, bins, lookup0, lookup1,
                               count0, count1, MAXBITS);
    } else {
        distribution_parallel(matrix, words, length, threads, lookup0, lookup1,
                              count0, count1, bins);
    }
    free(lookup1);
    free(lookup0);
}

static uint64_t now_ns(void)
{
    struct timespec time;
    if (clock_gettime(CLOCK_MONOTONIC, &time) != 0) {
        perror("clock_gettime");
        exit(EXIT_FAILURE);
    }
    return (uint64_t)time.tv_sec * UINT64_C(1000000000) + (uint64_t)time.tv_nsec;
}

int main(int argc, char **argv)
{
    if (argc != 4) {
        fputs("usage: blcutil LOW MID THREADS\n", stderr);
        return EXIT_FAILURE;
    }
    const int low = atoi(argv[1]), mid = atoi(argv[2]), threads = atoi(argv[3]);
    if (low < 0 || low > 16 || mid < 0 || mid > 16 || low + mid > 30 || threads < 1 ||
        (low == 0 ? (mid != 0 || threads != 1) : low < LOOKUP0_UNROLL)) {
        return EXIT_FAILURE;
    }

    omp_set_dynamic(0);
    puts(__VERSION__);
    fflush(stdout);
    int batch, length, rows;
    int parsed;
    while ((parsed = scanf("%d %d %d", &batch, &length, &rows)) == 3) {
        if (batch < 1 || length < 0 || length > MAXBITS || rows < low + mid || rows > 63) {
            return EXIT_FAILURE;
        }
        INTEGER matrix[63] = {0};
        for (int row = 0; row < rows; ++row) {
            for (int column = 0; column < length; ++column) {
                unsigned bit;
                if (scanf("%u", &bit) != 1 || bit > 1) {
                    return EXIT_FAILURE;
                }
                matrix[row].uint64[column / 64] |= (uint64_t)bit << (column % 64);
            }
        }

        uint64_t elapsed = 0, expected[MAXBITS + 1];
        for (int repetition = 0; repetition < batch; ++repetition) {
            INTEGER fresh[63];
            memcpy(fresh, matrix, (size_t)rows * sizeof *matrix);
            uint64_t bins[MAXBITS + 1];
            const uint64_t start = now_ns();
            memset(bins, 0, (size_t)(length + 1) * sizeof *bins);
            histogram(fresh, length, rows, low, mid, threads, bins);
            elapsed += now_ns() - start;
            if (repetition == 0) {
                memcpy(expected, bins, (size_t)(length + 1) * sizeof *bins);
            } else if (memcmp(expected, bins, (size_t)(length + 1) * sizeof *bins) != 0) {
                fputs("blcutil bins changed between repetitions\n", stderr);
                return EXIT_FAILURE;
            }
        }
        printf("{\"ns\":%" PRIu64 ",\"bins\":[", elapsed);
        for (int bin = 0; bin <= length; ++bin) {
            printf("%s%" PRIu64, bin ? "," : "", expected[bin]);
        }
        puts("]}");
        fflush(stdout);
    }
    return parsed == EOF ? EXIT_SUCCESS : EXIT_FAILURE;
}
