// IT++ 4.3.1's native systematic batch encoder. Inputs and outputs use
// descending coefficients; conversion to packed gf2 words is not timed.
#include <itpp/itbase.h>
#include <itpp/itcomm.h>
#include <cstdint>
#include <memory>

namespace {
struct Encoder {
    itpp::BCH code;
    itpp::bvec input, output;

    Encoder(int n, int t, int batch, int k, const uint8_t* bits)
        : code(n, t, true), input(batch * k), output(batch * n)
    {
        for (int i = 0; i < input.length(); ++i)
            input(i) = itpp::bin(bits[i]);
    }
};
}

extern "C" {
// Caller checks primitive length before entering IT++, whose assertion would
// otherwise terminate the process. A rejected shape or exception returns null.
void* gf2_itpp_bch_new(int32_t n, int32_t t, int32_t k, int32_t batch, const uint8_t* bits)
{
    try {
        auto encoder = std::make_unique<Encoder>(n, t, batch, k, bits);
        if (encoder->code.get_k() != k)
            return nullptr;
        return encoder.release();
    } catch (...) {
        return nullptr;
    }
}

int32_t gf2_itpp_bch_encode(void* handle)
{
    try {
        auto& encoder = *static_cast<Encoder*>(handle);
        encoder.code.encode(encoder.input, encoder.output);
        return 0;
    } catch (...) {
        return -1;
    }
}

// `bits` has batch * n entries, with one byte per bit.
void gf2_itpp_bch_output(void* handle, uint8_t* bits)
{
    const auto& output = static_cast<Encoder*>(handle)->output;
    for (int i = 0; i < output.length(); ++i)
        bits[i] = static_cast<int>(output(i));
}

void gf2_itpp_bch_free(void* handle) { delete static_cast<Encoder*>(handle); }
}
