import unittest

import campaign as c


class CampaignTests(unittest.TestCase):
    def test_exact(self):
        for result in ({"ns": 0, "bins": [1]}, {"ns": 5, "bins": [0]},
                       {"ns": 5, "bins": [1.0]}):
            with self.assertRaises(ValueError):
                c.checked_time(result, [1])

    def test_restart(self):
        records = [{"cell": 2, "block": 0, "times": [2, 4]}]
        self.assertEqual(c.resume(records, {2: 2}, 2), {2: [[2, 4]]})
        for bad in (records * 2, [dict(records[0], block=1)],
                    [dict(records[0], times=[1])]):
            with self.assertRaises(ValueError):
                c.resume(bad, {2: 2}, 2)

    def test_fastest_in_each_cell(self):
        for t, expected in [(4, 2), (2, 1), (1, 0.5)]:
            data = [[[1, 8, 4]] * 100, [[2, t, 10]] * 100]
            self.assertEqual(c.lower_bound(data, draws=100), expected)

    def test_pairing_preserved(self):
        self.assertEqual(c.lower_bound([[[1, 2], [100, 200]] * 50], draws=100), 2)

class InventoryTests(unittest.TestCase):
    def test_reference_projection(self):
        from references import RUNNERS
        config = c.baseline_config([1, 4])
        for operation in ('weights', 'dual'):
            arms = config[operation]
            for name, spec in RUNNERS.items():
                matches = [a for a in arms if a['argv'][-3] == name]
                if spec['operation'] != operation:
                    self.assertFalse(matches)
                    continue
                count = 2 if name.startswith('flint') or name == 'ntl' else 1
                self.assertEqual(len(matches), count)
                self.assertTrue(all(a['fields'] == spec['q'] for a in matches))


class ScreeningTests(unittest.TestCase):
    def test_select_independently_and_retain_overlap(self):
        from window import select
        samples = [[5, 6, 8], [4, 5, 5], [2, 3, 4], [4, 6, 7], [5, 8, 9]]
        self.assertEqual(select(samples, 2), [1, 2, 3])
        with self.assertRaises(ValueError):
            select(samples, len(samples))

    def test_fixture_filter(self):
        f = dict(q=2, n=32, seed=17)
        arm = dict(fields=[2], cells=[[2, 32, 17]])
        self.assertTrue(c.applies(arm, f))
        self.assertFalse(c.applies(arm, dict(f, seed=43)))
        self.assertTrue(c.applies(dict(fields=[2]), f))

    def test_julia_reuses_only_same_runtime(self):
        from window import screen_command
        arm = ['julia', '--threads', '2', '/path/codingtheory.jl', 'weights', '0', 'fq']
        self.assertEqual(screen_command(arm), (arm[:4] + ['screen'], arm[4:]))
        self.assertEqual(screen_command(['other']), (['other'], None))

    def test_python_reference_uses_exact_sparse_input(self):
        from references import pylinear
        from unittest.mock import patch
        from types import SimpleNamespace
        def dual(counts, *, q, length, dimension):
            self.assertEqual((counts, q, length, dimension), ({0: 1, 2: 2}, 3, 2, 1))
            return {0: 1, 1: 0, 2: 2}
        module = SimpleNamespace(macwilliams_transform=dual, __file__=__file__)
        with patch.dict("sys.modules", pylinearcode=module):
            execute = pylinear("pylinear-dual")[-1]
            self.assertEqual(execute(dict(weights=[1, 0, 2], q=3, n=2), 2)["bins"], [1, 0, 2])
