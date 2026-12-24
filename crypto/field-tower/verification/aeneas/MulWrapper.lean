import MulCorrect
import MulBlocks
import ScaleProof
import PublicMath

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP TowerSpec
open Aeneas.Std.alloc.vec (Vec)

universe u v w
variable {B : Type u} {E : Type v} {R : Type w} {P : E → Prop} [Lean.Grind.CommRing R] [DecidableEq R]

theorem mul_matches_tower (base : FieldTower.Base B E) (b : B)
    (levels : Slice (Usize × Vec (Usize × Vec E))) (repr : E → R) (laws : CanonicalArithmetic base b repr P)
    (p q : Tower R) (hpq : p.IsPrefix q) (hq : q.Valid)
    (table : (levels.val.map (fun (k, terms) => (k.val, representedTerms repr terms))).take p.depth = levelsOf p)
    (depth : Usize) (hd : depth.val = p.depth) (short wide out scratch : Slice E)
    (hs : short.val.length = p.width) (hw : wide.val.length = q.width) (ho : out.val.length = q.width)
    (cap : p.width ≤ 256) (space : p.width - 1 ≤ scratch.val.length)
    (valid : ValidLevels P levels.val) (vs : AllCoeffs P short.val) (vw : AllCoeffs P wide.val) :
    FieldTower.Tower.mul base base.corecloneCloneInst base.corecmpPartialEqInst
      b levels depth short wide out scratch ⦃ z =>
        z.1.val.length = q.width ∧ z.2.val.length = scratch.val.length ∧ AllCoeffs P z.1.val ∧
        ∀ (S : Type w) [Lean.Grind.CommRing S] (f : RingMap R S) (g : Nat → S), q.Realizes f g →
          q.eval f g (z.1.val.map repr) = p.eval f g (short.val.map repr) * q.eval f g (wide.val.map repr) ⦄ := by
  have hp := valid_prefix hpq hq
  have pos := Tower.width_pos hp
  unfold FieldTower.Tower.mul
  by_cases unit : short.len = 1#usize
  · have one : p.width = 1 := by simpa [hs] using congrArg UScalar.val unit
    have isp : p = .base := by
      cases p with
      | base => rfl
      | step lower coeffs =>
        have := Tower.width_lt_step hp
        have := Tower.width_pos hp.1
        omega
    subst p
    rw [ite_eq_left unit]
    have idx : 0 < short.val.length := by omega
    apply spec_bind (Slice.index_usize_spec short 0#usize (by simpa using idx))
    intro a ha
    apply spec_bind (scale_matches base b repr laws a wide out (hw.trans ho.symm)
      (by rw [ha]; exact vs.getElem idx) vw)
    rintro scaled ⟨size, vz, vals⟩
    apply (spec_ok _).mpr
    refine ⟨size.trans ho, rfl, vz, ?_⟩
    intro S _ f g model
    have hx : short.val = [a] := by
      rw [ha]
      exact List.eq_getElem_of_length_eq_one short.val (by omega)
    let y : q.Element := ⟨wide.val.map repr, by simpa using hw⟩
    have scaledVal : scaled.val.map repr = (q.scaleElement (repr a) y).val := by
      rw [vals]
      change _ = (wide.val.map repr).map (· * repr a)
      simp only [List.map_map, Function.comp_def]
      exact List.map_congr_left (fun _ _ => Lean.Grind.CommSemiring.mul_comm _ _)
    rw [scaledVal, hx, List.map_cons, List.map_nil]
    have heval := ((Tower.correctProduct_iff_eval ..).mp (q.scalarShortcut_correct hq (repr a) y)).2.2.2.2 S f g model
    have pad := hpq.eval_pad hq f g (xs := [repr a]) rfl
    exact heval.trans (congrArg (· * q.eval f g y.val) pad)
  · rw [ite_eq_right unit]
    apply spec_bind (Usize.sub_spec (x := short.len) (y := 1#usize)
      (show 1 ≤ short.val.length by omega))
    intro last hlast
    have lastVal : last.val = p.width - 1 := by simpa [hs] using hlast.1
    rw [Slice.index_mut_SliceIndexRangeToUsizeSliceInst]
    apply spec_bind (core.slice.index.SliceIndexRangeToUsizeSlice.index_mut.step_spec
      ⟨last⟩ scratch (show last.val ≤ scratch.val.length by omega))
    rintro ⟨tmp, back⟩ ⟨_, htmp, hback⟩
    rw [Aeneas.Std.uncurry_apply_pair]
    apply spec_bind (zero_fill_matches base b repr laws out)
    rintro empty ⟨hlen, ve, zero⟩
    have wideDiv : p.width ∣ wide.val.length := hw.symm ▸ prefix_width_dvd hpq
    have word : 2 * p.width ≤ Usize.max := by scalar_tac
    have loop := mul_loop_blocks base b levels repr p hp depth short wide empty short.len tmp 0#usize
      hs wideDiv (by omega) (by simp) (by simp [zero, hlen]) vw ve
    apply spec_bind (loop (by
      intro y target s hy ht hs' initial vy vt
      apply spec_mono (add_product_canonical base b levels repr laws p hp table depth hd short y target s hs hy ht word
        (by rw [Slice.length, hs']; exact Nat.le_of_eq (htmp.trans lastVal).symm) valid vs vy vt)
      rintro z ⟨size, same, vz, values⟩
      refine ⟨size, same, vz, ?_⟩
      intro S _ f g model
      rw [values, Tower.eval_addElement, Tower.eval_multiply _ _ _ _ _ _ model]
      change p.eval f g (target.val.map repr) + _ = _
      rw [initial, Tower.eval_zero]
      exact Lean.Grind.AddCommMonoid.zero_add _))
    rintro ⟨z, s⟩ ⟨size, _, vz, _, eval⟩
    rw [Aeneas.Std.uncurry_apply_pair]
    apply (spec_ok _).mpr
    refine ⟨size.trans hw, by rw [hback, List.length_setSlice!], vz, ?_⟩
    intro S _ f g model
    exact mixed_product_eval hpq hq _ _ _ (by simpa using hw)
      (by simpa using size.trans hw) eval f g model

end FieldTowerVerification
