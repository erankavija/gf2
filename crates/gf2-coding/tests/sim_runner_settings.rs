//! Engine selection as reported by a campaign dry run.
use std::process::Command;

#[test]
fn gpu_notice_respects_curve_selection_and_chase_override() {
    let dir = gf2_core::test_scratch::scratch("gf2-engine-notice");
    let mut campaign = String::from("[campaign]\nname = 'engines'\noutput_dir = 'unused'\n");
    for (name, option) in [
        ("gpu-visible", "engine = 'gpu_bcjr'"),
        ("gpu-filtered", "engine = 'gpu_bcjr'"),
        ("cpu", "engine = 'bcjr'"),
        (
            "override",
            "engine = 'gpu_bcjr', chase_pyndiah = { p = 3, max_iterations = 7 }",
        ),
    ] {
        campaign.push_str(&format!(
            "
[[curve]]
name = '{name}'
type = 'product'
component = 'ebch_16_11'
turbo = {{ max_iterations = 1, alpha = 0.5, list_size = 1, max_queries = 10, {option} }}
snr = {{ start = 1.0, stop = 2.0, step = 1.0 }}
min_errors = 1
max_frames = 1
"
        ));
    }
    std::fs::write(dir.join("campaign.toml"), campaign).unwrap();
    for flags in [&[][..], &["--parallel"][..]] {
        let output = Command::new(env!("CARGO_BIN_EXE_sim_runner"))
            .current_dir(dir.path())
            .args(flags)
            .args([
                "campaign.toml",
                "--dry-run",
                "--curve",
                "gpu-visible",
                "--curve",
                "cpu",
                "--curve",
                "override",
            ])
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{stderr}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(
            stdout
                .lines()
                .any(|line| line.contains("iters=7,") && line.contains("engine=chase_pyndiah")),
            "{stdout}"
        );
        assert!(stdout.contains("unused/override.chase-p3-i7.csv"));
        assert!(stdout.contains("unused/cpu.csv"));
        if cfg!(feature = "hip") {
            assert!(stderr.is_empty(), "{stderr}");
        } else {
            assert_eq!(stderr.lines().count(), 1, "{stderr}");
            for word in ["gpu-visible", "gpu_bcjr", "CPU", "hip", "would"] {
                assert!(stderr.contains(word), "{stderr}");
            }
        }
    }
}
