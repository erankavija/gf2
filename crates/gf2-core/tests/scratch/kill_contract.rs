use super::{scratch, scratch_with, KEEP_VAR};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

const ROLE: &str = "GF2_SCRATCH_TEST_ROLE";

fn reexec(role: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .env_remove(KEEP_VAR)
        .env(ROLE, role);
    command
}

fn owner() -> (Child, PathBuf) {
    let mut child = reexec("owner")
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.as_mut().unwrap());
    // libtest also writes to stdout. NUL frames the raw Unix path.
    let mut bytes = Vec::new();
    output.read_until(0, &mut bytes).unwrap();
    assert_eq!(bytes.pop(), Some(0), "owner exited before creating scratch");
    bytes.clear();
    output.read_until(0, &mut bytes).unwrap();
    assert_eq!(bytes.pop(), Some(0));
    (child, OsStr::from_bytes(&bytes).into())
}

#[test]
fn scratch_sweeps_killed_owners() {
    match std::env::var(ROLE).as_deref() {
        Ok("owner") => {
            let tree = scratch("gf2-owner\nname");
            fs::write(tree.join("payload"), b"live").unwrap();
            let mut out = io::stdout().lock();
            out.write_all(&[0]).unwrap();
            out.write_all(tree.as_os_str().as_bytes()).unwrap();
            out.write_all(&[0]).unwrap();
            out.flush().unwrap();
            io::stdin().read_to_end(&mut Vec::new()).unwrap();
        }
        Ok("sweep") => {
            let (mut live, live_path) = owner();
            for kill_group in [false, true] {
                let (mut victim, tree) = owner();
                symlink(&live_path, tree.join("symlink")).unwrap();
                if kill_group {
                    assert!(Command::new("kill")
                        .args(["-KILL", "--", &format!("-{}", victim.id())])
                        .status()
                        .unwrap()
                        .success());
                } else {
                    victim.kill().unwrap();
                }
                assert_eq!(victim.wait().unwrap().signal(), Some(9));
                assert!(tree.is_dir());
                let namespace = tree.parent().unwrap().parent().unwrap();
                let interrupted = namespace.join("run-interrupted");
                fs::create_dir(&interrupted).unwrap();
                let next = scratch_with("gf2-next", kill_group);
                assert!(!interrupted.try_exists().unwrap());
                if kill_group {
                    assert_eq!(next.parent().unwrap(), std::env::temp_dir());
                }
                assert!(!tree.parent().unwrap().try_exists().unwrap(), "{tree:?}");
                assert_eq!(fs::read(live_path.join("payload")).unwrap(), b"live");
            }
            drop(live.stdin.take());
            assert!(live.wait().unwrap().success());
            let _next = scratch("gf2-after-exit");
            assert!(!live_path.parent().unwrap().exists());
        }
        _ => {
            let base = tempfile::tempdir().unwrap();
            assert!(reexec("sweep")
                .env("TMPDIR", base.path())
                .status()
                .unwrap()
                .success());
        }
    }
}
