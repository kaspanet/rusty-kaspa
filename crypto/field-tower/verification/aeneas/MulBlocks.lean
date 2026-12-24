import MixedProduct
import CoefficientValidity

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP TowerSpec
open Aeneas.Std.alloc.vec (Vec)

universe u v w
variable {B : Type u} {E : Type v} {R : Type w} {P : E → Prop} [Lean.Grind.CommRing R]

omit [Lean.Grind.CommRing R] in
private theorem block_write (xs ys : List R) (start : Nat) (fits : start + ys.length ≤ xs.length) :
    (xs.setSlice! start ys).drop (start + ys.length) = xs.drop (start + ys.length) ∧
    (xs.setSlice! start ys).take (start + ys.length) = xs.take start ++ ys := by
  have ha : (xs.take start).length = start := by rw [List.length_take]; omega
  have hb : (xs.take start ++ ys).length = start + ys.length := by simp only [List.length_append, ha]
  simp only [List.setSlice!, Nat.min_eq_left (show ys.length ≤ xs.length - start by omega), List.take_length]
  constructor
  · exact (show _ from by simpa only [hb] using
      (List.drop_append_length (l₁ := xs.take start ++ ys) (l₂ := xs.drop (start + ys.length))))
  · simpa only [hb] using
      (List.take_append_length (l₁ := xs.take start ++ ys) (l₂ := xs.drop (start + ys.length)))

/-- The loop multiplies a wider element one lower-level block at a time.
Each untouched output block still contains the initial zeros. -/
theorem mul_loop_blocks (base : FieldTower.Base B E) (b : B)
    (levels : Slice (Usize × Vec (Usize × Vec E))) (repr : E → R)
    (p : Tower R) (hp : p.Valid) (depth : Usize) (short wide out : Slice E)
    (stride : Usize) (scratch : Slice E) (start : Usize)
    (hs : stride.val = p.width) (hw : p.width ∣ wide.val.length)
    (ho : out.val.length = wide.val.length) (hd : p.width ∣ start.val)
    (hzero : (out.val.map repr).drop start.val = List.replicate (out.val.length - start.val) 0)
    (vw : AllCoeffs P wide.val) (vo : AllCoeffs P out.val)
    (kernel : ∀ y target tmp : Slice E, y.val.length = p.width → target.val.length = p.width →
      tmp.val.length = scratch.val.length → target.val.map repr = List.replicate p.width 0 →
      AllCoeffs P y.val → AllCoeffs P target.val →
      FieldTower.Tower.add_product base base.corecloneCloneInst base.corecmpPartialEqInst
        b levels depth short y target tmp ⦃ z =>
          z.1.val.length = p.width ∧ z.2.val.length = tmp.val.length ∧ AllCoeffs P z.1.val ∧
          ∀ (S : Type w) [Lean.Grind.CommRing S] (f : RingMap R S) (g : Nat → S),
            p.Realizes f g → p.eval f g (z.1.val.map repr) =
              p.eval f g (short.val.map repr) * p.eval f g (y.val.map repr) ⦄) :
    FieldTower.Tower.mul_loop base base.corecloneCloneInst base.corecmpPartialEqInst b levels depth
      short wide out stride scratch start ⦃ z =>
        z.1.val.length = wide.val.length ∧ z.2.val.length = scratch.val.length ∧ AllCoeffs P z.1.val ∧
        (z.1.val.map repr).take start.val = (out.val.map repr).take start.val ∧
        BlockProducts p (short.val.map repr) (wide.val.map repr) (z.1.val.map repr) start.val ⦄ := by
  have pos := Tower.width_pos hp
  rw [FieldTower.Tower.mul_loop.eq_1]
  by_cases go : start.val < wide.val.length
  · rw [ite_eq_left (show start < wide.len from go)]
    have room := Nat.le_of_dvd (by omega : 0 < wide.val.length - start.val) (Nat.dvd_sub hw hd)
    have := wide.property
    apply spec_bind (Usize.add_spec (by omega : start.val + stride.val ≤ Usize.max))
    intro stop hn
    have hstop : stop.val = start.val + p.width := by rw [hn, hs]
    have hle : start ≤ stop := show start.val ≤ stop.val by omega
    rw [Slice.index_SliceIndexRangeUsizeSliceInst]
    apply spec_bind (core.slice.index.SliceIndexRangeUsizeSlice.index.step_spec
      ⟨start, stop⟩ wide hle (show stop.val ≤ wide.val.length by omega))
    rintro y ⟨hy, hyl⟩
    rw [Slice.index_mut_SliceIndexRangeUsizeSliceInst]
    apply spec_bind (core.slice.index.SliceIndexRangeUsizeSlice.index_mut.step_spec
      ⟨start, stop⟩ out hle (show stop.val ≤ out.val.length by omega))
    rintro ⟨target, back⟩ ⟨ht, htl, hback⟩
    rw [Aeneas.Std.uncurry_apply_pair]
    have diff : stop.val - start.val = p.width := by omega
    have read : y.val.map repr = ((wide.val.map repr).drop start.val).take p.width := by
      rw [hy, List.slice, List.map_take, List.map_drop, diff]
    have initial : target.val.map repr = List.replicate p.width 0 := by
      rw [ht, List.slice, List.map_take, List.map_drop, diff, hzero,
        List.take_replicate, Nat.min_eq_left (by omega)]
    apply spec_bind (kernel y target scratch (hyl.trans diff) (htl.trans diff) rfl initial
      (by rw [hy]; exact vw.slice _ _) (by rw [ht]; exact vo.slice _ _))
    rintro ⟨block, tmp⟩ ⟨hbl, htmp, vb, eval⟩
    rw [Aeneas.Std.uncurry_apply_pair]
    have size : (back block).val.length = out.val.length := by rw [hback]; simp
    have hlen : (block.val.map repr).length = p.width := by rw [List.length_map, hbl]
    have write := block_write (out.val.map repr) (block.val.map repr) start.val
      (by rw [hlen, List.length_map]; omega)
    rw [hlen, ← hstop, ← List.map_setSlice!, ← Slice.setSlice!_val] at write
    have zero : ((back block).val.map repr).drop stop.val =
        List.replicate ((back block).val.length - stop.val) 0 := by
      rw [size, hback, write.1, hstop, ← List.drop_drop, hzero, List.drop_replicate]
      simp only [Nat.sub_sub]
    have next := mul_loop_blocks base b levels repr p hp depth short wide (back block) stride tmp stop
      hs hw (size.trans ho) (by rw [hstop]; exact Nat.dvd_add hd (Nat.dvd_refl _)) zero vw
      (by rw [hback, Slice.setSlice!_val]; exact vo.setSlice _ vb)
      (fun y z s a c d => kernel y z s a c (d.trans htmp))
    apply spec_mono next
    rintro z ⟨len, cap, vz, before, after⟩
    have prefixEq : (z.1.val.map repr).take stop.val =
        (out.val.map repr).take start.val ++ block.val.map repr := by
      rw [before, hback, write.2]
    have prelen : ((out.val.map repr).take start.val).length = start.val := by
      rw [List.length_take, List.length_map]; omega
    refine ⟨len, cap.trans htmp, vz, ?_, ?_⟩
    · have same := congrArg (List.take start.val) prefixEq
      rwa [List.take_take, Nat.min_eq_left (by omega), List.take_append_of_le_length (by omega),
        List.take_take, Nat.min_self] at same
    intro i lo div fits S _ f g model
    by_cases eq : i = start.val
    · subst i
      rw [List.take_drop, ← hstop, prefixEq, List.drop_append_of_le_length (by omega),
        List.drop_of_length_le (by omega), List.nil_append, ← read]
      exact eval S f g model
    · have := Nat.le_of_dvd (show 0 < i - start.val by omega) (Nat.dvd_sub div hd)
      exact after i (by omega) div fits S f g model
  · rw [ite_eq_right (show ¬ start < wide.len from go)]
    apply (spec_ok _).mpr
    refine ⟨ho, rfl, vo, rfl, ?_⟩
    intro i lo _ fits
    rw [List.length_map] at fits
    omega
termination_by wide.val.length - start.val
decreasing_by omega

end FieldTowerVerification
