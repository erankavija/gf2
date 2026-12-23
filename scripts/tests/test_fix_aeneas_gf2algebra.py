"""Regression tests for the gf2-algebra Aeneas postprocessor."""

from importlib.util import module_from_spec, spec_from_file_location
from pathlib import Path
import unittest


SCRIPT = Path(__file__).parents[1] / "fix-aeneas-gf2algebra.py"
SPEC = spec_from_file_location("fix_aeneas_gf2algebra", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
MODULE = module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)


PREFIX = "gf2_core.gfp.Fp.Insts."
OPAQUE_WRAPPERS = (
    "CoreOpsArithAddFpFp",
    "CoreOpsArithSubFpFp",
    "CoreOpsArithMulFpFp",
    "CoreOpsArithDivFpFp",
    "CoreOpsArithAddAssignFp",
    "CoreOpsArithAddAssignShared0Fp",
    "CoreOpsArithSubAssignShared0Fp",
    "CoreOpsArithMulAssignShared0Fp",
    "CoreOpsArithAddShared0FpFp",
    "CoreOpsArithSubShared0FpFp",
    "CoreOpsArithMulShared0FpFp",
    "CoreOpsArithDivShared0FpFp",
)
TRANSPARENT_WRAPPER = "CoreOpsArithNegFp"


FINITE_FIELD_DICTIONARY = """\
@[reducible, rust_trait_impl
  "gf2_core::field::traits::FiniteField<gf2_core::gfp::Fp<@M, @P>, u64, u128>"]
def gf2_core.gfp.Fp.Insts.Gf2_coreFieldTraitsFiniteFieldU64U128 {M : Type _} (P
  : Std.U64) (fieldresourcesResourceMarkerInst :
  gf2_core.field.resources.ResourceMarker M) :
  gf2_core.field.traits.FiniteField (gf2_core.gfp.Fp M P) Std.U64 Std.U128 := {
  characteristic := gf2_core.gfp.Fp.Insts.characteristic
    fieldresourcesResourceMarkerInst
}
"""

# The binders as Aeneas wraps them, and as the axioms restate them.
WRAPPED_BINDERS = """{M : Type _} (P : Std.U64)
  (fieldresourcesResourceMarkerInst : gf2_core.field.resources.ResourceMarker
  M)"""
BINDERS = (
    "{M : Type _} (P : Std.U64) (fieldresourcesResourceMarkerInst : "
    "gf2_core.field.resources.ResourceMarker M)"
)
SIGNATURE = """core.ops.arith.Add (gf2_core.gfp.Fp M P) (gf2_core.gfp.Fp M P)
  (gf2_core.gfp.Fp M P)"""


def wrapper(name: str, binders: str = WRAPPED_BINDERS) -> str:
    return f"""\
@[reducible, rust_trait_impl
  "fixture::{name}"]
def {PREFIX}{name} {binders} : {SIGNATURE} := {{
  add := {PREFIX}{name}.add
    fieldresourcesResourceMarkerInst
}}
"""


def valid_source() -> str:
    wrappers = "\n".join(wrapper(name) for name in OPAQUE_WRAPPERS)
    return f"{FINITE_FIELD_DICTIONARY}\n{wrappers}\n{wrapper(TRANSPARENT_WRAPPER)}"


class OpaqueFpWrapperTests(unittest.TestCase):
    def test_exact_allowlist_is_axiomatized(self) -> None:
        actual, replaced = MODULE.axiomatize_opaque_fp_wrappers(valid_source())

        self.assertEqual(replaced, len(OPAQUE_WRAPPERS))
        for name in OPAQUE_WRAPPERS:
            self.assertIn(
                f'@[rust_trait_impl "fixture::{name}"]\n'
                f"axiom {PREFIX}{name} {BINDERS} :\n  {SIGNATURE}\n",
                actual,
            )
            self.assertNotIn(f"def {PREFIX}{name}", actual)

    def test_finite_field_and_known_transparent_wrapper_survive(self) -> None:
        actual, _ = MODULE.axiomatize_opaque_fp_wrappers(valid_source())

        finite_field = f"{PREFIX}Gf2_coreFieldTraitsFiniteFieldU64U128"
        self.assertIn(f"def {finite_field}", actual)
        self.assertNotIn(f"axiom {finite_field}", actual)
        self.assertIn(f"def {PREFIX}{TRANSPARENT_WRAPPER}", actual)
        self.assertNotIn(f"axiom {PREFIX}{TRANSPARENT_WRAPPER}", actual)

    def test_transparent_wrapper_is_unchanged(self) -> None:
        actual, _ = MODULE.axiomatize_opaque_fp_wrappers(valid_source())

        self.assertIn(wrapper(TRANSPARENT_WRAPPER), actual)
        self.assertIn(FINITE_FIELD_DICTIONARY, actual)

    def test_other_binders_are_rejected(self) -> None:
        for binders in (
            "(P : Std.U64)",
            "{R : Type _} (P : Std.U64) (ResourceMarkerInst : "
            "gf2_core.gfp.ResourceMarker R)",
            "{M : Type _} (P : Std.U64)",
            BINDERS.replace("gf2_core.field.resources.", "gf2_core.gfp."),
            BINDERS + " (extra : Std.U64)",
            "(P : Std.U64) {M : Type _} (fieldresourcesResourceMarkerInst : "
            "gf2_core.field.resources.ResourceMarker M)",
        ):
            with self.subTest(binders=binders):
                source = valid_source().replace(
                    wrapper(OPAQUE_WRAPPERS[0]),
                    wrapper(OPAQUE_WRAPPERS[0], binders),
                    1,
                )
                with self.assertRaisesRegex(
                    SystemExit, "unsupported.*shape: .*CoreOpsArithAddFpFp$"
                ):
                    MODULE.axiomatize_opaque_fp_wrappers(source)

    def test_binders_wrapped_at_any_space_are_preserved(self) -> None:
        name = OPAQUE_WRAPPERS[0]
        words = BINDERS.split(" ")
        for i in range(1, len(words)):
            wrapped = " ".join(words[:i]) + "\n  " + " ".join(words[i:])
            with self.subTest(binders=wrapped):
                source = valid_source().replace(
                    wrapper(name), wrapper(name, wrapped), 1
                )
                actual, _ = MODULE.axiomatize_opaque_fp_wrappers(source)
                self.assertIn(f"axiom {PREFIX}{name} {BINDERS} :\n", actual)

    def test_malformed_trait_annotation_is_rejected(self) -> None:
        name = OPAQUE_WRAPPERS[0]
        annotation = f'@[reducible, rust_trait_impl\n  "fixture::{name}"]\n'
        for malformed in (
            "",
            "@[reducible]\n",
            f'@[rust_trait_impl "fixture::{name}"]\n',
        ):
            with self.subTest(annotation=malformed):
                source = valid_source().replace(annotation, malformed, 1)
                with self.assertRaisesRegex(SystemExit, f"shape: .*{name}$"):
                    MODULE.axiomatize_opaque_fp_wrappers(source)

    def test_malformed_body_is_rejected(self) -> None:
        name = OPAQUE_WRAPPERS[0]
        source = valid_source().replace(
            f"{SIGNATURE} := {{\n  add := {PREFIX}{name}.add",
            f"{SIGNATURE} {{\n  add := {PREFIX}{name}.add",
            1,
        )

        with self.assertRaisesRegex(SystemExit, f"shape: .*{name}"):
            MODULE.axiomatize_opaque_fp_wrappers(source)

    def test_missing_allowlisted_wrapper_fails(self) -> None:
        for name in (OPAQUE_WRAPPERS[-1], TRANSPARENT_WRAPPER):
            with self.subTest(name=name):
                source = valid_source().replace(wrapper(name), "", 1)
                with self.assertRaisesRegex(SystemExit, f"missing.*{name}"):
                    MODULE.axiomatize_opaque_fp_wrappers(source)

    def test_duplicate_allowlisted_wrapper_fails(self) -> None:
        source = valid_source() + wrapper(OPAQUE_WRAPPERS[0])

        with self.assertRaisesRegex(SystemExit, "duplicate.*CoreOpsArithAddFpFp"):
            MODULE.axiomatize_opaque_fp_wrappers(source)

    def test_unknown_core_ops_wrapper_fails(self) -> None:
        source = valid_source() + wrapper("CoreOpsArithPowFpFp")

        with self.assertRaisesRegex(SystemExit, "unexpected.*CoreOpsArithPowFpFp"):
            MODULE.axiomatize_opaque_fp_wrappers(source)


class IteratorModelTests(unittest.TestCase):
    def source(self):
        return "\n".join(
            f'''@[reducible, rust_trait_impl "fixture::{name}"]
impl_def {name} (T : Type _) : Iterator T T := {{
  next := {name}.next T
  zip := unsupported_zip
  map := unsupported_map
}}
'''
            for name in MODULE.ITERATOR_NAMES
        )

    def test_map_and_zip_keep_concrete_next_with_model_defaults(self):
        result = MODULE.normalize_iterator_wrappers(self.source())
        for name in MODULE.ITERATOR_NAMES:
            self.assertIn(f"def {name}", result)
            self.assertIn(f"next := {name}.next T", result)
            self.assertNotIn(f"axiom {name}", result)
        self.assertNotIn("unsupported_", result)
        self.assertNotIn("axiom ", result)

    def test_missing_or_duplicate_dictionary_fails(self):
        with self.assertRaisesRegex(SystemExit, "expected one"):
            MODULE.normalize_iterator_wrappers("")
        with self.assertRaisesRegex(SystemExit, "expected one"):
            MODULE.normalize_iterator_wrappers(self.source() * 2)


if __name__ == "__main__":
    unittest.main()
