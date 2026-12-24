import FieldTower

namespace FieldTowerVerification.Native

open Aeneas Aeneas.Std Aeneas.Std.WP
open FieldTower.coefficients (Residues)
open FieldTower.coefficients.ResiduesU64.Insts.Field_towerBaseU64 (zero add sub mul)

/-- Interpret a native word in the ring of residues modulo the fixed modulus. -/
def repr (p : Nat) [NeZero p] (x : U64) : Fin p := Fin.ofNat p x.val

theorem repr_val {p : Nat} [NeZero p] {x : U64} (h : x.val < p) :
    (repr p x).val = x.val := by
  rw [repr, Fin.val_ofNat, Nat.mod_eq_of_lt h]

private theorem word_bound (x : U64) : x.val ≤ U64.max := by
  rw [U64.max_eq]
  exact U64.le_max x

private theorem product_sum_lt_square {p a b sum : Nat}
    (ha : a < p) (hb : b < p) (hsum : sum < p) :
    a * b + sum < p * p := by
  calc
    a * b + sum ≤ p * b + sum := Nat.add_le_add_right (Nat.mul_le_mul_right b ha.le) sum
    _ < p * (b + 1) := by rw [Nat.mul_succ]; exact Nat.add_lt_add_left hsum _
    _ ≤ p * p := Nat.mul_le_mul_left p hb

theorem zero_spec (backend : Residues U64) [NeZero backend.modulus.val] :
    zero backend ⦃ result => result.val < backend.modulus.val ∧ repr backend.modulus.val result = 0 ⦄ := by
  unfold zero
  apply (spec_ok _).mpr
  have hp := NeZero.pos backend.modulus.val
  have hz : (0#u64).val < backend.modulus.val := by simpa using hp
  refine ⟨hz, Fin.ext ?_⟩
  rw [repr_val hz, Fin.val_zero]
  rfl

theorem add_spec (backend : Residues U64) [NeZero backend.modulus.val]
    (a b : U64) (ha : a.val < backend.modulus.val) (hb : b.val < backend.modulus.val) :
    add backend a b ⦃ result => result.val < backend.modulus.val ∧
      repr backend.modulus.val result = repr backend.modulus.val a + repr backend.modulus.val b ⦄ := by
  unfold add
  apply spec_bind (U64.sub_spec hb.le)
  intro gap hgap
  have hgap' := hgap.1
  by_cases h : gap.val ≤ a.val
  · rw [ite_eq_left (show a ≥ gap from h)]
    apply spec_mono (U64.sub_spec h)
    intro result hresult
    have hr : result.val < backend.modulus.val := by have := hresult.1; omega
    refine ⟨hr, Fin.ext ?_⟩
    rw [repr_val hr, Fin.val_add, repr_val ha, repr_val hb, Nat.mod_eq_sub_mod (by omega),
      Nat.mod_eq_of_lt (show a.val + b.val - backend.modulus.val < backend.modulus.val by omega)]
    have := hresult.1
    omega
  · rw [ite_eq_right (show ¬ a ≥ gap from h)]
    have hsum : a.val + b.val < backend.modulus.val := by omega
    apply spec_mono (U64.add_spec (hsum.le.trans (word_bound backend.modulus)))
    intro result hresult
    have hr : result.val < backend.modulus.val := hresult ▸ hsum
    exact ⟨hr, Fin.ext (by rw [repr_val hr, Fin.val_add, repr_val ha, repr_val hb,
      Nat.mod_eq_of_lt hsum, hresult])⟩

theorem sub_spec (backend : Residues U64) [NeZero backend.modulus.val]
    (a b : U64) (ha : a.val < backend.modulus.val) (hb : b.val < backend.modulus.val) :
    sub backend a b ⦃ result => result.val < backend.modulus.val ∧
      repr backend.modulus.val result = repr backend.modulus.val a - repr backend.modulus.val b ⦄ := by
  unfold sub
  by_cases h : b.val ≤ a.val
  · rw [ite_eq_left (show a ≥ b from h)]
    apply spec_mono (U64.sub_spec h)
    intro result hresult
    have hr : result.val < backend.modulus.val := by have := hresult.1; omega
    refine ⟨hr, Fin.ext ?_⟩
    rw [repr_val hr, Fin.val_sub, repr_val ha, repr_val hb, hresult.1,
      show backend.modulus.val - b.val + a.val = backend.modulus.val + (a.val - b.val) by omega,
      Nat.add_mod_left, Nat.mod_eq_of_lt (show a.val - b.val < backend.modulus.val by omega)]
  · rw [ite_eq_right (show ¬ a ≥ b from h)]
    apply spec_bind (U64.sub_spec (show a.val ≤ b.val by omega))
    intro delta hdelta
    have hd := hdelta.1
    apply spec_mono (U64.sub_spec (show delta.val ≤ backend.modulus.val by omega))
    intro result hresult
    have hr : result.val < backend.modulus.val := by have := hresult.1; omega
    refine ⟨hr, Fin.ext ?_⟩
    rw [repr_val hr, Fin.val_sub, repr_val ha, repr_val hb,
      Nat.mod_eq_of_lt (show backend.modulus.val - b.val + a.val < backend.modulus.val by omega)]
    have := hresult.1
    omega

private theorem add_mul_result (backend : Residues U64) [NeZero backend.modulus.val]
    (sum a b result : U64) (hsum : sum.val < backend.modulus.val)
    (ha : a.val < backend.modulus.val) (hb : b.val < backend.modulus.val)
    (hresult : result.val = (a.val * b.val + sum.val) % backend.modulus.val) :
    result.val < backend.modulus.val ∧
      repr backend.modulus.val result =
        repr backend.modulus.val sum + repr backend.modulus.val a * repr backend.modulus.val b := by
  have hr := hresult ▸ Nat.mod_lt (a.val * b.val + sum.val) (NeZero.pos backend.modulus.val)
  refine ⟨hr, Fin.ext ?_⟩
  rw [repr_val hr, Fin.val_add, Fin.val_mul, repr_val hsum, repr_val ha, repr_val hb,
    hresult, Nat.add_mod_mod, Nat.add_comm]

/-- The narrow and double-width branches both compute the reduced fused
sum and product. All checked machine arithmetic succeeds on reduced inputs. -/
theorem add_mul_spec (backend : Residues U64) [NeZero backend.modulus.val]
    (sum a b : U64) (hsum : sum.val < backend.modulus.val)
    (ha : a.val < backend.modulus.val) (hb : b.val < backend.modulus.val) :
    FieldTower.coefficients.ResiduesU64.Insts.Field_towerBaseU64.add_mul backend sum a b ⦃ result =>
      result.val < backend.modulus.val ∧
      repr backend.modulus.val result =
        repr backend.modulus.val sum + repr backend.modulus.val a * repr backend.modulus.val b ⦄ := by
  unfold FieldTower.coefficients.ResiduesU64.Insts.Field_towerBaseU64.add_mul
  simp only [lift, Aeneas.Std.bind_ok]
  let limit := core.convert.num.FromU64U32.from core.num.U32.MAX
  have hlimit : limit.val = U32.max := by
    rw [U32.max_eq]
    decide
  have hnz : backend.modulus.val ≠ 0 := NeZero.ne _
  have hlt := product_sum_lt_square ha hb hsum
  by_cases h : backend.modulus ≤ limit
  · rw [ite_eq_left h]
    have hm : backend.modulus.val ≤ U32.max := by
      have h' : backend.modulus.val ≤ limit.val := h
      rwa [hlimit] at h'
    have hsquare : U32.max * U32.max ≤ U64.max := by
      rw [U32.max_eq, U64.max_eq]
      decide
    have hsumFits : a.val * b.val + sum.val ≤ U64.max :=
      hlt.le.trans ((Nat.mul_le_mul hm hm).trans hsquare)
    apply spec_bind (U64.mul_spec (x := a) (y := b) (by omega))
    intro product hproduct
    apply spec_bind (U64.add_spec (x := product) (y := sum) (by omega))
    intro total htotal
    apply spec_mono (U64.rem_spec total hnz)
    intro result hresult
    exact add_mul_result backend sum a b result hsum ha hb (by rw [hresult, htotal, hproduct])
  · rw [ite_eq_right h]
    let wide := core.convert.num.FromU128U64.from
    have hsquare : U64.max * U64.max ≤ U128.max := by
      rw [U64.max_eq, U128.max_eq]
      decide
    have hsumFits : a.val * b.val + sum.val ≤ U128.max :=
      hlt.le.trans ((Nat.mul_le_mul (word_bound backend.modulus) (word_bound backend.modulus)).trans hsquare)
    have hwideMul : (wide a).val * (wide b).val ≤ U128.max := by
      simp only [wide, core.convert.num.FromU128U64.from_val_eq]
      omega
    apply spec_bind (U128.mul_spec hwideMul)
    intro product hproduct
    have hwideAdd : product.val + (wide sum).val ≤ U128.max := by
      simpa only [hproduct, wide, core.convert.num.FromU128U64.from_val_eq] using hsumFits
    apply spec_bind (U128.add_spec hwideAdd)
    intro total htotal
    have hwideNz : (wide backend.modulus).val ≠ 0 := by
      simpa only [wide, core.convert.num.FromU128U64.from_val_eq] using hnz
    apply spec_bind (U128.rem_spec total hwideNz)
    intro rem hrem
    have hrem' : rem.val = (a.val * b.val + sum.val) % backend.modulus.val := by
      simpa only [htotal, hproduct, wide, core.convert.num.FromU128U64.from_val_eq] using hrem
    have hremBound : rem.val < 2 ^ 64 := by
      rw [hrem']
      exact (Nat.mod_lt _ (NeZero.pos backend.modulus.val)).trans (UScalar.hBounds backend.modulus)
    apply (spec_ok _).mpr
    apply add_mul_result backend sum a b _ hsum ha hb
    rw [UScalar.cast_val_eq, UScalarTy.U64_numBits_eq, Nat.mod_eq_of_lt hremBound, hrem']

theorem mul_spec (backend : Residues U64) [NeZero backend.modulus.val]
    (a b : U64) (ha : a.val < backend.modulus.val) (hb : b.val < backend.modulus.val) :
    mul backend a b ⦃ result => result.val < backend.modulus.val ∧
      repr backend.modulus.val result = repr backend.modulus.val a * repr backend.modulus.val b ⦄ := by
  unfold mul
  have hz : (0#u64).val < backend.modulus.val := by simpa using NeZero.pos backend.modulus.val
  have hzero : repr backend.modulus.val 0#u64 = 0 := Fin.ext (by
    rw [repr_val hz, Fin.val_zero]
    rfl)
  apply spec_mono (add_mul_spec backend 0#u64 a b hz ha hb)
  intro result hr
  exact ⟨hr.1, by simpa only [hzero, Fin.zero_add] using hr.2⟩

end FieldTowerVerification.Native
