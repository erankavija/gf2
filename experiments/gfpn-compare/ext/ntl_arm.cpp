#include "protocol.h"
#include <NTL/mat_GF2E.h>
#include <NTL/mat_lzz_pE.h>
#include <NTL/mat_ZZ_pE.h>
#include <NTL/BasicThreadPool.h>
#include <exception>
using namespace NTL;

template <class E, class X> void read_matrix(Mat<E> &m, const char *name, const arm_args &a) {
    FILE *f = file_at(a.fixture, name, "rb");
    for (long i = 0; i < m.NumRows(); ++i)
        for (long j = 0; j < m.NumCols(); ++j) {
            X p;
            for (size_t k = 0; k < a.degree; ++k) {
                uint64_t v = read_word(f);
                if (v >= a.p)
                    die("noncanonical coordinate");
                SetCoeff(p, (long)k, (long)v);
            }
            conv(m[i][j], p);
        }
    if (fgetc(f) != EOF)
        die("long payload");
    close_file(f);
}
template <class E> void write_matrix(const Mat<E> &m, const char *name, const arm_args &a) {
    FILE *f = file_at(a.out, name, "wb");
    for (long i = 0; i < m.NumRows(); ++i)
        for (long j = 0; j < m.NumCols(); ++j)
            for (size_t k = 0; k < a.degree; ++k)
                write_word(f, (uint64_t)conv<long>(coeff(rep(m[i][j]), (long)k)));
    close_file(f);
}

template <class E, class X> int run(const arm_args &a) {
    X modulus;
    for (size_t k = 0; k <= a.degree; ++k)
        SetCoeff(modulus, (long)k, (long)a.modulus[k]);
    // Initialization failures are eligibility failures; operational failures
    // below must remain failures, rather than silently excluding wrong results.
    try {
        E::init(modulus);
    } catch (const std::exception &e) {
        return ineligible(&a, e.what());
    }
    Mat<E> A, B, R, W;
    A.SetDims((long)a.rows, (long)a.cols);
    read_matrix<E, X>(A, "A.bin", a);
    bool product = operation_is(&a, ARM_GEMM), solve_op = operation_is(&a, ARM_SOLVE);
    if (product || solve_op) {
        B.SetDims((long)a.cols, solve_op ? 1 : (long)a.cols);
        read_matrix<E, X>(B, solve_op ? "b.bin" : "B.bin", a);
    }
    Vec<E> b, x;
    E det;
    if (solve_op) {
        b.SetLength((long)a.rows);
        for (long i = 0; i < b.length(); ++i)
            b[i] = B[i][0];
    }
    uint64_t calls = 0, total = 0;
    do {
        if (operation_is(&a, ARM_RREF))
            W = A;
        uint64_t start = now_ns();
        if (product)
            mul(R, A, B);
        else if (operation_is(&a, ARM_INV)) {
            inv(det, R, A);
            if (IsZero(det))
                die("singular inverse");
        } else if (solve_op) {
            solve(det, A, x, b);
            if (IsZero(det))
                die("singular solve");
        } else {
            long rank = gauss(W);
            for (long i = rank; i-- > 0;) {
                long pivot = 0;
                while (pivot < W.NumCols() && IsZero(W[i][pivot]))
                    ++pivot;
                if (pivot == W.NumCols())
                    die("missing echelon pivot");
                E scale;
                inv(scale, W[i][pivot]);
                for (long j = pivot; j < W.NumCols(); ++j)
                    W[i][j] *= scale;
                for (long row = 0; row < i; ++row) {
                    E factor = W[row][pivot];
                    if (!IsZero(factor))
                        for (long j = pivot; j < W.NumCols(); ++j)
                            W[row][j] -= factor * W[i][j];
                }
            }
        }
        uint64_t elapsed = now_ns() - start;
        total += elapsed ? elapsed : 1;
        ++calls;
        if (calls == 1) {
            output_dir(&a);
            if (solve_op) {
                R.SetDims(x.length(), 1);
                for (long i = 0; i < x.length(); ++i)
                    R[i][0] = x[i];
            }
            if (operation_is(&a, ARM_RREF))
                write_matrix(W, "R.bin", a);
            else
                write_matrix(R, product ? "C.bin" : solve_op ? "x.bin" : "inverse.bin", a);
        }
    } while (total < a.minimum_ns);
    reply(&a, calls, total, (int)AvailableThreads());
    return 0;
}
int main(int argc, char **argv) {
    arm_args a = parse_args(argc, argv);
    if (!a.type || (strcmp(a.type, "zz_pE") && strcmp(a.type, "ZZ_pE") && strcmp(a.type, "GF2E")))
        die("expected --type zz_pE|ZZ_pE|GF2E");
    if (!operation_is(&a, ARM_GEMM) && !operation_is(&a, ARM_RREF) && !operation_is(&a, ARM_INV) &&
        !operation_is(&a, ARM_SOLVE))
        return ineligible(&a, "not provided natively");
    SetNumThreads(a.workers);
    try {
        int result;
        if (!strcmp(a.type, "GF2E")) {
            if (a.p != 2)
                return ineligible(&a, "GF2E requires characteristic two");
            result = run<GF2E, GF2X>(a);
        } else if (!strcmp(a.type, "zz_pE")) {
            if (a.p >= NTL_SP_BOUND)
                return ineligible(&a, "characteristic reaches NTL_SP_BOUND");
            try {
                zz_p::init((long)a.p);
            } catch (const std::exception &e) {
                return ineligible(&a, e.what());
            }
            result = run<zz_pE, zz_pX>(a);
        } else {
            try {
                ZZ_p::init(to_ZZ((long)a.p));
            } catch (const std::exception &e) {
                return ineligible(&a, e.what());
            }
            result = run<ZZ_pE, ZZ_pX>(a);
        }
        free(a.modulus);
        return result;
    } catch (const std::exception &e) {
        fprintf(stderr, "%s\n", e.what());
        return 1;
    }
}
