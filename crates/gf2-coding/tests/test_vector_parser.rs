//! Integration tests for the DVB test-vector parser; the ignored tests read
//! external DVB vectors (`@/citation/DvbVerification2010`).

mod common;
mod test_vectors;

use test_vectors::{test_vectors_available, test_vectors_path, TestVectorSet};

#[test]
fn both_helper_modules_resolve_the_same_vector_tree() {
    let path = test_vectors_path();
    assert_eq!(common::dvb_vectors_dir(), path.is_dir().then_some(path));
}

#[test]
#[ignore = "slow: reads the VV001-CR35 reference stream from $DVB_TEST_VECTORS_PATH"]
fn test_parse_vv001_cr35_all_test_points() {
    if !test_vectors_available() {
        eprintln!("Test vectors not available at {:?}", test_vectors_path());
        eprintln!("Set DVB_TEST_VECTORS_PATH environment variable to the test vectors directory");
        return;
    }

    let vectors = TestVectorSet::load(&test_vectors_path(), "VV001-CR35")
        .expect("Failed to load VV001-CR35 test vectors");

    assert_eq!(vectors.config.name, "VV001-CR35");
    assert!(vectors.tp04.is_some(), "TP04 should be present");
    assert!(vectors.tp05.is_some(), "TP05 should be present");
    assert!(vectors.tp06.is_some(), "TP06 should be present");
    assert!(vectors.tp07a.is_some(), "TP07a should be present");

    println!("✓ Successfully loaded all test points for VV001-CR35");
}

#[test]
#[ignore = "slow: reads the VV001-CR35 reference stream from $DVB_TEST_VECTORS_PATH"]
fn test_tp04_structure() {
    if !test_vectors_available() {
        eprintln!("Test vectors not available at {:?}", test_vectors_path());
        return;
    }

    let vectors = TestVectorSet::load(&test_vectors_path(), "VV001-CR35")
        .expect("Failed to load test vectors");

    let tp04 = vectors.tp04.expect("TP04 should be present");

    assert!(tp04.num_frames() > 0, "Should have at least one frame");
    println!("TP04: {} frames", tp04.num_frames());

    let frame0 = tp04.frame(0);
    assert!(!frame0.is_empty(), "Frame 0 should have blocks");
    println!("Frame 0: {} blocks", frame0.len());

    if let Some(first_block) = frame0.first() {
        println!("First block:");
        println!("  Frame: {}", first_block.frame_number);
        println!(
            "  Block: {} of {}",
            first_block.block_number, first_block.total_blocks
        );
        println!("  Bits: {}", first_block.data.len());

        assert_eq!(first_block.frame_number, 1);
        assert_eq!(first_block.block_number, 1);
        assert!(first_block.total_blocks > 0);
        assert!(!first_block.data.is_empty());

        assert_eq!(
            frame0.len(),
            first_block.total_blocks,
            "Frame should contain declared number of blocks"
        );
    }

    println!("✓ TP04 structure validated");
}

#[test]
#[ignore = "slow: reads the VV001-CR35 reference stream from $DVB_TEST_VECTORS_PATH"]
fn test_all_test_points_consistent_structure() {
    if !test_vectors_available() {
        eprintln!("Test vectors not available at {:?}", test_vectors_path());
        return;
    }

    let vectors = TestVectorSet::load(&test_vectors_path(), "VV001-CR35")
        .expect("Failed to load test vectors");

    let tp04 = vectors.tp04.as_ref().expect("TP04 should be present");
    let tp05 = vectors.tp05.as_ref().expect("TP05 should be present");
    let tp06 = vectors.tp06.as_ref().expect("TP06 should be present");
    let tp07a = vectors.tp07a.as_ref().expect("TP07a should be present");

    println!("Checking consistency across test points...");
    println!("TP04:  {} frames", tp04.num_frames());
    println!("TP05:  {} frames", tp05.num_frames());
    println!("TP06:  {} frames", tp06.num_frames());
    println!("TP07a: {} frames", tp07a.num_frames());

    assert_eq!(
        tp04.num_frames(),
        tp05.num_frames(),
        "TP04 and TP05 frame count mismatch"
    );
    assert_eq!(
        tp04.num_frames(),
        tp06.num_frames(),
        "TP04 and TP06 frame count mismatch"
    );
    assert_eq!(
        tp04.num_frames(),
        tp07a.num_frames(),
        "TP04 and TP07a frame count mismatch"
    );

    let frame0_blocks_tp04 = tp04.frame(0).len();
    let frame0_blocks_tp05 = tp05.frame(0).len();
    let frame0_blocks_tp06 = tp06.frame(0).len();
    let frame0_blocks_tp07a = tp07a.frame(0).len();

    println!("Frame 0 blocks:");
    println!("  TP04:  {}", frame0_blocks_tp04);
    println!("  TP05:  {}", frame0_blocks_tp05);
    println!("  TP06:  {}", frame0_blocks_tp06);
    println!("  TP07a: {}", frame0_blocks_tp07a);

    assert_eq!(
        frame0_blocks_tp04, frame0_blocks_tp05,
        "TP04 and TP05 block count mismatch"
    );
    assert_eq!(
        frame0_blocks_tp04, frame0_blocks_tp06,
        "TP04 and TP06 block count mismatch"
    );
    assert_eq!(
        frame0_blocks_tp04, frame0_blocks_tp07a,
        "TP04 and TP07a block count mismatch"
    );

    println!("✓ All test points have consistent structure");
}

#[test]
#[ignore = "slow: reads the VV001-CR35 reference stream from $DVB_TEST_VECTORS_PATH"]
fn test_bit_lengths_match_encoding_stages() {
    if !test_vectors_available() {
        eprintln!("Test vectors not available at {:?}", test_vectors_path());
        return;
    }

    let vectors = TestVectorSet::load(&test_vectors_path(), "VV001-CR35")
        .expect("Failed to load test vectors");

    let tp04 = vectors.tp04.as_ref().expect("TP04 should be present");
    let tp05 = vectors.tp05.as_ref().expect("TP05 should be present");
    let tp06 = vectors.tp06.as_ref().expect("TP06 should be present");

    let block04 = &tp04.frame(0)[0];
    let block05 = &tp05.frame(0)[0];
    let block06 = &tp06.frame(0)[0];

    println!("Block bit lengths:");
    println!("  TP04 (BCH input):  {} bits", block04.data.len());
    println!("  TP05 (BCH output): {} bits", block05.data.len());
    println!("  TP06 (LDPC output): {} bits", block06.data.len());

    assert!(
        block05.data.len() > block04.data.len(),
        "BCH encoding should increase bit length"
    );

    assert!(
        block06.data.len() > block05.data.len(),
        "LDPC encoding should increase bit length"
    );

    println!("✓ Bit lengths follow expected encoding progression");
}

mod parser_tests {
    use super::test_vectors::parser::{
        parse_binary_lines, parse_block_marker, parse_filename, parse_frame_marker, ParseError,
        TestVectorFile,
    };
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn test_parse_filename() {
        let (config, tp) = parse_filename("VV001-CR35_TP04_CSP.txt");
        assert_eq!(config, "VV001-CR35");
        assert_eq!(tp, "TP04");
    }

    #[test]
    fn test_parse_frame_marker() {
        assert_eq!(parse_frame_marker("# frame 1", 1).unwrap(), 1);
        assert_eq!(parse_frame_marker("# frame 42", 2).unwrap(), 42);
        assert!(parse_frame_marker("# frame", 3).is_err());
    }

    #[test]
    fn test_parse_block_marker() {
        assert_eq!(parse_block_marker("# block 1 of 202", 1).unwrap(), (1, 202));
        assert_eq!(
            parse_block_marker("# block 42 of 100", 2).unwrap(),
            (42, 100)
        );
        assert!(parse_block_marker("# block 1", 3).is_err());
    }

    #[test]
    fn test_parse_binary_lines() {
        let lines = vec!["1010".to_string(), "1100".to_string()];
        let bitvec = parse_binary_lines(&lines).unwrap();
        assert_eq!(bitvec.len(), 8);
        assert!(bitvec.get(0));
        assert!(!bitvec.get(1));
        assert!(bitvec.get(2));
        assert!(!bitvec.get(3));
        assert!(bitvec.get(4));
        assert!(bitvec.get(5));
        assert!(!bitvec.get(6));
        assert!(!bitvec.get(7));
    }

    #[test]
    fn test_parse_simple_file() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(file, "% Comment line").unwrap();
        writeln!(file, "# frame 1").unwrap();
        writeln!(file, "# block 1 of 2").unwrap();
        writeln!(file, "10101010").unwrap();
        writeln!(file, "11001100").unwrap();
        writeln!(file, "# block 2 of 2").unwrap();
        writeln!(file, "00110011").unwrap();
        writeln!(file, "01010101").unwrap();
        file.flush().unwrap();

        let tvf = TestVectorFile::from_file(file.path()).unwrap();
        assert_eq!(tvf.num_frames(), 1);
        assert_eq!(tvf.frame(0).len(), 2);

        let block1 = &tvf.frame(0)[0];
        assert_eq!(block1.frame_number, 1);
        assert_eq!(block1.block_number, 1);
        assert_eq!(block1.total_blocks, 2);
        assert_eq!(block1.data.len(), 16);

        let block2 = &tvf.frame(0)[1];
        assert_eq!(block2.frame_number, 1);
        assert_eq!(block2.block_number, 2);
        assert_eq!(block2.total_blocks, 2);
        assert_eq!(block2.data.len(), 16);
    }

    #[test]
    fn test_parse_multiple_frames() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(file, "# frame 1").unwrap();
        writeln!(file, "# block 1 of 1").unwrap();
        writeln!(file, "1010").unwrap();
        writeln!(file, "# frame 2").unwrap();
        writeln!(file, "# block 1 of 1").unwrap();
        writeln!(file, "0101").unwrap();
        file.flush().unwrap();

        let tvf = TestVectorFile::from_file(file.path()).unwrap();
        assert_eq!(tvf.num_frames(), 2);
        assert_eq!(tvf.frame(0)[0].data.len(), 4);
        assert_eq!(tvf.frame(1)[0].data.len(), 4);
    }

    #[test]
    fn test_invalid_binary() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(file, "# frame 1").unwrap();
        writeln!(file, "# block 1 of 1").unwrap();
        writeln!(file, "10X0").unwrap();
        file.flush().unwrap();

        let result = TestVectorFile::from_file(file.path());
        assert!(matches!(result, Err(ParseError::InvalidBinary { .. })));
    }

    #[test]
    fn test_block_count_mismatch() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(file, "# frame 1").unwrap();
        writeln!(file, "# block 1 of 3").unwrap();
        writeln!(file, "1010").unwrap();
        writeln!(file, "# block 2 of 3").unwrap();
        writeln!(file, "0101").unwrap();
        // Missing block 3
        file.flush().unwrap();

        let result = TestVectorFile::from_file(file.path());
        assert!(matches!(result, Err(ParseError::BlockCountMismatch { .. })));
    }
}

mod config_tests {
    use super::test_vectors::config::{DvbConfig, FrameSize};
    use gf2_coding::CodeRate;

    #[test]
    fn test_parse_vv001_cr35() {
        let config = DvbConfig::from_reference("VV001-CR35").unwrap();
        assert_eq!(config.name, "VV001-CR35");
        assert_eq!(config.frame_size, FrameSize::Normal);
        assert_eq!(config.code_rate, CodeRate::Rate3_5);
    }

    #[test]
    fn test_parse_all_code_rates() {
        let rates = vec![
            ("VV001-CR12", CodeRate::Rate1_2),
            ("VV002-CR35", CodeRate::Rate3_5),
            ("VV003-CR23", CodeRate::Rate2_3),
            ("VV004-CR34", CodeRate::Rate3_4),
            ("VV005-CR45", CodeRate::Rate4_5),
            ("VV006-CR56", CodeRate::Rate5_6),
        ];

        for (ref_name, expected_rate) in rates {
            let config = DvbConfig::from_reference(ref_name).unwrap();
            assert_eq!(config.code_rate, expected_rate);
        }
    }

    #[test]
    fn test_invalid_reference() {
        assert!(DvbConfig::from_reference("VV001").is_err());
        assert!(DvbConfig::from_reference("INVALID").is_err());
    }

    #[test]
    fn test_unknown_code_rate() {
        assert!(DvbConfig::from_reference("VV001-CR99").is_err());
    }
}

mod loader_tests {
    use super::test_vectors::{self, TestVectorSet};

    #[test]
    #[ignore = "sim: requires the DVB test vectors (DVB_TEST_VECTORS_PATH)"]
    fn test_load_vv001_cr35() {
        if !test_vectors::test_vectors_available() {
            eprintln!("Test vectors not available, skipping test");
            return;
        }

        let base_path = test_vectors::test_vectors_path();
        let vectors = TestVectorSet::load(&base_path, "VV001-CR35").unwrap();

        assert_eq!(vectors.config.name, "VV001-CR35");
        assert!(vectors.tp04.is_some());
        assert!(vectors.tp05.is_some());
        assert!(vectors.tp06.is_some());
        assert!(vectors.tp07a.is_some());
    }

    #[test]
    #[ignore = "sim: requires the DVB test vectors (DVB_TEST_VECTORS_PATH)"]
    fn test_load_tp04_structure() {
        if !test_vectors::test_vectors_available() {
            eprintln!("Test vectors not available, skipping test");
            return;
        }

        let base_path = test_vectors::test_vectors_path();
        let vectors = TestVectorSet::load(&base_path, "VV001-CR35").unwrap();
        let tp04 = vectors.tp04.expect("TP04 should be present");

        assert!(tp04.num_frames() > 0, "Should have at least one frame");

        let frame0 = tp04.frame(0);
        assert!(!frame0.is_empty(), "Frame 0 should have blocks");

        if let Some(first_block) = frame0.first() {
            println!(
                "First block: frame {}, block {} of {}, {} bits",
                first_block.frame_number,
                first_block.block_number,
                first_block.total_blocks,
                first_block.data.len()
            );

            assert_eq!(first_block.frame_number, 1);
            assert_eq!(first_block.block_number, 1);
            assert!(first_block.total_blocks > 0);
            assert!(!first_block.data.is_empty());
        }
    }

    #[test]
    #[ignore = "sim: requires the DVB test vectors (DVB_TEST_VECTORS_PATH)"]
    fn test_all_test_points_consistent() {
        if !test_vectors::test_vectors_available() {
            eprintln!("Test vectors not available, skipping test");
            return;
        }

        let base_path = test_vectors::test_vectors_path();
        let vectors = TestVectorSet::load(&base_path, "VV001-CR35").unwrap();

        let tp04 = vectors.tp04.as_ref().expect("TP04 should be present");
        let tp05 = vectors.tp05.as_ref().expect("TP05 should be present");
        let tp06 = vectors.tp06.as_ref().expect("TP06 should be present");

        assert_eq!(tp04.num_frames(), tp05.num_frames());
        assert_eq!(tp04.num_frames(), tp06.num_frames());

        assert_eq!(tp04.frame(0).len(), tp05.frame(0).len());
        assert_eq!(tp04.frame(0).len(), tp06.frame(0).len());
    }

    #[test]
    fn test_load_nonexistent_config() {
        let base_path = test_vectors::test_vectors_path();
        let result = TestVectorSet::load(&base_path, "VV999-CR99");

        assert!(result.is_err());
    }
}
