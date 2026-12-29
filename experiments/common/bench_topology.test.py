"""Small sysfs fixtures for benchmark defaults."""

from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from bench_topology import observe, select


class TopologyTest(unittest.TestCase):
    def fixture(self, online, cores, caches, allowed=None):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        root = Path(directory.name)
        (root / "online").write_text(online)
        for cpu, (package, core) in enumerate(cores):
            base = root / f"cpu{cpu}"
            topology = base / "topology"
            topology.mkdir(parents=True)
            (topology / "physical_package_id").write_text(str(package))
            (topology / "core_id").write_text(str(core))
            if caches:
                cache = base / "cache/index4"
                cache.mkdir(parents=True)
                (cache / "level").write_text("3")
                (cache / "shared_cpu_list").write_text(caches[cpu])
        if allowed is None:
            allowed = set(range(len(cores)))
        return observe(root, allowed)

    def test_two_core_smt_laptop(self):
        host = self.fixture("0-3", [(0, 0), (0, 1)] * 2, ["0-3"] * 4)
        self.assertEqual(select(host, "group", {}), "0-1")
        self.assertEqual(select(host, "core", {}), "0")
        self.assertEqual(select(host, "nr", {}), "0,1,2,3 1,2")
        self.assertEqual(select(host, "ldpc", {}).splitlines(), [
            "0,1,2,3", "1 1 pinned", "1 8 pinned", "1 16 pinned", "1 32 pinned",
            "2 8 pinned", "2 16 pinned", "2 32 pinned", "4 16 pinned",
            "2 16 unpinned", "4 16 unpinned",
        ])
        self.assertEqual(select(host, "nr", {"ENCODE_COMPARE_WORKERS": "4,1,12"}),
                         "0,1,2,3 4,1")
        for value in ("0", "24", "x"):
            with self.assertRaises(ValueError):
                select(host, "nr", {"ENCODE_COMPARE_WORKERS": value})

    def test_two_l3_complexes(self):
        cores = [(0, i) for i in range(12)] * 2
        caches = (["0-5,12-17"] * 6 + ["6-11,18-23"] * 6) * 2
        host = self.fixture("0-23", cores, caches)
        self.assertEqual(select(host, "group", {}), "6-11")
        self.assertEqual(select(host, "core", {}), "8")
        self.assertEqual(select(host, "indication", {}), "6-9")
        self.assertTrue(select(host, "nr", {}).endswith(" 1,12"))
        self.assertEqual(select(host, "ldpc", {}).splitlines()[5:], [
            "12 8 pinned", "12 16 pinned", "12 32 pinned", "24 16 pinned",
            "12 16 unpinned", "24 16 unpinned",
        ])

    def test_affinity_offline_and_missing_l3(self):
        cores = [(0, 0), (0, 0), (1, 0), (1, 0), (1, 1)]
        host = self.fixture("0-3", cores, [], {1, 2, 3, 4})
        self.assertEqual(select(host, "group", {}), "2")
        self.assertEqual(select(host, "nr", {}), "1,2,3 1,2")
        self.assertEqual(select(host, "indication", {"GF2_INDICATION_CPUS": "1,3"}), "1,3")
        for value in ("0", "4", "1-4", "2-1"):
            with self.assertRaises(ValueError):
                select(host, "indication", {"GF2_INDICATION_CPUS": value})
        with self.assertRaises(ValueError):
            self.fixture("0-3", cores, [], {4})

    def test_partial_smt_reorders_primary_threads_and_merges_duplicate_cells(self):
        cores = [(0, 0), (0, 0), (0, 1), (0, 1)]
        host = self.fixture("0-3", cores, ["0-3"] * 4, {0, 1, 3})
        self.assertEqual(select(host, "ldpc", {}).splitlines()[0], "0,3,1")
        self.assertEqual(select(host, "group", {}), "0,3")
        host = self.fixture("0-3", cores, ["0-3"] * 4, {3})
        self.assertEqual(select(host, "nr", {}), "3 1")
        self.assertEqual(select(host, "ldpc", {}).splitlines(), [
            "3", "1 1 pinned", "1 8 pinned", "1 16 pinned", "1 32 pinned",
            "1 16 unpinned",
        ])


if __name__ == "__main__":
    unittest.main()
