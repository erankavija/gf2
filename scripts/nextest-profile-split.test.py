#!/usr/bin/env python3
"""Exercise the fast-tier reporting/termination split with a release sleeper.

Timing settings come from both production configurations; unrelated package
filters and device wrappers are excluded from the dependency-free fixture.
The fixture uses a private host-shim pool, so its intentional timeout cannot
lose a token belonging to another build.
"""

import concurrent.futures
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import tempfile
import tomllib


def scalar(value):
    if isinstance(value, dict):
        return "{ " + ", ".join(f"{k} = {scalar(v)}" for k, v in value.items()) + " }"
    return json.dumps(value)


def timing_config(source):
    profiles = tomllib.loads(source.read_text())["profile"]
    ci, budget = profiles["ci"], profiles["budget"]
    assert ci["slow-timeout"] == {"period": "15s"}, source
    assert budget["inherits"] == "ci", source
    assert budget["slow-timeout"] == {"period": "15s", "terminate-after": 1}, source
    assert budget["global-timeout"] == "60s", source
    assert "global-timeout" not in ci, source
    assert "ci-busy" not in profiles, source
    ci_overrides = {o["filter"]: o["slow-timeout"] for o in ci.get("overrides", []) if "slow-timeout" in o}
    budget_overrides = {o["filter"]: o["slow-timeout"] for o in budget.get("overrides", []) if "slow-timeout" in o}
    assert ci_overrides.keys() == budget_overrides.keys(), source
    for filter_, timeout in ci_overrides.items():
        assert "terminate-after" not in timeout, (source, filter_)
        assert budget_overrides[filter_] == dict(timeout, **{"terminate-after": 1}), (source, filter_)
    lines = []
    for name in ("default", "ci", "budget"):
        lines.append(f"[profile.{name}]")
        for key, value in profiles[name].items():
            if key in ("inherits", "slow-timeout", "global-timeout", "fail-fast"):
                lines.append(f"{key} = {scalar(value)}")
    return "\n".join(lines) + "\n"


def run(command, directory, env):
    result = subprocess.run(command, cwd=directory, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    return result.returncode, result.stdout


def main():
    root = Path(__file__).resolve().parent.parent
    sources = [root / ".config/nextest.toml", root / "crates/gf2-kernels-hip/.config/nextest.toml"]
    configs = [timing_config(source) for source in sources]
    with tempfile.TemporaryDirectory(prefix="gf2-profile-split-") as tmp:
        scratch = Path(tmp)
        (scratch / "src").mkdir()
        (scratch / "Cargo.toml").write_text('[package]\nname="nextest-profile-probe"\nversion="0.0.0"\nedition="2021"\n[workspace]\n')
        (scratch / "src/lib.rs").write_text('#[test]\nfn sleeps_past_fast_budget() { std::thread::sleep(std::time::Duration::from_secs(16)); }\n')
        (scratch / "pool.conf").write_text("TOKENS=4\n")
        env = dict(os.environ, CARGO_POOL_DIR=str(scratch / "pool"), CARGO_POOL_CONF=str(scratch / "pool.conf"), CARGO_TARGET_DIR=str(scratch / "target"))
        for key in ("CARGO_POOL", "MAKEFLAGS", "CARGO_MAKEFLAGS", "CARGO_BUILD_RUSTC_WRAPPER", "RUSTC_WRAPPER", "CARGO_CI_BUDGET"):
            env.pop(key, None)
        try:
            paths = []
            for index, config in enumerate(configs):
                path = scratch / f"nextest-{index}.toml"
                path.write_text(config)
                paths.append(path)
            command = ["cargo", "nextest", "run", "--release", "--offline", "--color", "never", "--user-config-file", "none"]
            rc, output = run(command + ["--config-file", str(paths[0]), "--profile", "ci", "--no-run"], scratch, env)
            assert rc == 0, output
            # At most two Cargo commands run together, leaving one host worker
            # available while retaining the real 15 s limit in each check.
            with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
                pending = [(source, profile, pool.submit(run, command + ["--config-file", str(path), "--profile", profile], scratch, env))
                           for source, path in zip(sources, paths) for profile in ("ci", "budget")]
                for source, profile, future in pending:
                    rc, output = future.result()
                    if profile == "ci":
                        assert rc == 0 and "SLOW" in output and "1 passed" in output and "TIMEOUT" not in output, output
                    else:
                        assert rc != 0 and "TIMEOUT" in output and "1 timed out" in output, output
                    print(f"{source.relative_to(root)}: {profile} {'reports and passes' if profile == 'ci' else 'terminates'} the sleeper")
        finally:
            # Only a shim-created daemon in this fresh scratch directory is ours.
            log = scratch / "pool/log"
            if log.exists():
                for pid in set(re.findall(r"daemon (\d+) start", log.read_text())):
                    try:
                        os.kill(int(pid), signal.SIGTERM)
                    except ProcessLookupError:
                        pass
    print("nextest-profile-split: all checks passed")


if __name__ == "__main__":
    main()
