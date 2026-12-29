mod make_rules;

use std::env;
use std::fs::{self, File};
use std::path::PathBuf;
use std::process::Command;

#[path = "../../common/aff3ct.rs"]
mod aff3ct;

/// First word `command` prints.
fn first_word(command: &mut Command) -> String {
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("{command:?}: {error}"));
    assert!(output.status.success(), "{command:?} failed");
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .next()
        .unwrap_or_else(|| panic!("{command:?} printed nothing"))
        .to_owned()
}

fn build_aff3ct() {
    println!("cargo:rerun-if-env-changed=GF2_AFF3CT_ROOT");
    let aff3ct = PathBuf::from(
        env::var("GF2_AFF3CT_ROOT")
            .expect("GF2_AFF3CT_ROOT must name the staged AFF3CT tree for the AFF3CT arm"),
    );
    aff3ct::shim(&aff3ct)
        .file("cpp/throughput_shim.cpp")
        // The archive's flag. Shim and archive both instantiate scalar flooding
        // f32 NMS, of which the linker keeps one copy.
        .flag("-funroll-loops")
        .flag("-g1")
        .flag("-MD")
        .flag("-frecord-gcc-switches")
        .include("cpp")
        // The factory headers include the command-line parser.
        .include(aff3ct.join("lib/cli/src"))
        .compile("aff3ct_throughput_shim");
    rerun_if_compiler_input_changed();

    let library = aff3ct::link(&aff3ct);
    println!(
        "cargo:rustc-env=LDPC_THROUGHPUT_AFF3CT_LIBRARY_SHA256={}",
        first_word(
            Command::new("sha256sum")
                .stdin(File::open(&library).expect("the AFF3CT static library"))
        )
    );
    println!(
        "cargo:rustc-env=LDPC_THROUGHPUT_AFF3CT_REVISION={}",
        first_word(
            Command::new("git")
                .arg("-C")
                .arg(&aff3ct)
                .args(["rev-parse", "HEAD"])
        )
    );
}

/// Names to cargo each prerequisite of the make rules `-MD` writes beside the
/// objects.
fn rerun_if_compiler_input_changed() {
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
    let mut files = 0;
    for entry in fs::read_dir(&out_dir).expect("the build script output directory") {
        let path = entry.expect("a directory entry").path();
        if path.extension().is_some_and(|extension| extension == "d") {
            let rules = fs::read_to_string(&path).expect("a compiler dependency file");
            for input in make_rules::prerequisites(&rules) {
                println!("cargo:rerun-if-changed={input}");
            }
            files += 1;
        }
    }
    assert!(files > 0, "the compiler wrote no dependency file");
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=make_rules.rs");
    build_aff3ct();
}
