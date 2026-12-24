import DescriptorProof
import TowerLevels

/-!
# Checked guarantees for descriptors and level lookup

The functions below are generated from Rust. Read DescriptorSpec.lean for
the ordering of the bytes and retained terms, and BaseSpec.lean and
CodecSpec.lean for the backend contracts.
-/

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP TowerSpec

universe u v w

-- Construction preserves the backend and supplies the exact sparse tower,
-- cached indices and working buffers. All retained coefficients are canonical.
-- Failure reports the first descriptor error.
example {B : Type u} {E : Type v} {R : Type w} {P : (coeff : E) → Prop}
    [Lean.Grind.CommRing R] [DecidableEq R]
    (base : FieldTower.Base B E) (b : B) (repr : (coeff : E) → R) (codec : CoefficientCodec R)
    (codecLaws : CanonicalCodec base b repr codec P) (arithmeticLaws : CanonicalArithmetic base b repr P)
    (desc : Slice U8) :
    FieldTower.Tower.new base base.corecloneCloneInst base.corecmpPartialEqInst b desc ⦃ result =>
      DescriptorResult b repr codec.width P (parseDescriptor codec desc.val) result ⦄ :=
  new_matches_spec base b repr codec codecLaws arithmeticLaws desc

-- Lookup returns the base or the first matching cached extension,
-- and issues InvalidOperandWidth when the byte length matches no level.
example {B : Type u} {E : Type v} (base : FieldTower.Base B E) (self : FieldTower.Tower B E)
    (operandWidth : Usize) :
    FieldTower.Tower.level base base.corecloneCloneInst base.corecmpPartialEqInst
      self operandWidth ⦃ result =>
        let expected := cachedLevel self.width.val operandWidth.val (representedIndex self.index)
        match result with
        | .Ok (t, n, products) => expected = some (t.val, n.val, products.val)
        | .Err error => error = .InvalidOperandWidth ∧ expected = none ⦄ :=
  level_matches_spec base self operandWidth

-- On any successfully constructed tower the match is an exact prefix.
example {B : Type u} {E : Type v} {R : Type w} [Zero R] [DecidableEq R]
    (base : FieldTower.Base B E) (self : FieldTower.Tower B E)
    (codec : CoefficientCodec R) (t : Tower R) (ht : t.Valid)
    (hWidth : self.width.val = codec.width) (hIndex : representedIndex self.index = indicesOf codec.width t)
    (fits : t.width * codec.width ≤ Usize.max) (operandWidth : Usize) :
    FieldTower.Tower.level base base.corecloneCloneInst base.corecmpPartialEqInst self operandWidth ⦃ result =>
      match result with
      | .Ok (depth, degree, _) => ∃ p : Tower R, p.IsPrefix t ∧ p.depth = depth.val ∧
          p.width = degree.val ∧ p.width * codec.width = operandWidth.val
      | .Err err => err = .InvalidOperandWidth ∧
          ∀ p : Tower R, p.IsPrefix t → p.width * codec.width ≠ operandWidth.val ⦄ :=
  level_matches_tower_prefix base self codec t ht hWidth hIndex fits operandWidth

-- The scheduled product count is for this width before mixed-level shortcuts.
example {B : Type u} {E : Type v} {R : Type w} [Zero R] [DecidableEq R]
    (base : FieldTower.Base B E) (self : FieldTower.Tower B E)
    (codec : CoefficientCodec R) (t : Tower R) (ht : t.Valid)
    (hWidth : self.width.val = codec.width) (hIndex : representedIndex self.index = indicesOf codec.width t)
    (op : FieldTower.FieldOp) (operandWidth : Usize) :
    FieldTower.Tower.operation_counts base base.corecloneCloneInst base.corecmpPartialEqInst
      self op operandWidth ⦃ result =>
        match result with
        | .Ok (degree, count) => ∃ p : Tower R, p.IsPrefix t ∧ p.width = degree.val ∧
            p.width * codec.width = operandWidth.val ∧
            count.val = (match op with | .Mul => productsAt p | _ => 0)
        | .Err err => err = .InvalidOperandWidth ∧
            ∀ p : Tower R, p.IsPrefix t → p.width * codec.width ≠ operandWidth.val ⦄ :=
  operation_counts_matches_prefix base self codec t ht hWidth hIndex op operandWidth

end FieldTowerVerification
