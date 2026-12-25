import BaseSpec

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP

universe u v w
variable {B : Type u} {E : Type v} {R : Type w} [Lean.Grind.CommRing R] [DecidableEq R]

theorem ArithmeticLaws.canonical {base : FieldTower.Base B E} {b : B} {repr : E → R}
    (laws : ArithmeticLaws base b repr) : CanonicalArithmetic base b repr (fun _ => True) where
  zero := spec_mono laws.zero (fun _ h => ⟨trivial, h⟩)
  add x y _ _ := spec_mono (laws.add x y) (fun _ h => ⟨trivial, h⟩)
  sub x y _ _ := spec_mono (laws.sub x y) (fun _ h => ⟨trivial, h⟩)
  mul x y _ _ := spec_mono (laws.mul x y) (fun _ h => ⟨trivial, h⟩)
  add_mul s x y _ _ _ := spec_mono (laws.add_mul s x y) (fun _ h => ⟨trivial, h⟩)
  clone x _ := spec_mono (laws.clone x) (fun _ h => ⟨trivial, h⟩)
  ne x y _ _ := laws.ne x y

end FieldTowerVerification
