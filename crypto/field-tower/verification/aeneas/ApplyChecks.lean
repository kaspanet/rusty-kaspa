import CodecRefinement
import PublicMath

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP TowerSpec
open Aeneas.Std.alloc.vec (Vec)
open Aeneas.Std.core.result.Result.Insts

universe u v w
variable {B : Type u} {E : Type v} {R : Type w} {P : E → Prop}

private theorem written_prefix (v : Vec E) (s : Slice E) (n : Usize) (h : s.val.length = n.val)
    (le : n.val ≤ v.val.length) : (v.val.setSlice! 0 s.val).take n.val = s.val := by
  rw [List.setSlice!, h]
  simp only [List.take_zero, List.nil_append, Nat.sub_zero, Nat.min_eq_left le,
    List.take_of_length_le (Nat.le_of_eq h), Nat.zero_add]
  rw [List.take_append_of_le_length (by omega), List.take_of_length_le (by omega)]

variable [Lean.Grind.CommRing R] [DecidableEq R]

/-- The two length checks precede both decodes. Even a partial write
on error leaves all the reusable buffer lengths intact. -/
theorem apply_checks (base : FieldTower.Base B E) (self : FieldTower.Tower B E)
    (repr : E → R) (codec : CoefficientCodec R) (laws : CanonicalCodec base self.base repr codec P)
    (t : Tower R) (ht : t.Valid) (width : self.width.val = codec.width)
    (index : representedIndex self.index = indicesOf codec.width t)
    (fits : t.width * codec.width ≤ Usize.max) (buffers : BufferShape self t.width)
    (op : FieldTower.FieldOp) (left right : Slice U8)
    (post : core.result.Result (Vec U8) FieldTower.TowerError → Prop)
    (failure : ∀ e, checkOperands codec ((levelsOf t).map Prod.fst) left.val right.val =
      .error e → post (.Err e))
    (success : ∀ (ta da tb db capacity : Usize) (decoded : FieldTower.Tower B E),
      Reusable self decoded t.width →
      AllCoeffs P (decoded.lhs.val.take da.val) → AllCoeffs P (decoded.rhs.val.take db.val) →
      checkOperands codec ((levelsOf t).map Prod.fst) left.val right.val =
        .ok ⟨ta.val, da.val, tb.val, db.val, (decoded.lhs.val.take da.val).map repr,
          (decoded.rhs.val.take db.val).map repr⟩ →
        FieldTower.Tower.apply_decoded base base.corecloneCloneInst base.corecmpPartialEqInst
          decoded op (ta, da) (tb, db) capacity ⦃ out => post (.Ok out.1) ∧ Reusable self out.2 t.width ⦄) :
    FieldTower.Tower.apply base base.corecloneCloneInst base.corecmpPartialEqInst
      self op left right ⦃ result => post result.1 ∧ Reusable self result.2 t.width ⦄ := by
  have reused : Reusable self self t.width := ⟨rfl, rfl, rfl, rfl, buffers⟩
  unfold FieldTower.Tower.apply
  apply spec_bind (level_matches_findLevel base self codec t ht width index fits left.len)
  intro la hla
  cases la with
  | Err err =>
    obtain ⟨rfl, he⟩ := hla
    rw [Slice.len_val] at he
    simp only [CoreOpsTry.branch, bind_ok, CoreOpsTry_traitFromResidualResult.from_residual, bind_tc_ok, spec_ok]
    exact ⟨failure .InvalidOperandWidth (by simp [checkOperands, he]), reused⟩
  | Ok pair =>
    obtain ⟨ta, da, _⟩ := pair
    change findLevel codec.width left.len.val _ = some (ta.val, da.val) at hla
    rw [Slice.len_val] at hla
    simp only [CoreOpsTry.branch, bind_ok]
    apply spec_bind (level_matches_findLevel base self codec t ht width index fits right.len)
    intro lb hlb
    cases lb with
    | Err err =>
      obtain ⟨rfl, he⟩ := hlb
      rw [Slice.len_val] at he
      simp only [bind_ok, CoreOpsTry_traitFromResidualResult.from_residual, bind_tc_ok, spec_ok]
      exact ⟨failure .InvalidOperandWidth (by simp [checkOperands, hla, he]), reused⟩
    | Ok pair =>
      obtain ⟨tb, db, _⟩ := pair
      change findLevel codec.width right.len.val _ = some (tb.val, db.val) at hlb
      rw [Slice.len_val] at hlb
      simp only [bind_ok]
      obtain ⟨p, hp, _, pw, plen⟩ := (findLevel_eq_some_iff t ht _ _ _ _ codec.width_pos fits).mp hla
      obtain ⟨q, hq, _, qw, qlen⟩ := (findLevel_eq_some_iff t ht _ _ _ _ codec.width_pos fits).mp hlb
      obtain ⟨ls, rs, rest⟩ := buffers
      have le : da.val ≤ self.lhs.val.length := by rw [ls, ← pw]; exact hp.width_le ht
      have re : db.val ≤ self.rhs.val.length := by rw [rs, ← qw]; exact hq.width_le ht
      apply spec_bind (Vec.index_mut_RangeTo_spec self.lhs ⟨da⟩ le)
      rintro ⟨x, setX⟩ ⟨_, lx, backX⟩
      rw [Aeneas.Std.uncurry_apply_pair]
      change x.val.length = da.val at lx
      apply spec_bind (decode_matches_codec base self.base repr codec laws self.width left x width
        (by rw [lx, ← pw, plen]))
      rintro ⟨cx, x'⟩ ⟨nx, hx⟩
      rw [Aeneas.Std.uncurry_apply_pair]
      have lenX : (setX x').val.length = t.width := by rw [backX, List.length_setSlice!, ls]
      cases cx with
      | Err err =>
        obtain ⟨rfl, he⟩ := hx
        simp only [bind_ok, CoreOpsTry_traitFromResidualResult.from_residual, bind_tc_ok, spec_ok]
        exact ⟨failure .NonCanonicalElement (by simp [checkOperands, hla, hlb, he]),
          rfl, rfl, rfl, rfl, lenX, rs, rest⟩
      | Ok _ =>
        obtain ⟨vx, hx⟩ := hx
        change some (x'.val.map repr) = codec.decodeBytes left.val at hx
        simp only [bind_ok]
        apply spec_bind (Vec.index_mut_RangeTo_spec self.rhs ⟨db⟩ re)
        rintro ⟨y, setY⟩ ⟨_, ly, backY⟩
        rw [Aeneas.Std.uncurry_apply_pair]
        change y.val.length = db.val at ly
        apply spec_bind (decode_matches_codec base self.base repr codec laws self.width right y width
          (by rw [ly, ← qw, qlen]))
        rintro ⟨cy, y'⟩ ⟨ny, hy⟩
        rw [Aeneas.Std.uncurry_apply_pair]
        have lenY : (setY y').val.length = t.width := by rw [backY, List.length_setSlice!, rs]
        let updated := { self with lhs := setX x', rhs := setY y' }
        have ready : Reusable self updated t.width := ⟨rfl, rfl, rfl, rfl, lenX, lenY, rest⟩
        cases cy with
        | Err err =>
          obtain ⟨rfl, he⟩ := hy
          simp only [bind_ok, CoreOpsTry_traitFromResidualResult.from_residual, bind_tc_ok, spec_ok]
          exact ⟨failure .NonCanonicalElement (by simp [checkOperands, hla, hlb, ← hx, he]), ready⟩
        | Ok _ =>
          obtain ⟨vy, hy⟩ := hy
          change some (y'.val.map repr) = codec.decodeBytes right.val at hy
          simp only [bind_ok, lift]
          have ax : updated.lhs.val.take da.val = x'.val := by
            change (setX x').val.take _ = _
            rw [backX, written_prefix self.lhs x' da (nx.trans lx) le]
          have ay : updated.rhs.val.take db.val = y'.val := by
            change (setY y').val.take _ = _
            rw [backY, written_prefix self.rhs y' db (ny.trans ly) re]
          apply spec_bind (success ta da tb db _ updated ready (ax.symm ▸ vx) (ay.symm ▸ vy)
            (by simp only [checkOperands, hla, hlb, ← hx, ← hy, ax, ay]))
          rintro ⟨bytes, next⟩ result
          rw [Aeneas.Std.uncurry_apply_pair]
          exact (spec_ok _).mpr result

end FieldTowerVerification
