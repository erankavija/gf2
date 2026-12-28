//! Equivalence coverage for the `resolve_xor_*` callables in
//! `gf2_core::kernels::ops`, which the M4RM, elimination and Newton–John hot
//! loops bind once and reuse, against word loops local to this file. The resolvers answer on every host;
//! [`resolvers`] names what they resolve to.

mod simd_equiv;

use gf2_core::kernels::backend::contract::{assert_each, backends, Implementation};
use gf2_core::kernels::ops::{
    resolve_xor_inplace, resolve_xor_sources, resolve_xor_table_rows,
    resolve_xor_table_rows_accumulate, resolve_xor_table_rows_indexed,
};
use gf2_core::reference::{self, BitBackend, Routes};
use proptest::prelude::any;
use proptest::strategy::Strategy;
use simd_equiv::{assert_simd_matches_scalar, unaligned_slice, WORD_BOUNDARY_LENGTHS};

const SCALAR: Routes = Routes::AUTOMATIC.with_bit_backend(BitBackend::Scalar);
const SIMD: Routes = Routes::AUTOMATIC.with_bit_backend(BitBackend::SimdFrom(0));

type Resolver = fn(usize) -> fn(&mut [u64], &[u64]);

/// The resolver under test, labelled with the backends it selects between on
/// this host, and the forced reference routes.
fn resolvers() -> Vec<Implementation<Resolver>> {
    let selected: Vec<String> = backends().into_iter().map(|entry| entry.label).collect();
    vec![
        Implementation::new(
            format!("resolve_xor_inplace over {}", selected.join(", ")),
            resolve_xor_inplace as Resolver,
        ),
        Implementation::new("forced scalar", |_| {
            |dst, src| reference::xor_inplace(SCALAR, dst, src)
        }),
        Implementation::new("forced SIMD", |_| {
            |dst, src| reference::xor_inplace(SIMD, dst, src)
        }),
    ]
}

/// The definition the resolved callable is compared with.
fn word_loop_xor(dst: &mut [u64], src: &[u64]) {
    for i in 0..dst.len().min(src.len()) {
        dst[i] ^= src[i];
    }
}

fn xor_pair_strategy() -> impl Strategy<Value = (Vec<u64>, Vec<u64>)> {
    (0usize..=64).prop_flat_map(|len| {
        (
            proptest::collection::vec(any::<u64>(), len..=len),
            proptest::collection::vec(any::<u64>(), len..=len),
        )
    })
}

#[test]
fn hoisted_xor_dispatch_matches_the_word_loop_proptest() {
    assert_each(&resolvers(), |resolve| {
        assert_simd_matches_scalar::<(Vec<u64>, Vec<u64>), (), _, _, _>(
            |(dst, src)| word_loop_xor(dst, src),
            |(dst, src)| {
                let xor = resolve(dst.len());
                xor(dst, src);
            },
            xor_pair_strategy(),
        );
    });
}

#[test]
fn hoisted_xor_dispatch_word_boundaries() {
    assert_each(&resolvers(), |resolve| {
        let word_lengths = WORD_BOUNDARY_LENGTHS
            .iter()
            .map(|bits| bits.div_ceil(64))
            .chain([7, 8, 9, 15, 16, 63, 64, 65]);

        for words in word_lengths {
            let mut expected: Vec<u64> = (0..words as u64)
                .map(|i| 0x1357_9bdf_2468_ace0 ^ i.rotate_left(7))
                .collect();
            let mut hoisted_dst = expected.clone();
            let src: Vec<u64> = (0..words as u64)
                .map(|i| 0xfedc_ba98_7654_3210 ^ i.rotate_left(11))
                .collect();

            word_loop_xor(&mut expected, &src);
            let xor = resolve(words);
            xor(&mut hoisted_dst, &src);

            assert_eq!(
                expected, hoisted_dst,
                "resolved XOR diverged at {words} words"
            );
        }
    });
}

#[test]
fn hoisted_xor_dispatch_unaligned_slices() {
    const LEN: usize = 16;
    assert_each(&resolvers(), |resolve| {
        let mut expected_back = vec![0u64; 8 + LEN];
        let mut hoisted_back = vec![0u64; 8 + LEN];
        let src_back: Vec<u64> = (0..(8 + LEN) as u64)
            .map(|i| 0x0123_4567_89ab_cdef ^ i.rotate_left(13))
            .collect();
        let xor = resolve(LEN);

        for offset in 0..8 {
            expected_back.fill(0xaaaa_5555_cccc_3333);
            hoisted_back.fill(0xaaaa_5555_cccc_3333);

            let src_view = &src_back[offset..offset + LEN];
            word_loop_xor(unaligned_slice(&mut expected_back, offset, LEN), src_view);
            xor(unaligned_slice(&mut hoisted_back, offset, LEN), src_view);

            assert_eq!(
                expected_back, hoisted_back,
                "resolved XOR diverged at unaligned offset {offset}"
            );
        }
    });
}

/// Word-boundary row widths, the vector tails of each, and more than one
/// pass's worth of sources, each source longer than `dst` by its index.
#[test]
fn hoisted_xor_sources_dispatch_matches_the_word_loop() {
    let selected: Vec<String> = backends().into_iter().map(|entry| entry.label).collect();
    let resolvers = [
        Implementation::new(
            format!("resolve_xor_sources over {}", selected.join(", ")),
            resolve_xor_sources as fn(usize) -> fn(&mut [u64], &[&[u64]]),
        ),
        Implementation::new("forced scalar", |_| {
            |dst, sources| reference::xor_sources(SCALAR, dst, sources)
        }),
        Implementation::new("forced SIMD", |_| {
            |dst, sources| reference::xor_sources(SIMD, dst, sources)
        }),
    ];
    assert_each(&resolvers, |resolve| {
        let word_lengths = WORD_BOUNDARY_LENGTHS
            .iter()
            .map(|bits| bits.div_ceil(64))
            .chain(7..=20)
            .chain([31, 32, 33, 63, 64, 65]);
        for words in word_lengths {
            for count in 0..=17 {
                let sources: Vec<Vec<u64>> = (0..count as u64)
                    .map(|k| {
                        (0..words as u64 + k)
                            .map(|i| {
                                0x9e37_79b9_7f4a_7c15_u64.wrapping_mul(k + 1)
                                    ^ i.rotate_left(k as u32 + 3)
                            })
                            .collect()
                    })
                    .collect();
                let views: Vec<&[u64]> = sources.iter().map(Vec::as_slice).collect();
                let mut expected: Vec<u64> = (0..words as u64)
                    .map(|i| 0x1357_9bdf_2468_ace0 ^ i.rotate_left(7))
                    .collect();
                let mut resolved = expected.clone();
                for source in &views {
                    word_loop_xor(&mut expected, source);
                }
                resolve(words)(&mut resolved, &views);
                assert_eq!(expected, resolved, "{words} words, {count} sources");
            }
        }
    });
}

#[test]
fn xor_sources_stops_at_the_shortest_slice() {
    for &bits in WORD_BOUNDARY_LENGTHS {
        let short_len = bits.div_ceil(64);
        let short = vec![1u64; short_len];
        let long = [2u64; 12];
        for count in [1, 7, 8, 9, 17] {
            let mut sources = vec![long.as_slice(); count];
            sources[0] = &[4; 12];
            sources[count - 1] = &short;
            for words in [1, 40] {
                let mut dst = [0u64; 12];
                resolve_xor_sources(words)(&mut dst, &sources);
                let mut expected = [0u64; 12];
                for source in &sources {
                    word_loop_xor(&mut expected[..short_len], source);
                }
                assert_eq!(dst, expected, "{bits} bits, {count} sources, {words} words");
            }
        }
    }
}

/// Word-boundary row widths with windows inside one word, across two and in
/// the last word, against the portable update.
#[test]
fn hoisted_xor_table_rows_dispatch_matches_the_scalar_update() {
    let selected: Vec<String> = backends().into_iter().map(|entry| entry.label).collect();
    let resolvers = [Implementation::new(
        format!("resolve_xor_table_rows over {}", selected.join(", ")),
        resolve_xor_table_rows,
    )];
    assert_each(&resolvers, |resolve| {
        let strides = WORD_BOUNDARY_LENGTHS
            .iter()
            .map(|bits| bits.div_ceil(64).max(1))
            .chain([7, 8, 9, 16, 17, 64, 65]);
        for stride in strides {
            for lo in [0, 1, 63, 64, 65, 64 * stride - 1] {
                if lo >= 64 * stride {
                    continue;
                }
                // The compact layout, and an XOR start before the key word
                // with entries padded past the suffix.
                for (first, table_stride) in [(lo / 64, stride - lo / 64), (0, stride + 3)] {
                    for (bits, groups) in [(1, 1), (4, 8), (8, 8), (10, 6)] {
                        let tables: Vec<u64> = (0..((groups << bits) * table_stride) as u64)
                            .map(|i| 0x9e37_79b9_7f4a_7c15_u64.wrapping_mul(i + 1))
                            .collect();
                        let mut expected: Vec<u64> = (0..5 * stride as u64)
                            .map(|i| 0x1357_9bdf_2468_ace0 ^ i.rotate_left(7))
                            .collect();
                        let mut resolved = expected.clone();
                        let mask = 0xf0f0_ffff_ffff_fff7;
                        let args = (stride, lo, first, mask, table_stride, bits, groups);
                        gf2_kernels_simd::xor_table_rows_scalar(
                            &mut expected,
                            stride,
                            lo,
                            first,
                            mask,
                            &tables,
                            table_stride,
                            bits,
                            groups,
                        );
                        resolve(stride)(
                            &mut resolved,
                            stride,
                            lo,
                            first,
                            mask,
                            &tables,
                            table_stride,
                            bits,
                            groups,
                        );
                        assert_eq!(expected, resolved, "{args:?}");
                    }
                }
            }
        }
    });
}

fn kernel_bundle() -> gf2_kernels_simd::LogicalFns {
    gf2_kernels_simd::contract::require_detected("avx2", gf2_kernels_simd::detect())
}

fn indexed_updates() -> Vec<Implementation<gf2_kernels_simd::XorTableRowsIndexedFn>> {
    let fns = kernel_bundle();
    vec![
        Implementation::new(
            "portable",
            gf2_kernels_simd::xor_table_rows_indexed_scalar
                as gf2_kernels_simd::XorTableRowsIndexedFn,
        ),
        Implementation::new("detected", fns.xor_table_rows_indexed_fn),
    ]
}

/// Precomputed indices for short and long suffixes, including zero and the
/// last complete table row.
#[test]
fn xor_table_rows_indexed_match_the_word_definition() {
    assert_each(&indexed_updates(), |update| {
        let strides = WORD_BOUNDARY_LENGTHS
            .iter()
            .map(|bits| bits.div_ceil(64).max(1))
            .chain(3..=9)
            .chain([17]);
        for stride in strides {
            for first_word in [0, stride / 2, stride - 1] {
                let suffix = stride - first_word;
                for entries in [2, 3, 4, 8, 16, 32, 64, 128, 256] {
                    let tables: Vec<u64> =
                        (0..(entries * suffix) as u64).map(|i| 11 * i + 1).collect();
                    let spread: Vec<usize> = (0..9).map(|r| (r * 37 + 1) % entries).collect();
                    for indices in [&[][..], &[entries - 1], &[0, entries - 1, 1, 0], &spread] {
                        let input: Vec<u64> = (0..(indices.len() * stride) as u64).collect();
                        let mut expected = input.clone();
                        let rows = expected.chunks_exact_mut(stride).zip(indices);
                        for (row, &key) in rows.filter(|(_, key)| **key != 0) {
                            for i in 0..suffix {
                                row[first_word + i] ^= tables[key * suffix + i];
                            }
                        }
                        let mut actual = input;
                        update(&mut actual, stride, first_word, indices, &tables);
                        let case = (stride, first_word, entries);
                        assert_eq!(actual, expected, "{case:?}");
                    }
                }
            }
        }
    });
}

#[test]
fn xor_table_rows_indexed_rejects_invalid_ranges_before_updating() {
    assert_each(&indexed_updates(), |update| {
        let cases = [
            (2, 1, &[1, 4][..], 4),
            (2, 0, &[1, usize::MAX], 8),
            (2, 0, &[1, 2], 5),
            (2, 1, &[1], 4),
            (2, 1, &[1, 1, 1], 4),
            (2, 2, &[1, 1], 4),
            (0, 0, &[1, 1], 4),
            (3, 0, &[1, 1], 6),
        ];
        for (stride, first_word, indices, table_words) in cases {
            let input = [1, 2, 3, 4];
            let mut actual = input;
            let table = vec![u64::MAX; table_words];
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                update(&mut actual, stride, first_word, indices, &table);
            }));
            let case = (stride, first_word, indices, table_words);
            assert!(result.is_err(), "{case:?}");
            assert_eq!(actual, input, "{case:?}");
        }
    });
}

fn accumulate_updates() -> Vec<Implementation<gf2_kernels_simd::XorTableRowsAccumulateFn>> {
    let fns = kernel_bundle();
    vec![
        Implementation::new(
            "portable",
            gf2_kernels_simd::xor_table_rows_accumulate_scalar
                as gf2_kernels_simd::XorTableRowsAccumulateFn,
        ),
        Implementation::new("detected", fns.xor_table_rows_accumulate_fn),
    ]
}

#[test]
fn xor_table_rows_accumulate_matches_the_word_definition() {
    assert_each(&accumulate_updates(), |update| {
        for words in [1, 2, 4, 8, 16, 3] {
            for depth in 1..=8 {
                for degree in 2..=7 {
                    let order = 1 << degree;
                    let tables: Vec<u64> = (0..depth * order * words)
                        .map(|i| (i as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15))
                        .collect();
                    for count in [0, 1, 63, 64, 65] {
                        let indices: Vec<u8> =
                            (0..count * depth).map(|i| (i * 37 + 255) as u8).collect();
                        let mut actual: Vec<u64> = (0..count * words)
                            .map(|i| 0x1357_9bdf_2468_ace0 ^ i as u64)
                            .collect();
                        let mut expected = actual.clone();
                        for p in 0..depth {
                            for r in 0..count {
                                let entry = usize::from(indices[r * depth + p]) % order;
                                for w in 0..words {
                                    expected[r * words + w] ^=
                                        tables[(p * order + entry) * words + w];
                                }
                            }
                        }
                        update(&mut actual, words, &indices, depth, &tables, order);
                        assert_eq!(
                            actual, expected,
                            "{words} words, depth {depth}, order {order}, {count} rows"
                        );
                    }
                }
            }
        }
    });
}

#[test]
fn xor_table_rows_accumulate_rejects_invalid_shapes_before_updating() {
    assert_each(&accumulate_updates(), |update| {
        for (words, indices, depth, table_words, order) in [
            (0, 2, 1, 8, 4),
            (3, 1, 1, 12, 4),
            (2, 0, 0, 0, 4),
            (2, 2, 1, 0, 0),
            (2, 2, 1, 6, 3),
            (2, 3, 2, 16, 4),
            (2, 5, 2, 16, 4),
            (2, 4, 2, 15, 4),
            (2, 0, usize::MAX / 2 + 1, 0, 4),
        ] {
            let input = [1, 2, 3, 4];
            let mut actual = input;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                update(
                    &mut actual,
                    words,
                    &vec![0; indices],
                    depth,
                    &vec![1; table_words],
                    order,
                );
            }));
            assert!(result.is_err());
            assert_eq!(actual, input);
        }
    });
}

/// Eight-word rows resolve to the detected kernel when the resolved route is
/// SIMD, otherwise to the portable update.
#[test]
fn indexed_and_accumulated_table_rows_select_the_detected_kernels() {
    use gf2_core::kernels::ops::{popcount_route, PopcountRoute};
    let simd = popcount_route(8) != PopcountRoute::Scalar;
    let expected = match (simd, gf2_kernels_simd::detect()) {
        (true, Some(fns)) => fns.xor_table_rows_indexed_fn,
        _ => gf2_kernels_simd::xor_table_rows_indexed_scalar,
    };
    assert!(std::ptr::fn_addr_eq(
        resolve_xor_table_rows_indexed(8),
        expected
    ));

    let expected = match (simd, gf2_kernels_simd::detect()) {
        (true, Some(fns)) => fns.xor_table_rows_accumulate_fn,
        _ => gf2_kernels_simd::xor_table_rows_accumulate_scalar,
    };
    assert!(std::ptr::fn_addr_eq(
        resolve_xor_table_rows_accumulate(8),
        expected
    ));
}

fn extend_updates() -> Vec<Implementation<gf2_kernels_simd::ExtendTableRowsFn>> {
    let fns = kernel_bundle();
    vec![
        Implementation::new(
            "portable",
            gf2_kernels_simd::extend_table_rows_scalar as gf2_kernels_simd::ExtendTableRowsFn,
        ),
        Implementation::new("detected", fns.extend_table_rows_fn),
    ]
}

/// Words outside the written suffix keep a sentinel; the suffix is the
/// bitwise definition.
#[test]
fn extend_table_rows_matches_the_word_definition() {
    const SENTINEL: u64 = 0xdead_beef_dead_beef;
    assert_each(&extend_updates(), |extend| {
        for pivot_len in [0usize, 1, 2, 3, 4, 5, 63, 64, 65] {
            for padding in [0usize, 1, 3] {
                let stride = pivot_len + padding;
                for bit in [0usize, 1, 2, 4] {
                    let rows = 1usize << bit;
                    let pivot: Vec<u64> = (0..pivot_len)
                        .map(|i| (i as u64 + 7).wrapping_mul(0xbf58_476d_1ce4_e5b9))
                        .collect();
                    let mut table = vec![SENTINEL; 2 * rows * stride];
                    for (i, word) in table[..rows * stride].iter_mut().enumerate() {
                        *word = (i as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                    }
                    let mut expected = table.clone();
                    for r in 0..rows {
                        for w in stride - pivot_len..stride {
                            expected[(rows + r) * stride + w] =
                                table[r * stride + w] ^ pivot[w - (stride - pivot_len)];
                        }
                    }
                    extend(&mut table, stride, bit, &pivot);
                    assert_eq!(
                        table, expected,
                        "pivot {pivot_len}, stride {stride}, bit {bit}"
                    );
                }
            }
        }
    });
}

#[test]
fn extend_table_rows_rejects_invalid_shapes_before_updating() {
    assert_each(&extend_updates(), |extend| {
        for (table_words, stride, bit, pivot) in [
            (7, 2, 1, 2),
            (8, 2, 1, 3),
            (8, 2, 64, 1),
            (8, 2, usize::MAX, 1),
        ] {
            let mut table = vec![5u64; table_words];
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                extend(&mut table, stride, bit, &vec![1; pivot]);
            }));
            assert!(result.is_err(), "{table_words} {stride} {bit} {pivot}");
            assert!(table.iter().all(|&word| word == 5));
        }
    });
}
