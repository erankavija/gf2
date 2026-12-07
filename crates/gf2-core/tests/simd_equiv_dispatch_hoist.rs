//! Equivalence coverage for `resolve_xor_inplace`, `resolve_xor_sources` and
//! `resolve_xor_table_rows`, the XOR callables that M4RM and elimination hot
//! loops bind once and reuse,
//! against word loops local to this file. The resolvers answer on every host;
//! [`resolvers`] names what they resolve to.

mod simd_equiv;

use gf2_core::kernels::backend::contract::{assert_each, backends, Implementation};
use gf2_core::kernels::ops::{resolve_xor_inplace, resolve_xor_sources, resolve_xor_table_rows};
use proptest::prelude::any;
use proptest::strategy::Strategy;
use simd_equiv::{assert_simd_matches_scalar, unaligned_slice, WORD_BOUNDARY_LENGTHS};

type Resolver = fn(usize) -> fn(&mut [u64], &[u64]);
type TableRowsResolver = fn(usize) -> gf2_kernels_simd::XorTableRowsFn;

/// The resolver under test, labelled with the backends it selects between on
/// this host.
fn resolvers() -> Vec<Implementation<Resolver>> {
    let selected: Vec<String> = backends().into_iter().map(|entry| entry.label).collect();
    vec![Implementation::new(
        format!("resolve_xor_inplace over {}", selected.join(", ")),
        resolve_xor_inplace as Resolver,
    )]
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
    let resolvers = [Implementation::new(
        format!("resolve_xor_sources over {}", selected.join(", ")),
        resolve_xor_sources as fn(usize) -> fn(&mut [u64], &[&[u64]]),
    )];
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

/// The table-row resolver, labelled with the backends it selects between.
fn table_rows_resolvers() -> [Implementation<TableRowsResolver>; 1] {
    let selected: Vec<String> = backends().into_iter().map(|entry| entry.label).collect();
    [Implementation::new(
        format!("resolve_xor_table_rows over {}", selected.join(", ")),
        resolve_xor_table_rows as TableRowsResolver,
    )]
}

/// Word-boundary row widths with windows inside one word, across two and in
/// the last word, against the portable update.
#[test]
fn hoisted_xor_table_rows_dispatch_matches_the_scalar_update() {
    assert_each(&table_rows_resolvers(), |resolve| {
        let strides = WORD_BOUNDARY_LENGTHS
            .iter()
            .map(|bits| bits.div_ceil(64).max(1))
            .chain([7, 8, 9, 16, 17, 64, 65]);
        for stride in strides {
            for lo in [0, 1, 63, 64, 65, 64 * stride - 1] {
                if lo >= 64 * stride {
                    continue;
                }
                let suffix = stride - lo / 64;
                for (bits, groups) in [(1, 1), (4, 8), (8, 8), (10, 6)] {
                    let tables: Vec<u64> = (0..((groups << bits) * suffix) as u64)
                        .map(|i| 0x9e37_79b9_7f4a_7c15_u64.wrapping_mul(i + 1))
                        .collect();
                    let mut expected: Vec<u64> = (0..5 * stride as u64)
                        .map(|i| 0x1357_9bdf_2468_ace0 ^ i.rotate_left(7))
                        .collect();
                    let mut resolved = expected.clone();
                    let mask = 0xf0f0_ffff_ffff_fff7;
                    let index = gf2_kernels_simd::TableRowIndex::Window { lo, mask };
                    gf2_kernels_simd::xor_table_rows_scalar(
                        &mut expected,
                        stride,
                        index,
                        &tables,
                        bits,
                        groups,
                    );
                    resolve(stride)(&mut resolved, stride, index, &tables, bits, groups);
                    assert_eq!(
                        expected, resolved,
                        "{stride} words, lo {lo}, {bits}x{groups}"
                    );
                }
            }
        }
    });
}

/// Precomputed indices of every table width up to eight bits, from suffixes
/// of one word to whole rows, in the portable and the resolved update.
#[test]
fn hoisted_elimination_indices_match_the_word_definition() {
    assert_each(&table_rows_resolvers(), |resolve| {
        let strides = WORD_BOUNDARY_LENGTHS
            .iter()
            .map(|bits| bits.div_ceil(64).max(1))
            .chain([7, 8, 9, 17]);
        for stride in strides {
            for first_word in [0, stride / 2, stride - 1] {
                let suffix = stride - first_word;
                for bits in 1..=8 {
                    let entries = 1usize << bits;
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
                        let index = gf2_kernels_simd::TableRowIndex::Indices {
                            first_word,
                            rows: indices,
                        };
                        for update in [gf2_kernels_simd::xor_table_rows_scalar, resolve(stride)] {
                            let mut actual = input.clone();
                            update(&mut actual, stride, index, &tables, bits, 1);
                            let case = (stride, first_word, bits);
                            assert_eq!(actual, expected, "words, first word, bits {case:?}");
                        }
                    }
                }
            }
        }
    });
}

/// An index outside its table, more than one table or an index count other
/// than the row count panics in the portable and the resolved update before
/// any row changes.
#[test]
fn hoisted_elimination_indices_reject_invalid_ranges() {
    assert_each(&table_rows_resolvers(), |resolve| {
        // (stride, first word, rows, indices, bits, groups)
        let cases = [
            (1, 0, 2, &[1, 4][..], 2, 1),
            (8, 0, 3, &[3, 0, 4], 2, 1),
            (8, 6, 2, &[1, 4], 2, 1),
            (8, 0, 2, &[1, 1], 2, 2),
            (8, 0, 2, &[1], 2, 1),
            (8, 0, 2, &[1, 1, 1], 2, 1),
        ];
        for (stride, first_word, rows, indices, bits, groups) in cases {
            let input: Vec<u64> = (0..(rows * stride) as u64).collect();
            let tables = vec![u64::MAX; (groups << bits) * (stride - first_word)];
            let index = gf2_kernels_simd::TableRowIndex::Indices {
                first_word,
                rows: indices,
            };
            let case = format!("{stride} words, {indices:?}, {bits}x{groups}");
            for update in [gf2_kernels_simd::xor_table_rows_scalar, resolve(stride)] {
                let mut actual = input.clone();
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    update(&mut actual, stride, index, &tables, bits, groups);
                }));
                assert!(result.is_err(), "{case}");
                assert_eq!(actual, input, "{case}");
            }
        }
    });
}

/// Eight-word rows resolve to the detected kernel when the backend selection
/// is SIMD, otherwise to the portable update.
#[test]
fn resolve_xor_table_rows_selects_the_detected_kernel() {
    let selection = gf2_core::kernels::backend::select_backend_for_size(8);
    let expected = match (selection.name(), gf2_kernels_simd::detect()) {
        ("simd", Some(fns)) => fns.xor_table_rows_fn,
        _ => gf2_kernels_simd::xor_table_rows_scalar,
    };
    assert!(std::ptr::fn_addr_eq(resolve_xor_table_rows(8), expected));
}
