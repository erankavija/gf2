#!/usr/bin/env python3
"""Projects the step logs of dvb-t2-r12-diagnosis.sh into Markdown tables.

Usage: dvb-t2-r12-tables.py [LOG_DIR]

LOG_DIR defaults to target/aff3ct-ldpc-gaps/dvb-t2-r12-diagnosis of the
repository holding this script. Each table row names the log line it comes
from. Frame error rates carry their 95% Wilson score interval from the Rust
diagnostic output. FAIL records summarize per step and Eb/N0.
"""

import collections
import json
import pathlib
import re
import statistics
import subprocess
import sys


def fields(line):
    return dict(re.findall(r"(\S+?)=(\{[^}]*\}|\[[^\]]*\]|\S+)", line))


def short(command):
    return re.sub(r"/\S*/", "", command)


def annotate_legacy_rows(path, numbered_rows, annotator):
    if not numbered_rows:
        return {}
    if not annotator.is_file():
        number, _ = numbered_rows[0]
        raise SystemExit(
            f"{path}:{number}: cannot annotate legacy AFF3CT row; build the Rust "
            "annotator with: cargo build --release -p aff3ct-ldpc-gaps "
            "--bin dvb_t2_aff3ct_point"
        )

    try:
        result = subprocess.run(
            [str(annotator)],
            input="\n".join(line for _, line in numbered_rows) + "\n",
            capture_output=True,
            check=False,
            text=True,
        )
    except OSError as error:
        number, _ = numbered_rows[0]
        raise SystemExit(f"{path}:{number}: cannot run Rust AFF3CT annotator: {error}")

    if result.returncode:
        number, _ = numbered_rows[0]
        message = result.stderr.strip() or f"exited with status {result.returncode}"
        raise SystemExit(f"{path}:{number}: Rust AFF3CT annotator failed: {message}")

    annotated = result.stdout.splitlines()
    if len(annotated) != len(numbered_rows):
        number, _ = numbered_rows[0]
        raise SystemExit(
            f"{path}:{number}: Rust AFF3CT annotator returned {len(annotated)} rows "
            f"for {len(numbered_rows)} input rows"
        )

    converted = {}
    for (number, _), line in zip(numbered_rows, annotated):
        if "fer_wilson95" not in fields(line):
            raise SystemExit(
                f"{path}:{number}: Rust AFF3CT annotator did not add fer_wilson95"
            )
        converted[number] = line
    return converted


def project(path, annotator):
    step = path.stem
    print(f"\n## {step}\n")
    lines = path.read_text().splitlines()
    for line in lines:
        if line.startswith(("STEP", "EXECUTABLE", "INPUT", "END")):
            print(f"- `{short(line)}`")
    legacy_rows, command = [], None
    for number, line in enumerate(lines, 1):
        if line.startswith("COMMAND"):
            command = short(line[len("COMMAND ") :])
        elif "||" in line and command and "aff3ct" in command:
            if "fer_wilson95" not in fields(line):
                legacy_rows.append((number, line))
    converted_rows = annotate_legacy_rows(path, legacy_rows, annotator)

    rows, failures, command = [], collections.defaultdict(list), None
    for number, line in enumerate(lines, 1):
        if line.startswith("COMMAND"):
            command = short(line[len("COMMAND ") :])
        elif line.startswith("POINT"):
            f = fields(line)
            low, high = f["fer_wilson95"].strip("[]").split(",")
            extra = ""
            if "mean_beliefs_saturated" in f:
                extra = f"clipped {f['mean_channel_clipped']}, saturated {f['mean_beliefs_saturated']}"
            rows.append((number, "gf2", f["ebn0"], f["decoder"], f["frames"], f["errors"],
                         f["fer"], f"[{low}, {high}]", f["undetected"], f["mean_iterations"], extra))
        elif "||" in line and command and "aff3ct" in command:
            line = converted_rows.get(number, line)
            cells = [c.strip() for c in line.replace("||", "|").split("|")]
            ebn0, frames, errors = cells[1], int(cells[2]), int(cells[4])
            interval = fields(line).get("fer_wilson95")
            low, high = (
                float(value)
                for value in interval.strip("[]").split(",")
            )
            seed = re.search(r"--sim-seed (\S+)", command).group(1)
            decoder = " ".join(re.findall(r"(?:--enc-type|-D|--dec-implem|--dec-norm|-i) \S+", command))
            rows.append((number, "AFF3CT", ebn0, decoder, frames, errors, f"{errors / frames:.3e}",
                         f"[{low:.3e}, {high:.3e}]", "", "", f"seed {seed}"))
        elif line.startswith("FAIL"):
            failures[fields(line)["ebn0"]].append(fields(line))
    if rows:
        print("\n| line | side | Eb/N0 | decoder | frames | FE | FER | 95% Wilson | undetected | mean it. | notes |")
        print("|---|---|---|---|---|---|---|---|---|---|---|")
        for row in rows:
            print("| " + " | ".join(str(c) for c in row) + " |")
    for ebn0, fs in sorted(failures.items()):
        n = len(fs)
        degrees = collections.Counter()
        for f in fs:
            for d, c in re.findall(r"(\d+): (\d+)", f["wrong_by_degree"]):
                degrees[int(d)] += int(c)
        cap = {f["iterations"] for f in fs}
        print(f"\nFAIL records at {ebn0} dB: {n} lost ({fs[0]['decoder']}); "
              f"syndrome passed {sum(f['syndrome_passed'] == 'true' for f in fs)}; "
              f"terminal iteration counts {sorted(cap, key=int)}; "
              f"syndrome weight median {statistics.median(int(f['syndrome_weight']) for f in fs)}, "
              f"max {max(int(f['syndrome_weight']) for f in fs)}; "
              f"wrong info bits median {statistics.median(int(f['wrong_info']) for f in fs)}, "
              f"max {max(int(f['wrong_info']) for f in fs)}; "
              f"wrong bits by column degree {dict(sorted(degrees.items()))}")
        if "frame_scale" in fs[0]:
            print(f"frame scales {sorted({f['frame_scale'] for f in fs})}; channel clipped median "
                  f"{statistics.median(int(f['channel_clipped']) for f in fs)}; beliefs saturated median "
                  f"{statistics.median(int(f['beliefs_saturated']) for f in fs)}")
        rechecks = [k for k in fs[0] if k.startswith("recheck[")]
        print("\n| recheck | recovered |\n|---|---|")
        for key in rechecks:
            print(f"| `{key[8:-1]}` | {sum(f[key].startswith('ok') for f in fs)}/{n} |")


def main():
    here = pathlib.Path(__file__).resolve().parent
    repo = subprocess.run(["git", "-C", str(here), "rev-parse", "--show-toplevel"],
                          check=True, capture_output=True, text=True).stdout.strip()
    # The diagnosis script builds the annotator into Cargo's target directory,
    # which a configured `build.target-dir` or CARGO_TARGET_DIR may move.
    metadata = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--no-deps", "--offline"],
        cwd=repo, check=True, capture_output=True, text=True).stdout
    annotator = pathlib.Path(json.loads(metadata)["target_directory"]) / "release/dvb_t2_aff3ct_point"
    if len(sys.argv) > 1:
        root = pathlib.Path(sys.argv[1])
    else:
        root = pathlib.Path(repo) / "target/aff3ct-ldpc-gaps/dvb-t2-r12-diagnosis"
    for path in sorted(root.glob("*.log")):
        project(path, annotator)


if __name__ == "__main__":
    main()
