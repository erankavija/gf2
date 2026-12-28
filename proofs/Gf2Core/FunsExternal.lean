-- External models for the selected gf2-core extraction.
-- Concrete definitions and trusted declarations are described in WORKAROUNDS.md.
module
public import Aeneas
public import Gf2Core.Types
@[expose] public section
open Aeneas Aeneas.Std Result ControlFlow Error
set_option linter.dupNamespace false
set_option linter.hashCommand false
set_option linter.unusedVariables false
set_option linter.style.whitespace false
set_option linter.style.setOption false
set_option linter.style.longLine false
set_option linter.internalConstructors false

/- You can set the `maxHeartbeats` value with the `-max-heartbeats` CLI option -/
set_option maxHeartbeats 1000000

/- You can set the `maxRecDepth` value with the `-max-recdepth` CLI option -/
set_option maxRecDepth 2048
open gf2_core

/-- [core::fmt::builders::{core::fmt::builders::DebugStruct<'a, 'b>}::field]:
    Source: '/rustc/library/core/src/fmt/builders.rs'
    Name pattern: [core::fmt::builders::{core::fmt::builders::DebugStruct<'a, 'b>}::field]
    Visibility: public -/
@[rust_fun
  "core::fmt::builders::{core::fmt::builders::DebugStruct<'a, 'b>}::field"]
axiom core.fmt.builders.DebugStruct.field
  :
  core.fmt.builders.DebugStruct → Str → Dyn (fun _dyn => core.fmt.Debug
    _dyn) → Result (core.fmt.builders.DebugStruct ×
    (core.fmt.builders.DebugStruct → core.fmt.builders.DebugStruct) ×
    (core.fmt.builders.DebugStruct → core.fmt.builders.DebugStruct →
    (core.fmt.builders.DebugStruct × core.fmt.builders.DebugStruct)))

/-- [core::fmt::builders::{core::fmt::builders::DebugStruct<'a, 'b>}::finish]:
    Source: '/rustc/library/core/src/fmt/builders.rs'
    Name pattern: [core::fmt::builders::{core::fmt::builders::DebugStruct<'a, 'b>}::finish]
    Visibility: public -/
@[rust_fun
  "core::fmt::builders::{core::fmt::builders::DebugStruct<'a, 'b>}::finish"]
axiom core.fmt.builders.DebugStruct.finish
  :
  core.fmt.builders.DebugStruct → Result ((core.result.Result Unit
    core.fmt.Error) × core.fmt.builders.DebugStruct ×
    (core.fmt.builders.DebugStruct → core.fmt.builders.DebugStruct))

/-- [core::fmt::{core::fmt::Formatter<'a>}::debug_struct]:
    Source: '/rustc/library/core/src/fmt/mod.rs'
    Name pattern: [core::fmt::{core::fmt::Formatter<'a>}::debug_struct]
    Visibility: public -/
@[rust_fun "core::fmt::{core::fmt::Formatter<'a>}::debug_struct"]
axiom core.fmt.Formatter.debug_struct
  :
  core.fmt.Formatter → Str → Result (core.fmt.builders.DebugStruct ×
    (core.fmt.builders.DebugStruct → core.fmt.Formatter))

/-- [core::hash::impls::{impl core::hash::Hash for u64}::hash]:
    Source: '/rustc/library/core/src/hash/mod.rs'; this code is generated from a macro invocation at: '/rustc/library/core/src/hash/mod.rs'
    Name pattern: [core::hash::impls::{core::hash::Hash<u64>}::hash]
    Visibility: public -/
@[rust_fun "core::hash::impls::{core::hash::Hash<u64>}::hash"]
axiom U64.Insts.CoreHashHash.hash
  {H : Type _} (HasherInst : core.hash.Hasher H) : Std.U64 → H → Result H

/-- [core::marker::{impl core::hash::Hash for core::marker::PhantomData<T>}::hash]:
    Source: '/rustc/library/core/src/marker.rs'
    Name pattern: [core::marker::{core::hash::Hash<core::marker::PhantomData<@T>>}::hash]
    Visibility: public -/
@[rust_fun
  "core::marker::{core::hash::Hash<core::marker::PhantomData<@T>>}::hash"]
def core.marker.PhantomData.Insts.CoreHashHash.hash
  {T : Type _} {H : Type _} (hashHasherInst : core.hash.Hasher H)
  (_ : core.marker.PhantomData T) (state : H) : Result H :=
  ok state

/-- [core::marker::{impl core::cmp::PartialEq<core::marker::PhantomData<T>> for core::marker::PhantomData<T>}::eq]:
    Source: '/rustc/library/core/src/marker.rs'
    Name pattern: [core::marker::{core::cmp::PartialEq<core::marker::PhantomData<@T>, core::marker::PhantomData<@T>>}::eq]
    Visibility: public -/
@[rust_fun
  "core::marker::{core::cmp::PartialEq<core::marker::PhantomData<@T>, core::marker::PhantomData<@T>>}::eq"]
def core.marker.PhantomData.Insts.CoreCmpPartialEqPhantomData.eq
  {T : Type _} (_ _ : core.marker.PhantomData T) : Result Bool :=
  ok true

/-- [core::marker::{impl core::clone::Clone for core::marker::PhantomData<T>}::clone]:
    Source: '/rustc/library/core/src/marker.rs'
    Name pattern: [core::marker::{core::clone::Clone<core::marker::PhantomData<@T>>}::clone]
    Visibility: public -/
@[rust_fun
  "core::marker::{core::clone::Clone<core::marker::PhantomData<@T>>}::clone"]
def core.marker.PhantomData.Insts.CoreCloneClone.clone
  {T : Type _} (q : core.marker.PhantomData T) :
  Result (core.marker.PhantomData T) :=
  ok q

/-- [core::num::{u64}::wrapping_neg]:
    Source: '/rustc/library/core/src/num/uint_macros.rs'; this code is generated from a macro invocation at: '/rustc/library/core/src/num/mod.rs'
    Name pattern: [core::num::{u64}::wrapping_neg]
    Visibility: public -/
@[rust_fun "core::num::{u64}::wrapping_neg"]
def core.num.U64.wrapping_neg (x : Std.U64) : Result Std.U64 :=
  ok (UScalar.wrapping_sub (⟨0#64⟩ : Std.U64) x)

/-- [core::num::{u64}::trailing_zeros]:
    Source: '/rustc/library/core/src/num/uint_macros.rs'; this code is generated from a macro invocation at: '/rustc/library/core/src/num/mod.rs'
    Name pattern: [core::num::{u64}::trailing_zeros]
    Visibility: public -/
@[rust_fun "core::num::{u64}::trailing_zeros"]
axiom core.num.U64.trailing_zeros : Std.U64 → Result Std.U32

/-- [core::num::{u128}::saturating_mul]:
    Source: '/rustc/library/core/src/num/uint_macros.rs'; this code is generated from a macro invocation at: '/rustc/library/core/src/num/mod.rs'
    Name pattern: [core::num::{u128}::saturating_mul]
    Visibility: public -/
@[rust_fun "core::num::{u128}::saturating_mul"]
axiom core.num.U128.saturating_mul : Std.U128 → Std.U128 → Result Std.U128

/-- [core::ops::arith::{impl core::ops::arith::Add<u128, u128> for u128}::add]:
    Source: '/rustc/library/core/src/ops/arith.rs'; this code is generated from a macro invocation at: '/rustc/library/core/src/ops/arith.rs'
    Name pattern: [core::ops::arith::{core::ops::arith::Add<u128, u128, u128>}::add]
    Visibility: public -/
@[rust_fun "core::ops::arith::{core::ops::arith::Add<u128, u128, u128>}::add"]
def U128.Insts.CoreOpsArithAddU128U128.add (x y : Std.U128) : Result Std.U128 :=
  UScalar.add x y

/-- [core::ops::arith::{impl core::ops::arith::AddAssign<u128> for u128}::add_assign]:
    Source: '/rustc/library/core/src/ops/arith.rs'; this code is generated from a macro invocation at: '/rustc/library/core/src/ops/arith.rs'
    Name pattern: [core::ops::arith::{core::ops::arith::AddAssign<u128, u128>}::add_assign]
    Visibility: public -/
@[rust_fun
  "core::ops::arith::{core::ops::arith::AddAssign<u128, u128>}::add_assign"]
def U128.Insts.CoreOpsArithAddAssignU128.add_assign (x y : Std.U128) : Result Std.U128 :=
  UScalar.add x y

/-- [gf2_core::field::vec::{impl core::clone::Clone for gf2_core::field::vec::FieldVec<F>}::clone]:
    Source: 'crates/gf2-core/src/field/vec.rs'
    Visibility: public -/
axiom field.vec.FieldVec.Insts.CoreCloneClone.clone
  {F : Type _} (corecloneCloneInst : core.clone.Clone F) :
  field.vec.FieldVec F → Result (field.vec.FieldVec F)

/-- [gf2_core::field::vec::{impl core::fmt::Debug for gf2_core::field::vec::FieldVec<F>}::fmt]:
    Source: 'crates/gf2-core/src/field/vec.rs'
    Visibility: public -/
axiom field.vec.FieldVec.Insts.CoreFmtDebug.fmt
  {F : Type _} (corefmtDebugInst : core.fmt.Debug F) :
  field.vec.FieldVec F → core.fmt.Formatter → Result ((core.result.Result
    Unit core.fmt.Error) × core.fmt.Formatter)

/-- [gf2_core::field::vec::{impl core::cmp::Eq for gf2_core::field::vec::FieldVec<F>}::assert_fields_are_eq]:
    Source: 'crates/gf2-core/src/field/vec.rs'
    Visibility: public -/
axiom field.vec.FieldVec.Insts.CoreCmpEq.assert_fields_are_eq
  {F : Type _} (corecmpEqInst : core.cmp.Eq F) :
  field.vec.FieldVec F → Result Unit

/-- [gf2_core::field::vec::{impl core::cmp::PartialEq<gf2_core::field::vec::FieldVec<F>> for gf2_core::field::vec::FieldVec<F>}::eq]:
    Source: 'crates/gf2-core/src/field/vec.rs'
    Visibility: public -/
axiom field.vec.FieldVec.Insts.CoreCmpPartialEqFieldVec.eq
  {F : Type _} (corecmpPartialEqInst : core.cmp.PartialEq F F) :
  field.vec.FieldVec F → field.vec.FieldVec F → Result Bool

/-- [gf2_core::field::matrix::{impl gf2_core::field::matrix::CellStore<F> for gf2_core::field::vec::FieldVec<F>}::into_vec]:
    Source: 'crates/gf2-core/src/field/matrix.rs'
    Visibility: public -/
def field.vec.FieldVec.Insts.Gf2_coreFieldMatrixCellStore.into_vec
  {F : Type _} (corecloneCloneInst : core.clone.Clone F) (corefmtDebugInst :
  core.fmt.Debug F) (corecmpEqInst : core.cmp.Eq F) (x : field.vec.FieldVec F) :
  Result (field.vec.FieldVec F) := ok x

/-- [gf2_core::field::matrix::{impl gf2_core::field::matrix::CellStore<F> for gf2_core::field::vec::FieldVec<F>}::vec_mut]:
    Source: 'crates/gf2-core/src/field/matrix.rs'
    Visibility: public -/
def field.vec.FieldVec.Insts.Gf2_coreFieldMatrixCellStore.vec_mut
  {F : Type _} (corecloneCloneInst : core.clone.Clone F) (corefmtDebugInst :
  core.fmt.Debug F) (corecmpEqInst : core.cmp.Eq F) (x : field.vec.FieldVec F) :
  Result ((field.vec.FieldVec F) ×
    (field.vec.FieldVec F → field.vec.FieldVec F)) := ok (x, id)

/-- [gf2_core::field::matrix::{impl gf2_core::field::matrix::CellStore<F> for gf2_core::field::vec::FieldVec<F>}::vec]:
    Source: 'crates/gf2-core/src/field/matrix.rs'
    Visibility: public -/
def field.vec.FieldVec.Insts.Gf2_coreFieldMatrixCellStore.vec
  {F : Type _} (corecloneCloneInst : core.clone.Clone F) (corefmtDebugInst :
  core.fmt.Debug F) (corecmpEqInst : core.cmp.Eq F) (x : field.vec.FieldVec F) :
  Result (field.vec.FieldVec F) := ok x

/-- [gf2_core::field::matrix::{impl gf2_core::field::matrix::CellStore<F> for gf2_core::field::vec::FieldVec<F>}::from_vec]:
    Source: 'crates/gf2-core/src/field/matrix.rs'
    Visibility: public -/
def field.vec.FieldVec.Insts.Gf2_coreFieldMatrixCellStore.from_vec
  {F : Type _} (corecloneCloneInst : core.clone.Clone F) (corefmtDebugInst :
  core.fmt.Debug F) (corecmpEqInst : core.cmp.Eq F) (x : field.vec.FieldVec F) :
  Result (field.vec.FieldVec F) := ok x

/-- [gf2_core::field::traits::FiniteField::zero_hint]:
    Source: 'crates/gf2-core/src/field/traits.rs'
    Visibility: public -/
@[trait_default]
axiom field.traits.FiniteField.zero_hint.default
  {Self : Type _} {Clause0_Cells : Type _} {Clause0_Characteristic : Type _}
  {Clause0_Wide : Type _} (FiniteFieldInst : field.traits.FiniteField Self
  Clause0_Cells Clause0_Characteristic Clause0_Wide) :
  Result (Option Self)

/-- [gf2_core::field::traits::FiniteField::cardinality_log2_hint]:
    Source: 'crates/gf2-core/src/field/traits.rs'
    Visibility: public -/
@[trait_default]
def field.traits.FiniteField.cardinality_log2_hint.default
  {Self : Type _} {Clause0_Cells : Type _} {Clause0_Characteristic : Type _}
  {Clause0_Wide : Type _} (FiniteFieldInst : field.traits.FiniteField Self
  Clause0_Cells Clause0_Characteristic Clause0_Wide) :
  Result (Option Std.U32) := ok none

/-- [gf2_core::field::traits::FiniteField::mul_product_sum_wide]:
    Source: 'crates/gf2-core/src/field/traits.rs'
    Visibility: public -/
@[trait_default]
axiom field.traits.FiniteField.mul_product_sum_wide.default
  {Self : Type _} {Clause0_Cells : Type _} {Clause0_Characteristic : Type _}
  {Clause0_Wide : Type _} (FiniteFieldInst : field.traits.FiniteField Self
  Clause0_Cells Clause0_Characteristic Clause0_Wide) :
  Self → Self → Result Clause0_Wide

/-- [gf2_core::field::traits::FiniteField::reduce_product_sum_wide]:
    Source: 'crates/gf2-core/src/field/traits.rs'
    Visibility: public -/
@[trait_default]
axiom field.traits.FiniteField.reduce_product_sum_wide.default
  {Self : Type _} {Clause0_Cells : Type _} {Clause0_Characteristic : Type _}
  {Clause0_Wide : Type _} (FiniteFieldInst : field.traits.FiniteField Self
  Clause0_Cells Clause0_Characteristic Clause0_Wide) :
  Clause0_Wide → Result Self

/-- [gf2_core::gfp::specialized::batch_mul_mersenne31]:
    Source: 'crates/gf2-core/src/gfp/specialized.rs'
    Visibility: public -/
axiom gfp.specialized.batch_mul_mersenne31
  :
  Slice Std.U32 → Slice Std.U32 → Slice Std.U32 → Result (Slice Std.U32)

/-- [gf2_core::gfp::specialized::batch_mul_add_mersenne31]:
    Source: 'crates/gf2-core/src/gfp/specialized.rs'
    Visibility: public -/
axiom gfp.specialized.batch_mul_add_mersenne31
  :
  Slice Std.U32 → Slice Std.U32 → Slice Std.U32 → Result (Slice Std.U32)

/-- [gf2_core::gfp::specialized::batch_dot_mersenne31]:
    Source: 'crates/gf2-core/src/gfp/specialized.rs'
    Visibility: public -/
axiom gfp.specialized.batch_dot_mersenne31
  : Slice Std.U32 → Slice Std.U32 → Result Std.U32

/-- [gf2_core::gfpn::cubic::{impl core::fmt::Debug for gf2_core::gfpn::cubic::CubicExtWide<W>}::fmt]:
    Source: 'crates/gf2-core/src/gfpn/cubic.rs'
    Visibility: public -/
axiom gfpn.cubic.CubicExtWide.Insts.CoreFmtDebug.fmt
  {W : Type _} (corefmtDebugInst : core.fmt.Debug W) :
  gfpn.cubic.CubicExtWide W → core.fmt.Formatter → Result
    ((core.result.Result Unit core.fmt.Error) × core.fmt.Formatter)

/-- [gf2_core::gfpn::quadratic::{impl core::fmt::Debug for gf2_core::gfpn::quadratic::QuadraticExtWide<W>}::fmt]:
    Source: 'crates/gf2-core/src/gfpn/quadratic.rs'
    Visibility: public -/
axiom gfpn.quadratic.QuadraticExtWide.Insts.CoreFmtDebug.fmt
  {W : Type _} (corefmtDebugInst : core.fmt.Debug W) :
  gfpn.quadratic.QuadraticExtWide W → core.fmt.Formatter → Result
    ((core.result.Result Unit core.fmt.Error) × core.fmt.Formatter)
