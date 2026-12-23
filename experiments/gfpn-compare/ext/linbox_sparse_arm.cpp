#include "sparse_givaro.h"
#include <linbox/matrix/dense-matrix.h>
#include <linbox/matrix/sparse-matrix.h>
#include <linbox/matrix/matrix-domain.h>
#include <linbox/vector/blas-vector.h>
#include <linbox/ring/ntl.h>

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

template<class F, class M> static void import_sparse(M &matrix, const F &field,
                                                    const arm_csr &raw, const arm_args &a) {
    auto values = sparse_values(field, raw, a);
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
template<class F> static int run(const arm_args &a, const F &field, int workers) {
    using Sparse = LinBox::SparseMatrix<F, LinBox::SparseMatrixFormat::SparseSeq>;
#ifdef GFPN_PARALLEL_ENTRY
    using Triples = LinBox::SparseMatrix<F, LinBox::SparseMatrixFormat::TPL_omp>;
#else
    using Triples = LinBox::SparseMatrix<F, LinBox::SparseMatrixFormat::TPL>;
#endif
    using Dense = LinBox::DenseMatrix<F>;
    auto raw = read_csr(&a, "A", a.rows, a.cols);
    Sparse A(field, a.rows, a.cols);
    Triples block(field, a.rows, a.cols);
#ifdef GFPN_PARALLEL_ENTRY
    import_sparse(block, field, raw, a);
    block.finalize();
#else
    if (operation_is(&a, ARM_SPARSE_MATMAT)) {
        import_sparse(block, field, raw, a);
        block.finalize(Triples::cacheOpt);
    } else
        import_sparse(A, field, raw, a);
#endif
    free_csr(&raw);
    size_t width = operation_is(&a, ARM_SPARSE_MATVEC) ? 1 : 16;
    LinBox::DenseVector<F> x(field, a.cols), y(field, a.rows);
    Dense B(field, a.cols, width), C(field, a.rows, width);
    Sparse right(field, a.cols, a.cols);
    if (operation_is(&a, ARM_SPARSE_MATMUL)) {
        auto b = read_csr(&a, "B", a.cols, a.cols);
        import_sparse(right, field, b, a);
        free_csr(&b);
    } else {
        auto b = sparse_dense_input(field, width == 1 ? "b.bin" : "B.bin", a.cols * width, a);
        for (size_t r = 0; r < a.cols; ++r)
            if (width == 1)
                x[r] = b[r];
            else
                for (size_t c = 0; c < width; ++c)
                    B.setEntry(r, c, b[r * width + c]);
    }
    LinBox::MatrixDomain<F> domain(field);
    uint64_t calls = 0, total = 0;
    do {
        // axpyin adds into a fresh zero SparseSeq; never accumulate prior calls.
        Sparse product(field, a.rows, a.cols);
        uint64_t start = now_ns();
#ifdef GFPN_PARALLEL_ENTRY
        if (operation_is(&a, ARM_SPARSE_MATVEC))
            block.apply(y, x);
#else
        if (operation_is(&a, ARM_SPARSE_MATVEC))
            A.apply(y, x);
#endif
        else if (operation_is(&a, ARM_SPARSE_MATMAT))
            block.applyLeft(C, B);
        else
            domain.axpyin(product, A, right);
        uint64_t elapsed = now_ns() - start;
        total += elapsed ? elapsed : 1;
        if (++calls == 1) {
            output_dir(&a);
            if (operation_is(&a, ARM_SPARSE_MATMUL))
                export_sparse(product, field, a);
            else {
                FILE *f = file_at(a.out, width == 1 ? "y.bin" : "C.bin", "wb");
                for (size_t r = 0; r < a.rows; ++r)
                    for (size_t c = 0; c < width; ++c)
                        SparseCoordinates<F>::write(f, field, width == 1 ? y[r] : C.getEntry(r, c), a);
                close_file(f);
            }
        }
    } while (total < a.minimum_ns);
    reply(&a, calls, total, workers);
    return 0;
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
