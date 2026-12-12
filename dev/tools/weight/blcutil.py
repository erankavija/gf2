"""Build and serve the external blcutil 1.1a CPU benchmark for @/issue/3378e9fc."""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

from references import digest


ARCHIVE_SHA256 = "9b012746f7810e3411ccb4db0881ca7aacb949b75f0bc52901dc7dba5d3bd685"
ROUTES = {
    "gpr": ("gpr", (), ()),
    "xmmpop": ("xmmpop", ("__POPCNT__",), ("-mno-avx",)),
    "ymmpop": ("ymmpop", ("__AVX__", "__POPCNT__"), ("-mno-avx2",)),
    "sse": ("sse", ("__SSSE3__",), ("-mno-avx",)),
    "avx": ("sse", ("__AVX__", "__SSSE3__"), ("-mno-avx2",)),
    "avx2": ("avx2", ("__AVX2__",), ()),
}


def build(archive, output):
    if digest(archive) != ARCHIVE_SHA256:
        raise ValueError("unexpected blcutil archive SHA-256")
    gcc = os.environ.get("CC", "gcc")
    flags = ["-O3", "-march=native", "-fopenmp", "-std=c11",
             "-falign-functions=1", "-falign-labels=1", "-falign-loops=16"]
    defines = subprocess.check_output(
        [gcc, *flags, "-dM", "-E", "-x", "c", "-"], input="", text=True
    )
    available = {line.split()[1] for line in defines.splitlines()}
    if "__x86_64__" not in available:
        raise ValueError("blcutil CPU variants require x86-64")

    adapter = Path(__file__).with_suffix(".c").resolve()
    root = Path(subprocess.check_output(
        ["git", "-C", adapter.parent, "rev-parse", "--show-toplevel"], text=True
    ).strip())
    output = output.resolve()
    if output.is_relative_to(root):
        raise ValueError("build external blcutil outside the checkout")
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output) as temp:
        temp = Path(temp)
        subprocess.run(["7z", "x", f"-o{temp}", archive.resolve()], check=True,
                       stdout=subprocess.DEVNULL)
        upstream = temp / "blcutil_1.1a"
        header = (upstream / "project.h").read_text()
        header = re.sub(r'^#include [<"](?:windows.h|process.h|intrin.h|resource.h)[>"]\n',
                        "", header, flags=re.MULTILINE)
        (temp / "project.h").write_text("#include <immintrin.h>\ntypedef void *HANDLE;\n" + header)
        source = (upstream / "blcutil.c").read_text()
        functions = []
        for name in ("generatecodeword", "weightDistributionCore"):
            start = re.search(rf"^static .*{name} \(", source, re.MULTILINE).start()
            end = source.index("\n//----------------------------------------------------------------------------", start)
            functions.append(source[start:end])
        (temp / "blcutil-core.h").write_text("\n".join(functions))
        for isa, (backend, required, isa_flags) in ROUTES.items():
            if set(required) <= available:
                executable = output / f"blcutil-{isa}"
                subprocess.run([
                    gcc, *flags, *isa_flags, "-DMAXBITS=256", f"-D{isa.upper()}_BUILD",
                    f'-DBLC_POPCOUNT="extendedInteger/popcnt_{backend}.c"',
                    "-I", temp, "-I", upstream, adapter, "-o", executable,
                ], check=True)
                print(executable)


def run(executable, lookup0, lookup1, threads):
    unoptimized = lookup0 == lookup1 == 0
    if not 1 <= threads <= 2**31 - 1:
        raise ValueError("thread count must be a positive native int")
    if unoptimized and threads != 1:
        raise ValueError("unoptimized enumeration requires one thread")
    if not unoptimized and not (3 <= lookup0 <= 16 and 0 <= lookup1 <= 16
                                and lookup0 + lookup1 <= 30):
        raise ValueError("lookup bits must be 3..16 and 0..16 with sum <= 30, or both zero")
    executable = executable.resolve()
    with subprocess.Popen(
        [executable, str(lookup0), str(lookup1), str(threads)],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
    ) as child:
        compiler = child.stdout.readline().strip()
        if not compiler:
            raise RuntimeError("blcutil worker failed to start")
        print(json.dumps(dict(
            name="blcutil", version="1.1a", compiler=compiler, isa=executable.name,
            lookup=[lookup0, lookup1], threads=threads, executable=str(executable),
            sha256=digest(executable), source_sha256=ARCHIVE_SHA256,
        )), flush=True)
        for line in sys.stdin:
            request = json.loads(line)
            case, batch = request["fixture"], request["batch"]
            rows, length = case["rows"], case["n"]
            if case["q"] != 2 or not (type(batch) is int and 1 <= batch <= 2**31 - 1):
                raise ValueError("expected binary weights and a positive batch count")
            if not (0 <= length <= 256 and lookup0 + lookup1 <= len(rows) <= 63):
                raise ValueError("generator dimensions and lookup split are incompatible")
            if any(len(row) != length for row in rows):
                raise ValueError("generator rows must have the code length")
            print(batch, length, len(rows), *(x for row in rows for x in row),
                  file=child.stdin, flush=True)
            result = json.loads(child.stdout.readline())
            if (result["bins"] != case["weights"]
                    or any(type(count) is not int for count in result["bins"])):
                raise ValueError(f"blcutil mismatch for n={length} seed={case['seed']}")
            print(json.dumps(result), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    build_parser = commands.add_parser("build")
    build_parser.add_argument("archive", type=Path)
    build_parser.add_argument("output", type=Path)
    run_parser = commands.add_parser("run")
    run_parser.add_argument("executable", type=Path)
    run_parser.add_argument("--lookup", type=int, nargs=2, metavar=("LOW", "MID"), required=True)
    run_parser.add_argument("--threads", type=int, default=1)
    args = parser.parse_args()
    if args.action == "build":
        build(args.archive, args.output)
    else:
        run(args.executable, *args.lookup, args.threads)
