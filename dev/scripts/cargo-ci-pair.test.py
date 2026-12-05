#!/usr/bin/env python3
"""Dry-check the pair harness with real scratch worktrees and a stub CI command."""
import hashlib
import json
import os
from pathlib import Path
import select
import shutil
import signal
import subprocess
import tempfile
import time
import unittest


HARNESS = Path(__file__).with_name("cargo-ci-pair.sh")
STUB = r'''#!/usr/bin/env python3
import json, os, pathlib, signal, subprocess
if os.environ.get("CARGO_CI_STEPS") == "^$":
    raise SystemExit(0)
root = pathlib.Path.cwd()
target = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", root / "target"))
warm = (target / "cache").exists()
with open(os.environ["PAIR_TRACE"], "a") as trace:
    trace.write(json.dumps([root.joinpath("arm").read_text().strip(), "warm" if warm else "cold", str(root)]) + "\n")
target.mkdir(exist_ok=True)
(target / "cache").touch()
logs = target / "cargo-ci-logs"
logs.mkdir(exist_ok=True)
(logs / "step.log").write_text(os.environ.get("PAIR_MARK", "first"))
print(os.environ.get("PAIR_MARK", "first"), flush=True)
mode = os.environ.get("PAIR_MODE", "")
if mode in ("interrupt", "ignore_child", "ignore_descendant", "separate_group"):
    if mode != "interrupt":
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
    # The TERM-ignoring descendant outlives its parent until the test releases it.
    command = (["sh", "-c", 'until [ -e "$1" ]; do sleep 0.02; done', "release", os.environ["PAIR_RELEASE"]]
               if mode == "ignore_descendant" else ["sleep", "600"])
    restore = (lambda: signal.signal(signal.SIGTERM, signal.SIG_DFL)) if mode == "separate_group" else None
    child = subprocess.Popen(command, process_group=0 if mode == "separate_group" else None,
                             preexec_fn=restore)
    def stop(signum, frame):
        if mode == "interrupt":
            child.wait()
        pathlib.Path(os.environ["PAIR_STOPPED"]).write_text("stopped")
        raise SystemExit(128 + signum)
    if mode != "ignore_child":
        signal.signal(signal.SIGTERM, stop)
    with open(os.environ["PAIR_READY"], "w") as ready:
        ready.write(f"{os.getpid()} {child.pid}\n")
    signal.pause()
raise SystemExit(17 if os.environ.get("PAIR_MODE") == "fail" else 0)
'''


class PairTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="gf2-ci-pair-test-")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.repo = self.root / "repo"
        self.repo.mkdir()
        self.out = self.root / "out"
        self.trace = self.root / "trace"
        self.env = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull,
                        GIT_CONFIG_NOSYSTEM="1", PAIR_TRACE=str(self.trace),
                        CARGO_CI_PAIR_TERM_GRACE_SECONDS="3600")
        for name in ("GIT_DIR", "GIT_INDEX_FILE", "GIT_WORK_TREE"):
            self.env.pop(name, None)
        self.git("init", "-q")
        self.git("config", "user.name", "test")
        self.git("config", "user.email", "test@example.invalid")
        scripts = self.repo / "scripts"
        scripts.mkdir()
        (scripts / "cargo-ci.sh").write_text(STUB)
        (scripts / "cargo-ci.sh").chmod(0o755)
        self.commits = []
        for arm in ("before", "after"):
            (self.repo / "arm").write_text(arm)
            self.git("add", ".")
            self.git("commit", "-qm", arm)
            self.commits.append(self.git("rev-parse", "HEAD").strip())
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        (bin_dir / "cargo").write_text("#!/bin/sh\nprintf 'cargo-nextest stub\\n'\n")
        (bin_dir / "git").write_text(
            '#!/bin/bash\nif [[ ${PAIR_FAIL_CLEANUP:-} == 1 && "$*" == *"worktree remove"* ]]; then\n'
            '  echo "injected worktree removal failure" >&2\n  exit 90\nfi\n'
            f'exec "{shutil.which("git")}" "$@"\n')
        # A live session's process list outgrows a pipe buffer, so a reader that
        # stops at the first live process leaves ps writing to a closed pipe.
        # Each live listing is counted in $PAIR_PS_LOG.
        (bin_dir / "ps").write_text(
            f'#!/bin/sh\nout=$("{shutil.which("ps")}" "$@") || exit\nprintf \'%s\\n\' "$out"\n'
            'case $out in *[!Z[:space:]]*) echo live >>"${PAIR_PS_LOG:-/dev/null}"; '
            'yes S | head -n 100000 ;; esac\n')
        for path in bin_dir.iterdir():
            path.chmod(0o755)
        self.env["PATH"] = str(bin_dir) + os.pathsep + self.env["PATH"]

    def git(self, *args):
        return subprocess.check_output(["git", "-C", str(self.repo), *args],
                                       env=self.env, text=True)

    def command(self):
        return ["bash", str(HARNESS), str(self.out), *self.commits]

    def run_pair(self, **env):
        return subprocess.run(self.command(), cwd=self.repo, env=dict(self.env, **env),
                              capture_output=True, text=True)

    def assert_removed(self):
        trees = [line for line in self.git("worktree", "list", "--porcelain").splitlines()
                 if line.startswith("worktree ")]
        self.assertEqual(trees, [f"worktree {self.repo}"])

    def test_order_and_cache(self):
        result = self.run_pair()
        self.assertEqual(result.returncode, 0, result.stderr)
        trace = [json.loads(line) for line in self.trace.read_text().splitlines()]
        self.assertEqual([row[:2] for row in trace],
                         [[arm, phase] for arm in ("before", "after") for phase in ("cold", "warm")])
        self.assertEqual(trace[0][2], trace[1][2])
        self.assertEqual(trace[2][2], trace[3][2])
        self.assertNotEqual(trace[0][2], trace[2][2])
        self.assertEqual(len(list(self.out.rglob("*.out"))), 4)
        log = (self.out / "pair.log").read_text()
        self.assertIn(f"executable harness sha256={hashlib.sha256(HARNESS.read_bytes()).hexdigest()}", log)
        self.assertIn(f"executable cargo-ci-1 sha256={hashlib.sha256(STUB.encode()).hexdigest()}", log)
        self.assertIn("host kernel=", log)
        self.assertIn("affinity=", log)
        self.assertIn("configuration command=./scripts/cargo-ci.sh seed=none", log)
        self.assert_removed()

    def test_inherited_target_is_not_shared(self):
        shared = self.root / "shared-target"
        shared.mkdir()
        (shared / "foreign").write_text("untouched")
        result = self.run_pair(CARGO_TARGET_DIR=str(shared))
        self.assertEqual(result.returncode, 0, result.stderr)
        trace = [json.loads(line) for line in self.trace.read_text().splitlines()]
        self.assertEqual([row[:2] for row in trace],
                         [[arm, phase] for arm in ("before", "after") for phase in ("cold", "warm")])
        self.assertEqual(list(shared.iterdir()), [shared / "foreign"])
        self.assertEqual((shared / "foreign").read_text(), "untouched")
        self.assert_removed()

    def test_inherited_step_filter_cannot_skip_ci(self):
        result = self.run_pair(CARGO_CI_STEPS="^$")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(list(self.out.rglob("step.log"))), 4,
                         "inherited CARGO_CI_STEPS skipped CI steps")
        self.assert_removed()

    def test_separate_process_group(self):
        self.interruption(signal.SIGTERM, "separate_group")

    def test_failed_command_and_retry_evidence(self):
        self.assertNotEqual(self.run_pair(PAIR_MODE="fail", PAIR_MARK="failure evidence").returncode, 0)
        self.assert_removed()
        evidence = {path: path.read_bytes() for path in self.out.rglob("*")
                    if path.is_file() and path.name != "pair.log"}
        old_log = (self.out / "pair.log").read_bytes()
        self.assertEqual(len([path for path in evidence if path.suffix == ".out"]), 4)
        self.assertEqual(self.run_pair(PAIR_MARK="retry evidence").returncode, 0)
        for path, data in evidence.items():
            self.assertEqual(path.read_bytes(), data, f"retry replaced {path}")
        self.assertTrue((self.out / "pair.log").read_bytes().startswith(old_log))
        self.assertEqual(len(list(self.out.rglob("*.out"))), 8)
        self.assert_removed()

    def test_failed_cleanup(self):
        self.assertNotEqual(self.run_pair(PAIR_FAIL_CLEANUP="1").returncode, 0,
                            "cleanup failure must fail the queue command")
        self.assertIn("worktree remove failed", (self.out / "pair.log").read_text())

    def test_sigterm(self):
        self.interruption(signal.SIGTERM)

    def test_sigint(self):
        self.interruption(signal.SIGINT)

    def test_term_ignoring_child(self):
        self.interruption(signal.SIGTERM, "ignore_child")

    def test_term_ignoring_descendant(self):
        self.interruption(signal.SIGTERM, "ignore_descendant")

    def interruption(self, signum, mode="interrupt"):
        """The grace outlasts the test except for a TERM-ignoring CI command,
        whose session only the KILL after the grace ends."""
        ready = self.root / "ready"
        stopped = self.root / "stopped"
        release = self.root / "release"
        ps_log = self.root / "ps.log"
        grace = "0.1" if mode == "ignore_child" else self.env["CARGO_CI_PAIR_TERM_GRACE_SECONDS"]
        os.mkfifo(ready)
        fd = os.open(ready, os.O_RDWR | os.O_NONBLOCK)
        self.addCleanup(os.close, fd)
        process = subprocess.Popen(self.command(), cwd=self.repo, start_new_session=True,
                                   env=dict(self.env, PAIR_MODE=mode, PAIR_READY=str(ready),
                                            PAIR_STOPPED=str(stopped), PAIR_RELEASE=str(release),
                                            PAIR_PS_LOG=str(ps_log),
                                            CARGO_CI_PAIR_TERM_GRACE_SECONDS=grace),
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        unrelated = subprocess.Popen(["sleep", "600"])
        pids = []
        try:
            # The stub reports its PIDs or the harness exits; cargo-ci bounds the step.
            while not select.select([fd], [], [], 0.05)[0]:
                self.assertIsNone(process.poll(), "the harness exited before the stub started")
            pids = [int(pid) for pid in os.read(fd, 1024).split()]
            process.send_signal(signum)
            if mode == "ignore_descendant":
                # The grace holds while a descendant lives on after the CI command stopped.
                while not stopped.exists():
                    self.assertIsNone(process.poll(), "the harness exited before the CI command stopped")
                    time.sleep(0.02)
                # A second live listing means the grace outlived its first check.
                while not ps_log.exists() or len(ps_log.read_text().split()) < 2:
                    self.assertIsNone(process.poll(), "the grace ended with a live descendant")
                    time.sleep(0.02)
                self.assertIsNone(process.poll(), "the grace ended with a live descendant")
                self.assertNotEqual(Path(f"/proc/{pids[1]}/stat").read_text().split(") ", 1)[1].split()[0],
                                    "Z", "the descendant ended before its release")
                release.touch()
            # Every other process exits on TERM, so the harness ends before the grace.
            process.communicate()
            self.assertIn(f"end status={128 + signum}", (self.out / "pair.log").read_text())
            self.assertEqual(process.returncode, 128 + signum)
            if mode != "ignore_child":
                self.assertTrue(stopped.exists(), "CI command did not handle TERM")
            self.assertIsNone(unrelated.poll(), "cleanup signalled an unrelated process")
            for pid in pids:
                stat = Path(f"/proc/{pid}/stat")
                if stat.exists():
                    self.assertEqual(stat.read_text().split(") ", 1)[1].split()[0], "Z",
                                     f"process {pid} survived cleanup")
            self.assert_removed()
            self.assertIn("first", next(self.out.rglob("*.out")).read_text())
            self.assertTrue(list(self.out.rglob("step.log")), "interrupted step log lost")
        finally:
            unrelated.terminate()
            unrelated.wait()
            for pid in pids:
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            if process.poll() is None:
                os.killpg(process.pid, signal.SIGKILL)
            process.communicate()


if __name__ == "__main__":
    unittest.main()
