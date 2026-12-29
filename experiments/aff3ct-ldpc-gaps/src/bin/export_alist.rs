//! Exports a gf2-coding LDPC parity-check matrix to the AList format of `@/citation/MacKay2006`, so
//! that aff3ct (`@/citation/Cassagne2019`, `--dec-h-path <file.alist>`) decodes
//! the same matrix. The code selection is [`ComparisonCode`], shared with the
//! `ldpc_bler_sweep` binary.

use std::path::PathBuf;

use aff3ct_ldpc_gaps::bundle::write_alist;
use aff3ct_ldpc_gaps::comparison_code::ComparisonCode;
use gf2_core::sparse::SpBitMatrixDual;

fn main() {
    let mut code: Option<ComparisonCode> = None;
    let mut output: Option<PathBuf> = None;

    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--code" => {
                let v = args.next().expect("--code requires a value");
                code = Some(ComparisonCode::parse(&v).unwrap_or_else(|e| {
                    eprintln!("error: {e}");
                    std::process::exit(2);
                }));
            }
            "--output" => {
                output = Some(PathBuf::from(
                    args.next().expect("--output requires a value"),
                ));
            }
            "-h" | "--help" => {
                println!(
                    "export_alist --code <dvb-t2-r12|nr-bg1-r12> --output <file.alist>\n\
                     Exports a gf2-coding LDPC parity-check matrix to MacKay AList format."
                );
                return;
            }
            other => {
                eprintln!("error: unknown argument '{other}'");
                std::process::exit(2);
            }
        }
    }

    let code = code.unwrap_or_else(|| {
        eprintln!("error: --code is required");
        std::process::exit(2);
    });
    let output = output.unwrap_or_else(|| {
        eprintln!("error: --output is required");
        std::process::exit(2);
    });

    let h: SpBitMatrixDual = code.build().tanner_matrix().clone();
    let (m, n, nnz) = (h.rows(), h.cols(), h.nnz());
    write_alist(&h, &output).unwrap_or_else(|e| {
        eprintln!("error: failed to write {}: {e}", output.display());
        std::process::exit(1);
    });

    println!(
        "wrote {} : H is {m} x {n} ({nnz} nonzeros), rate ~ {:.4}",
        output.display(),
        1.0 - (m as f64) / (n as f64)
    );
}
