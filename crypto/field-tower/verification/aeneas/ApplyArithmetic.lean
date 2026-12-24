import AddSubProof
import CodecRefinement
import MulWrapper

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP TowerSpec
open Aeneas.Std.alloc.vec (Vec)

universe u v w
variable {B : Type u} {E : Type v} {R : Type w} {P : E → Prop} [Lean.Grind.CommRing R] [DecidableEq R]

theorem take_prefix_levels {t p : Tower R} (h : p.IsPrefix t) :
    (levelsOf t).take p.depth = levelsOf p := by
  induction h with
  | refl => exact List.take_of_length_le (by simp)
  | @step lower coeffs h ih =>
    rw [levelsOf, List.take_append_of_le_length (by simpa using h.depth_le), ih]

omit [Lean.Grind.CommRing R] [DecidableEq R] in
private theorem prefix_trans {p q t : Tower R} (a : p.IsPrefix q) (b : q.IsPrefix t) : p.IsPrefix t := by
  induction b with
  | refl => exact a
  | step _ ih => exact .step ih

omit [DecidableEq R] in
private theorem set_padding (repr : E → R) (v : Vec E) (s z : Slice E)
    (n d : Nat) (hd : d ≤ n) (hs : s.val = v.val.slice 0 n) (len : s.val.length = n)
    (fill : z.val.map repr = List.replicate (n - d) 0) :
    (s.val.setSlice! d z.val).map repr =
      promoteCoefficients n ((v.val.take d).map repr) := by
  have size := congrArg List.length hs
  simp only [List.slice, Nat.sub_zero, List.drop_zero, List.length_take] at size hs
  have eq : d + (n - d) = n := by omega
  rw [List.map_setSlice!, fill, List.setSlice!, List.length_map, len, List.length_replicate,
    Nat.min_self, List.take_replicate, Nat.min_self, eq,
    List.drop_of_length_le (by rw [List.length_map, len]), List.append_nil, ← List.map_take,
    hs, List.take_take, Nat.min_eq_left hd, promoteCoefficients, List.length_map, List.length_take,
    Nat.min_eq_left (by omega)]

omit [DecidableEq R] in
private theorem evaluate_sum (t p q : Tower R) (ht : t.Valid) (pr : p.IsPrefix t) (qr : q.IsPrefix t)
    (op : FieldTower.FieldOp) (sub : Bool) (hop : op = if sub then .Sub else .Add)
    (a b result : List R) (ha : a.length = p.width) (hb : b.length = q.width)
    (hz : result = List.zipWith (if sub then (· - ·) else (· + ·))
      (promoteCoefficients t.width a) (promoteCoefficients t.width b))
    {S : Type w} [Lean.Grind.CommRing S] (f : RingMap R S) (g : Nat → S) (model : t.Realizes f g) :
    t.eval f g result = evalOp op (p.eval f g a) (q.eval f g b) := by
  let x := promoteElement t a (ha ▸ pr.width_le ht)
  let y := promoteElement t b (hb ▸ qr.width_le ht)
  have hx : t.eval f g x.val = p.eval f g a := by
    change t.eval f g (a ++ List.replicate (t.width - a.length) 0) = _
    rw [ha]; exact pr.eval_pad ht f g ha
  have hy : t.eval f g y.val = q.eval f g b := by
    change t.eval f g (b ++ List.replicate (t.width - b.length) 0) = _
    rw [hb]; exact qr.eval_pad ht f g hb
  have same : result = (operate t ht op x y).val := by rw [hz, hop]; cases sub <;> rfl
  rw [same, operate_eval t ht op x y f g model, hx, hy]

private theorem padding_valid (v : Vec E) (s z : Slice E) (n d : Nat)
    (hd : d ≤ n) (hs : s.val = v.val.slice 0 n) (len : s.val.length = n)
    (size : z.val.length = n - d) (valid : AllCoeffs P (v.val.take d)) (zeros : AllCoeffs P z.val) :
    AllCoeffs P (s.val.setSlice! d z.val) := by
  have done : d + (n - d) = n := by omega
  rw [List.setSlice!, len, size, Nat.min_self, done, List.drop_of_length_le len.le,
    List.append_nil, hs, List.slice, List.drop_zero, Nat.sub_zero, List.take_take, Nat.min_eq_left hd]
  exact valid.append (zeros.take _)

set_option maxHeartbeats 1800000 in
theorem apply_decoded_matches (base : FieldTower.Base B E) (self : FieldTower.Tower B E)
    (repr : E → R) (codec : CoefficientCodec R)
    (encoding : CanonicalCodec base self.base repr codec P) (laws : CanonicalArithmetic base self.base repr P)
    (t p q r : Tower R) (ht : t.Valid)
    (levels : representedLevels repr self = levelsOf t) (fits : t.width * codec.width ≤ Usize.max)
    (cap : t.width ≤ 256) (buffers : BufferShape self t.width)
    (pr : p.IsPrefix r) (qr : q.IsPrefix r) (rt : r.IsPrefix t)
    (rwth : r.width = max p.width q.width)
    (op : FieldTower.FieldOp) (ta da tb db capacity : Usize)
    (pd : p.depth = ta.val) (pw : p.width = da.val) (qd : q.depth = tb.val) (qw : q.width = db.val)
    (valid : ValidLevels P self.levels.val)
    (vx : AllCoeffs P (self.lhs.val.take da.val)) (vy : AllCoeffs P (self.rhs.val.take db.val)) :
    FieldTower.Tower.apply_decoded base base.corecloneCloneInst base.corecmpPartialEqInst
      self op (ta, da) (tb, db) capacity ⦃ result =>
        Reusable self result.2 t.width ∧ ∃ z : List R, z.length = r.width ∧
        result.1.val = codec.encodeBytes z ∧
        ∀ (S : Type w) [Lean.Grind.CommRing S] (f : RingMap R S) (g : Nat → S),
        r.Realizes f g → r.eval f g z =
          evalOp op (p.eval f g ((self.lhs.val.take da.val).map repr))
            (q.eval f g ((self.rhs.val.take db.val).map repr)) ⦄ := by
  let n := core.cmp.impls.OrdUsize.max da db
  have hn : n.val = r.width := by rw [rwth, pw, qw]; exact core.cmp.impls.OrdUsize.max_val da db
  have hr := valid_prefix rt ht
  have le := rt.width_le ht
  obtain ⟨ls, rs, os, ss⟩ := buffers
  have dn : da.val ≤ r.width := by rw [← pw]; exact pr.width_le hr
  have en : db.val ≤ r.width := by rw [← qw]; exact qr.width_le hr
  have hx : ((self.lhs.val.take da.val).map repr).length = p.width := by
    rw [List.length_map, List.length_take]; omega
  have hy : ((self.rhs.val.take db.val).map repr).length = q.width := by
    rw [List.length_map, List.length_take]; omega
  unfold FieldTower.Tower.apply_decoded
  simp only [lift, bind_ok, Aeneas.Std.uncurry_apply_pair]
  apply spec_bind (Vec.index_mut_RangeTo_spec self.result ⟨n⟩
    (show n.val ≤ self.result.val.length by omega))
  rintro ⟨out, back⟩ ⟨_, ol, hback⟩
  rw [Aeneas.Std.uncurry_apply_pair]
  change out.val.length = n.val at ol
  apply spec_bind (Pₘ := fun v : Vec E × Vec E × Vec E × Slice E =>
    v.1.val.length = t.width ∧ v.2.1.val.length = t.width ∧ v.2.2.1.val.length = t.width - 1 ∧
      v.2.2.2.val.length = r.width ∧ AllCoeffs P v.2.2.2.val ∧
      ∀ (S : Type w) [Lean.Grind.CommRing S] (f : RingMap R S) (g : Nat → S),
        r.Realizes f g → r.eval f g (v.2.2.2.val.map repr) =
          evalOp op (p.eval f g ((self.lhs.val.take da.val).map repr))
            (q.eval f g ((self.rhs.val.take db.val).map repr)))
  rotate_left
  · rintro ⟨x,y,s,z⟩ ⟨xl, yl, sl, zl, vz, meaning⟩
    simp only [Aeneas.Std.uncurry_apply_pair]
    have bound : z.val.length * codec.width ≤ Usize.max := by
      rw [zl]; exact (Nat.mul_le_mul_right _ le).trans fits
    apply spec_bind (encode_matches_codec base self.base repr codec encoding z capacity bound vz)
    intro bytes hb
    apply (spec_ok _).mpr
    exact ⟨⟨rfl, rfl, rfl, rfl, xl, yl, by rw [hback, List.length_setSlice!, os], sl⟩,
      _, by rw [List.length_map, zl], hb, meaning⟩
  cases op
  case Add | Sub =>
    apply spec_bind (Vec.index_mut_RangeTo_spec self.lhs ⟨n⟩ (show n.val ≤ self.lhs.val.length by omega))
    rintro ⟨x, putX⟩ ⟨hxs, xl, bx⟩
    rw [Aeneas.Std.uncurry_apply_pair]
    apply spec_bind (Vec.index_mut_RangeTo_spec self.rhs ⟨n⟩ (show n.val ≤ self.rhs.val.length by omega))
    rintro ⟨y, putY⟩ ⟨hys, yl, by'⟩
    rw [Aeneas.Std.uncurry_apply_pair, Slice.index_mut_SliceIndexRangeFromUsizeSliceInst]
    change x.val.length = n.val at xl
    change y.val.length = n.val at yl
    apply spec_bind (core.slice.index.SliceIndexRangeFromUsizeSlice.index_mut.step_spec
      ⟨da⟩ x (show da.val ≤ x.val.length by omega))
    rintro ⟨tailX, padX⟩ ⟨_, tx, px⟩
    rw [Aeneas.Std.uncurry_apply_pair]
    apply spec_bind (zero_fill_matches base self.base repr laws tailX)
    rintro zx ⟨zxl, vzx, zxv⟩
    rw [Slice.index_mut_SliceIndexRangeFromUsizeSliceInst]
    apply spec_bind (core.slice.index.SliceIndexRangeFromUsizeSlice.index_mut.step_spec
      ⟨db⟩ y (show db.val ≤ y.val.length by omega))
    rintro ⟨tailY, padY⟩ ⟨_, ty, py⟩
    rw [Aeneas.Std.uncurry_apply_pair]
    apply spec_bind (zero_fill_matches base self.base repr laws tailY)
    rintro zy ⟨zyl, vzy, zyv⟩
    have nx : (padX zx).val.length = out.val.length := by rw [px, List.length_setSlice!, xl, ol]
    have ny : (padY zy).val.length = out.val.length := by rw [py, List.length_setSlice!, yl, ol]
    change tailX.val.length = x.val.length - da.val at tx
    change tailY.val.length = y.val.length - db.val at ty
    apply spec_bind (add_sub_matches base self.base repr laws _ _ _ out nx ny
      (by rw [px]; exact padding_valid self.lhs x zx n.val da.val (by omega) hxs xl (by omega) vx vzx)
      (by rw [py]; exact padding_valid self.rhs y zy n.val db.val (by omega) hys yl (by omega) vy vzy))
    rintro z ⟨zl, vz, hz⟩
    apply (spec_ok _).mpr
    refine ⟨by rw [bx, List.length_setSlice!, ls], by rw [by', List.length_setSlice!, rs],
      ss, zl.trans (ol.trans hn), vz, ?_⟩
    rw [tx, xl] at zxv
    rw [ty, yl] at zyv
    rw [px, py, set_padding repr self.lhs x zx n.val da.val (by omega) hxs xl zxv,
      set_padding repr self.rhs y zy n.val db.val (by omega) hys yl zyv, hn] at hz
    intro S _ f g model
    exact evaluate_sum r p q hr pr qr _ _ rfl _ _ _ hx hy hz f g model
  case Mul =>
    apply spec_bind (Vec.index_RangeTo_spec self.lhs ⟨da⟩ (show da.val ≤ self.lhs.val.length by omega))
    rintro x ⟨hxs, xl⟩
    apply spec_bind (Vec.index_RangeTo_spec self.rhs ⟨db⟩ (show db.val ≤ self.rhs.val.length by omega))
    rintro y ⟨hys, yl⟩
    change x.val.length = da.val at xl
    change y.val.length = db.val at yl
    change x.val = self.lhs.val.slice 0 da.val at hxs
    change y.val = self.rhs.val.slice 0 db.val at hys
    simp only [List.slice, Nat.sub_zero, List.drop_zero] at hxs hys
    by_cases order : ta ≤ tb
    · rw [ite_eq_left order]
      have sub := pr.of_depth_le qr (by rw [pd, qd]; exact order)
      have eq : q = r := qr.eq_of_width_eq .refl hr (by rw [rwth, Nat.max_eq_right (sub.width_le (valid_prefix qr hr))])
      subst r
      have table := take_prefix_levels (show p.IsPrefix t from prefix_trans pr rt)
      rw [← levels] at table
      simp only [Vec.deref_mut, Aeneas.Std.uncurry_apply_pair, Aeneas.Std.bind_assoc]
      apply spec_bind (mul_matches_tower base self.base self.levels.deref repr laws p q sub hr
        (by simpa [Vec.deref, representedLevels] using table) ta pd.symm x y out self.scratch.slice (xl.trans pw.symm) (yl.trans qw.symm)
        (ol.trans hn) (by omega) (show p.width - 1 ≤ self.scratch.val.length by omega)
        (by simpa [Vec.deref] using valid) (by rwa [hxs]) (by rwa [hys]))
      rintro ⟨z,s⟩ ⟨zl, sl, vz, ev⟩
      simp only [Aeneas.Std.uncurry_apply_pair, bind_ok, spec_ok]
      refine ⟨ls, rs, sl.trans ss, zl, vz, ?_⟩
      rw [hxs, hys] at ev
      exact ev
    · rw [ite_eq_right order]
      have sub := qr.of_depth_le pr (by change ¬ ta.val ≤ tb.val at order; omega)
      have eq : p = r := pr.eq_of_width_eq .refl hr (by rw [rwth, Nat.max_eq_left (sub.width_le (valid_prefix pr hr))])
      subst r
      have table := take_prefix_levels (show q.IsPrefix t from prefix_trans qr rt)
      rw [← levels] at table
      simp only [Vec.deref_mut, Aeneas.Std.uncurry_apply_pair, Aeneas.Std.bind_assoc]
      apply spec_bind (mul_matches_tower base self.base self.levels.deref repr laws q p sub hr
        (by simpa [Vec.deref, representedLevels] using table) tb qd.symm y x out self.scratch.slice (yl.trans qw.symm) (xl.trans pw.symm)
        (ol.trans hn) (by omega) (show q.width - 1 ≤ self.scratch.val.length by omega)
        (by simpa [Vec.deref] using valid) (by rwa [hys]) (by rwa [hxs]))
      rintro ⟨z,s⟩ ⟨zl, sl, vz, ev⟩
      simp only [Aeneas.Std.uncurry_apply_pair, bind_ok, spec_ok]
      refine ⟨ls, rs, sl.trans ss, zl, vz, ?_⟩
      rw [hxs, hys] at ev
      intro S _ f g model
      exact (ev S f g model).trans (Lean.Grind.CommSemiring.mul_comm _ _)

end FieldTowerVerification
