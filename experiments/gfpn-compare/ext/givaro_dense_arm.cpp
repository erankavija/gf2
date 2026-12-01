#include "dense_reference.h"
#include <linbox/matrix/matrix-domain.h>
#include <linbox/polynomial/dense-polynomial.h>
#include <linbox/solutions/charpoly.h>
#include <linbox/solutions/solve.h>
#include <fflas-ffpack/fflas/fflas.h>

// FFPACK's default Winograd helper does not instantiate for GFqDom
// (MMHelper::Outmax), nor for Extension (also Extension::reduce).
static const char *unavailable(const arm_args &a, bool extension, bool classic) {
    if (operation_is(&a, ARM_GEMM))
        return nullptr;
    if (a.operation == ARM_MINPOLY)
        return "FFPACK MinPoly (also LinBox dense-elimination) and Wiedemann return one "
               "uncertified projection; matrix minpoly not established";
    // Intermittent SIGSEGV in BBcharpoly::findMultiplicities (linbox/algorithms/
    // bbcharpoly.h:605, LinBox 1.7.1) under ASAN; a crash during timing would fail
    // the whole cell, so this configuration takes no charpoly cells.
    if (a.operation == ARM_CHARPOLY && !extension && !classic)
        return "LinBox blackbox charpoly crashes intermittently (BBcharpoly::findMultiplicities, "
               "bbcharpoly.h:605)";
    if (a.operation == ARM_CHARPOLY && extension)
        return "LinBox Extension blackbox charpoly fails polynomial factor overload; Auto does not "
               "link";
    if (extension && a.operation == ARM_RREF)
        return "LinBox GenericTag reducedRowEchelon Elimination unavailable; FFPACK requires "
               "Extension::reduce";
    if (a.operation == ARM_SOLVE) {
        if (extension)
            return "LinBox WiedemannSolver::solveNonsingular fails instantiation: "
                   "givpoly1padic.h:51:46: error: 'class "
                   "Givaro::Extension<Givaro::Modular<long int, __int128> >' "
                   "has no member named 'size'; DenseElimination and Coppersmith "
                   "also fail: MMHelper has no member named 'Outmax'";
        if (!classic)
            return nullptr;
        return "FFPACK fgesv fails instantiation: fgemm_winograd.inl:403:15: error: "
               "MMHelper has no member named 'Outmax'";
    }
    if (extension && a.operation == ARM_INV)
        return "FFPACK Invert fails instantiation: Extension::reduce unavailable";
    if (a.operation == ARM_PLE || a.operation == ARM_RREF || a.operation == ARM_INV ||
        a.operation == ARM_SOLVE || a.operation == ARM_CHARPOLY)
        return "FFPACK/LinBox dense default fails instantiation: MMHelper::Outmax (Extension also "
               "lacks reduce)";
    return "not a dense operation";
}

template <class F> int run(const arm_args &a, const F &field, bool classic, int workers) {
    using M = LinBox::DenseMatrix<F>;
    M A(field, a.rows, a.cols), B(field, a.cols, a.cols), C(field, a.rows, a.cols);
    dense_read(A, "A.bin", a);
    if (a.operation == ARM_GEMM)
        dense_read(B, "B.bin", a);
    M rhs(field, a.rows, 1);
    LinBox::DenseVector<F> b(field, a.rows), x(field, a.cols);
    if (a.operation == ARM_SOLVE) {
        dense_read(rhs, "b.bin", a);
        for (size_t i = 0; i < a.rows; ++i)
            field.assign(b[i], rhs.getEntry(i, 0));
    }
    LinBox::MatrixDomain<F> domain(field);
    LinBox::DensePolynomial<F> polynomial(field);
    FFLAS::MMHelper<F, FFLAS::MMHelperAlgo::Classic, FFLAS::ModeCategories::DefaultTag> helper(
        field, 0);
    uint64_t calls = 0, total = 0;
    do {
        uint64_t start = now_ns();
        if (a.operation == ARM_SOLVE) {
            if constexpr (std::is_integral_v<typename F::Element>) {
                LinBox::Method::Wiedemann method;
                method.checkResult = true;
                LinBox::WiedemannSolver<F> solver(field, method);
                // The direct entry point avoids the general wrapper's singular
                // paths, which instantiate unsupported FFPACK helpers.
                auto status = decltype(solver)::FAILED;
                for (size_t trial = 0; trial < method.trialsBeforeFailure; ++trial) {
                    status = solver.solveNonsingular(A, x, b);
                    if (status != decltype(solver)::FAILED)
                        break;
                }
                if (status != decltype(solver)::OK)
                    throw std::runtime_error("LinBox solveNonsingular failed");
            }
        } else if (a.operation == ARM_CHARPOLY) {
            if constexpr (std::is_integral_v<typename F::Element>)
                LinBox::charpoly(polynomial, A, LinBox::Method::Blackbox());
        } else if (classic) {
            FFLAS::fgemm(field, FFLAS::FflasNoTrans, FFLAS::FflasNoTrans, a.rows, a.cols, a.cols,
                         field.one, A.getPointer(), a.cols, B.getPointer(), a.cols, field.zero,
                         C.getPointer(), a.cols, helper);
        } else
            domain.mul(C, A, B);
        uint64_t elapsed = now_ns() - start;
        total += elapsed ? elapsed : 1;
        if (++calls == 1) {
            output_dir(&a);
            if (a.operation == ARM_SOLVE) {
                for (size_t i = 0; i < a.rows; ++i)
                    rhs.setEntry(i, 0, x[i]);
                dense_write(rhs, "x.bin", a);
            } else if (a.operation == ARM_CHARPOLY) {
                FILE *f = file_at(a.out, "coefficients.bin", "wb");
                std::vector<uint64_t> v(a.degree);
                for (const auto &x : polynomial) {
                    dense_coordinates(field, x, v.data(), a);
                    for (auto z : v)
                        write_word(f, z);
                }
                close_file(f);
            } else
                dense_write(C, "C.bin", a);
        }
    } while (total < a.minimum_ns);
    reply(&a, calls, total, workers);
    return 0;
}

template <class T> int table_run(const arm_args &a, bool classic, int workers) {
    uint64_t q = field_order_at_most(&a, Givaro::GFqDom<T>::maxCardinality());
    if (!q)
        return ineligible(&a, "field order exceeds GFqDom::maxCardinality table bound");
    if (field_table_bytes(q, a.p, 3 * sizeof(T), 3 * sizeof(T)) > FIELD_TABLE_BUDGET)
        return table_budget_ineligible(&a, "GFqDom", q, a.p, 3 * sizeof(T), 3 * sizeof(T));
    std::unique_ptr<Givaro::GFqDom<T>> field;
    try {
        field = dense_table<T>(a);
    } catch (const std::exception &e) {
        return ineligible(&a, e.what());
    }
    return run(a, *field, classic, workers);
}
int main(int argc, char **argv) {
    arm_args a = parse_args(argc, argv);
    if (!a.type ||
        (strcmp(a.type, "gfq32") && strcmp(a.type, "gfq64") && strcmp(a.type, "extension")))
        die("expected --type gfq32|gfq64|extension");
    bool extension = !strcmp(a.type, "extension"), classic = !strcmp(a.mul, "classic");
    if (!classic && strcmp(a.mul, "matrixdomain"))
        die("expected --mul classic|matrixdomain");
    if (extension && classic)
        return ineligible(&a, "Classic Extension product not a configured arm");
    if (const char *reason = unavailable(a, extension, classic))
        return ineligible(&a, reason);
    int workers = dense_workers(a);
    try {
        if (!extension)
            return !strcmp(a.type, "gfq32") ? table_run<int32_t>(a, classic, workers)
                                            : table_run<int64_t>(a, classic, workers);
        using Base = Givaro::Modular<int64_t, __int128_t>;
        using F = Givaro::Extension<Base>;
        if (a.p > Base::maxCardinality())
            return ineligible(&a,
                              "characteristic exceeds Modular<int64_t,__int128_t>::maxCardinality");
        std::unique_ptr<F> field;
        try {
            Base base(a.p);
            F::Pol_t ring(base);
            F::Element modulus(a.modulus, a.modulus + a.degree + 1);
            field = std::make_unique<F>(ring, modulus);
        } catch (const std::exception &e) {
            return ineligible(&a, e.what());
        }
        return run(a, *field, false, workers);
    } catch (const std::exception &e) {
        fprintf(stderr, "%s\n", e.what());
        return 1;
    }
}
