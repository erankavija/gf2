#include "dense_reference.h"
#include <linbox/matrix/matrixdomain/blas-matrix-domain.h>
#include <linbox/algorithms/matrix-blas3/mul.h>
// LinBox includes FLINT in this namespace; keep subsequent headers there.
namespace FLINT {
#include <flint/flint.h>
#include <flint/nmod.h>
#include <flint/nmod_poly.h>
#include <flint/fq_nmod.h>
#include <flint/fq_nmod_poly.h>
#include <flint/fq_nmod_poly_factor.h>
#include <flint/nmod_poly_factor.h>
#include <flint/nmod_mat.h>
} // namespace FLINT
using namespace FLINT;

struct Presentation {
    std::vector<uint64_t> modulus, forward, backward;
};
static bool has_binomial(const arm_args &a) {
    size_t d = a.degree;
    for (size_t prime = 2; prime <= d / prime; ++prime) {
        if (d % prime)
            continue;
        if ((a.p - 1) % prime)
            return false;
        while (d % prime == 0)
            d /= prime;
    }
    return (d == 1 || (a.p - 1) % d == 0) && (a.degree % 4 || a.p % 4 == 1);
}
static Presentation binomial(const arm_args &a) {
    Presentation result;
    nmod_poly_t f;
    nmod_poly_init(f, a.p);
    nmod_poly_set_coeff_ui(f, a.degree, 1);
    // Irreducibility is checked over F_p, independent of fixture names.
    uint64_t c = 1;
    for (; c < a.p; ++c) {
        nmod_poly_set_coeff_ui(f, 0, a.p - c);
        if (nmod_poly_is_irreducible(f))
            break;
    }
    if (c == a.p)
        die("binomial existence test and irreducibility search disagree");
    result.modulus.resize(a.degree + 1);
    result.modulus[0] = a.p - c;
    result.modulus[a.degree] = 1;
    fq_nmod_ctx_t ctx;
    fq_nmod_ctx_init_modulus(ctx, f, "s");
    fq_nmod_poly_t agreed;
    fq_nmod_poly_init(agreed, ctx);
    fq_nmod_t coefficient, root, power, value;
    for (auto x : {coefficient, root, power, value})
        fq_nmod_init(x, ctx);
    for (size_t j = 0; j <= a.degree; ++j) {
        fq_nmod_set_ui(coefficient, a.modulus[j], ctx);
        fq_nmod_poly_set_coeff(agreed, j, coefficient, ctx);
    }
    fq_nmod_poly_factor_t roots;
    fq_nmod_poly_factor_init(roots, ctx);
    fq_nmod_poly_roots(roots, agreed, 0, ctx);
    if (!roots->num)
        die("agreed modulus has no root in isomorphic binomial field");
    fq_nmod_poly_get_coeff(root, roots->poly, 0, ctx);
    fq_nmod_neg(root, root, ctx);
    fq_nmod_poly_evaluate_fq_nmod(value, agreed, root, ctx);
    if (!fq_nmod_is_zero(value, ctx))
        die("basis root does not satisfy agreed modulus");
    nmod_mat_t map, inverse;
    nmod_mat_init(map, a.degree, a.degree, a.p);
    nmod_mat_init(inverse, a.degree, a.degree, a.p);
    fq_nmod_one(power, ctx);
    for (size_t j = 0; j < a.degree; ++j) {
        for (size_t i = 0; i < a.degree; ++i)
            nmod_mat_entry(map, i, j) = nmod_poly_get_coeff_ui(power, i);
        fq_nmod_mul(power, power, root, ctx);
    }
    if (!nmod_mat_inv(inverse, map))
        die("isomorphism basis is singular");
    for (size_t i = 0; i < a.degree; ++i)
        for (size_t j = 0; j < a.degree; ++j) {
            result.forward.push_back(nmod_mat_entry(map, i, j));
            result.backward.push_back(nmod_mat_entry(inverse, i, j));
        }
    nmod_mat_clear(inverse);
    nmod_mat_clear(map);
    fq_nmod_poly_factor_clear(roots, ctx);
    for (auto x : {coefficient, root, power, value})
        fq_nmod_clear(x, ctx);
    fq_nmod_poly_clear(agreed, ctx);
    fq_nmod_ctx_clear(ctx);
    nmod_poly_clear(f);
    return result;
}

template <class F>
void change_basis(LinBox::DenseMatrix<F> &out, const LinBox::DenseMatrix<F> &in,
                  const std::vector<typename F::BaseField_t::Element> &map, size_t degree) {
    const auto &base = out.field().base_field();
    for (size_t i = 0; i < in.rowdim(); ++i)
        for (size_t j = 0; j < in.coldim(); ++j) {
            const auto &x = in.getEntry(i, j);
            typename F::Element y(degree, base.zero);
            for (size_t r = 0; r < degree; ++r)
                for (size_t k = 0; k < x.size(); ++k)
                    base.axpyin(y[r], map[r * degree + k], x[k]);
            out.field().polynomial_domain().modin(y, out.field().irreducible());
            out.setEntry(i, j, y);
        }
}

template <class Base> int run(const arm_args &a, int workers) {
    using F = Givaro::Extension<Base>;
    using M = LinBox::DenseMatrix<F>;
    if constexpr (!std::is_same_v<typename Base::Element, Givaro::Integer>) {
        if (a.p > Base::maxCardinality())
            return ineligible(&a, "characteristic exceeds modular base maxCardinality");
    }
    if constexpr (std::is_same_v<Base, Givaro::Modular<int64_t>>) {
        // FFLAS computes the product bound in its signed delayed field.
        const uint64_t residue = a.p - 1;
        if (residue && residue > uint64_t(INT64_MAX) / residue)
            return ineligible(&a, "residue product exceeds the signed FFLAS delayed field");
    }
    bool mapped = !strcmp(a.repr, "binomial");
    Presentation presentation;
    std::unique_ptr<F> agreed, product_field;
    try {
        Base base(a.p);
        typename F::Pol_t ring(base);
        typename F::Element modulus(a.degree + 1);
        for (size_t j = 0; j <= a.degree; ++j)
            base.init(modulus[j], a.modulus[j]);
        agreed = std::make_unique<F>(ring, modulus);
        if (mapped) {
            presentation = binomial(a);
            for (size_t j = 0; j <= a.degree; ++j)
                base.init(modulus[j], presentation.modulus[j]);
        }
        product_field = std::make_unique<F>(ring, modulus);
    } catch (const std::exception &e) {
        return ineligible(&a, e.what());
    }
    M A(*agreed, a.rows, a.cols), B(*agreed, a.cols, a.cols), C(*agreed, a.rows, a.cols);
    M MA(*product_field, a.rows, a.cols), MB(*product_field, a.cols, a.cols),
        MC(*product_field, a.rows, a.cols);
    dense_read(A, "A.bin", a);
    dense_read(B, "B.bin", a);
    std::vector<typename Base::Element> forward(a.degree * a.degree), backward(forward.size());
    if (mapped)
        for (size_t i = 0; i < forward.size(); ++i) {
            agreed->base_field().init(forward[i], presentation.forward[i]);
            agreed->base_field().init(backward[i], presentation.backward[i]);
        }
    bool unlimited = !strcmp(a.mul, "unlimited");
    uint64_t calls = 0, total = 0;
    do {
        uint64_t start = now_ns();
        if (mapped) {
            change_basis(MA, A, forward, a.degree);
            change_basis(MB, B, forward, a.degree);
            LinBox::BLAS3::mul(MC, MA, MB,
                               LinBox::BLAS3::mulMethod::ToomCook<F>(*product_field, unlimited));
            change_basis(C, MC, backward, a.degree);
        } else
            LinBox::BLAS3::mul(C, A, B, LinBox::BLAS3::mulMethod::ToomCook<F>(*agreed, unlimited));
        uint64_t elapsed = now_ns() - start;
        total += elapsed ? elapsed : 1;
        if (++calls == 1) {
            output_dir(&a);
            dense_write(C, "C.bin", a);
        }
    } while (total < a.minimum_ns);
    reply(&a, calls, total, workers);
    return 0;
}
int main(int argc, char **argv) {
    arm_args a = parse_args(argc, argv);
    if (!a.type || !a.repr)
        die("expected --type float|double|int64|integer --repr agreed|binomial");
    if (strcmp(a.repr, "agreed") && strcmp(a.repr, "binomial"))
        die("unknown presentation");
    if (strcmp(a.mul, "streaming") && strcmp(a.mul, "unlimited"))
        die("expected --mul streaming|unlimited");
    if (!operation_is(&a, ARM_GEMM))
        return ineligible(&a, "LinBox Toom-Cook exposes GEMM only");
    if (!strcmp(a.repr, "binomial") && !has_binomial(a))
        return ineligible(&a, "no irreducible binomial of this degree over the prime field");
    if (a.degree < 2 || a.degree > (a.p + 1) / 2)
        return ineligible(&a, "Toom-Cook requires 2d-1 distinct prime-field evaluation points");
    int workers = dense_workers(a);
    try {
        if (!strcmp(a.type, "float"))
            return run<Givaro::Modular<float>>(a, workers);
        if (!strcmp(a.type, "double"))
            return run<Givaro::Modular<double>>(a, workers);
        if (!strcmp(a.type, "int64"))
            return run<Givaro::Modular<int64_t>>(a, workers);
        if (!strcmp(a.type, "integer"))
            return run<Givaro::Modular<Givaro::Integer>>(a, workers);
        die("unknown modular base");
    } catch (const std::exception &e) {
        fprintf(stderr, "%s\n", e.what());
        return 1;
    }
}
