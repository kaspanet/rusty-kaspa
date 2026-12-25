import PublicMath
import ApplyChecks
import ApplyArithmetic
import MulWrapper
import DescriptorProof

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP TowerSpec
open Aeneas.Std.alloc.vec (Vec)

universe u v w
variable {B : Type u} {E : Type v} {R : Type w} {P : E → Prop} [Lean.Grind.CommRing R] [DecidableEq R]

private theorem max_bytes (a b w : Nat) : max a b * w = max (a * w) (b * w) := by
  rcases Nat.le_total a b with h | h
  · rw [Nat.max_eq_right h, Nat.max_eq_right (Nat.mul_le_mul_right w h)]
  · rw [Nat.max_eq_left h, Nat.max_eq_left (Nat.mul_le_mul_right w h)]

private theorem encoded_operand (codec : CoefficientCodec R) (t : Tower R)
    (ht : t.Valid) (fits : t.width * codec.width ≤ Usize.max)
    (bytes : List U8) (x : List R) (d n : Nat)
    (level : findLevel codec.width bytes.length ((levelsOf t).map Prod.fst) = some (d, n))
    (decoded : codec.decodeBytes bytes = some x) :
    ∃ p : Tower R, p.IsPrefix t ∧ p.depth = d ∧ p.width = n ∧
      x.length = n ∧ bytes = codec.encodeBytes x ∧ (d = 0 → n = 1) := by
  obtain ⟨p, hp, hd, hn, hw⟩ :=
    (findLevel_eq_some_iff t ht _ _ _ _ codec.width_pos fits).mp level
  have length := findLevel_success_width ht codec.width_pos fits level
  exact ⟨p, hp, hd, hn, codec.decodeBytes_length bytes x n length decoded,
    (codec.decodeBytes_eq_some_iff bytes x (by rw [length]; exact Nat.dvd_mul_left ..)).mp decoded,
    fun h => findLevel_base_degree ht codec.width_pos fits (h ▸ level)⟩

/-- All three operations preserve the reusable tower on success or failure. -/
theorem apply_matches_tower (base : FieldTower.Base B E) (self : FieldTower.Tower B E)
    (repr : E → R) (codec : CoefficientCodec R) (encoding : CanonicalCodec base self.base repr codec P)
    (laws : CanonicalArithmetic base self.base repr P) (t : Tower R) (ht : t.Valid)
    (width : self.width.val = codec.width) (levels : representedLevels repr self = levelsOf t)
    (index : representedIndex self.index = indicesOf codec.width t)
    (cap : t.width ≤ 256) (fits : t.width * codec.width ≤ Usize.max) (buffers : BufferShape self t.width)
    (valid : ValidLevels P self.levels.val) (op : FieldTower.FieldOp) (a b : Slice U8) :
    FieldTower.Tower.apply base base.corecloneCloneInst base.corecmpPartialEqInst self op a b
      ⦃ result => ByteResult codec t op a.val b.val result.1 ∧ Reusable self result.2 t.width ⦄ := by
  apply apply_checks base self repr codec encoding t ht width index fits buffers op a b
    (ByteResult codec t op a.val b.val)
  · exact operand_error_of_check codec t ht fits a.val b.val
  intro ta da tb db capacity decoded ready vx vy hi
  let i : DecodedOperands R := ⟨ta.val, da.val, tb.val, db.val,
    (decoded.lhs.val.take da.val).map repr, (decoded.rhs.val.take db.val).map repr⟩
  change checkOperands _ _ _ _ = .ok i at hi
  obtain ⟨la, lb, left, right⟩ := checked_inputs hi
  obtain ⟨p, hp, pd, pw, hx, ha, _⟩ :=
    encoded_operand codec t ht fits a.val i.left i.leftLevel i.leftDegree la left
  obtain ⟨q, hq, qd, qw, hy, hb, _⟩ :=
    encoded_operand codec t ht fits b.val i.right i.rightLevel i.rightDegree lb right
  obtain ⟨r, pr, qr, rt, depth, deg⟩ := common_target ht hp hq
  obtain ⟨hbase, hwidth, hlevels, hindex, sizes⟩ := ready
  have table : representedLevels repr decoded = levelsOf t := by
    rw [← levels, representedLevels, representedLevels, hlevels]
  apply spec_mono (apply_decoded_matches base decoded repr codec (by rwa [hbase]) (by rwa [hbase])
    t p q r ht table fits cap sizes pr qr rt deg op ta da tb db capacity pd pw qd qw
    (by rwa [hlevels]) vx vy)
  rintro ⟨bytes, next⟩ ⟨⟨base', width', levels', index', sizes'⟩, z, hz, enc, value⟩
  refine ⟨?_, base'.trans hbase, width'.trans hwidth, levels'.trans hlevels, index'.trans hindex, sizes'⟩
  refine ⟨p, q, r, i.left, i.right, z, pr, qr, rt, depth, hx.trans pw.symm, hy.trans qw.symm,
    hz, ha, hb, enc, ?_, exact_coefficients r p q (valid_prefix rt ht) pr qr op _ _ _
      (hx.trans pw.symm) (hy.trans qw.symm) hz value, value⟩
  rw [ha, hb, enc, codec.encodeBytes_length, codec.encodeBytes_length, codec.encodeBytes_length,
    hx, hy, hz, deg, pw, qw, max_bytes]

/-- Rejection has no scratch-size precondition. Both width checks precede either
decode, and construction errors take priority over operand errors. -/
theorem new_apply_error (base : FieldTower.Base B E) (backend : B)
    (repr : E → R) (codec : CoefficientCodec R) (encoding : CanonicalCodec base backend repr codec P)
    (laws : CanonicalArithmetic base backend repr P) (desc : Slice U8)
    (op : FieldTower.FieldOp) (a b : Slice U8) (e : FieldTower.TowerError)
    (bad : (match parseDescriptor codec desc.val with
      | .error err => .error err
      | .ok t => checkOperands codec ((levelsOf t).map Prod.fst) a.val b.val) =
        (Except.error e : Except FieldTower.TowerError (DecodedOperands R))) :
    runTower base backend desc op a b ⦃ result => result = .Err e ⦄ := by
  unfold runTower
  apply spec_bind (new_matches_spec base backend repr codec encoding laws desc)
  intro tower h
  cases tower with
  | Err err =>
    change parseDescriptor codec desc.val = .error err at h
    simp only [h, Except.error.injEq] at bad
    exact (spec_ok _).mpr (by rw [bad])
  | Ok self =>
    obtain ⟨t, parsed, hb, width, _, index, ht, _, fits, buffers, _⟩ := h
    subst backend
    simp only [parsed] at bad
    apply spec_bind (apply_checks base self repr codec encoding t ht width index fits buffers op a b
      (fun status => status = .Err e)
      (by
        intro err h
        rw [h] at bad
        cases bad
        rfl)
      (by
        intro ta da tb db capacity decoded _ _ _ ok
        rw [ok] at bad
        contradiction))
    rintro ⟨status, _⟩ ⟨same, _⟩
    exact (spec_ok _).mpr same

end FieldTowerVerification
