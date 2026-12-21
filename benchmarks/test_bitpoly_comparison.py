"""Trinomial configuration and NTL denominator selection of the bitpoly comparison."""

import csv
import math
from pathlib import Path
from runpy import run_path
from tempfile import TemporaryDirectory
import unittest


HERE = Path(__file__).parent
analyze = run_path(str(HERE / "analyze.py"))


def trinomials():
    lines = [line for line in (HERE / "trinomials.tsv").read_text().splitlines()
             if not line.startswith("#")]
    return [(int(row["degree"]), int(row["middle"]), row["irreducible"])
            for row in csv.DictReader(lines, delimiter="\t")]


class Trinomials(unittest.TestCase):
    def test_each_decade_has_an_irreducible_and_a_reducible_trinomial(self):
        rows = trinomials()
        for decade in (3, 4, 5):
            verdicts = sorted(irreducible for degree, _, irreducible in rows
                              if round(math.log10(degree)) == decade)
            self.assertEqual(verdicts, ["0", "1"], decade)

    def test_middle_exponents_lie_where_the_cited_list_is_complete(self):
        for degree, middle, _ in trinomials():
            self.assertTrue(0 < middle <= degree // 2, (degree, middle))


class Denominator(unittest.TestCase):
    def render(self, text):
        with TemporaryDirectory() as directory:
            path = Path(directory) / "run.csv"
            path.write_text(text)
            return analyze["render_markdown"](analyze["read_csv"](path))

    def test_fastest_ntl_configuration_is_the_denominator_and_is_named(self):
        md = self.render(
            "lib,operation,field,m,k,n,rank_regime,seed,wall_ns,throughput_ops\n"
            "gf2,is_irreducible,GF(2)[x],0,216,1279,irreducible_trinomial,0,200,5e6\n"
            "ntl:slow,is_irreducible,GF(2)[x],0,216,1279,irreducible_trinomial,0,400,2.5e6\n"
            "ntl:fast,is_irreducible,GF(2)[x],0,216,1279,irreducible_trinomial,0,100,1e7\n"
            "ntl:fast,is_irreducible,GF(2)[x],0,216,1279,irreducible_trinomial,0,300,3.333e6\n"
            "ntl:slow,is_irreducible,GF(2)[x],0,216,1279,irreducible_trinomial,0,180,5.5e6\n"
        )
        row = next(line for line in md.splitlines() if "x^1279 + x^216 + 1" in line)
        # Means: fast 200 ns, slow 290 ns.
        self.assertIn("ntl:fast", row)
        self.assertIn("200 ns", row)
        self.assertNotIn("ntl:slow", row)

    def test_plain_ntl_rows_remain_the_reference(self):
        md = self.render(
            "lib,operation,field,m,k,n,rank_regime,seed,wall_ns,throughput_ops\n"
            "gf2,gcd,GF(2)[x],0,0,10000,dense_monic,1,100,1e7\n"
            "ntl,gcd,GF(2)[x],0,0,10000,dense_monic,1,200,5e6\n"
        )
        self.assertIn("| 200 ns |", md)
        self.assertIn("| 2.00× |", md)


if __name__ == "__main__":
    unittest.main()
