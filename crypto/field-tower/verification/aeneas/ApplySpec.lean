import DescriptorSpec

/-!
# Byte operands and results

The operand widths are checked before either operand is decoded.
Coefficients occupy consecutive fixed-width chunks, from low to high.
A shorter tower operand is embedded by appending high zero coefficients.
-/

namespace FieldTowerVerification

open Aeneas Aeneas.Std

universe w
variable {R : Type w}

structure DecodedOperands (R : Type w) where
  leftLevel : Nat
  leftDegree : Nat
  rightLevel : Nat
  rightDegree : Nat
  left : List R
  right : List R

def checkOperands (codec : CoefficientCodec R) (degrees : List Nat) (a b : List U8) :
    Except FieldTower.TowerError (DecodedOperands R) :=
  match findLevel codec.width a.length degrees with
  | none => .error .InvalidOperandWidth
  | some (ta, da) =>
    match findLevel codec.width b.length degrees with
    | none => .error .InvalidOperandWidth
    | some (tb, db) =>
      match codec.decodeBytes a with
      | none => .error .NonCanonicalElement
      | some x =>
        match codec.decodeBytes b with
        | none => .error .NonCanonicalElement
        | some y => .ok ⟨ta, da, tb, db, x, y⟩

variable [Lean.Grind.CommRing R]

def promoteCoefficients (n : Nat) (xs : List R) : List R :=
  xs ++ List.replicate (n - xs.length) 0

end FieldTowerVerification
