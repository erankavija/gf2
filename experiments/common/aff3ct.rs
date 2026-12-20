//! Native adapters for the staged AFF3CT v4.7.0 static build.

use std::path::{Path, PathBuf};

const LIBRARY: &str = "aff3ct-4.7.0";

/// Match the definitions and header search path of the AFF3CT archive.
pub fn shim(root: &Path) -> cc::Build {
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .flag("-std=gnu++17")
        .flag("-O3")
        .flag("-march=native")
        .define("NDEBUG", None);
    for definition in [
        "AFF3CT_EXT_STRINGS",
        "AFF3CT_MULTI_PREC",
        "AFF3CT_POLAR_BIT_PACKING",
        "MIPP_ENABLE_BACKTRACE",
        "SPU_COLORS",
        "SPU_STACKTRACE",
    ] {
        build.define(definition, None);
    }
    for include in [
        "include",
        "src",
        "lib/streampu/src",
        "lib/MIPP/include",
        "lib/streampu/include",
        "lib/streampu/lib/cli/src",
        "lib/streampu/lib/json/single_include",
        "lib/streampu/lib/rang/include",
        "lib/streampu/lib/cpptrace/include",
        "build/lib/streampu/include",
    ] {
        build.include(root.join(include));
    }
    build
}

/// StreamPU selects cpptrace's addr2line backend. Match the native link
/// line of the AFF3CT executable and return the archive for build records.
pub fn link(root: &Path) -> PathBuf {
    println!("cargo:rerun-if-changed={}", file!());
    let lib = root.join("build/lib");
    let archive = lib.join(format!("lib{LIBRARY}.a"));
    let cpptrace = lib.join("streampu/lib/cpptrace/lib");
    for path in [&archive, &cpptrace.join("libcpptrace.a")] {
        assert!(path.is_file(), "missing staged archive {}", path.display());
        println!("cargo:rerun-if-changed={}", path.display());
    }
    for dir in [lib, cpptrace] {
        println!("cargo:rustc-link-search=native={}", dir.display());
    }
    for library in [LIBRARY, "cpptrace", "dl"] {
        println!("cargo:rustc-link-lib={library}");
    }
    archive
}
