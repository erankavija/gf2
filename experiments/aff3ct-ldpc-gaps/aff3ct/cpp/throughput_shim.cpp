// AFF3CT v4.7.0 LDPC decoders: any belief-propagation decoder the archive's own
// factory builds, and scalar flooding f32 NMS with a counting replay prototype.
#include <algorithm>
#include <cmath>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <memory>
#include <numeric>
#include <stdexcept>
#include <string>
#include <type_traits>
#include <typeinfo>
#include <vector>

#include <cxxabi.h>

#include "Factory/Module/Decoder/LDPC/Decoder_LDPC.hpp"
#include "Module/Decoder/LDPC/BP/Flooding/Decoder_LDPC_BP_flooding.hpp"
#include "Tools/Code/LDPC/AList/AList.hpp"
#include "Tools/Code/LDPC/Update_rule/NMS/Update_rule_NMS.hpp"

namespace {

// AFF3CT pairs each LLR type with a decision type of the same width.
template<typename Q>
struct Bit_type;
template<>
struct Bit_type<double>
{
    typedef int64_t type;
};
template<>
struct Bit_type<float>
{
    typedef int32_t type;
};
template<>
struct Bit_type<int16_t>
{
    typedef int16_t type;
};
template<>
struct Bit_type<int8_t>
{
    typedef int8_t type;
};

/// Fixed-point types round `value * scale` and saturate at `limit`;
/// floating-point types take the value unchanged.
template<typename Q>
Q quantize(float value, float scale, float limit)
{
    if (std::is_floating_point<Q>::value) return (Q)value;
    return (Q)std::max(-limit, std::min(limit, std::nearbyint(value * scale)));
}

/// The demangled dynamic type of `object`.
template<typename T>
std::string type_name(const T& object)
{
    int status = 0;
    std::unique_ptr<char, decltype(&std::free)> name(
      abi::__cxa_demangle(typeid(object).name(), 0, 0, &status), &std::free);
    if (status != 0) throw std::runtime_error("cannot demangle a decoder type");
    return name.get();
}

/// The counter a flooding decoder fills while it iterates.
struct Iteration_counter
{
    int iterations;
    Iteration_counter()
      : iterations(0)
    {
    }
};

/// Counts AFF3CT's own flooding iterations without changing them.
template<typename Q, class Update_rule>
class Counting_flooding
  : public aff3ct::module::Decoder_LDPC_BP_flooding<typename Bit_type<Q>::type, Q, Update_rule>
{
    typedef typename Bit_type<Q>::type B;
    typedef aff3ct::module::Decoder_LDPC_BP_flooding<B, Q, Update_rule> Base;

  public:
    Iteration_counter counter;

    Counting_flooding(const int K,
                      const int N,
                      const int n_ite,
                      const aff3ct::tools::Sparse_matrix& H,
                      const std::vector<unsigned>& info_bits_pos,
                      const Update_rule& up_rule,
                      const bool enable_syndrome,
                      const int syndrome_depth)
      : Base(K, N, n_ite, H, info_bits_pos, up_rule, enable_syndrome, syndrome_depth)
      , counter()
    {
    }

  protected:
    void _decode_single_ite(const std::vector<Q>& msg_var_to_chk, std::vector<Q>& msg_chk_to_var)
    {
        this->counter.iterations += 1;
        Base::_decode_single_ite(msg_var_to_chk, msg_chk_to_var);
    }
};

/// What every handle exposes to the C ABI.
struct Handle_base
{
    virtual ~Handle_base() {}
    virtual int frames_per_wave() const = 0;
    virtual const char* name() const = 0;
    /// The decoder's C++ type, which names its schedule, rule and LLR type.
    virtual const char* specialization() const = 0;
    /// Whether this decoder reports its own iteration count.
    virtual bool has_counter() const = 0;
    /// Decodes `frames` frames; `ites` may be null when counts are not wanted.
    virtual int decode(const float* llrs, unsigned char* bits, int frames, int* ites) = 0;
    /// A handle over AFF3CT's `clone()` of the decoder; it has no counter.
    virtual Handle_base* clone() const = 0;
};

template<typename Q, class Decoder>
Handle_base* make_handle(Decoder* built, Iteration_counter* counter, int K, int N, int wave, float scale, float limit);

/// A handle owning one AFF3CT decoder and the buffers its calls need.
template<typename Q, class Decoder>
struct Owned_handle : Handle_base
{
    Decoder* decoder;
    Iteration_counter* counter;
    int K;
    int N;
    int wave;
    float scale;
    float limit;
    std::string decoder_name;
    std::string decoder_type;
    std::vector<Q> input;
    std::vector<typename Bit_type<Q>::type> output;

    Owned_handle(Decoder* built, Iteration_counter* counter_, int K_, int N_, int wave_, float scale_, float limit_)
      : decoder(built)
      , counter(counter_)
      , K(K_)
      , N(N_)
      , wave(wave_)
      , scale(scale_)
      , limit(limit_)
      , decoder_name(built->get_name() + " backend=" + mipp::InstructionFullType + " wave=" + std::to_string(wave_))
      , decoder_type(type_name(*built))
      , input((size_t)wave_ * (size_t)N_)
      , output((size_t)wave_ * (size_t)K_)
    {
        decoder->set_n_frames((size_t)wave_);
    }

    ~Owned_handle() { delete decoder; }

    int frames_per_wave() const { return wave; }
    const char* name() const { return decoder_name.c_str(); }
    const char* specialization() const { return decoder_type.c_str(); }
    bool has_counter() const { return counter != 0; }
    Handle_base* clone() const { return make_handle<Q>(decoder->clone(), 0, K, N, wave, scale, limit); }

    int decode(const float* llrs, unsigned char* bits, int frames, int* ites)
    {
        const int waves = frames / wave;
        for (int w = 0; w < waves; w++)
        {
            const float* source = llrs + (size_t)w * (size_t)wave * (size_t)N;
            for (size_t i = 0; i < input.size(); i++)
                input[i] = quantize<Q>(source[i], scale, limit);
            if (counter != 0) counter->iterations = 0;
            const int status = decoder->decode_siho(input.data(), output.data(), -1, false);
            unsigned char* target = bits + (size_t)w * (size_t)wave * (size_t)K;
            for (size_t i = 0; i < output.size(); i++)
                target[i] = (unsigned char)(output[i] != 0 ? 1 : 0);
            if (ites != 0)
            {
                // Negative counts identify a plain clone without a counter.
                ites[w] = counter != 0 ? counter->iterations : -1 - status;
            }
        }
        return 0;
    }
};

template<typename Q, class Decoder>
Handle_base* make_handle(Decoder* built, Iteration_counter* counter, int K, int N, int wave, float scale, float limit)
{
    return new Owned_handle<Q, Decoder>(built, counter, K, N, wave, scale, limit);
}

/// The information-bit positions AFF3CT uses when no encoder supplies them:
/// `Codec_LDPC` fills the vector with 0..K-1 (`src/Tools/Codec/LDPC/Codec_LDPC.cpp`
/// lines 125-136), which is the information window this survey scores.
std::vector<unsigned> iota_positions(int K)
{
    std::vector<unsigned> positions((size_t)K);
    std::iota(positions.begin(), positions.end(), 0u);
    return positions;
}

void report(char* err, int errlen, const std::string& message)
{
    if (err == 0 || errlen <= 0) return;
    const int length = std::min((int)message.size(), errlen - 1);
    std::memcpy(err, message.data(), (size_t)length);
    err[length] = '\0';
}

/// The decoder the archive's factory builds, owned with its buffers.
template<typename Q>
Handle_base* build(const aff3ct::factory::Decoder_LDPC& factory,
                   const aff3ct::tools::Sparse_matrix& H,
                   float scale,
                   float limit)
{
    typedef typename Bit_type<Q>::type B;
    typedef aff3ct::module::Decoder_SIHO<B, Q> Decoder;
    std::unique_ptr<Decoder> decoder(factory.build_siso<B, Q>(H, iota_positions(factory.K)));
    const int wave = (int)decoder->get_n_frames_per_wave();
    const int lanes = factory.simd_strategy == "INTER" ? mipp::N<Q>() : 1;
    if (wave != lanes)
        throw std::runtime_error("the archive decodes waves of " + std::to_string(wave) +
                                 " frames where this build has " + std::to_string(lanes) + " lanes");
    return make_handle<Q>(decoder.release(), 0, factory.K, factory.N, wave, scale, limit);
}

/// Scalar flooding f32 NMS that counts its iterations.
Handle_base* build_counting(const aff3ct::factory::Decoder_LDPC& factory, const aff3ct::tools::Sparse_matrix& H)
{
    typedef aff3ct::tools::Update_rule_NMS<float> Rule;
    typedef Counting_flooding<float, Rule> Decoder;
    Decoder* decoder =
      new Decoder(factory.K, factory.N, factory.n_ite, H, iota_positions(factory.K), Rule(factory.norm_factor),
                  factory.enable_syndrome, factory.syndrome_depth);
    return make_handle<float>(decoder, &decoder->counter, factory.K, factory.N, 1, 1.f, 0.f);
}

} // namespace

extern "C" {

/// Builds the decoder that AFF3CT's factory names `type`, `implem`, `min` and
/// `simd`, over LLRs of `bits` bits. `offset` is in units of the decoder's
/// LLRs. The caller refuses the combinations AFF3CT constructs with undefined
/// behavior.
void* a3_new(const char* alist_path,
             int K,
             int N,
             int n_ite,
             const char* type,
             const char* implem,
             const char* min,
             const char* simd,
             int bits,
             float norm_factor,
             float offset,
             int enable_syndrome,
             float quant_scale,
             float quant_limit,
             int counting,
             char* err,
             int errlen)
{
    try
    {
        std::ifstream stream(alist_path);
        if (!stream.is_open())
        {
            report(err, errlen, std::string("cannot open ") + alist_path);
            return 0;
        }
        const aff3ct::tools::Sparse_matrix H = aff3ct::tools::AList::read(stream);
        if ((int)H.get_n_rows() != N)
        {
            report(err, errlen,
                   "the AList holds " + std::to_string(H.get_n_rows()) +
                     " variable nodes, not " + std::to_string(N));
            return 0;
        }
        aff3ct::factory::Decoder_LDPC factory;
        factory.K = K;
        factory.N_cw = factory.N = N;
        factory.n_ite = n_ite;
        factory.type = type;
        factory.implem = implem;
        factory.min = min;
        factory.simd_strategy = simd;
        factory.norm_factor = norm_factor;
        factory.offset = offset;
        factory.enable_syndrome = enable_syndrome != 0;
        factory.syndrome_depth = 1;
        if (counting != 0) return build_counting(factory, H);
        switch (bits)
        {
            case 8: return build<int8_t>(factory, H, quant_scale, quant_limit);
            case 16: return build<int16_t>(factory, H, quant_scale, quant_limit);
            case 32: return build<float>(factory, H, quant_scale, quant_limit);
            case 64: return build<double>(factory, H, quant_scale, quant_limit);
        }
        throw std::invalid_argument("no LLR type of " + std::to_string(bits) + " bits");
    }
    catch (const std::exception& error)
    {
        report(err, errlen, error.what());
        return 0;
    }
    catch (...)
    {
        report(err, errlen, "aff3ct threw a non-standard exception");
        return 0;
    }
}

/// Frames one inter-frame SIMD wave of `bits`-bit LLRs holds.
int a3_lanes(int bits)
{
    switch (bits)
    {
        case 8: return mipp::N<int8_t>();
        case 16: return mipp::N<int16_t>();
        case 32: return mipp::N<float>();
        case 64: return mipp::N<double>();
    }
    return 0;
}

int a3_has_counter(void* h)
{
    if (h == 0) return 0;
    return static_cast<Handle_base*>(h)->has_counter() ? 1 : 0;
}

int a3_frames_per_wave(void* h)
{
    if (h == 0) return -1;
    return static_cast<Handle_base*>(h)->frames_per_wave();
}

const char* a3_name(void* h)
{
    if (h == 0) return "";
    return static_cast<Handle_base*>(h)->name();
}

const char* a3_specialization(void* h)
{
    if (h == 0) return "";
    return static_cast<Handle_base*>(h)->specialization();
}

int a3_decode(void* h, const float* llrs, unsigned char* bits, int frames)
{
    try
    {
        if (h == 0 || llrs == 0 || bits == 0 || frames <= 0) return 1;
        Handle_base* handle = static_cast<Handle_base*>(h);
        const int wave = handle->frames_per_wave();
        if (wave <= 0 || frames % wave != 0) return 1;
        return handle->decode(llrs, bits, frames, 0);
    }
    catch (...)
    {
        return 2;
    }
}

int a3_decode_counted(void* h, const float* llrs, unsigned char* bits, int frames, int* ites)
{
    try
    {
        if (h == 0 || llrs == 0 || bits == 0 || ites == 0 || frames <= 0) return 1;
        Handle_base* handle = static_cast<Handle_base*>(h);
        const int wave = handle->frames_per_wave();
        if (wave <= 0 || frames % wave != 0) return 1;
        return handle->decode(llrs, bits, frames, ites);
    }
    catch (...)
    {
        return 2;
    }
}

void* a3_clone(void* h)
{
    try {
        if (h == 0) return 0;
        return static_cast<Handle_base*>(h)->clone();
    } catch (...) { return 0; }
}

void a3_free(void* h)
{
    delete static_cast<Handle_base*>(h);
}

} // extern "C"
