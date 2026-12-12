"""Run a binary fixture indication under the GPU lock, passing the full worker command."""

import json
import subprocess
import sys

from fixtures import SEEDS, WORKLOADS, fixture
from references import digest


def check(command):
    lengths, rank = WORKLOADS[2]
    cases = [fixture(2, n, rank, seed) for n in lengths for seed in SEEDS]
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as worker:
        info = json.loads(worker.stdout.readline())
        if info["sha256"] != digest(command[0]):
            raise ValueError("unexpected worker executable")
        for case in cases:
            print(json.dumps(dict(fixture=case, batch=2)), file=worker.stdin, flush=True)
            result = json.loads(worker.stdout.readline())
            if (result["bins"] != case["weights"] or type(result["ns"]) is not int
                    or any(type(x) is not int for x in result["bins"])):
                raise ValueError(f"mismatch at n={case['n']}, seed={case['seed']}")
    if worker.returncode:
        raise SystemExit(worker.returncode)
    print(f"indication verified {len(cases)} binary matrices on {info['device']}")


if __name__ == "__main__":
    check(sys.argv[1:])
