use gf2_core::BitVec;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct TestVector {
    pub frame_number: usize,
    pub block_number: usize,
    pub total_blocks: usize,
    pub data: BitVec,
}

#[derive(Debug)]
#[allow(dead_code)]
pub struct TestVectorFile {
    pub test_point: String,
    pub config: String,
    /// The file this stream was parsed from, so a test can report or digest
    /// the exact bytes it consumed.
    pub path: PathBuf,
    frames: Vec<Vec<TestVector>>,
}

#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Parse error at line {line}: {message}")]
    Parse { line: usize, message: String },
    #[error("Invalid binary string at line {line}: {char}")]
    InvalidBinary { line: usize, char: char },
    #[error("Block count mismatch: expected {expected}, got {actual}")]
    BlockCountMismatch { expected: usize, actual: usize },
}

impl TestVectorFile {
    /// Parses a reference-stream file; errors when a frame's block count
    /// differs from its declared total.
    pub fn from_file(path: &Path) -> Result<Self, ParseError> {
        let file = File::open(path)?;
        let reader = BufReader::new(file);

        let filename = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown");

        let (config, test_point) = parse_filename(filename);

        let mut frames: Vec<Vec<TestVector>> = Vec::new();
        let mut current_frame: Vec<TestVector> = Vec::new();
        let mut current_frame_number = 0;
        let mut current_block_number = 0;
        let mut current_total_blocks = 0;
        let mut current_data_lines: Vec<String> = Vec::new();
        let mut line_number = 0;

        for line_result in reader.lines() {
            line_number += 1;
            let line = line_result?;
            let trimmed = line.trim();

            if trimmed.is_empty() || trimmed.starts_with('%') {
                continue;
            }

            if trimmed.starts_with("# frame ") {
                if !current_data_lines.is_empty() {
                    let data = parse_binary_lines(&current_data_lines)?;
                    current_frame.push(TestVector {
                        frame_number: current_frame_number,
                        block_number: current_block_number,
                        total_blocks: current_total_blocks,
                        data,
                    });
                    current_data_lines.clear();
                }

                if !current_frame.is_empty() {
                    frames.push(current_frame);
                    current_frame = Vec::new();
                }

                current_frame_number = parse_frame_marker(trimmed, line_number)?;
                continue;
            }

            if trimmed.starts_with("# block ") {
                if !current_data_lines.is_empty() {
                    let data = parse_binary_lines(&current_data_lines)?;
                    current_frame.push(TestVector {
                        frame_number: current_frame_number,
                        block_number: current_block_number,
                        total_blocks: current_total_blocks,
                        data,
                    });
                    current_data_lines.clear();
                }

                let (block_num, total_blocks) = parse_block_marker(trimmed, line_number)?;
                current_block_number = block_num;
                current_total_blocks = total_blocks;
                continue;
            }

            if !trimmed.chars().all(|c| c == '0' || c == '1') {
                return Err(ParseError::InvalidBinary {
                    line: line_number,
                    char: trimmed.chars().find(|&c| c != '0' && c != '1').unwrap(),
                });
            }

            current_data_lines.push(trimmed.to_string());
        }

        if !current_data_lines.is_empty() {
            let data = parse_binary_lines(&current_data_lines)?;
            current_frame.push(TestVector {
                frame_number: current_frame_number,
                block_number: current_block_number,
                total_blocks: current_total_blocks,
                data,
            });
        }

        if !current_frame.is_empty() {
            frames.push(current_frame);
        }

        for frame in frames.iter() {
            if let Some(first) = frame.first() {
                let expected = first.total_blocks;
                let actual = frame.len();
                if expected != actual {
                    return Err(ParseError::BlockCountMismatch { expected, actual });
                }
            }
        }

        Ok(TestVectorFile {
            test_point,
            config,
            path: path.to_path_buf(),
            frames,
        })
    }

    pub fn frame(&self, frame_idx: usize) -> &[TestVector] {
        self.frames
            .get(frame_idx)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    pub fn num_frames(&self) -> usize {
        self.frames.len()
    }
}

pub(crate) fn parse_filename(filename: &str) -> (String, String) {
    // VV001-CR35_TP04_CSP.txt -> ("VV001-CR35", "TP04")
    let parts: Vec<&str> = filename.split('_').collect();
    if parts.len() >= 2 {
        (parts[0].to_string(), parts[1].to_string())
    } else {
        ("unknown".to_string(), "unknown".to_string())
    }
}

pub(crate) fn parse_frame_marker(line: &str, line_number: usize) -> Result<usize, ParseError> {
    // Parse "# frame 1" -> 1
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() >= 3 {
        parts[2].parse().map_err(|_| ParseError::Parse {
            line: line_number,
            message: format!("Invalid frame number: {}", parts[2]),
        })
    } else {
        Err(ParseError::Parse {
            line: line_number,
            message: "Invalid frame marker format".to_string(),
        })
    }
}

pub(crate) fn parse_block_marker(
    line: &str,
    line_number: usize,
) -> Result<(usize, usize), ParseError> {
    // Parse "# block 1 of 202" -> (1, 202)
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() >= 5 {
        let block_num = parts[2].parse().map_err(|_| ParseError::Parse {
            line: line_number,
            message: format!("Invalid block number: {}", parts[2]),
        })?;
        let total_blocks = parts[4].parse().map_err(|_| ParseError::Parse {
            line: line_number,
            message: format!("Invalid total blocks: {}", parts[4]),
        })?;
        Ok((block_num, total_blocks))
    } else {
        Err(ParseError::Parse {
            line: line_number,
            message: "Invalid block marker format".to_string(),
        })
    }
}

pub(crate) fn parse_binary_lines(lines: &[String]) -> Result<BitVec, ParseError> {
    let mut bits = BitVec::new();
    for line in lines {
        for c in line.chars() {
            match c {
                '0' => bits.push_bit(false),
                '1' => bits.push_bit(true),
                _ => unreachable!("Invalid binary char already checked"),
            }
        }
    }
    Ok(bits)
}
