"""CPU selection for benchmark wrappers, within the calling process's affinity."""

import argparse
from collections import defaultdict
from dataclasses import dataclass
import os
from pathlib import Path
import re


def cpu_set(value):
    cpus = set()
    for part in value.strip().split(","):
        match = re.fullmatch(r"(\d+)(?:-(\d+)(?::(\d+))?)?", part)
        if not match:
            raise ValueError(f"invalid CPU list {value!r}")
        start, end, stride = match.groups()
        if int(end or start) < int(start) or stride == "0":
            raise ValueError(f"invalid CPU range {part!r}")
        cpus.update(range(int(start), int(end or start) + 1, int(stride or 1)))
    return cpus


def csv(values):
    return ",".join(map(str, values))


def taskset(cpus):
    ordered = sorted(cpus)
    if ordered[-1] - ordered[0] + 1 == len(ordered) > 1:
        return f"{ordered[0]}-{ordered[-1]}"
    return csv(ordered)


@dataclass
class Topology:
    cores: int
    order: list[int]
    group: list[int]


def observe(root, allowed):
    cpus = allowed & cpu_set((root / "online").read_text())
    if not cpus:
        raise ValueError("no online CPU in the current affinity")
    # Use the same physical identity and SMT order as CpuTopology and the LDPC pool.
    cores = defaultdict(list)
    for cpu in sorted(cpus):
        path = root / f"cpu{cpu}/topology"
        package = int((path / "physical_package_id").read_text())
        core = int((path / "core_id").read_text())
        cores[package, core].append(cpu)
    order = [threads[rank] for rank in range(max(map(len, cores.values())))
             for threads in cores.values() if rank < len(threads)]

    groups = defaultdict(list)
    for cpu in order[:len(cores)]:
        # Without a reported L3, only this core is known to be local.
        shared = {cpu}
        for cache in (root / f"cpu{cpu}/cache").glob("index*"):
            if (cache / "level").read_text().strip() == "3":
                shared = cpu_set((cache / "shared_cpu_list").read_text())
                break
        groups[frozenset(shared)].append(cpu)
    # Prefer the largest L3 group, breaking ties away from the boot CPU.
    group = max(groups.values(), key=lambda group: (len(group), group[0]))
    return Topology(len(cores), order, group)


def select(host, mode, env):
    group = host.group
    if mode == "group":
        return taskset(group)
    if mode == "core":
        return str(group[(len(group) - 1) // 2])
    if mode == "indication":
        override = env.get("GF2_INDICATION_CPUS")
        cpus = cpu_set(override) if override else set(group[:4])
        if cpus.difference(host.order):
            raise ValueError("GF2_INDICATION_CPUS exceeds the online CPU affinity")
        return taskset(cpus)

    physical, logical = host.cores, len(host.order)
    if mode == "nr":
        counts = env.get("ENCODE_COMPARE_WORKERS", f"1,{physical}")
        workers = [int(value) for value in counts.split(",")]
        if min(workers) < 1:
            raise ValueError("ENCODE_COMPARE_WORKERS must be positive")
        workers = dict.fromkeys(w for w in workers if w <= logical)
        if not workers:
            raise ValueError("ENCODE_COMPARE_WORKERS exceeds the online CPU affinity")
        return f"{csv(host.order)} {csv(workers)}"

    # Pinned runs consume a prefix of the CPU order. Merge coincident cells on
    # single-core or non-SMT hosts while retaining each distinct batch size.
    cells = [
        "1 1 pinned", "1 8 pinned", "1 16 pinned", "1 32 pinned",
        f"{physical} 8 pinned", f"{physical} 16 pinned", f"{physical} 32 pinned",
        f"{logical} 16 pinned",
        f"{physical} 16 unpinned", f"{logical} 16 unpinned",
    ]
    return "\n".join([csv(host.order), *dict.fromkeys(cells)])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("group", "core", "indication", "nr", "ldpc"))
    args = parser.parse_args()
    try:
        topology = observe(Path("/sys/devices/system/cpu"), os.sched_getaffinity(0))
        print(select(topology, args.mode, os.environ))
    except (OSError, ValueError) as error:
        parser.error(str(error))
