import ResidueDefine
import ResidueApply

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP

/-- Run the production Rust constructor and apply one operation. All byte
slices are arbitrary. The width bounds and backend laws are derived here. -/
theorem residue_new_apply (m desc : Slice U8) (op : FieldTower.FieldOp) (a b : Slice U8) :
    runResidues m desc op a b ⦃ ResidueResult m.val desc.val op a.val b.val ⦄ := by
  unfold runResidues
  apply spec_bind (residue_define_matches m desc)
  intro tower ht
  by_cases valid : ModulusAccepted m.val 512
  · have : Fact (ModulusAccepted m.val 512) := ⟨valid⟩
    simp only [DefinitionResult, dite_eq_left valid, Parsed] at ht
    cases parsed : parseDescriptor (modulusCodec m.val valid) desc.val with
    | error e =>
      rw [parsed] at ht
      change tower = .Err (.Tower e) at ht
      subst tower
      apply (spec_ok _).mpr
      simp [ResidueResult, valid, PublicResult, parsed]
    | ok t =>
      rw [parsed] at ht
      obtain ⟨self, rfl, _, ready⟩ := ht
      obtain ⟨validTower, cap⟩ := ready_valid self _ t ready
      apply spec_bind (residue_apply_matches self _ t ready op a b)
      rintro ⟨status, _⟩ ⟨bytes, _⟩
      apply (spec_ok _).mpr
      simp only [ResidueResult, dite_eq_left valid]
      refine ⟨status, rfl, ?_⟩
      rw [PublicResult, parsed]
      exact ⟨validTower, cap, bytes⟩
  · simp only [DefinitionResult, dite_eq_right valid] at ht
    subst tower
    apply (spec_ok _).mpr
    simp [ResidueResult, valid]

end FieldTowerVerification
