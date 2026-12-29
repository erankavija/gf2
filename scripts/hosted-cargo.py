"""Monitor a Cargo subcommand or, after --, a script that invokes Cargo."""

from contextlib import suppress
import os
from pathlib import Path
import signal
import subprocess
import sys
import time


def sample():
    with suppress(OSError):
        print(time.strftime("%T UTC", time.gmtime()), flush=True)
    for command in (["free", "-m"], ["df", "-h", "."]):
        with suppress(OSError, subprocess.TimeoutExpired):
            subprocess.run(command, timeout=5, check=False)

    counters = [Path("/proc/pressure/memory")]
    with suppress(OSError):
        for line in Path("/proc/self/cgroup").read_text(errors="replace").splitlines():
            if line.startswith("0::"):
                group = Path("/sys/fs/cgroup") / line[3:].lstrip("/")
                counters.extend(group / f"memory.{key}" for key in ("current", "peak", "max", "events"))
    for counter in counters:
        with suppress(OSError):
            print(f"{counter}: {counter.read_text(errors='replace').strip()}", flush=True)


def main():
    jobs = "2"
    with suppress(OSError):
        print(f"CPUs available: {len(os.sched_getaffinity(0))}, CARGO_BUILD_JOBS={jobs}", flush=True)

    # The CI script and its nested Cargo must receive cancellation together.
    nested = sys.argv[1:2] == ["--"]
    command = sys.argv[2:] if nested else ["cargo", *sys.argv[1:]]
    build = None
    cancelled = None

    def forward(signum, _frame):
        nonlocal cancelled
        cancelled = signum
        if build is not None:
            if nested:
                with suppress(ProcessLookupError):
                    os.killpg(build.pid, signum)
            else:
                build.send_signal(signum)

    for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, forward)

    env = dict(os.environ, CARGO_BUILD_JOBS=jobs)
    with subprocess.Popen(command, env=env, start_new_session=nested) as build:
        if cancelled:
            forward(cancelled, None)
        while True:
            sample()
            try:
                status = build.wait(timeout=60)
                break
            except subprocess.TimeoutExpired:
                continue
        if not cancelled:
            sample()
    if cancelled:
        return 128 + cancelled
    return status if status >= 0 else 128 - status


if __name__ == "__main__":
    sys.exit(main())
