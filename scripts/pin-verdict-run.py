#!/usr/bin/env python3
"""Pins the commit of the latest gate run after tracker-env evaluates it."""

import sys

from landing_gates import (
    GitError,
    JitError,
    JitUnavailable,
    executing_run,
    jit,
    parse_gate_key,
    parse_gate_run,
    pin_verdict_commit,
)


def main(executable, issue_ref, gate_key):
    gate = parse_gate_run(jit("gate", "status", issue_ref, gate_key, executable=executable))
    if not gate.recorded:
        return
    executed = executing_run(parse_gate_key(gate_key), gate.fields, executable=executable)
    commit = (executed or {}).get("commit")
    if commit:
        issue = jit("issue", "show", issue_ref, executable=executable)
        pin_verdict_commit(issue["id"], commit)


if __name__ == "__main__":
    try:
        main(*sys.argv[1:])
    except (GitError, JitError, JitUnavailable) as err:
        print(f"tracker-env: {err}", file=sys.stderr)
        sys.exit(1)
