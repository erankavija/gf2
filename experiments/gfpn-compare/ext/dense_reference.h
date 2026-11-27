#ifndef GFPN_DENSE_REFERENCE_H
#define GFPN_DENSE_REFERENCE_H
#include "protocol.h"
#include <givaro/gfq.h>
#include <givaro/extension.h>
#include <linbox/matrix/dense-matrix.h>
#include <exception>
#include <memory>
#include <stdexcept>
#include <type_traits>
#ifdef _OPENMP
#include <omp.h>
#endif
extern "C" void openblas_set_num_threads(int) __attribute__((weak));
extern "C" int openblas_get_num_threads(void) __attribute__((weak));

static int dense_workers(const arm_args &a) {
    if (!openblas_set_num_threads || !openblas_get_num_threads)
        die("OpenBLAS worker controls unavailable");
    openblas_set_num_threads(a.workers);
    int applied = openblas_get_num_threads();
    if (applied != a.workers)
        die("OpenBLAS worker count differs from requested count");
#ifdef _OPENMP
    omp_set_dynamic(0);
    omp_set_num_threads(a.workers);
    int team = 0;
#pragma omp parallel
    {
#pragma omp single
        team = omp_get_num_threads();
    }
    if (omp_get_max_threads() != applied || team != applied)
        die("OpenMP and OpenBLAS worker counts differ");
#endif
    return applied;
}

template <class F>
typename F::Element dense_element(const F &field, const uint64_t *v, const arm_args &a) {
    typename F::Element x;
    if constexpr (std::is_integral_v<typename F::Element>) {
        uint64_t index = 0;
        for (size_t j = a.degree; j--;)
            index = index * a.p + v[j];
        field.init(x, index);
    } else {
        x.resize(a.degree);
        for (size_t j = 0; j < a.degree; ++j)
            field.base_field().init(x[j], v[j]);
        field.polynomial_domain().modin(x, field.irreducible());
    }
    return x;
}

template <class F>
void dense_coordinates(const F &field, const typename F::Element &x, uint64_t *v,
                       const arm_args &a) {
    if constexpr (std::is_integral_v<typename F::Element>) {
        uint64_t index;
        field.convert(index, x);
        for (size_t j = 0; j < a.degree; ++j) {
            v[j] = index % a.p;
            index /= a.p;
        }
        if (index)
            die("GFqDom export exceeds field order");
    } else {
        for (size_t j = 0; j < a.degree; ++j) {
            v[j] = 0;
            if (j < x.size())
                field.base_field().convert(v[j], x[j]);
        }
    }
}

template <class F> void dense_read(LinBox::DenseMatrix<F> &m, const char *name, const arm_args &a) {
    FILE *f = file_at(a.fixture, name, "rb");
    std::vector<uint64_t> v(a.degree);
    for (size_t i = 0; i < m.rowdim(); ++i)
        for (size_t j = 0; j < m.coldim(); ++j) {
            for (auto &z : v) {
                z = read_word(f);
                if (z >= a.p)
                    die("noncanonical coordinate");
            }
            m.setEntry(i, j, dense_element(m.field(), v.data(), a));
        }
    if (fgetc(f) != EOF)
        die("long payload");
    close_file(f);
}

template <class F>
void dense_write(const LinBox::DenseMatrix<F> &m, const char *name, const arm_args &a) {
    FILE *f = file_at(a.out, name, "wb");
    std::vector<uint64_t> v(a.degree);
    for (size_t i = 0; i < m.rowdim(); ++i)
        for (size_t j = 0; j < m.coldim(); ++j) {
            dense_coordinates(m.field(), m.getEntry(i, j), v.data(), a);
            for (auto z : v)
                write_word(f, z);
        }
    close_file(f);
}

template <class T> bool dense_table_bound(const arm_args &a) {
    uint64_t q = 1, bound = Givaro::GFqDom<T>::maxCardinality();
    for (size_t j = 0; j < a.degree; ++j) {
        if (a.p > bound / q)
            return false;
        q *= a.p;
    }
    return q <= bound;
}

template <class T> std::unique_ptr<Givaro::GFqDom<T>> dense_table(const arm_args &a) {
    using F = Givaro::GFqDom<T>;
    std::vector<int64_t> modulus(a.modulus, a.modulus + a.degree + 1);
    auto field = std::make_unique<F>(a.p, a.degree, modulus);
    uint64_t encoded = 0;
    for (size_t j = a.degree + 1; j--;)
        encoded = encoded * a.p + a.modulus[j];
    if (field->irreducible() != encoded)
        throw std::runtime_error("GFqDom modulus differs");
    // The table constructor chooses a primitive generator; init/convert must
    // nevertheless round-trip the fixture's polynomial coordinates.
    for (uint64_t i = 0; i < field->cardinality(); ++i) {
        typename F::Element x;
        uint64_t back;
        field->init(x, i);
        field->convert(back, x);
        if (back != i)
            throw std::runtime_error("GFqDom polynomial mapping differs");
    }
    return field;
}
#endif
