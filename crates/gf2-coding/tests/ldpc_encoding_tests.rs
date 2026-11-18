//! LDPC systematic encoding: codeword validity, systematic form, and the
//! shared batch-encoding contract of `LdpcCode`, `LdpcEncoder` and
//! `RuEncodingMatrices`.

use gf2_coding::ldpc::encoding::{CacheKey, EncodingCache, PreprocessError, RuEncodingMatrices};
use gf2_coding::ldpc::{LdpcCode, LdpcEncodeError, LdpcEncoder};
use gf2_coding::traits::block::conformance::batch_encoder_contract;
use gf2_coding::traits::block::BatchEncoder;
use gf2_core::BitVec;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use thread_allocations::{count, CountingAllocator};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn simple_ldpc_7_4() -> LdpcCode {
    let edges = vec![
        (0, 0),
        (0, 2),
        (0, 3),
        (0, 4),
        (1, 1),
        (1, 3),
        (1, 5),
        (2, 2),
        (2, 3),
        (2, 6),
    ];
    LdpcCode::from_edges(3, 7, &edges)
}

fn all_4_bit_messages() -> Vec<BitVec> {
    (0u8..16)
        .map(|n| {
            let mut bv = BitVec::new();
            for i in 0..4 {
                bv.push_bit((n >> i) & 1 == 1);
            }
            bv
        })
        .collect()
}

#[test]
fn test_ru_preprocess_simple_ldpc() {
    use gf2_coding::ldpc::LdpcEncoder;

    let code = simple_ldpc_7_4();

    let encoder = LdpcEncoder::new(code.clone());

    assert_eq!(
        gf2_coding::traits::BlockEncoder::n(&encoder),
        7,
        "n should be 7"
    );
    assert_eq!(
        gf2_coding::traits::BlockEncoder::k(&encoder),
        4,
        "k should be 4 (7-3)"
    );
}

#[test]
fn test_ru_encoding_produces_valid_codewords() {
    use gf2_coding::ldpc::LdpcEncoder;
    use gf2_coding::traits::BlockEncoder;

    let code = simple_ldpc_7_4();
    let encoder = LdpcEncoder::new(code.clone());

    for message in all_4_bit_messages() {
        let codeword = encoder.encode(&message);
        assert_eq!(codeword.len(), 7, "Codeword should be 7 bits");
        assert!(
            code.is_valid_codeword(&codeword),
            "Encoded codeword must satisfy H·c = 0"
        );
    }
}

#[test]
fn test_ru_encoding_is_systematic() {
    use gf2_coding::ldpc::LdpcEncoder;
    use gf2_coding::traits::BlockEncoder;

    let code = simple_ldpc_7_4();
    let encoder = LdpcEncoder::new(code);

    let mut message = BitVec::new();
    message.push_bit(false);
    message.push_bit(true);
    message.push_bit(false);
    message.push_bit(true);

    let codeword = encoder.encode(&message);

    for i in 0..4 {
        assert_eq!(
            codeword.get(i),
            message.get(i),
            "Bit {} should match message bit",
            i
        );
    }
}

#[test]
fn test_dvb_t2_preprocessing_all_configs() {
    use gf2_coding::bch::CodeRate;
    use gf2_coding::ldpc::{encoding::EncodingCache, LdpcEncoder};
    use gf2_coding::traits::BlockEncoder;

    let cache = EncodingCache::new();

    let rates = [
        CodeRate::Rate1_2,
        CodeRate::Rate3_5,
        CodeRate::Rate2_3,
        CodeRate::Rate3_4,
        CodeRate::Rate4_5,
        CodeRate::Rate5_6,
    ];

    for rate in &rates {
        let code_short = LdpcCode::dvb_t2_short(*rate);
        let encoder = LdpcEncoder::with_cache(code_short.clone(), &cache);
        assert!(encoder.is_ira(), "DVB-T2 short should use IRA encoder");

        let msg = BitVec::zeros(code_short.k());
        let cw = encoder.encode(&msg);
        assert!(code_short.is_valid_codeword(&cw), "H·c must be zero");
    }

    assert_eq!(
        cache.stats().entries,
        0,
        "IRA encoders do not populate the RREF cache"
    );
}

#[test]
fn test_ldpc_encoder_creation() {
    use gf2_coding::bch::CodeRate;
    use gf2_coding::ldpc::{encoding::EncodingCache, LdpcEncoder};
    use gf2_coding::traits::BlockEncoder;

    let cache = EncodingCache::new();
    let code = LdpcCode::dvb_t2_short(CodeRate::Rate1_2);
    let encoder = LdpcEncoder::with_cache(code.clone(), &cache);

    let mut message = BitVec::new();
    for _ in 0..code.k() {
        message.push_bit(rand::random());
    }

    let codeword = encoder.encode(&message);

    assert_eq!(codeword.len(), code.n(), "Codeword length should match n");

    for i in 0..code.k() {
        assert_eq!(
            codeword.get(i),
            message.get(i),
            "Systematic encoding: bit {} should match",
            i
        );
    }
}

#[test]
fn test_dvb_t2_encoded_codewords_valid() {
    use gf2_coding::bch::CodeRate;
    use gf2_coding::ldpc::{encoding::EncodingCache, LdpcEncoder};
    use gf2_coding::traits::BlockEncoder;

    let cache = EncodingCache::new();
    let code = LdpcCode::dvb_t2_short(CodeRate::Rate1_2);
    let encoder = LdpcEncoder::with_cache(code.clone(), &cache);

    for _ in 0..10 {
        let mut message = BitVec::new();
        for _ in 0..code.k() {
            message.push_bit(rand::random());
        }

        let codeword = encoder.encode(&message);
        assert!(
            code.is_valid_codeword(&codeword),
            "Encoded codeword must be valid (H·c = 0)"
        );
    }
}

#[test]
#[ignore = "slow: DVB-T2 Short encode + 50-iteration BP decode"]
fn test_ldpc_encode_decode_roundtrip_simple() {
    use gf2_coding::bch::CodeRate;
    use gf2_coding::ldpc::{LdpcDecoder, LdpcEncoder};
    use gf2_coding::llr::Llr;
    use gf2_coding::traits::{BlockEncoder, IterativeSoftDecoder};

    let code = LdpcCode::dvb_t2_short(CodeRate::Rate1_2);
    let encoder = LdpcEncoder::new(code.clone());
    let mut decoder = LdpcDecoder::new(code.clone());

    let mut message = BitVec::new();
    for _ in 0..code.k() {
        message.push_bit(rand::random());
    }

    let codeword = encoder.encode(&message);

    // L = log(P(0)/P(1)): a set bit maps to a negative LLR.
    let mut llrs = Vec::with_capacity(codeword.len());
    for i in 0..codeword.len() {
        let bit = codeword.get(i);
        llrs.push(if bit {
            Llr::new(-10.0f32)
        } else {
            Llr::new(10.0f32)
        });
    }

    let result = decoder.decode_iterative(&llrs, 50);
    assert!(result.converged, "Decoding should converge");

    let decoded = result.decoded_bits;

    let mut recovered_message = BitVec::new();
    for i in 0..code.k() {
        recovered_message.push_bit(decoded.get(i));
    }

    assert_eq!(
        recovered_message, message,
        "Roundtrip should recover original message"
    );
}

/// A dual-diagonal (IRA) code with `k` information columns; `twist` moves one
/// information edge, giving a different code of equal size.
fn ira_code(k: usize, m: usize, twist: bool) -> LdpcCode {
    let mut edges = Vec::new();
    for p in 0..m {
        for j in 0..3 {
            let col = (p * 5 + j * 7 + usize::from(twist && p == 0 && j == 0)) % k;
            edges.push((p, col));
        }
        edges.push((p, k + p));
        if p > 0 {
            edges.push((p, k + p - 1));
        }
    }
    LdpcCode::from_edges(m, k + m, &edges)
}

/// A full-rank `m x n` code with seeded rows. A zero rightmost column, when
/// `displaced`, carries a message bit, so message bits are not at `0..k`.
fn rref_code(m: usize, n: usize, seed: u64, displaced: bool) -> LdpcCode {
    let mut state = seed;
    let mut edges = Vec::new();
    let width = if displaced { n - 1 } else { n };
    for row in 0..m {
        for _ in 0..n / 2 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            edges.push((row, (state >> 33) as usize % width));
        }
    }
    LdpcCode::from_edges(m, n, &edges)
}

fn message(k: usize, index: usize) -> BitVec {
    BitVec::random_seeded(k, 0x9a1b_24fc ^ index as u64)
}

fn scalar(encoder: &LdpcEncoder) -> impl Fn(&BitVec) -> BitVec + '_ {
    |message| gf2_coding::traits::BlockEncoder::encode(encoder, message)
}

/// Runs the shared contract on the code and its encoder, each rejecting the
/// workspace of `other`, a different code of equal size.
fn ldpc_contract(code: &LdpcCode, other: &LdpcCode) {
    assert_eq!((code.m(), code.n()), (other.m(), other.n()));
    let encoder = LdpcEncoder::try_new(code.clone()).unwrap();
    let k = code.k();
    batch_encoder_contract(
        code,
        |i| message(k, i),
        scalar(&encoder),
        other.encode_workspace().unwrap(),
        None,
    );
    batch_encoder_contract(
        &encoder,
        |i| message(k, i),
        scalar(&encoder),
        other.encode_workspace().unwrap(),
        None,
    );
    let messages: Vec<_> = (0..65).map(|i| message(k, i)).collect();
    for codeword in code.encode_batch(&messages).unwrap() {
        assert!(code.is_valid_codeword(&codeword));
    }
}

fn ru_contract(code: &LdpcCode, other: &LdpcCode) {
    let ru = RuEncodingMatrices::preprocess(code.parity_check_matrix()).unwrap();
    let foreign = RuEncodingMatrices::preprocess(other.parity_check_matrix()).unwrap();
    let k = code.k();
    batch_encoder_contract(
        &ru,
        |i| message(k, i),
        |message| ru.encode(message),
        foreign.encode_workspace().unwrap(),
        None,
    );
}

#[test]
fn batch_contract_on_an_ira_code() {
    let (code, other) = (ira_code(70, 66, false), ira_code(70, 66, true));
    assert!(LdpcEncoder::new(code.clone()).is_ira());
    ldpc_contract(&code, &other);
    ru_contract(&code, &other);
}

#[test]
fn batch_contract_on_the_dvb_t2_short_rate_1_2_code() {
    use gf2_coding::bch::CodeRate;
    let code = LdpcCode::dvb_t2_short(CodeRate::Rate1_2);
    let other = LdpcCode::dvb_t2_short(CodeRate::Rate1_2);
    let encoder = LdpcEncoder::try_new(code.clone()).unwrap();
    assert!(encoder.is_ira());
    let k = code.k();
    let foreign = ira_code(code.k(), code.m(), false);
    batch_encoder_contract(
        &encoder,
        |i| message(k, i),
        scalar(&encoder),
        foreign.encode_workspace().unwrap(),
        None,
    );
    let codewords = other.encode_batch(&[message(k, 0)]).unwrap();
    assert!(code.is_valid_codeword(&codewords[0]));
}

#[test]
fn batch_contract_on_a_non_ira_code_with_prefix_message_columns() {
    use gf2_coding::traits::GeneratorMatrixAccess;
    let (code, other) = (rref_code(20, 70, 1, false), rref_code(20, 70, 2, false));
    assert!(!LdpcEncoder::new(code.clone()).is_ira());
    assert!(GeneratorMatrixAccess::is_systematic(&code));
    ldpc_contract(&code, &other);
    ru_contract(&code, &other);
}

#[test]
fn batch_contract_on_non_prefix_systematic_columns() {
    use gf2_coding::traits::GeneratorMatrixAccess;
    let (code, other) = (rref_code(20, 70, 3, true), rref_code(20, 70, 4, true));
    assert!(!GeneratorMatrixAccess::is_systematic(&code));
    let ru = RuEncodingMatrices::preprocess(code.parity_check_matrix()).unwrap();
    assert_ne!(ru.systematic_cols(), (0..code.k()).collect::<Vec<_>>());
    ldpc_contract(&code, &other);
    ru_contract(&code, &other);
}

#[test]
fn preprocessing_errors_surface_as_errors() {
    // Two equal rows: rank 1 below m = 2, and no dual-diagonal parity.
    let deficient = LdpcCode::from_edges(2, 5, &[(0, 0), (0, 3), (1, 0), (1, 3)]);
    // m = n: no message dimension to prepare.
    let square = LdpcCode::from_edges(3, 3, &[(0, 0), (1, 1), (2, 2)]);
    for (code, expected) in [
        (deficient, PreprocessError::RankDeficient),
        (square, PreprocessError::InvalidDimensions),
    ] {
        let error = LdpcEncodeError::Preprocess(expected.clone());
        assert_eq!(
            LdpcEncoder::try_new(code.clone()).err(),
            Some(error.clone())
        );
        assert_eq!(code.encode_workspace().err(), Some(error.clone()));
        assert_eq!(
            code.encode_workspaces(NonZeroUsize::new(3).unwrap()).err(),
            Some(error.clone())
        );
        let messages = [BitVec::zeros(code.k())];
        assert_eq!(code.encode_batch(&messages).err(), Some(error.clone()));
        assert_eq!(
            code.encode_batch_parallel(&messages, NonZeroUsize::new(2).unwrap())
                .err(),
            Some(error)
        );
        assert_eq!(
            RuEncodingMatrices::preprocess(code.parity_check_matrix()).err(),
            Some(expected)
        );
    }
}

#[test]
fn equal_codes_share_workspaces_and_equal_sized_codes_do_not() {
    for (first, twin, other) in [
        (
            ira_code(40, 24, false),
            ira_code(40, 24, false),
            ira_code(40, 24, true),
        ),
        (
            rref_code(16, 48, 5, false),
            rref_code(16, 48, 5, false),
            rref_code(16, 48, 6, false),
        ),
    ] {
        // `first` stays unprepared: it encodes with the twin's preparation.
        let messages: Vec<_> = (0..5).map(|i| message(first.k(), i)).collect();
        let expected = twin.encode_batch(&messages).unwrap();
        let mut outputs = vec![BitVec::zeros(first.n()); messages.len()];
        let mut workspace = twin.encode_workspace().unwrap();
        first
            .encode_batch_into(&messages, &mut workspace, &mut outputs)
            .unwrap();
        assert_eq!(outputs, expected);

        let mut foreign = other.encode_workspace().unwrap();
        let untouched = vec![BitVec::zeros(first.n()); messages.len()];
        let mut outputs = untouched.clone();
        assert!(matches!(
            first.encode_batch_into(&messages, &mut foreign, &mut outputs),
            Err(LdpcEncodeError::WorkspaceMismatch { .. })
        ));
        assert_eq!(outputs, untouched);
    }
}

/// A CPU backend that counts its batch transpose products.
struct CountingBackend {
    inner: gf2_core::compute::CpuBackend,
    batch_products: AtomicUsize,
}

impl gf2_core::compute::ComputeBackend for CountingBackend {
    fn name(&self) -> &str {
        "counting-cpu"
    }
    fn kernel_backend(&self) -> &dyn gf2_core::kernels::Backend {
        self.inner.kernel_backend()
    }
    fn matmul(&self, a: &gf2_core::BitMatrix, b: &gf2_core::BitMatrix) -> gf2_core::BitMatrix {
        self.inner.matmul(a, b)
    }
    fn rref(
        &self,
        matrix: &gf2_core::BitMatrix,
        pivot_from_right: bool,
    ) -> gf2_core::alg::rref::RrefResult {
        self.inner.rref(matrix, pivot_from_right)
    }
    fn matvec(&self, matrix: &gf2_core::BitMatrix, vector: &BitVec) -> BitVec {
        self.inner.matvec(matrix, vector)
    }
    fn matvec_transpose(&self, matrix: &gf2_core::BitMatrix, vector: &BitVec) -> BitVec {
        self.inner.matvec_transpose(matrix, vector)
    }
    fn batch_matvec(&self, matrix: &gf2_core::BitMatrix, vectors: &[BitVec]) -> Vec<BitVec> {
        self.inner.batch_matvec(matrix, vectors)
    }
    fn batch_matvec_transpose(
        &self,
        matrix: &gf2_core::BitMatrix,
        vectors: &[BitVec],
    ) -> Vec<BitVec> {
        self.batch_products.fetch_add(1, Ordering::Relaxed);
        self.inner.batch_matvec_transpose(matrix, vectors)
    }
}

#[test]
fn rref_batches_dispatch_one_product_on_the_configured_backend() {
    let code = rref_code(16, 48, 7, true);
    let encoder = LdpcEncoder::new(code.clone());
    let ru = RuEncodingMatrices::preprocess(code.parity_check_matrix()).unwrap();
    let messages: Vec<_> = (0..9).map(|i| message(code.k(), i)).collect();
    let expected: Vec<_> = messages.iter().map(scalar(&encoder)).collect();
    let backend = Arc::new(CountingBackend {
        inner: gf2_core::compute::CpuBackend::new(),
        batch_products: AtomicUsize::new(0),
    });

    let mut ru_workspace = ru.encode_workspace().unwrap();
    ru_workspace.set_backend(backend.clone());
    let mut ldpc_workspace = code.encode_workspace().unwrap();
    ldpc_workspace
        .ru_workspace_mut()
        .expect("a non-IRA code has RREF scratch")
        .set_backend(backend.clone());
    let mut outputs = vec![BitVec::zeros(code.n()); messages.len()];
    for round in 1..=2 {
        ru.encode_batch_into(&messages, &mut ru_workspace, &mut outputs)
            .unwrap();
        assert_eq!(outputs, expected);
        encoder
            .encode_batch_into(&messages, &mut ldpc_workspace, &mut outputs)
            .unwrap();
        assert_eq!(outputs, expected);
        assert_eq!(backend.batch_products.load(Ordering::Relaxed), 2 * round);
    }
    ru.encode_batch_into(&[], &mut ru_workspace, &mut [])
        .unwrap();
    assert_eq!(backend.batch_products.load(Ordering::Relaxed), 4);

    let mut ira = ira_code(40, 24, false).encode_workspace().unwrap();
    assert!(ira.ru_workspace_mut().is_none());
}

#[test]
fn ira_batch_into_reuse_allocates_nothing() {
    use gf2_coding::bch::CodeRate;
    for code in [
        ira_code(70, 66, false),
        LdpcCode::dvb_t2_short(CodeRate::Rate1_2),
    ] {
        let encoder = LdpcEncoder::new(code.clone());
        let expected_for = |messages: &[BitVec]| -> Vec<BitVec> {
            messages.iter().map(scalar(&encoder)).collect()
        };
        let mut workspace = encoder.encode_workspace().unwrap();
        for len in [0, 1, 63, 64, 65] {
            let messages: Vec<_> = (0..len).map(|i| message(code.k(), i)).collect();
            let expected = expected_for(&messages);
            let mut outputs = vec![BitVec::zeros(code.n()); len];
            for _ in 0..2 {
                let (result, counts) =
                    count(|| encoder.encode_batch_into(&messages, &mut workspace, &mut outputs));
                result.unwrap();
                assert_eq!(counts.allocations, 0, "batch length {len}");
                assert_eq!(counts.reallocations, 0, "batch length {len}");
                assert_eq!(outputs, expected);
            }
        }
    }
}

#[test]
fn validation_against_an_unprepared_equal_code_allocates_nothing() {
    for (receiver, twin, ira) in [
        (ira_code(70, 66, false), ira_code(70, 66, false), true),
        (
            rref_code(16, 48, 8, true),
            rref_code(16, 48, 8, true),
            false,
        ),
    ] {
        let messages: Vec<_> = (0..65).map(|i| message(twin.k(), i)).collect();
        let expected = twin.encode_batch(&messages).unwrap();
        let mut workspace = twin.encode_workspace().unwrap();
        let mut outputs = vec![BitVec::zeros(twin.n()); messages.len()];
        let (result, counts) = count(|| receiver.encode_batch_into(&[], &mut workspace, &mut []));
        result.unwrap();
        assert_eq!(counts.allocations, 0, "empty call, IRA {ira}");
        let (result, counts) =
            count(|| receiver.encode_batch_into(&messages, &mut workspace, &mut outputs));
        result.unwrap();
        if ira {
            assert_eq!(counts.allocations, 0, "first non-empty IRA call");
        }
        assert_eq!(outputs, expected);
    }
}

/// Two 2 × 104 matrices whose `CacheKey`s collide: equal dimensions and edge
/// counts, and equal first 100 edges (row 0, columns 0..100). Row 1 holds
/// {100, 102} in the first and {101, 102} in the second.
fn colliding_codes() -> (LdpcCode, LdpcCode) {
    let build = |second: usize| {
        let mut edges: Vec<_> = (0..100).map(|col| (0, col)).collect();
        edges.extend([(1, second), (1, 102)]);
        LdpcCode::from_edges(2, 104, &edges)
    };
    (build(100), build(101))
}

/// Every unit message, which includes the one that sets column 100.
fn unit_messages(k: usize) -> Vec<BitVec> {
    (0..k)
        .map(|i| {
            let mut message = BitVec::zeros(k);
            message.set(i, true);
            message
        })
        .collect()
}

#[test]
fn a_cache_key_collision_never_shares_matrices() {
    let (first, second) = colliding_codes();
    let key =
        |code: &LdpcCode| CacheKey::from_params(code.n(), code.k(), code.parity_check_matrix());
    assert_eq!(key(&first), key(&second));
    let messages = unit_messages(second.k());
    let valid = |code: &LdpcCode, codewords: &[BitVec]| {
        assert!(codewords
            .iter()
            .all(|codeword| code.is_valid_codeword(codeword)));
    };

    let cache = EncodingCache::new();
    let first_encoder = LdpcEncoder::with_cache(first.clone(), &cache);
    let encoder = LdpcEncoder::with_cache(second.clone(), &cache);
    let expected: Vec<_> = messages.iter().map(scalar(&encoder)).collect();
    valid(&second, &expected);
    valid(
        &first,
        &messages
            .iter()
            .map(scalar(&first_encoder))
            .collect::<Vec<_>>(),
    );

    assert_eq!(encoder.encode_batch(&messages).unwrap(), expected);
    assert_eq!(second.encode_batch(&messages).unwrap(), expected);
    assert_eq!(second.clone().encode_batch(&messages).unwrap(), expected);
    let fresh = colliding_codes().1;
    let mut workspace = fresh.encode_workspace().unwrap();
    let mut outputs = vec![BitVec::zeros(second.n()); messages.len()];
    second
        .encode_batch_into(&messages, &mut workspace, &mut outputs)
        .unwrap();
    assert_eq!(outputs, expected);
    assert!(matches!(
        second.encode_batch_into(
            &messages,
            &mut first.encode_workspace().unwrap(),
            &mut outputs
        ),
        Err(LdpcEncodeError::WorkspaceMismatch { .. })
    ));

    // The persisted entry is the second code's. After a reload, codes that
    // were never prepared reach the cache: the second code's stamp matches and
    // takes the reloaded entry, and the first code's mismatches and replaces it.
    let dir = gf2_core::test_scratch::scratch("gf2-ldpc-cache-collision");
    cache.save_to_directory(dir.path()).unwrap();
    let reloaded = EncodingCache::from_directory(dir.path()).unwrap();
    let persisted = reloaded.get(&key(&second)).expect("the saved entry");
    let (fresh_first, fresh_second) = colliding_codes();
    let (twin_first, twin_second) = colliding_codes();
    for (code, twin, hits) in [
        (fresh_second, twin_second, true),
        (fresh_first, twin_first, false),
    ] {
        // A separately built twin, so `code` stays unprepared until the cache.
        let independent = LdpcEncoder::new(twin);
        let reference: Vec<_> = messages.iter().map(scalar(&independent)).collect();
        let encoder = LdpcEncoder::with_cache(code.clone(), &reloaded);
        let entry = reloaded.get(&key(&code)).expect("an entry under the key");
        assert_eq!(Arc::ptr_eq(&entry, &persisted), hits, "hit {hits}");
        let codewords = code.encode_batch(&messages).unwrap();
        valid(&code, &codewords);
        assert_eq!(codewords, reference);
        assert_eq!(encoder.encode_batch(&messages).unwrap(), reference);
    }
}
