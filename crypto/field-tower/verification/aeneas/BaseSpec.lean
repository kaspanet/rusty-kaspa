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
    (base : FieldTower.Base B E) (b : B) (repr : E → R) : Prop where
  zero : base.zero b ⦃ c => repr c = 0 ⦄
  add : ∀ x y, base.add b x y ⦃ c => repr c = repr x + repr y ⦄
  sub : ∀ x y, base.sub b x y ⦃ c => repr c = repr x - repr y ⦄
  mul : ∀ x y, base.mul b x y ⦃ c => repr c = repr x * repr y ⦄
  add_mul : ∀ sum x y, base.add_mul b sum x y ⦃ c => repr c = repr sum + repr x * repr y ⦄
  clone : ∀ x, base.corecloneCloneInst.clone x ⦃ c => repr c = repr x ⦄
  ne : ∀ x y, base.corecmpPartialEqInst.ne x y ⦃ different =>
    different = decide (repr x ≠ repr y) ⦄

end FieldTowerVerification
