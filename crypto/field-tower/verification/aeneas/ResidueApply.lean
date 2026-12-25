import ResidueSpec
import PublicProof

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP TowerSpec
open FieldTower.residues (ResidueTower)

variable {R : Type} [Lean.Grind.CommRing R] [DecidableEq R]

private theorem prepared_reuse {B E : Type} (ops : FieldTower.Base B E)
    (before after : FieldTower.Tower B E) (codec : CoefficientCodec R) (t : Tower R)
    (prepared : Prepared ops before codec t) (reuse : Reusable before after t.width) :
    Prepared ops after codec t := by
  obtain ⟨repr, P, encoding, laws, valid, width, levels, index, cap, fits, _, canonical⟩ := prepared
  obtain ⟨baseSame, widthSame, levelsSame, indexSame, buffers⟩ := reuse
  refine ⟨repr, P, ?_, ?_, valid, ?_, ?_, ?_, cap, fits, buffers, ?_⟩
  · rwa [baseSame]
  · rwa [baseSame]
  · rwa [widthSame]
  · rwa [representedLevels, levelsSame, ← representedLevels]
  · rwa [indexSame]
  · rwa [levelsSame]

private theorem prepared_apply {B E : Type} (ops : FieldTower.Base B E)
    (self : FieldTower.Tower B E) (codec : CoefficientCodec R) (t : Tower R)
    (prepared : Prepared ops self codec t) (op : FieldTower.FieldOp) (a b : Slice U8) :
    FieldTower.Tower.apply ops ops.corecloneCloneInst ops.corecmpPartialEqInst self op a b
      ⦃ result => ByteResult codec t op a.val b.val result.1 ∧ Prepared ops result.2 codec t ⦄ := by
  obtain ⟨repr, P, encoding, laws, valid, width, levels, index, cap, fits, buffers, canonical⟩ := prepared
  apply spec_mono (apply_matches_tower ops self repr codec encoding laws t valid width levels
    index cap fits buffers canonical op a b)
  intro result ⟨value, reuse⟩
  exact ⟨value, prepared_reuse ops self result.2 codec t
    ⟨repr, P, encoding, laws, valid, width, levels, index, cap, fits, buffers, canonical⟩ reuse⟩

/-- Every width specialization preserves readiness when applying a byte
operation, including when operand validation returns an error. -/
theorem residue_apply_matches (self : ResidueTower) (codec : CoefficientCodec R) (t : Tower R)
    (ready : Ready self codec t) (op : FieldTower.FieldOp) (a b : Slice U8) :
    ResidueTower.apply self op a b ⦃ result =>
      ByteResult codec t op a.val b.val result.1 ∧ Ready result.2 codec t ⦄ := by
  cases self <;> simp only [ResidueTower.apply, Ready] at ready ⊢
  all_goals
    apply spec_bind (prepared_apply _ _ codec t ready op a b)
    rintro ⟨status, tower⟩ ⟨value, prepared⟩
    exact (spec_ok _).mpr ⟨value, prepared⟩

/-- The cached counts for each width specialization refer to the same tower
prefix and multiplication schedule used by the generic Rust tower. -/
theorem residue_counts_matches (self : ResidueTower) (codec : CoefficientCodec R) (t : Tower R)
    (ready : Ready self codec t) (op : FieldTower.FieldOp) (width : Usize) :
    ResidueTower.operation_counts self op width ⦃ result =>
      match result with
      | .Ok (degree, count) => ∃ p : Tower R, p.IsPrefix t ∧ p.width = degree.val ∧
          p.width * codec.width = width.val ∧
          count.val = (match op with | .Mul => productsAt p | _ => 0)
      | .Err err => err = .InvalidOperandWidth ∧
          ∀ p : Tower R, p.IsPrefix t → p.width * codec.width ≠ width.val ⦄ := by
  cases self <;> simp only [ResidueTower.operation_counts, Ready] at ready ⊢
  all_goals
    obtain ⟨_, _, _, _, valid, coefficientWidth, _, index, _, _, _, _⟩ := ready
    exact operation_counts_matches_prefix _ _ codec t valid coefficientWidth index op width

theorem ready_valid (self : ResidueTower) (codec : CoefficientCodec R) (t : Tower R)
    (ready : Ready self codec t) : t.Valid ∧ t.width ≤ 256 := by
  cases self <;> simp only [Ready] at ready
  all_goals
    obtain ⟨_, _, _, _, valid, _, _, _, cap, _, _, _⟩ := ready
    exact ⟨valid, cap⟩

end FieldTowerVerification
