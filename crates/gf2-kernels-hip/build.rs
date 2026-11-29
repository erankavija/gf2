use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

const KERNEL_ARCH: &str = "gfx1030";

fn main() {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let (rocm_path, hipcc) = find_rocm(&manifest_dir);

    let mut build = cc::Build::new();
    build
        .compiler(&hipcc)
        .file("hip/host_runtime.hip")
        .file("hip/bcjr_kernel.hip")
        .file("hip/gray_qam_demapper.hip")
        .file("hip/chacha20_awgn.hip")
        .file("hip/ldpc_bp.hip");

    let hip_feature = env::var("CARGO_FEATURE_HIP").is_ok();
    if hip_feature {
        build
            .file("hip/bch_syndrome.hip")
            .file("hip/permanent/permanent_bipedal3.hip")
            .file("hip/permanent/permanent_bipedal5.hip")
            .file("hip/permanent/permanent_bipedal7.hip")
            .file("hip/permanent/gray_update_micro.hip");
    }

    build
        .flag(format!("--rocm-path={rocm_path}"))
        .flag(format!("--offload-arch={KERNEL_ARCH}"))
        .flag("-fPIC")
        .flag("-O3")
        .cpp(true)
        .compile("gf2_kernels_hip");

    println!("cargo:rustc-env=GF2_HIP_KERNEL_ARCH={KERNEL_ARCH}");

    let lib_path = format!("{rocm_path}/lib");
    println!("cargo:rustc-link-search=native={lib_path}");
    println!("cargo:rustc-link-lib=dylib=amdhip64");

    println!("cargo:rerun-if-changed=hip/host_runtime.hip");
    println!("cargo:rerun-if-changed=hip/bcjr_kernel.hip");
    println!("cargo:rerun-if-changed=hip/gray_qam_demapper.hip");
    println!("cargo:rerun-if-changed=hip/chacha20_awgn.hip");
    println!("cargo:rerun-if-changed=hip/ldpc_bp.hip");
    if hip_feature {
        println!("cargo:rerun-if-changed=hip/bch_syndrome.hip");
        println!("cargo:rerun-if-changed=hip/permanent/permanent_bipedal3.hip");
        println!("cargo:rerun-if-changed=hip/permanent/permanent_bipedal5.hip");
        println!("cargo:rerun-if-changed=hip/permanent/permanent_bipedal7.hip");
        println!("cargo:rerun-if-changed=hip/permanent/gray_update_micro.hip");
        println!("cargo:rerun-if-changed=hip/permanent/horizontal_product_micro.hip");
    }
    println!("cargo:rustc-env=GF2_ROCM_LIB_PATH={lib_path}");
}

fn find_rocm(manifest_dir: &Path) -> (String, String) {
    let resolver = manifest_dir.join("find-rocm.sh");
    println!("cargo:rerun-if-changed={}", resolver.display());
    println!("cargo:rerun-if-env-changed=ROCM_PATH");
    println!("cargo:rerun-if-env-changed=PATH");
    let output = Command::new("/bin/sh")
        .arg(resolver)
        .output()
        .expect("failed to run the ROCm compiler resolver");
    assert!(
        output.status.success(),
        "hipcc not found in the ROCm installation or on PATH"
    );
    let resolved = String::from_utf8(output.stdout).expect("ROCm paths must be UTF-8");
    let (rocm_path, hipcc) = resolved
        .split_once('\0')
        .expect("missing path separator in ROCm compiler resolver output");
    let hipcc = hipcc
        .strip_suffix('\0')
        .expect("unterminated compiler path in ROCm compiler resolver output");
    (rocm_path.to_owned(), hipcc.to_owned())
}
