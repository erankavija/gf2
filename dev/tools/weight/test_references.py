import hashlib
import itertools
import unittest

import fixtures
import references


def oracle(q, rows):
    """Enumerate an ambient space using discrete logs for extension products."""
    powers = {4: [1, 2, 3], 9: [1, 4, 6, 7, 2, 8, 3, 5]}.get(q)
    p = {4: 2, 9: 3}.get(q, q)

    def product(x, y):
        if not powers or not x or not y:
            return x * y % p
        return powers[(powers.index(x) + powers.index(y)) % (q - 1)]

    def dot(u, v):
        terms = list(map(product, u, v))
        return sum(x % p for x in terms) % p + p * (sum(x // p for x in terms) % p)

    n = len(rows[0])
    bins, dual = [0] * (n + 1), [0] * (n + 1)
    columns = list(zip(*rows))
    for word in itertools.product(range(q), repeat=n):
        w = n - word.count(0)
        if all(dot(word, row) == 0 for row in rows):
            dual[w] += 1
        # The systematic prefix uniquely determines the coefficients.
        if all(dot(word, col) == x for col, x in zip(columns, word)):
            bins[w] += 1
    return bins, dual


class FixtureTests(unittest.TestCase):
    def test_small_vectors(self):
        for q in fixtures.WORKLOADS:
            for seed in fixtures.SEEDS:
                with self.subTest(q=q, seed=seed):
                    f = fixtures.fixture(q, 4, 2, seed)
                    self.assertEqual((f["weights"], f["dual"]), oracle(q, f["rows"]))

    def test_workloads(self):
        corpus = hashlib.sha256()
        cells = set()
        for f in fixtures.cases():
            corpus.update((fixtures.canonical(f) + "\n").encode())
            q, n, seed = f["q"], f["n"], f["seed"]
            rank = fixtures.WORKLOADS[q][1]
            self.assertEqual(len(f["rows"]), rank)
            for i, row in enumerate(f["rows"]):
                self.assertEqual(len(row), n)
                self.assertEqual(row[:rank], [int(i == j) for j in range(rank)])
                self.assertTrue(all(0 <= v < q for v in row))
            self.assertEqual(f["rows"], fixtures.matrix(q, n, rank, seed))
            for key, size in (("weights", q**rank), ("dual", q**(n - rank))):
                self.assertEqual(len(f[key]), n + 1)
                self.assertEqual(f[key][0], 1)
                self.assertTrue(all(x >= 0 for x in f[key]))
                self.assertEqual(sum(f[key]), size)
            self.assertNotIn((q, n, seed), cells)
            cells.add((q, n, seed))
        self.assertEqual(
            corpus.hexdigest(), "b4132c8a65ba598da2ef7543483e73b8768ed5099d0998f3a98adc7c4f95d7ef"
        )
        self.assertEqual(cells, {
            (q, n, s) for q, (lengths, _) in fixtures.WORKLOADS.items()
            for n in lengths for s in fixtures.SEEDS
        })


class TimingTests(unittest.TestCase):
    def test_fresh_inputs(self):
        seen = []

        def observe(matrix):
            seen.append(matrix)
            return [1, 0, 1]

        answer = references.measure(list, observe, 3)
        self.assertEqual(answer["bins"], [1, 0, 1])
        self.assertEqual(len({id(m) for m in seen}), 3)

    def test_rejects_reused_or_mismatched_results(self):
        shared = [1, 0, 1]
        for answers in ([shared, shared], [shared, [1, 1, 0]], [shared, [1, 0, 1.0]]):
            with self.assertRaises(ValueError):
                references.measure(list, lambda m: answers.pop(0), 2)


if __name__ == "__main__":
    unittest.main()
