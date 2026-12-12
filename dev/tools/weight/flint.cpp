// An exact linear fractional substitution via two FLINT Taylor shifts.
#include <flint/fmpz.h>
#include <flint/fmpz_poly.h>
#include <array>
#include <chrono>
#include <iostream>
#include <string>
#include <vector>

using Bins = std::vector<std::array<ulong, 2>>;
using Shift = decltype(&fmpz_poly_taylor_shift);

static Bins transform(const std::vector<ulong>& input, ulong q, Shift shift) {
    const slong n = input.size() - 1;
    fmpz_poly_t poly;
    fmpz_poly_init2(poly, n + 1);
    ulong size = 0;
    for (slong i = 0; i <= n; ++i) {
        fmpz_poly_set_coeff_ui(poly, i, input[i]);
        size += input[i];
    }
    // With A(1+t) = sum g_i t^i, the numerator equals
    // sum g_i (-q z)^i (1+(q-1)z)^(n-i). Reverse around degree n even
    // when the input or output has trailing zero bins.
    fmpz_t c;
    fmpz_init_set_ui(c, 1);
    shift(poly, poly, c);
    for (slong i = 1; i < poly->length; ++i) {
        fmpz_mul_si(c, c, -static_cast<slong>(q));
        fmpz_mul(poly->coeffs + i, poly->coeffs + i, c);
    }
    fmpz_poly_reverse(poly, poly, n + 1);
    fmpz_set_ui(c, q - 1);
    shift(poly, poly, c);
    fmpz_poly_scalar_divexact_ui(poly, poly, size);

    Bins output(n + 1);
    for (slong i = 0; i < poly->length; ++i) {
        const fmpz *v = poly->coeffs + i;
        if (fmpz_sgn(v) < 0 || fmpz_bits(v) > 2 * FLINT_BITS) std::abort();
        fmpz_get_uiui(&output[n-i][0], &output[n-i][1], v);
    }
    fmpz_clear(c);
    fmpz_poly_clear(poly);
    return output;
}

int main(int argc, char **argv) {
    if (argc != 3) return 1;
    std::string name = argv[1];
    Shift shift;
    if (name == "flint") shift = fmpz_poly_taylor_shift;
    else if (name == "flint-horner") shift = fmpz_poly_taylor_shift_horner;
    else if (name == "flint-divconquer") shift = fmpz_poly_taylor_shift_divconquer;
    else if (name == "flint-multi-mod") shift = fmpz_poly_taylor_shift_multi_mod;
    else return 1;
    flint_set_num_threads(std::stoi(argv[2]));
    std::cout << "FLINT " << flint_version << std::endl;
    int batch, q, n;
    while (std::cin >> batch >> q >> n) {
        if (batch < 1 || n < 0 || q < 2) return 1;
        std::vector<ulong> weights(n + 1);
        for (auto& x : weights) if (!(std::cin >> x)) return 1;
        if (weights[0] != 1) return 1;
        std::vector<std::vector<ulong>> inputs(batch, weights);
        std::vector<Bins> outputs(batch);
        auto start = std::chrono::steady_clock::now();
        for (int i = 0; i < batch; ++i) outputs[i] = transform(inputs[i], q, shift);
        auto elapsed = std::chrono::steady_clock::now() - start;
        for (const auto& result : outputs) if (result != outputs.front()) return 2;
        std::cout << "{\"ns\":" << std::chrono::duration_cast<std::chrono::nanoseconds>(elapsed).count()
                  << ",\"bins\":[";
        fmpz_t v;
        fmpz_init(v);
        for (int i = 0; i <= n; ++i) {
            if (i) std::cout << ',';
            fmpz_set_uiui(v, outputs[0][i][0], outputs[0][i][1]);
            fmpz_print(v);
        }
        fmpz_clear(v);
        std::cout << "]}" << std::endl;
    }
    flint_cleanup_master();
}
