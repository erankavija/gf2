#!/usr/bin/env python3
"""Build a relocatable OSD campaign and its executable-bound resume inputs."""

import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile
import tomllib

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "common"))
from timed_build import RefusedBuild, artifacts, check, digest, record_path

BINARY = "ebch_osd_awgn_campaign"
CAPTURE = "OSD_RUSTC_INPUTS"


def capture(compiler, *arguments):
    """Cargo rustc wrapper. Probes and actual compilations use the same compiler."""
    if Path(compiler).stem != "rustc":
        raise RefusedBuild(f"unsupported nested compiler wrapper {compiler}")
    if "--out-dir" in arguments and "--crate-name" in arguments:
        with tempfile.NamedTemporaryFile(mode="w", dir=os.environ[CAPTURE], delete=False) as out:
            json.dump(dict(args=arguments, cwd=os.getcwd(), compiler=compiler,
                           manifest=os.environ["CARGO_MANIFEST_DIR"],
                           generated=os.environ.get("OUT_DIR")), out)
    os.execvp(compiler, [compiler, *arguments])


def build_environment(target, environment):
    # A cached unit has no rustc invocation to observe. Always build in a
    # fresh directory and check coverage against Cargo's artifact stream.
    if any(environment.get(key) for key in ("RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER",
            "CARGO_BUILD_RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER")):
        raise RefusedBuild("unset nested Rust compiler wrappers for this build")
    return dict(environment, CARGO_TARGET_DIR=str(target), CARGO_BUILD_BUILD_DIR=str(target),
                CARGO_NET_OFFLINE="true")


def role(path, target, host):
    prefix = Path(path).relative_to(target).parts[0]
    if prefix == host:
        return "target"
    if prefix == "release":
        return "host"
    raise RefusedBuild(f"unknown Cargo artifact location {path}")


def cargo_units(messages, root, target, host, packages):
    locked = {f"{p['source']}#{p['name']}@{p['version']}": p["checksum"]
              for p in packages if "checksum" in p}
    units = []
    for message in messages:
        if message["reason"] != "compiler-artifact":
            continue
        if message["fresh"] or not isinstance(message.get("features"), list):
            raise RefusedBuild("missing compilation or feature information for OSD")
        package = message["package_id"]
        if package.startswith("path+"):
            source = str(Path(message["manifest_path"]).relative_to(root))
        elif package in locked:
            source = (package, locked[package])
        else:
            raise RefusedBuild(f"no locked registry identity for {package}")
        roles = {role(path, target, host) for path in message["filenames"]}
        if len(roles) != 1:
            raise RefusedBuild(f"ambiguous host/target for {package}")
        units.append([roles.pop(), source, message["target"]["name"],
                      message["target"]["kind"], sorted(message["features"])])
    return sorted(units, key=str)


def replace_paths(value, replacements):
    for path, replacement in replacements.items():
        value = value.replace(path, replacement)
    return value


def effective_flags(args, bindings, replacements):
    """Keep ordered codegen, cfg and target flags. Replace Cargo output names by units."""
    flags = []
    rest = iter(args)
    for arg in rest:
        if arg in ("--out-dir", "--check-cfg", "--json", "--error-format"):
            next(rest)
        elif arg.startswith(("--emit=", "--json=", "--error-format=")) or arg.endswith(".rs"):
            continue
        elif arg == "--extern":
            dep = next(rest)
            name, sep, path = dep.partition("=")
            flags.append([arg, name, bindings[Path(path).stem] if sep else None])
        elif arg == "-L":
            directory = next(rest)
            if not directory.startswith("dependency="):
                flags.append([arg, replace_paths(directory, replacements)])
        elif arg == "-C":
            setting = next(rest)
            if not setting.startswith(("metadata=", "extra-filename=", "incremental=")):
                flags.append([arg, replace_paths(setting, replacements)])
        else:
            flags.append(replace_paths(arg, replacements))
    return flags


def dep_inputs(info, cwd, root, generated, local, replacements):
    lines = info.read_text().splitlines()
    files = []
    for name in shlex.split(lines[0].split(": ", 1)[1]):
        path = (cwd / name).resolve()
        if generated and path.is_relative_to(generated):
            files.append(["generated", str(path.relative_to(generated)), digest(path)])
        elif path.is_relative_to(root):
            if local:
                files.append(["local", str(path.relative_to(root)), digest(path)])
        else:
            raise RefusedBuild(f"unidentified local compiler input {path}")
    if generated:
        replacements = {**replacements, str(generated): "$OUT_DIR"}
    environment = [replace_paths(line, replacements)
                   for line in lines if line.startswith("# env-dep:")]
    return sorted(files), sorted(environment)


def compile_inputs(entry):
    args = entry["args"]
    directory = Path(args[args.index("--out-dir") + 1])
    crate = args[args.index("--crate-name") + 1]
    extra = next((arg.split("=", 1)[1] for arg in args if arg.startswith("extra-filename=")), "")
    return directory / f"{crate}{extra}.d", crate


def projection(root, target, host, messages, captures):
    packages = tomllib.loads((root / "Cargo.lock").read_text())["package"]
    units = cargo_units(messages, root, target, host, packages)
    manifests = {}
    owners = {}
    expected = Counter()
    for message in messages:
        if message["reason"] == "compiler-artifact":
            package = message["package_id"]
            manifest = Path(message["manifest_path"]).parent
            manifests[manifest] = (str(manifest.relative_to(root))
                                   if package.startswith("path+") else package)
            owners[package] = manifests[manifest]
            expected[(manifest, role(message["filenames"][0], target, host))] += 1
    bindings = {}
    replacements = {}
    native = []
    for entry in messages:
        if entry["reason"] == "build-script-executed":
            out = Path(entry["out_dir"])
            package = entry["package_id"]
            owner = owners[package]
            key = f"{role(out, target, host)}:{owner}"
            replacements[str(out)] = key
            if entry["linked_libs"]:
                native.extend([key, path.name, digest(path)] for path in out.glob("*.a"))
    replacements.update({str(path): owner for path, owner in manifests.items()
                         if not path.is_relative_to(root)})
    replacements.update({str(target): "$BUILD", str(root): "$REPO"})
    inputs = []
    for entry in captures:
        manifest = Path(entry["manifest"])
        args = entry["args"]
        # Build scripts may probe rustc with stdin in OUT_DIR. Only the
        # resulting cfg and generated inputs reach the compiled package.
        if ("-" in args and "--emit=llvm-ir" in args
                and args[args.index("--out-dir") + 1] == entry["generated"]):
            continue
        info, crate = compile_inputs(entry)
        kind = "target" if "--target" in entry["args"] else "host"
        expected[manifest, kind] -= 1
        key = (kind, manifests[manifest], crate)
        bindings["lib" + info.stem] = key
        cwd = Path(entry["cwd"])
        generated = Path(entry["generated"]) if entry["generated"] else None
        inputs.append((entry["args"], key, info, cwd, generated, manifest))
    if any(expected.values()):
        raise RefusedBuild("missing or unexpected rustc units for the campaign build")
    compiled = []
    for args, key, info, cwd, generated, manifest in inputs:
        flags = effective_flags(args, bindings, replacements)
        # Cargo verifies registry sources. Capture generated files and
        # environment expansions of those units as well as local units.
        local = manifest.is_relative_to(root)
        dependencies = dep_inputs(info, cwd, root if local else manifest, generated,
                                  local, replacements)
        compiled.append([key, flags, dependencies])
    rng, = {flag[2][1].split("@")[-1] for key, flags, _ in compiled if key[2] == BINARY
            for flag in flags if flag[:2] == ["--extern", "rand_chacha08"]}
    return [host, units, sorted(compiled, key=str), sorted(native)], rng


def cargo(root, env, host):
    run = subprocess.run(["cargo", "build", "--release", "--locked", "--offline",
                          "--target", host, "-p", "osd-ebch", "--bin", BINARY,
                          "--message-format=json-render-diagnostics"],
                         cwd=root, env=env, text=True, stdout=subprocess.PIPE, check=True)
    lines = run.stdout.splitlines()
    executables, features = artifacts(lines)
    check(features)
    executable, = executables
    return executable, [json.loads(line) for line in lines if line.startswith("{")]


def build(root, directory):
    env = build_environment(directory / "target", os.environ)
    compiler = env.get("RUSTC", "rustc")
    version = subprocess.check_output([compiler, "-vV"], text=True, cwd=root)
    host, = (line[6:] for line in version.splitlines() if line.startswith("host: "))
    capture_dir = directory / "capture"
    capture_dir.mkdir()
    watched = dict(env, RUSTC_WRAPPER=str(Path(__file__).resolve()), **{CAPTURE: str(capture_dir)})
    executable, messages = cargo(root, watched, host)
    captures = [json.loads(path.read_text()) for path in capture_dir.iterdir()]
    actual, = {entry["compiler"] for entry in captures}
    if subprocess.check_output([actual, "-vV"], text=True, cwd=root) != version:
        raise RefusedBuild("the Cargo compiler differs from the selected compiler")
    inputs, rng = projection(root, directory / "target", host, messages, captures)
    behavior = hashlib.sha256(json.dumps([version, inputs], sort_keys=True).encode()).hexdigest()
    return executable, behavior, version.splitlines()[0], rng


def build_record(root, executable, behavior, version, rng, reference):
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=root, text=True,
                                       env=dict(os.environ, GIT_OPTIONAL_LOCKS="0")).strip()

    def artifact(path):
        return dict(path=path, sha256=digest(root / path))

    context = ("--", "crates", "experiments", "Cargo.lock")
    return dict(sha256=digest(executable), behavior_sha256=behavior, compiler_version=version,
                rng_version=f"rand_chacha {rng} (gf2-coding BPSK channel ABI)",
                git_revision=git("rev-parse", "HEAD"),
                deps_source_revision=git("log", "-1", "--format=%H", *context),
                deps_source_dirty=bool(git("status", "--porcelain", *context)),
                configuration=artifact(reference),
                measurement_behavior=artifact(f"experiments/osd-ebch/src/bin/{BINARY}.rs"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path, help="directory for the executable and its record")
    args = parser.parse_args()
    root = Path(subprocess.check_output(["git", "rev-parse", "--show-toplevel"],
                                        cwd=HERE, text=True).strip())
    args.destination.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="osd-", dir=args.destination) as directory:
        executable, behavior, version, rng = build(root, Path(directory).resolve())
        record = build_record(root, executable, behavior, version, rng,
                              "dev/reference_data/osd_ebch_128_64_fossorier1994.md")
        destination = args.destination / BINARY
        staged = Path(directory) / BINARY
        shutil.copy2(executable, staged)
        record_path(staged).write_text(json.dumps(record, sort_keys=True) + "\n")
        staged.replace(destination)
        record_path(staged).replace(record_path(destination))
    print(destination)


if __name__ == "__main__":
    try:
        if CAPTURE in os.environ:
            capture(*sys.argv[1:])
        else:
            main()
    except (RefusedBuild, subprocess.CalledProcessError, ValueError, KeyError) as error:
        sys.exit(f"OSD build refused: {error}")
