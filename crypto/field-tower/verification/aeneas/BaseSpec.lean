import FieldTower

/-!
# Arithmetic backend contract

These laws describe the elementary operations used by the generated tower
code. A coefficient is observed through its mathematical value. Cloning may
change its representation as long as it preserves that value.
-/

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP

universe u v w

structure ArithmeticLaws {B : Type u} {E : Type v} {R : Type w}
    [Lean.Grind.CommRing R] [DecidableEq R]
    (base : FieldTower.Base B E) (b : B) (repr : (coeff : E) → R) : Prop where
  zero : base.zero b ⦃ c => repr c = 0 ⦄
  add : ∀ x y, base.add b x y ⦃ c => repr c = repr x + repr y ⦄
  sub : ∀ x y, base.sub b x y ⦃ c => repr c = repr x - repr y ⦄
  mul : ∀ x y, base.mul b x y ⦃ c => repr c = repr x * repr y ⦄
  add_mul : ∀ sum x y, base.add_mul b sum x y ⦃ c => repr c = repr sum + repr x * repr y ⦄
  clone : ∀ x, base.corecloneCloneInst.clone x ⦃ c => repr c = repr x ⦄
  ne : ∀ x y, base.corecmpPartialEqInst.ne x y ⦃ different =>
    different = decide (repr x ≠ repr y) ⦄


open Aeneas.Std.alloc.vec (Vec)

/-- A backend may use only part of its Rust coefficient type. -/
def AllCoeffs {E : Type v} (P : (coeff : E) → Prop) (xs : List E) : Prop := ∀ x ∈ xs, P x

def ValidTerms {E : Type v} (P : (coeff : E) → Prop) (terms : Vec (Usize × Vec E)) : Prop :=
  ∀ term ∈ terms.val, AllCoeffs P term.2.val

def ValidLevels {E : Type v} (P : (coeff : E) → Prop)
    (levels : List (Usize × Vec (Usize × Vec E))) : Prop :=
  ∀ level ∈ levels, ValidTerms P level.2

/-- Zero establishes the invariant. Arithmetic and copying preserve it. -/
structure CanonicalArithmetic {B : Type u} {E : Type v} {R : Type w}
    [Lean.Grind.CommRing R] [DecidableEq R]
    (base : FieldTower.Base B E) (b : B) (repr : (coeff : E) → R) (P : (coeff : E) → Prop) : Prop where
  zero : base.zero b ⦃ c => P c ∧ repr c = 0 ⦄
  add : ∀ x y, P x → P y → base.add b x y ⦃ c => P c ∧ repr c = repr x + repr y ⦄
  sub : ∀ x y, P x → P y → base.sub b x y ⦃ c => P c ∧ repr c = repr x - repr y ⦄
  mul : ∀ x y, P x → P y → base.mul b x y ⦃ c => P c ∧ repr c = repr x * repr y ⦄
  add_mul : ∀ sum x y, P sum → P x → P y →
    base.add_mul b sum x y ⦃ c => P c ∧ repr c = repr sum + repr x * repr y ⦄
  clone : ∀ x, P x → base.corecloneCloneInst.clone x ⦃ c => P c ∧ repr c = repr x ⦄
  ne : ∀ x y, P x → P y → base.corecmpPartialEqInst.ne x y ⦃ different =>
    different = decide (repr x ≠ repr y) ⦄

end FieldTowerVerification
