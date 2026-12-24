import ResidueEndToEnd

/-!
# Production residue API guarantees

Read ResidueSpec.lean for the dispatch and error cases, and PublicSpec.lean
for the byte result. There is no caller-supplied arithmetic or codec hypothesis.
The wide branches use the external primitives in FieldTower/FunsExternal.lean.
-/

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP TowerSpec
open FieldTower.residues (ResidueTower)
open FieldTower.coefficients (Residues)

variable (m desc : Slice U8) (op : FieldTower.FieldOp) (a b : Slice U8)

-- Arbitrary bytes, including all rejection paths.
example : runResidues m desc op a b ⦃ ResidueResult m.val desc.val op a.val b.val ⦄ :=
  residue_new_apply m desc op a b

example : ResidueTower.define m desc ⦃ DefinitionResult m.val desc.val ⦄ :=
  residue_define_matches m desc

example : ModulusAccepted m.val 512 ↔
    2 ≤ littleEndianValue m.val ∧ m.val = littleEndianBytes m.val.length (littleEndianValue m.val) ∧
    256 ^ (m.val.length - 1) ≤ littleEndianValue m.val ∧ m.val.length ≤ 512 :=
  modulus_accepted_iff _ _

section Reuse
variable {R : Type} [Lean.Grind.CommRing R] [DecidableEq R]
variable (self : ResidueTower) (codec : CoefficientCodec R) (t : Tower R) (ready : Ready self codec t)
include ready

-- A successful constructor establishes Ready. Every operation preserves it.
example : ResidueTower.apply self op a b ⦃ result =>
    ByteResult codec t op a.val b.val result.1 ∧ Ready result.2 codec t ⦄ :=
  residue_apply_matches self codec t ready op a b

example (width : Usize) :
    ResidueTower.operation_counts self op width ⦃ result =>
      match result with
      | .Ok (degree, count) => ∃ p : Tower R, p.IsPrefix t ∧ p.width = degree.val ∧
          p.width * codec.width = width.val ∧
          count.val = (match op with | .Mul => productsAt p | _ => 0)
      | .Err err => err = .InvalidOperandWidth ∧
          ∀ p : Tower R, p.IsPrefix t → p.width * codec.width ≠ width.val ⦄ :=
  residue_counts_matches self codec t ready op width
end Reuse

-- Private backend preconditions are established by the public constructor.
section Native
variable (base : Residues U64) [NeZero base.modulus.val]

example : CanonicalArithmetic Native.nativeOps base (Native.repr base.modulus.val) (Native.canonical base) :=
  Native.arithmetic_laws base

example (pos : 0 < base.width.val) (size : base.width.val ≤ 8) (fits : base.modulus.val ≤ 256 ^ base.width.val) :
    CanonicalCodec Native.nativeOps base (Native.repr base.modulus.val)
      (residueCodec base.modulus.val base.width.val pos fits) (Native.canonical base) :=
  Native.codec_laws base pos size fits
end Native

section Wide
variable {bits limbs : Usize} (base : Residues (ruint.Uint bits limbs))
variable [NeZero base.modulus.val]

example : CanonicalArithmetic (Wide.wideOps bits limbs) base (Wide.repr base.modulus.val) (Wide.canonical base) :=
  Wide.arithmetic_laws base

example (pos : 0 < base.width.val) (size : base.width.val * 8 ≤ bits.val)
    (fits : base.modulus.val ≤ 256 ^ base.width.val) :
    CanonicalCodec (Wide.wideOps bits limbs) base (Wide.repr base.modulus.val)
      (residueCodec base.modulus.val base.width.val pos fits) (Wide.canonical base) :=
  Wide.codec_laws base pos size fits
end Wide

end FieldTowerVerification
