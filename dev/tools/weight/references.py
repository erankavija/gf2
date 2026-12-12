"""Resident exact weight benchmarks. See README.md for the line protocol."""

import argparse
from contextlib import ExitStack
import hashlib
import json
import operator
import os
from pathlib import Path
import subprocess
import sys
import time

from fixtures import WORKLOADS


def runner(operation="weights", fields=WORKLOADS):
    return {"operation": operation, "q": list(fields)}


RUNNERS = {
    "pylinear-weights": runner(),
    "pylinear-dual": runner("dual"),
    "sage-binary": runner(fields=[2]),
    "sage-native": runner(fields=[2]),
    "sage-gap": runner(),
    "gap": runner(),
    "guava": runner(),
    "guava-matrix": runner("dual"),
    "guava-sum": runner("dual", [2, 3, 4]),
    "flint": runner("dual"),
    "flint-horner": runner("dual"),
    "flint-divconquer": runner("dual"),
    "flint-multi-mod": runner("dual"),
    "ntl": runner("dual"),
    "leon-binary": runner(fields=[2]),
}
# wtdist's -pf bound is q**factor <= 0x7fff. Its field tables omit GF(9).
for factor in range(1, 0x7fff.bit_length()):
    RUNNERS[f"leon-{factor}"] = runner(fields=[q for q in (2, 3, 4, 5) if q**factor <= 0x7fff])


def digest(path):
    with open(path, "rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def measure(prepare, operation, batch, unpack=lambda a: a):
    """Retain every output until validation so identity reuse is detectable."""
    inputs = [prepare() for _ in range(batch)]
    start = time.perf_counter_ns()
    answers = [operation(x) for x in inputs]
    ns = time.perf_counter_ns() - start
    if len({id(x) for x in answers}) != batch:
        raise ValueError("cached result")
    bins = None
    for answer in answers:
        try:
            values = [operator.index(v) for v in unpack(answer)]
        except TypeError as error:
            raise ValueError("noninteger result") from error
        if bins is not None and values != bins:
            raise ValueError("inconsistent batch")
        bins = values
    return dict(ns=ns, bins=bins)


def pylinear(name):
    import pylinearcode as plc

    def execute(case, batch):
        q, n = case["q"], case["n"]
        if name == "pylinear-weights":
            field = plc.GF(q, modulus={4: [1, 1, 1], 9: [1, 0, 1]}.get(q))
            def calculate(rows):
                return list(plc.LinearCode(field, rows).weight_distribution().values())
            return measure(lambda: [r[:] for r in case["rows"]], calculate, batch)

        def transform(counts):
            total = sum(counts.values())
            rank = 0
            while total > 1:
                total //= q
                rank += 1
            return list(plc.macwilliams_transform(
                counts, q=q, length=n, dimension=rank).values())

        sparse = {i: x for i, x in enumerate(case["weights"]) if x}
        return measure(sparse.copy, transform, batch)

    source = Path(plc.__file__).parent
    modules = {str(p): digest(p) for p in source.glob("*.py")}
    version = subprocess.check_output(["git", "-C", source, "rev-parse", "HEAD"], text=True)
    return Path(sys.executable), version.strip(), modules, execute


def sage(name):
    from sage.all import GF, LinearCode, matrix
    from sage.coding import binary_code, linear_code
    from sage.version import version

    meta = {"Sage": version}
    sources = [linear_code.__file__]
    if name in ("sage-native", "sage-binary"):
        sources.append(binary_code.__file__)
    else:
        from sage.libs.gap.libgap import libgap

        meta["GAP"] = libgap.eval("GAPInfo.Version").sage()
        sources.append(libgap.eval('Filename(DirectoriesLibrary("lib"),"listcoef.gi")').sage())
        if name.startswith("guava"):
            if not libgap.LoadPackage("guava").sage():
                raise RuntimeError("GUAVA unavailable")
            meta["GUAVA"] = libgap.eval('PackageInfo("guava")[1].Version').sage()
            package = libgap.eval('PackageInfo("guava")[1].InstallationPath').sage()
            sources.extend((Path(package) / "lib").glob("*.gi"))
        for line in Path("/proc/self/maps").read_text().splitlines():
            if "/libgap.so" in line:
                sources.append(line.split()[-1])
                break

    if name == "gap":
        call = libgap.eval("""function(m,F)
            return DistancesDistributionMatFFEVecFFE(BaseMat(m), F,
                ListWithIdenticalEntries(Length(m[1]),Zero(F)));
            end""")
    elif name == "guava":
        call = libgap.eval("""function(m,F) local c;
            c:=GeneratorMatCode(m,F);
            if HasWeightDistribution(c) then Error("cached result"); fi;
            return WeightDistribution(c); end""")
    elif name == "guava-matrix":
        call = libgap.eval("""function(w,q)
            return KrawtchoukMat(Length(w)-1,q)*w/Sum(w); end""")
    elif name == "guava-sum":
        call = libgap.eval("""function(w,q) local n,indices;
            n:=Length(w)-1;
            indices:=Filtered([0..n],j->w[j+1]<>0);
            return List([0..n],i->Sum(indices,j->w[j+1]*Krawtchouk(i,j,n,q)))/Sum(w);
            end""")

    def execute(case, batch):
        q = case["q"]
        if RUNNERS[name]["operation"] == "dual":
            order = libgap(q)
            return measure(lambda: libgap(case["weights"]), lambda w: call(w, order),
                           batch, lambda v: v.sage())

        field = GF(q, "a")
        p = int(field.characteristic())
        root = field.zero()
        if q in (4, 9):
            root = next(x for x in field if x*x == (x+1 if q == 4 else field(2)))
        alphabet = [i % p + (i // p) * root for i in range(q)]
        rows = [[alphabet[x] for x in row] for row in case["rows"]]

        def fresh():
            return matrix(field, rows)

        if name in ("gap", "guava"):
            domain = libgap.GF(q)
            return measure(lambda: libgap(fresh()), lambda m: call(m, domain),
                           batch, lambda v: v.sage())

        def distribution(m):
            if name == "sage-native":
                basis = m if m.rank() == m.nrows() else m.row_space().basis_matrix()
                return binary_code.weight_dist(basis)
            code = LinearCode(m)
            algorithm = name.removeprefix("sage-")
            if code.weight_distribution.is_in_cache(algorithm=algorithm):
                raise ValueError("cached result")
            return code.weight_distribution(algorithm=algorithm)

        return measure(fresh, distribution, batch)

    return Path(sys.executable), meta, {str(p): digest(p) for p in sources}, execute


def native(name, threads, stack):
    library = name.split("-")[0].upper()
    executable = Path(os.environ[f"WEIGHT_{library}"]).resolve()
    child = stack.enter_context(subprocess.Popen(
        [executable, name, str(threads)], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        text=True,
    ))
    version = child.stdout.readline().strip()
    if not version:
        raise RuntimeError(f"{name} unavailable")

    def execute(case, batch):
        if library == "LEON":
            rows = case["rows"]
            inputs = [len(rows), *(x for row in rows for x in row)]
        else:
            inputs = case["weights"]
        print(batch, case["q"], case["n"], *inputs, file=child.stdin, flush=True)
        return json.loads(child.stdout.readline())

    return executable, version, {}, execute


def serve(name, threads, stack):
    if threads < 1 or (not name.startswith("flint") and name != "ntl" and threads != 1):
        raise ValueError("unsupported thread count")
    if name.startswith("pylinear-"):
        executable, version, modules, execute = pylinear(name)
    elif name.startswith(("sage-", "guava")) or name == "gap":
        executable, version, modules, execute = sage(name)
    else:
        executable, version, modules, execute = native(name, threads, stack)
    print(json.dumps(dict(name=name, threads=threads, version=version, modules=modules,
                          executable=str(executable), sha256=digest(executable))), flush=True)
    for line in sys.stdin:
        request = json.loads(line)
        case, batch = request["fixture"], request["batch"]
        if type(batch) is not int or batch < 1 or case["q"] not in RUNNERS[name]["q"]:
            raise ValueError("unsupported request")
        result = execute(case, batch)
        expected = case[RUNNERS[name]["operation"]]
        if result["bins"] != expected or any(type(x) is not int for x in result["bins"]):
            raise ValueError(f"{name} mismatch for q={case['q']} n={case['n']} seed={case['seed']}")
        print(json.dumps(result), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("name", choices=RUNNERS, nargs="?")
    parser.add_argument("--threads", type=int, default=1)
    parser.add_argument("--list", action="store_true")
    args = parser.parse_args()
    if args.list:
        print(json.dumps(RUNNERS))
    elif args.name:
        with ExitStack() as stack:
            serve(args.name, args.threads, stack)
    else:
        parser.error("select a runner or --list")
