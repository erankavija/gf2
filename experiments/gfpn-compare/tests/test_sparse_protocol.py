from __future__ import annotations

import json
import os
import shutil
import struct
import subprocess
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
EXT = HERE.parent / "ext"
CXX = os.environ.get("CXX", "c++")
ORDER = 8
LIBRARIES = "-llinbox -lfflas -lffpack -lgivaro -lopenblas -lgmpxx -lgmp -lpthread -lntl".split()


def has_libraries():
    return shutil.which(CXX) and shutil.which("pkg-config") and subprocess.run(
        ["pkg-config", "--exists", "linbox", "fflas-ffpack", "givaro"]).returncode == 0


def pack(values):
    return b"".join(struct.pack("<Q", value) for value in values)


def write_csr(path, name, columns):
    (path / f"{name}.offsets.bin").write_bytes(pack(range(ORDER + 1)))
    (path / f"{name}.cols.bin").write_bytes(pack(columns))
    (path / f"{name}.vals.bin").write_bytes(pack((1, 0) * ORDER))


def write_fixture(path, cell, operation, p):
    """A is a cyclic row shift. Returns the expected output files."""
    path.mkdir()
    (path / "fixture.json").write_text(json.dumps({
        "cell": cell, "field": {"p": p, "degree": 2, "modulus": [1, 0, 1] if p == 7 else [1, 1, 1]},
        "operands": [{"rows": ORDER, "cols": ORDER}],
    }))
    write_csr(path, "A", [(row + 1) % ORDER for row in range(ORDER)])
    if operation == "sparse-matmul":
        write_csr(path, "B", range(ORDER))
        return {f"C.{part}.bin": (path / f"A.{part}.bin").read_bytes() for part in ("offsets", "cols", "vals")}
    width, operand, output = (1, "b.bin", "y.bin") if operation == "sparse-matvec" else (16, "B.bin", "C.bin")
    rows = [pack((3 * row + 2 * j + c) % p for j in range(width) for c in (0, 1)) for row in range(ORDER)]
    (path / operand).write_bytes(b"".join(rows))
    return {output: b"".join(rows[1:] + rows[:1])}


class SparseProtocolTests(unittest.TestCase):
    @unittest.skipUnless(shutil.which(CXX), "needs a C++ compiler")
    def test_first_call_is_separate_for_forward_sparse_only(self):
        with tempfile.TemporaryDirectory() as directory:
            binary = Path(directory) / "sparse_protocol"
            subprocess.run([CXX, "-std=c++17", "-UNDEBUG", HERE / "sparse_protocol.cpp", "-o", binary], check=True)
            subprocess.run([binary], check=True)

    @unittest.skipUnless(has_libraries(), "needs LinBox, FFLAS and Givaro")
    def test_every_client_separates_its_first_call(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            clock = root / "clock.o"
            subprocess.run([os.environ.get("CC", "cc"), "-std=gnu11", "-c", HERE / "clock.c", "-o", clock], check=True)
            builds = [subprocess.Popen(
                [CXX, "-std=c++17", "-O1", "-Wno-cpp", "-fopenmp", "-DDISABLE_COMMENTATOR", *flags,
                 EXT / f"{library}_sparse_arm.cpp", clock, "-Wl,--wrap=clock_gettime", *LIBRARIES,
                 "-o", root / f"{library}-{entry}"])
                for library in ("linbox", "fflas")
                for entry, flags in (("serial", []), ("parallel", ["-DGFPN_PARALLEL_ENTRY"]))]
            self.assertEqual([build.wait() for build in builds], [0] * len(builds))
            for operation in ("sparse-matvec", "sparse-matmat", "sparse-matmul"):
                for p in (7, 2):
                    cell = f"{p}^2/{operation}/n{ORDER}-w1"
                    fixture = root / f"{operation}-{p}"
                    expected = write_fixture(fixture, cell, operation, p)
                    for library, representations in (
                            ("linbox", ("gfq32", "gfq64", "extension") if p == 7 else ("ntl-gf2e",)),
                            ("fflas", ("gfq32", "gfq64") if p == 7 else ())):
                        for entry in ("serial", "parallel"):
                            if operation == "sparse-matmul" and (library, entry) != ("linbox", "serial"):
                                continue
                            for representation in representations:
                                for floor in (0, 100):
                                    with self.subTest(cell=cell, client=f"{library}-{entry}",
                                                      representation=representation, floor=floor):
                                        self.check(root / f"{library}-{entry}", cell, fixture, representation,
                                                   floor, expected, operation != "sparse-matmul")

    def check(self, client, cell, fixture, representation, floor, expected, forward):
        out = fixture / f"{client.name}-{representation}-{floor}"
        run = subprocess.run(
            [client, "--cell", cell, "--fixture", fixture, "--out", out, "--repr", representation,
             "--workers", "2" if client.name.endswith("parallel") else "1", "--min-sample-ms", str(floor)],
            text=True, capture_output=True, check=True)
        reply = json.loads(run.stdout)
        steady = forward and floor > 0
        self.assertEqual((reply["calls"], reply["total_ns"]), (2, 120_000_000) if steady else (1, 150_000_000))
        self.assertEqual(reply.get("cold_ns"), 150_000_000 if forward else None)
        self.assertEqual(reply.get("cold_scope"), "compressed-rows" if forward else None)
        self.assertIn(f"timed calls {3 if steady else 1}\n", run.stderr)
        self.assertEqual({file.name: file.read_bytes() for file in out.iterdir()}, expected)


if __name__ == "__main__":
    unittest.main()
