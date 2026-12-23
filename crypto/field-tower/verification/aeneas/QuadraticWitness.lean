import Mod17
import Quadratic

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP
open Aeneas.Std.alloc.vec (Vec)

private def mod17Term (i : Usize) (r : Fin 17) : List (Usize × Vec (Fin 17)) :=
  if r = 0 then [] else [(i, Vec.from [r] (by simp; scalar_tac))]

private def mod17QuadraticTerms (r₀ r₁ : Fin 17) : Vec (Usize × Vec (Fin 17)) :=
  Vec.from (mod17Term 0#usize r₀ ++ mod17Term 1#usize r₁) (by
    by_cases h₀ : r₀ = 0 <;> by_cases h₁ : r₁ = 0 <;> simp [mod17Term, h₀, h₁] <;> scalar_tac)

private theorem mod17QuadraticTerms_spec (r₀ r₁ : Fin 17) :
    (mod17QuadraticTerms r₀ r₁).val.map (fun p => (p.1.val, p.2.val.map id)) =
      TowerSpec.sparse [[r₀], [r₁]] := by
  by_cases h₀ : r₀ = 0 <;> by_cases h₁ : r₁ = 0 <;>
    simp [mod17QuadraticTerms, mod17Term, TowerSpec.sparse, List.zipIdx_cons, h₀, h₁, Prod.swap]

private def mod17QuadraticLevels (r₀ r₁ : Fin 17) : Slice (Usize × Vec (Usize × Vec (Fin 17))) :=
  Slice.from [(2#usize, mod17QuadraticTerms r₀ r₁)] (by simp; scalar_tac)

private def pair (a b : Fin 17) : Slice (Fin 17) :=
  Slice.from [a, b] (by simp; scalar_tac)

/-- The quadratic kernel adds the tower product for every Mod17 relation and
every pair of operands, with arbitrary initial output and scratch. -/
theorem add_product_mod17_quadratic_matches_tower
    (r₀ r₁ a₀ a₁ b₀ b₁ old₀ old₁ : Fin 17) (scratch : Slice (Fin 17)) :
    FieldTower.Tower.add_product mod17 mod17.corecloneCloneInst mod17.corecmpPartialEqInst
      () (mod17QuadraticLevels r₀ r₁) 1#usize (pair a₀ a₁) (pair b₀ b₁) (pair old₀ old₁) scratch
      ⦃ result =>
        result.1.val = ((TowerSpec.Tower.quadraticTower r₀ r₁).addElement
          (TowerSpec.Tower.quadraticElement r₀ r₁ old₀ old₁)
          ((TowerSpec.Tower.quadraticTower r₀ r₁).multiply
            (TowerSpec.Tower.quadraticTower_valid r₀ r₁)
            (TowerSpec.Tower.quadraticElement r₀ r₁ a₀ a₁)
            (TowerSpec.Tower.quadraticElement r₀ r₁ b₀ b₁))).val ∧
          result.2 = scratch ⦄ := by
  simpa [pair] using add_product_quadratic_matches_tower mod17 () (mod17QuadraticLevels r₀ r₁)
    (pair a₀ a₁) (pair b₀ b₁) (pair old₀ old₁) scratch id (mod17QuadraticTerms r₀ r₁)
    r₀ r₁ rfl rfl rfl rfl (mod17QuadraticTerms_spec r₀ r₁)
    (fun _ _ => (spec_ok _).mpr rfl) (fun _ _ _ => (spec_ok _).mpr rfl)

#print axioms add_product_mod17_quadratic_matches_tower

end FieldTowerVerification
