#ifndef GFPN_SPARSE_GIVARO_H
#define GFPN_SPARSE_GIVARO_H
#include "protocol.h"
#include <givaro/modular.h>
#include <givaro/gfq.h>
#include <givaro/extension.h>
#include <algorithm>
#include <memory>
#include <sstream>
#include <vector>
#include <omp.h>

extern "C" void openblas_set_num_threads(int) __attribute__((weak));
extern "C" int openblas_get_num_threads(void) __attribute__((weak));
// GFPN_PARALLEL_ENTRY selects a library's own parallel entry, which runs on the
// OpenMP team. OpenBLAS then keeps one thread, so the two levels do not multiply.
#ifdef GFPN_PARALLEL_ENTRY
static constexpr bool parallel_entry = true;
#else
static constexpr bool parallel_entry = false;
#endif
static int sparse_workers(const arm_args &a) {
    omp_set_dynamic(0);
    omp_set_num_threads(a.workers);
    if (openblas_set_num_threads)
        openblas_set_num_threads(parallel_entry ? 1 : a.workers);
    int applied = omp_get_max_threads();
    if (applied != a.workers ||
        (openblas_get_num_threads && openblas_get_num_threads() != (parallel_entry ? 1 : applied)))
        die("OpenMP/OpenBLAS worker count differs from request");
    return applied;
}

using SparseExtension = Givaro::Extension<Givaro::Modular<int64_t, __int128_t>>;
template<class F> struct SparseCoordinates;
template<class T> struct SparseCoordinates<Givaro::GFqDom<T>> {
    using F = Givaro::GFqDom<T>;
    static typename F::Element import(const F &field, const uint64_t *v, const arm_args &a) {
        // init/convert use the polynomial's radix-p value, never the log index.
        uint64_t code = 0;
        for (size_t k = a.degree; k-- > 0;)
            code = code * a.p + v[k];
        typename F::Element e;
        field.init(e, code);
        return e;
    }
    static void write(FILE *f, const F &field, const typename F::Element &e, const arm_args &a) {
        uint64_t code;
        field.convert(code, e);
        for (size_t k = 0; k < a.degree; ++k) {
            write_word(f, code % a.p);
            code /= a.p;
        }
        if (code)
            die("GFqDom export exceeds field degree");
    }
};
template<> struct SparseCoordinates<SparseExtension> {
    static SparseExtension::Element import(const SparseExtension &, const uint64_t *v, const arm_args &a) {
        SparseExtension::Element e;
        for (size_t k = 0; k < a.degree; ++k)
            e.push_back(static_cast<int64_t>(v[k]));
        while (!e.empty() && !e.back())
            e.pop_back();
        return e;
    }
    static void write(FILE *f, const SparseExtension &, const SparseExtension::Element &e, const arm_args &a) {
        if (e.size() > a.degree)
            die("Extension export exceeds field degree");
        for (size_t k = 0; k < a.degree; ++k)
            write_word(f, k < e.size() ? static_cast<uint64_t>(e[k]) : 0);
    }
};
template<class F> static std::vector<typename F::Element> sparse_values(
    const F &field, const arm_csr &m, const arm_args &a) {
    std::vector<typename F::Element> v;
    v.reserve(m.nnz);
    for (size_t i = 0; i < m.nnz; ++i)
        v.push_back(SparseCoordinates<F>::import(field, m.values + i * a.degree, a));
    return v;
}
template<class F> static std::vector<typename F::Element> sparse_dense_input(
    const F &field, const char *name, size_t count, const arm_args &a) {
    FILE *f = file_at(a.fixture, name, "rb");
    std::vector<uint64_t> coordinates(a.degree);
    std::vector<typename F::Element> result;
    result.reserve(count);
    for (size_t i = 0; i < count; ++i) {
        for (auto &v : coordinates) {
            v = read_word(f);
            if (v >= a.p)
                die("noncanonical coordinate");
        }
        result.push_back(SparseCoordinates<F>::import(field, coordinates.data(), a));
    }
    payload_end(f);
    return result;
}

template<class F, class Run> static int sparse_table(const arm_args &a, Run run) {
    uint64_t q = field_order_at_most(&a, F::maxCardinality());
    if (!q)
        return ineligible(&a, "GFqDom order exceeds representation maxCardinality");
    constexpr size_t table_bytes_per_residue = 3 * sizeof(typename F::Element);
    if (field_table_bytes(q, a.p, table_bytes_per_residue, table_bytes_per_residue) > FIELD_TABLE_BUDGET)
        return table_budget_ineligible(&a, "GFqDom", q, a.p, table_bytes_per_residue, table_bytes_per_residue);
    std::unique_ptr<F> field;
    try {
        std::vector<typename F::Element> modulus(a.modulus, a.modulus + a.degree + 1);
        field = std::make_unique<F>(a.p, a.degree, modulus);
    } catch (const Givaro::GivError &e) {
        std::ostringstream message;
        message << "GFqDom construction failed: " << e;
        return ineligible(&a, message.str().c_str());
    } catch (const std::exception &e) {
        return ineligible(&a, e.what());
    }
    return run(*field);
}
template<class Run> static int sparse_field(const arm_args &a, Run run, bool extension) {
    if (!a.repr)
        die("expected --repr gfq32|gfq64|extension");
    if (!strcmp(a.repr, "gfq32"))
        return sparse_table<Givaro::GFqDom<int32_t>>(a, run);
    if (!strcmp(a.repr, "gfq64"))
        return sparse_table<Givaro::GFqDom<int64_t>>(a, run);
    if (strcmp(a.repr, "extension"))
        die("expected --repr gfq32|gfq64|extension");
    if (!extension)
        return ineligible(&a, "FFLAS CSR initialization does not instantiate over Extension (DotProdBoundClassic)");
    if (a.p > INT64_MAX)
        return ineligible(&a, "Extension characteristic exceeds signed base representation");
    std::unique_ptr<SparseExtension> field;
    try {
        Givaro::Modular<int64_t, __int128_t> base(a.p);
        SparseExtension::Pol_t ring(base);
        SparseExtension::PolElement modulus;
        for (size_t k = 0; k <= a.degree; ++k)
            modulus.push_back(static_cast<int64_t>(a.modulus[k]));
        field = std::make_unique<SparseExtension>(ring, modulus);
    } catch (const Givaro::GivError &e) {
        std::ostringstream message;
        message << "Extension construction failed: " << e;
        return ineligible(&a, message.str().c_str());
    } catch (const std::exception &e) {
        return ineligible(&a, e.what());
    }
    return run(*field);
}
#endif
