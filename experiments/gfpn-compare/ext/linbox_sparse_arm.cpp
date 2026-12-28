#include "sparse_givaro.h"
#include <linbox/matrix/dense-matrix.h>
#include <linbox/matrix/sparse-matrix.h>
#include <linbox/matrix/matrix-domain.h>
#include <linbox/vector/blas-vector.h>
#include <linbox/ring/ntl.h>
#include <optional>
#include <type_traits>

template<> struct SparseCoordinates<LinBox::NTL_GF2E> {
    static NTL::GF2E import(const LinBox::NTL_GF2E &, const uint64_t *v, const arm_args &a) {
        NTL::GF2X polynomial;
        for (size_t k = 0; k < a.degree; ++k)
            NTL::SetCoeff(polynomial, k, v[k]);
        return NTL::to_GF2E(polynomial);
    }

    static void write(FILE *f, const LinBox::NTL_GF2E &, const NTL::GF2E &e, const arm_args &a) {
        for (size_t k = 0; k < a.degree; ++k)
            write_word(f, NTL::rep(NTL::coeff(NTL::rep(e), k)));
    }
};

template<class M, class E> static void import_sparse(M &matrix, const arm_csr &raw,
                                                    const std::vector<E> &values) {
    for (size_t r = 0; r < raw.rows; ++r)
        for (size_t k = raw.offsets[r]; k < raw.offsets[r + 1]; ++k)
            matrix.setEntry(r, raw.columns[k], values[k]);
}
template<class F, class M> static void export_sparse(const M &matrix, const F &field,
                                                    const arm_args &a) {
    FILE *offsets = csr_file(a.out, "C", "offsets", "wb");
    FILE *columns = csr_file(a.out, "C", "cols", "wb");
    FILE *values = csr_file(a.out, "C", "vals", "wb");
    uint64_t nnz = 0;
    write_word(offsets, 0);
    for (size_t r = 0; r < matrix.rowdim(); ++r) {
        std::vector<std::pair<size_t, typename F::Element>> row;
        for (const auto &entry : matrix[r])
            if (!field.isZero(entry.second))
                row.emplace_back(entry.first, entry.second);
        std::sort(row.begin(), row.end(), [](const auto &x, const auto &y) { return x.first < y.first; });
        for (const auto &entry : row) {
            write_word(columns, entry.first);
            SparseCoordinates<F>::write(values, field, entry.second, a);
            ++nnz;
        }
        write_word(offsets, nnz);
    }
    close_file(offsets);
    close_file(columns);
    close_file(values);
}
#ifndef GFPN_PARALLEL_ENTRY
template<class F> static int run_matmul(const arm_args &a, const F &field, int workers) {
    using Sparse = LinBox::SparseMatrix<F, LinBox::SparseMatrixFormat::SparseSeq>;
    auto load = [&](const char *name, size_t rows) {
        auto raw = read_csr(&a, name, rows, a.cols);
        Sparse matrix(field, rows, a.cols);
        import_sparse(matrix, raw, sparse_values(field, raw, a));
        free_csr(&raw);
        return matrix;
    };
    const auto A = load("A", a.rows);
    const auto right = load("B", a.cols);
    LinBox::MatrixDomain<F> domain(field);
    arm_sample sample{};
    do {
        // axpyin adds into a fresh zero SparseSeq.
        Sparse product(field, a.rows, a.cols);
        uint64_t start = now_ns();
        domain.axpyin(product, A, right);
        if (record_call(&a, &sample, now_ns() - start)) {
            output_dir(&a);
            export_sparse(product, field, a);
        }
    } while (sample.total_ns < a.minimum_ns);
    reply(&a, sample.calls, sample.total_ns, workers);
    return 0;
}
#endif

template<bool Matvec, class Matrix, class F> static int run_forward(const arm_args &a, const F &field,
                                                                    int workers) {
    using Dense = std::conditional_t<Matvec, LinBox::DenseVector<F>, LinBox::DenseMatrix<F>>;
    constexpr size_t width = Matvec ? 1 : 16;
    auto raw = read_csr(&a, "A", a.rows, a.cols);
    // The source at timer entry is sorted 64-bit CSR with native field elements.
    auto values = sparse_values(field, raw, a);
    free(raw.values);
    raw.values = nullptr;
    auto dense = sparse_dense_input(field, Matvec ? "b.bin" : "B.bin", a.cols * width, a);
    auto B = [&] {
        if constexpr (Matvec) {
            Dense x(field, a.cols);
            for (size_t r = 0; r < a.cols; ++r)
                x[r] = dense[r];
            return x;
        } else {
            Dense block(field, a.cols, width);
            for (size_t r = 0; r < a.cols; ++r)
                for (size_t c = 0; c < width; ++c)
                    block.setEntry(r, c, dense[r * width + c]);
            return block;
        }
    }();
    decltype(dense){}.swap(dense);
    std::optional<Matrix> A;
    std::optional<Dense> C;
    auto build = [&] {
        A.emplace(field, a.rows, a.cols);
        import_sparse(*A, raw, values);
        A->finalize();
        if constexpr (Matvec)
            C.emplace(field, a.rows);
        else
            C.emplace(field, a.rows, width);
    };
    auto product = [&] {
        if constexpr (Matvec)
            A->apply(*C, B);
        else
            A->applyLeft(*C, B);
    };
    arm_sample sample{};
    do {
        if (sparse_product_call(a, sample, build, product)) {
            free_csr(&raw);
            decltype(values){}.swap(values);
            output_dir(&a);
            FILE *f = file_at(a.out, Matvec ? "y.bin" : "C.bin", "wb");
            for (size_t r = 0; r < a.rows; ++r)
                if constexpr (Matvec)
                    SparseCoordinates<F>::write(f, field, (*C)[r], a);
                else
                    for (size_t c = 0; c < width; ++c)
                        SparseCoordinates<F>::write(f, field, C->getEntry(r, c), a);
            close_file(f);
        }
    } while (sample.total_ns < a.minimum_ns);
    reply_sparse_product(a, sample, workers);
    return 0;
}

template<class F> static int run(const arm_args &a, const F &field, int workers) {
#ifdef GFPN_PARALLEL_ENTRY
    using VectorMatrix = LinBox::SparseMatrix<F, LinBox::SparseMatrixFormat::TPL_omp>;
    using BlockMatrix = VectorMatrix;
#else
    using VectorMatrix = LinBox::SparseMatrix<F, LinBox::SparseMatrixFormat::SparseSeq>;
    using BlockMatrix = LinBox::SparseMatrix<F, LinBox::SparseMatrixFormat::TPL>;
    if (operation_is(&a, ARM_SPARSE_MATMUL))
        return run_matmul(a, field, workers);
#endif
    if (operation_is(&a, ARM_SPARSE_MATVEC))
        return run_forward<true, VectorMatrix>(a, field, workers);
    return run_forward<false, BlockMatrix>(a, field, workers);
}
int main(int argc, char **argv) {
    arm_args a = parse_args(argc, argv);
    if (!operation_is(&a, ARM_SPARSE_MATVEC) && !operation_is(&a, ARM_SPARSE_MATMAT) &&
        !operation_is(&a, ARM_SPARSE_MATMUL))
        return ineligible(&a, "LinBox sparse arm provides apply, applyLeft and axpyin only");
#ifdef GFPN_PARALLEL_ENTRY
    if (operation_is(&a, ARM_SPARSE_MATMUL))
        return ineligible(&a, "LinBox TPL_omp provides apply and applyLeft only");
#endif
    int workers = sparse_workers(a);
    if (a.repr && !strcmp(a.repr, "ntl-gf2e")) {
        if (a.p != 2)
            return ineligible(&a, "GF2E requires characteristic two");
        // LinBox chooses a sparse modulus by degree. Install the fixture's
        // basis before importing any values, including for non-default moduli.
        LinBox::NTL_GF2E field(2, a.degree);
        NTL::GF2X modulus;
        for (size_t k = 0; k <= a.degree; ++k)
            NTL::SetCoeff(modulus, k, a.modulus[k]);
        NTL::GF2E::init(modulus);
#ifdef GFPN_PARALLEL_ENTRY
        // NTL keeps the modulus per thread; each team member installs it.
        NTL::GF2EContext context;
        context.save();
#pragma omp parallel
        context.restore();
#endif
        return run(a, field, workers);
    }
    return sparse_field(a, [&](const auto &field) { return run(a, field, workers); }, true);
}
