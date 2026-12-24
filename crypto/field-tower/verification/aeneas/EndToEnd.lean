import PublicProof
import BaseWitness
import CodecWitness

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP TowerSpec

universe u v w
variable {B : Type u} {E : Type v} {R : Type w} [Lean.Grind.CommRing R] [DecidableEq R]

theorem new_apply_matches (base : FieldTower.Base B E) (backend : B)
    (repr : E → R) (codec : CoefficientCodec R) (encoding : CodecLaws base backend repr codec)
    (laws : ArithmeticLaws base backend repr) (desc : Slice U8)
    (op : FieldTower.FieldOp) (a b : Slice U8) :
    runTower base backend desc op a b ⦃ PublicResult codec desc.val op a.val b.val ⦄ := by
  unfold runTower
  apply spec_bind (new_matches_spec base backend repr codec encoding laws desc)
  intro tower h
  cases tower with
  | Err e =>
    change parseDescriptor codec desc.val = .error e at h
    apply (spec_ok _).mpr
    simp [PublicResult, h]
  | Ok self =>
    obtain ⟨t, parsed, hb, width, levels, index, ht, cap, fits, buffers⟩ := h
    subst backend
    apply spec_bind (apply_matches_tower base self repr codec encoding laws t ht width levels index
      cap fits buffers op a b)
    rintro ⟨result, _⟩ ⟨hr, _⟩
    apply (spec_ok _).mpr
    rw [PublicResult, parsed]
    exact ⟨ht, cap, hr⟩

/-- The earlier script-size version follows without using either operand bound. -/
theorem new_apply_script_size (base : FieldTower.Base B E) (backend : B)
    (repr : E → R) (codec : CoefficientCodec R) (encoding : CodecLaws base backend repr codec)
    (laws : ArithmeticLaws base backend repr) (desc : Slice U8)
    (op : FieldTower.FieldOp) (a b : Slice U8)
    (_ha : a.val.length ≤ 1000000) (_hb : b.val.length ≤ 1000000) :
    runTower base backend desc op a b ⦃ PublicResult codec desc.val op a.val b.val ⦄ :=
  new_apply_matches base backend repr codec encoding laws desc op a b

theorem mod17_new_apply (desc : Slice U8) (op : FieldTower.FieldOp) (a b : Slice U8) :
    runTower mod17 () desc op a b ⦃ PublicResult mod17Codec desc.val op a.val b.val ⦄ :=
  new_apply_matches mod17 () id mod17Codec mod17_codec_laws mod17_arithmetic_laws desc op a b

end FieldTowerVerification
