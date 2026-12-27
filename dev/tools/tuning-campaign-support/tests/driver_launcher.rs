//! Exercises launcher recovery using the real neutral discovery command.
//! `dev/scripts/tuning-extent-campaign.sh` resolves a campaign's stage as
//! literally `/tmp/<campaign-id>` and the driver refuses any other path, so
//! these tests stage under the real `/tmp` rather than `std::env::temp_dir()`.
//! [`ScratchPath`] removes the stage on drop unless the caller keeps it.
//! Everything else the tests write lives under `temp_dir()`.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use tuning_campaign_support::campaign::{
    locate_campaign_declaration, CanonicalJson, PreparationStore, SessionChannels, Token,
    DECLARATION_FILE,
};
use tuning_campaign_support::repository::repository_root;
use tuning_campaign_support::scratch::{keep_scratch, scratch, scratch_with, ScratchPath};

fn executable(path: &Path, content: &str) {
    fs::write(path, content).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn git(directory: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .args(arguments)
        .current_dir(directory)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {arguments:?}");
    String::from_utf8(output.stdout)
        .unwrap()
        .trim_end()
        .to_owned()
}

/// Copies the committed campaign launcher to `target`.
fn install_launcher(target: &Path) {
    let source = repository_root()
        .unwrap()
        .join("dev/scripts/tuning-extent-campaign.sh");
    fs::copy(source, target).unwrap();
}

/// An empty git checkout below `root` in which the launcher runs.
fn checkout(root: &Path) -> PathBuf {
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    repo
}

/// Installs a `cargo` below `root` that records its invocation in
/// `$TEST_BUILD_CAPTURE` and fails, and returns a `PATH` that finds it first.
fn forbid_builds(root: &Path) -> std::ffi::OsString {
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    executable(
        &bin.join("cargo"),
        "#!/bin/sh\necho forbidden-build > \"$TEST_BUILD_CAPTURE\"\nexit 91\n",
    );
    let inherited = std::env::var_os("PATH").unwrap();
    std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&inherited))).unwrap()
}

/// Copies the committed campaign declaration of `issue` into the stand-in
/// checkout under `directory`, away from its committed location; the launcher
/// locates it by its issue before selecting an identity.
fn declare(repo: &Path, issue: &str, directory: &str) {
    let committed = repository_root().unwrap();
    let source = committed.join(locate_campaign_declaration(&committed, issue).unwrap());
    let target = repo.join(directory).join(DECLARATION_FILE);
    assert_ne!(
        source.parent().unwrap().strip_prefix(&committed).unwrap(),
        Path::new(directory)
    );
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::copy(source, target).unwrap();
}

fn write_declaration(repo: &Path, directory: &str, content: &str) {
    fs::create_dir_all(repo.join(directory)).unwrap();
    fs::write(repo.join(directory).join(DECLARATION_FILE), content).unwrap();
}

const EXTERNAL_PARENT: &str = "TUNING_CAMPAIGN_SUPPORT_TEST_EXTERNAL_PARENT";

/// Runs `body` with a parent directory outside `temp_dir()`, wherever the
/// checkout lives: the test re-executes itself with `TMPDIR` set to a fresh
/// directory and passes it a sibling of that directory as the parent.
fn with_external_parent(test: &str, body: impl FnOnce(&Path)) {
    if let Some(parent) = std::env::var_os(EXTERNAL_PARENT) {
        let parent = PathBuf::from(parent);
        assert!(!parent.starts_with(std::env::temp_dir()));
        body(&parent);
        return;
    }
    let child_temp = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture"])
        .env("TMPDIR", child_temp.path())
        .env(EXTERNAL_PARENT, external.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}

fn marker_prefix(name: &str) -> String {
    format!("tuning-campaign-support-stage-{name}-")
}

// The CI fixture check sees external stages through markers in the temporary directory.
fn create_stage(parent: &Path, name: &str, keep: bool) -> ScratchPath {
    let temp_dir = std::env::temp_dir();
    let marker = (!parent.join(name).starts_with(&temp_dir)).then(|| {
        tempfile::Builder::new()
            .prefix(&marker_prefix(name))
            .tempdir_in(temp_dir)
            .expect("create stage marker")
    });
    ScratchPath::create_with(parent, name, keep, marker)
}

fn stage_markers(name: &str) -> Vec<PathBuf> {
    let prefix = marker_prefix(name);
    fs::read_dir(std::env::temp_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(&prefix)
        })
        .collect()
}

const STAND_IN_DECLARATION: &str =
    "{\"schema\":\"tuning-campaign-declaration-v1\",\"issue\":\"0badbeef\"}";

#[test]
fn a_named_scratch_tree_is_removed_when_the_test_panics() {
    let parent = scratch_with("tuning-campaign-support-named-panic", false);
    let expected = parent.join("fixed-name");
    let handle = ScratchPath::create_with(&parent, "fixed-name", false, None);
    assert_eq!(handle.path(), expected);
    let result = std::panic::catch_unwind(move || {
        let _handle = handle;
        panic!("named scratch test panic");
    });
    assert!(result.is_err());
    assert!(!expected.try_exists().unwrap());
}

#[test]
fn external_scratch_marker_tracks_stage_cleanup() {
    with_external_parent("external_scratch_marker_tracks_stage_cleanup", |root| {
        let kept = create_stage(root, "kept", true);
        let markers = stage_markers("kept");
        assert_eq!(markers.len(), 1);
        drop(kept);
        assert!(root.join("kept").is_dir());
        assert_eq!(stage_markers("kept"), markers);

        let missing = create_stage(root, "missing", false);
        assert_eq!(stage_markers("missing").len(), 1);
        fs::remove_dir(missing.path()).unwrap();
        drop(missing);
        assert!(stage_markers("missing").is_empty());

        // Replacing the directory with a file makes remove_dir_all fail even as root.
        let failed = create_stage(root, "failed", false);
        let markers = stage_markers("failed");
        assert_eq!(markers.len(), 1);
        fs::remove_dir(failed.path()).unwrap();
        fs::write(failed.path(), b"x").unwrap();
        drop(failed);
        assert!(root.join("failed").is_file());
        assert_eq!(stage_markers("failed"), markers);
    });
}

#[test]
fn external_scratch_stage_keeps_its_marker_until_drop() {
    with_external_parent(
        "external_scratch_stage_keeps_its_marker_until_drop",
        |root| {
            let parent = tempfile::tempdir_in(root).unwrap();
            let name = parent.path().file_name().unwrap().to_str().unwrap();

            let stage = create_stage(parent.path(), name, false);
            let path = stage.to_path_buf();
            assert!(path.is_dir());
            let markers = stage_markers(name);
            assert_eq!(markers.len(), 1);
            assert!(markers[0].is_dir());

            drop(stage);
            assert!(!path.try_exists().unwrap());
            assert!(stage_markers(name).is_empty());
        },
    );
}

#[test]
fn same_named_external_scratch_stages_have_distinct_markers() {
    with_external_parent(
        "same_named_external_scratch_stages_have_distinct_markers",
        |root| {
            let first_parent = tempfile::tempdir_in(root).unwrap();
            let second_parent = tempfile::tempdir_in(root).unwrap();
            let name = "same-basename";
            let first = create_stage(first_parent.path(), name, false);
            let second = create_stage(second_parent.path(), name, false);
            assert!(first.is_dir());
            assert!(second.is_dir());
            assert_ne!(first.path(), second.path());
            assert_eq!(stage_markers(name).len(), 2);

            drop(first);
            drop(second);
            assert!(stage_markers(name).is_empty());
        },
    );
}

#[test]
fn byte_identical_declaration_copies_are_one_declaration() {
    let root = scratch("gf2-declaration-copies");
    let repo = checkout(&root);
    for directory in ["live/x", "copies/of/x", "copies/again"] {
        write_declaration(&repo, directory, STAND_IN_DECLARATION);
    }
    let located = locate_campaign_declaration(&repo, "0badbeef").unwrap();
    assert_eq!(located, format!("copies/again/{DECLARATION_FILE}"));
    assert_eq!(
        fs::read_to_string(repo.join(located)).unwrap(),
        STAND_IN_DECLARATION
    );
}

#[test]
fn declarations_of_one_issue_with_different_bytes_are_rejected() {
    let root = scratch("gf2-declaration-conflict");
    let repo = checkout(&root);
    write_declaration(&repo, "first", STAND_IN_DECLARATION);
    write_declaration(&repo, "copy", STAND_IN_DECLARATION);
    write_declaration(&repo, "second", &format!("{STAND_IN_DECLARATION}\n"));
    let error = locate_campaign_declaration(&repo, "0badbeef").unwrap_err();
    assert_eq!(
        error.to_string(),
        "several campaign declarations name issue 0badbeef"
    );
}

fn launcher_replays_preparation(complete_temporary: bool) {
    let root = scratch("gf2-launcher-discovery");
    let campaign = format!(
        "gf2-a83583e0-19700101t00000{}z-{}{}",
        u8::from(complete_temporary),
        std::process::id(),
        u8::from(complete_temporary)
    );
    let stage = create_stage(Path::new("/tmp"), &campaign, keep_scratch());
    let session = "original-session";
    drop(
        PreparationStore::begin(
            SessionChannels::for_stage(&stage).unwrap(),
            Token::new(&campaign).unwrap(),
            Token::new(session).unwrap(),
            CanonicalJson::new("{}".to_owned()).unwrap(),
        )
        .unwrap(),
    );
    let canonical_intent = stage.join("preparations").join(session).join("intent.json");
    let original = fs::read(&canonical_intent).unwrap();
    // Retain only the publisher's durable initiation evidence, matching a
    // crash before the preparation intent or active anchor was published.
    fs::remove_file(&canonical_intent).unwrap();
    fs::remove_file(stage.join("active-preparation.json")).unwrap();
    if complete_temporary {
        let publisher = fs::read_dir(stage.join("artifact-publications"))
            .unwrap()
            .map(|entry| entry.unwrap().path().join("intent.json"))
            .find(|path| {
                let value: serde_json::Value =
                    serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
                value["target"] == canonical_intent.to_str().unwrap()
            })
            .unwrap();
        fs::rename(
            &publisher,
            publisher.with_file_name(".intent.json.tmp-1-2-0"),
        )
        .unwrap();
    }
    let repo = checkout(&root);
    declare(&repo, "a83583e0", "relocated/extent");
    declare(&repo, "a83583e0", "relocated/copy");
    let path = forbid_builds(&root);
    fs::create_dir(stage.join("bin")).unwrap();
    executable(
        &stage.join("bin/driver"),
        "#!/usr/bin/env python3\nimport json,os,sys\nif sys.argv[1]=='discover-preparation': os.execv(os.environ['TEST_REAL_DRIVER'],[os.environ['TEST_REAL_DRIVER']]+sys.argv[1:])\nif sys.argv[1]=='prepare-session':\n    open(os.environ['TEST_PREPARE_CAPTURE'],'w').write(json.dumps(sys.argv[2:]))\n    sys.exit(73)\nsys.exit(92)\n",
    );
    let launcher = root.join("launcher.sh");
    install_launcher(&launcher);
    let capture = root.join("prepare.json");
    let build_capture = root.join("build-called");
    let result = Command::new("bash")
        .arg(&launcher)
        .arg(&campaign)
        .current_dir(&repo)
        .env(
            "TEST_REAL_DRIVER",
            env!("CARGO_BIN_EXE_tuning-extent-campaign-driver"),
        )
        .env("TEST_PREPARE_CAPTURE", &capture)
        .env("PATH", &path)
        .env("TEST_BUILD_CAPTURE", &build_capture)
        .output()
        .unwrap();
    assert_eq!(
        result.status.code(),
        Some(73),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let arguments: Vec<String> = serde_json::from_slice(&fs::read(capture).unwrap()).unwrap();
    assert_eq!(&arguments[1..3], &[campaign.as_str(), session]);
    assert!(!build_capture.exists());
    assert_eq!(fs::read(&canonical_intent).unwrap(), original);
    assert!(!stage.join("execution.log").exists());
    assert_eq!(fs::read_dir(stage.join("preparations")).unwrap().count(), 1);
}

#[test]
fn launcher_discovers_publisher_intent_before_selecting_identity_or_building() {
    launcher_replays_preparation(false);
}

#[test]
fn launcher_discovers_complete_publisher_temporary_before_selecting_identity_or_building() {
    launcher_replays_preparation(true);
}

#[test]
fn launcher_requires_the_named_issue_declaration_before_creating_a_stage() {
    let root = scratch("gf2-launcher-declaration");
    let launcher = root.join("launcher.sh");
    install_launcher(&launcher);
    let repo = checkout(&root);
    write_declaration(&repo, "first", STAND_IN_DECLARATION);
    write_declaration(&repo, "second", &format!("{STAND_IN_DECLARATION}\n"));
    let build_capture = root.join("build-called");
    let path = forbid_builds(&root);
    for argument in [
        "0badc0de",
        "gf2-0badc0de-19700101t000000z-1",
        "0badbeef",
        "gf2-0badbeef-19700101t000000z-1",
    ] {
        let result = Command::new("bash")
            .arg(&launcher)
            .arg(argument)
            .current_dir(&repo)
            .env("PATH", &path)
            .env("TEST_BUILD_CAPTURE", &build_capture)
            .output()
            .unwrap();
        assert!(!result.status.success(), "{argument}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("campaign declarations name issue"),
            "{argument}"
        );
        assert!(!build_capture.exists());
        assert!(!Path::new("/tmp/gf2-0badc0de-19700101t000000z-1").exists());
        assert!(!Path::new("/tmp/gf2-0badbeef-19700101t000000z-1").exists());
    }
    for argument in ["", "DBD8787D", "gf2-dbd8787d-19700101T000000Z-1", "a b"] {
        let result = Command::new("bash")
            .arg(&launcher)
            .arg(argument)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2), "{argument:?}");
    }
}

#[test]
fn launcher_rejects_arbitrary_stage_paths_before_creating_them() {
    let root = scratch("gf2-launcher-stage-policy");
    let launcher = root.join("launcher.sh");
    install_launcher(&launcher);
    let forbidden = root.join("repository-adjacent-stage");
    let result = Command::new("bash")
        .arg(&launcher)
        .arg(&forbidden)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(!forbidden.exists());
}
