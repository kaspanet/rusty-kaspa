import BaseSpec

namespace FieldTowerVerification.Wide

open Aeneas Aeneas.Std Aeneas.Std.WP
open FieldTower.coefficients (Residues)
open FieldTower.coefficients.ResiduesUint.Insts.Field_towerBaseUint (zero add sub mul)

variable {BITS LIMBS : Usize}

/-- The Aeneas translation of the Rust wide-residue adapter. Its ruint calls
use the separately specified library model. -/
abbrev wideOps := FieldTower.coefficients.ResiduesUint.Insts.Field_towerBaseUint

def canonical (base : Residues (ruint.Uint BITS LIMBS)) (x : ruint.Uint BITS LIMBS) : Prop :=
  x.val < base.modulus.val

def repr (p : Nat) [NeZero p] (x : ruint.Uint BITS LIMBS) : Fin p := Fin.ofNat p x.val

theorem repr_val {p : Nat} [NeZero p] {x : ruint.Uint BITS LIMBS} (h : x.val < p) :
    (repr p x).val = x.val := by
  rw [repr, Fin.val_ofNat, Nat.mod_eq_of_lt h]

private theorem radix_bound (x : ruint.Uint BITS LIMBS) : x.val < RuintModel.radix BITS :=
  x.isLt

private theorem wrapping_add_spec (a b : ruint.Uint BITS LIMBS) :
    ruint.add.Uint.wrapping_add a b ⦃ result =>
      result.val = (a.val + b.val) % RuintModel.radix BITS ⦄ := by
  exact (spec_ok _).mpr rfl

private theorem wrapping_sub_spec (a b : ruint.Uint BITS LIMBS) :
    ruint.add.Uint.wrapping_sub a b ⦃ result =>
      result.val = (a.val + RuintModel.radix BITS - b.val) % RuintModel.radix BITS ⦄ := by
  exact (spec_ok _).mpr rfl

private theorem overflowing_add_spec (a b : ruint.Uint BITS LIMBS) :
    ruint.add.Uint.overflowing_add a b ⦃ result =>
      result.1.val = (a.val + b.val) % RuintModel.radix BITS ∧
      result.2 = decide (RuintModel.radix BITS ≤ a.val + b.val) ⦄ := by
  exact (spec_ok _).mpr ⟨rfl, rfl⟩

private theorem overflowing_sub_spec (a b : ruint.Uint BITS LIMBS) :
    ruint.add.Uint.overflowing_sub a b ⦃ result =>
      result.1.val = (a.val + RuintModel.radix BITS - b.val) % RuintModel.radix BITS ∧
      result.2 = decide (a.val < b.val) ⦄ := by
  exact (spec_ok _).mpr ⟨rfl, rfl⟩

private theorem ge_spec (a b : ruint.Uint BITS LIMBS) :
    ruint.Uint.Insts.CoreCmpPartialOrdUint.ge a b ⦃ result => result = decide (b.val ≤ a.val) ⦄ := by
  exact (spec_ok _).mpr rfl

theorem zero_spec (base : Residues (ruint.Uint BITS LIMBS)) [NeZero base.modulus.val] :
    zero base ⦃ result => canonical base result ∧ repr base.modulus.val result = 0 ⦄ := by
  unfold zero ruint.Uint.ZERO
  apply (spec_ok _).mpr
  have hz : (RuintModel.wrap BITS LIMBS 0).val = 0 := Nat.zero_mod _
  have hcanonical : canonical base (RuintModel.wrap BITS LIMBS 0) := by
    change (RuintModel.wrap BITS LIMBS 0).val < base.modulus.val
    rw [hz]
    exact NeZero.pos _
  exact ⟨hcanonical, Fin.ext (by rw [repr_val hcanonical, hz, Fin.val_zero])⟩

private theorem add_word_spec (base : Residues (ruint.Uint BITS LIMBS))
    (a b : ruint.Uint BITS LIMBS) (ha : canonical base a) (hb : canonical base b) :
    add base a b ⦃ result => result.val = (a.val + b.val) % base.modulus.val ⦄ := by
  unfold add
  apply spec_bind (overflowing_add_spec a b)
  rintro ⟨sum, carry⟩ ⟨hsum, hcarry⟩
  rw [Aeneas.Std.uncurry_apply_pair]
  let p := base.modulus.val
  let r := RuintModel.radix BITS
  change a.val < p at ha
  change b.val < p at hb
  have hp := radix_bound base.modulus
  by_cases over : r ≤ a.val + b.val
  · have hover : carry = true := hcarry.trans (decide_eq_true over)
    rw [ite_eq_left hover]
    apply spec_mono (wrapping_sub_spec sum base.modulus)
    intro result hresult
    have bounded : a.val + b.val - r < r := by change p < r at hp; omega
    have hlow : sum.val = a.val + b.val - r := by
      change sum.val = (a.val + b.val) % r at hsum
      rwa [Nat.mod_eq_sub_mod over, Nat.mod_eq_of_lt bounded] at hsum
    have hle : p ≤ a.val + b.val := by change p < r at hp; omega
    have reduced : a.val + b.val - p < p := by omega
    change result.val = (sum.val + r - p) % r at hresult
    rw [hlow, show a.val + b.val - r + r - p = a.val + b.val - p by omega,
      Nat.mod_eq_of_lt (show a.val + b.val - p < r from reduced.trans hp)] at hresult
    rw [hresult, Nat.mod_eq_sub_mod hle, Nat.mod_eq_of_lt reduced]
  · have hno : carry = false := hcarry.trans (decide_eq_false over)
    rw [ite_eq_right (show ¬ carry = true by simp [hno])]
    apply spec_bind (ge_spec sum base.modulus)
    intro ge hge
    have hlow : sum.val = a.val + b.val := by
      change sum.val = (a.val + b.val) % r at hsum
      rwa [Nat.mod_eq_of_lt (Nat.lt_of_not_ge over)] at hsum
    by_cases greater : p ≤ sum.val
    · have hg : ge = true := hge.trans (decide_eq_true greater)
      rw [ite_eq_left hg]
      apply spec_mono (wrapping_sub_spec sum base.modulus)
      intro result hresult
      have hle : p ≤ a.val + b.val := hlow ▸ greater
      have reduced : a.val + b.val - p < p := by omega
      change result.val = (sum.val + r - p) % r at hresult
      rw [hlow, show a.val + b.val + r - p = r + (a.val + b.val - p) by omega,
        Nat.add_mod_left, Nat.mod_eq_of_lt (show a.val + b.val - p < r from reduced.trans hp)] at hresult
      rw [hresult, Nat.mod_eq_sub_mod hle, Nat.mod_eq_of_lt reduced]
    · have hg : ge = false := hge.trans (decide_eq_false greater)
      rw [ite_eq_right (show ¬ ge = true by simp [hg])]
      apply (spec_ok _).mpr
      rw [hlow, Nat.mod_eq_of_lt (show a.val + b.val < p by omega)]

theorem add_spec (base : Residues (ruint.Uint BITS LIMBS)) [NeZero base.modulus.val]
    (a b : ruint.Uint BITS LIMBS) (ha : canonical base a) (hb : canonical base b) :
    add base a b ⦃ result => canonical base result ∧
      repr base.modulus.val result = repr base.modulus.val a + repr base.modulus.val b ⦄ := by
  apply spec_mono (add_word_spec base a b ha hb)
  intro result hresult
  have reduced : canonical base result := by
    change result.val < base.modulus.val
    rw [hresult]
    exact Nat.mod_lt _ (NeZero.pos _)
  exact ⟨reduced, Fin.ext (by rw [repr_val reduced, Fin.val_add, repr_val ha, repr_val hb, hresult])⟩

private theorem sub_word_spec (base : Residues (ruint.Uint BITS LIMBS))
    (a b : ruint.Uint BITS LIMBS) (ha : canonical base a) (hb : canonical base b) :
    sub base a b ⦃ result => result.val = (base.modulus.val - b.val + a.val) % base.modulus.val ⦄ := by
  unfold sub
  apply spec_bind (overflowing_sub_spec a b)
  rintro ⟨diff, borrow⟩ ⟨hdiff, hborrow⟩
  rw [Aeneas.Std.uncurry_apply_pair]
  let p := base.modulus.val
  let r := RuintModel.radix BITS
  change a.val < p at ha
  change b.val < p at hb
  have hp := radix_bound base.modulus
  change p < r at hp
  change diff.val = (a.val + r - b.val) % r at hdiff
  by_cases under : a.val < b.val
  · have hu : borrow = true := by simpa [under] using hborrow
    rw [ite_eq_left hu]
    apply spec_mono (wrapping_add_spec diff base.modulus)
    intro result hresult
    have bounded : a.val + r - b.val < r := by omega
    have hlow : diff.val = a.val + r - b.val := by
      rwa [Nat.mod_eq_of_lt bounded] at hdiff
    have reduced : p - b.val + a.val < p := by omega
    change result.val = (diff.val + p) % r at hresult
    rw [hlow, show a.val + r - b.val + p = r + (p - b.val + a.val) by omega,
      Nat.add_mod_left, Nat.mod_eq_of_lt (reduced.trans hp)] at hresult
    rw [hresult, Nat.mod_eq_of_lt reduced]
  · have hu : borrow = false := by simpa [under] using hborrow
    rw [ite_eq_right (show ¬ borrow = true by simp [hu])]
    apply (spec_ok _).mpr
    have reduced : a.val - b.val < p := by omega
    rw [show a.val + r - b.val = r + (a.val - b.val) by omega, Nat.add_mod_left,
      Nat.mod_eq_of_lt (reduced.trans hp)] at hdiff
    rw [hdiff, show base.modulus.val - b.val + a.val = base.modulus.val + (a.val - b.val) by
      change p - b.val + a.val = p + (a.val - b.val)
      omega, Nat.add_mod_left, Nat.mod_eq_of_lt reduced]

theorem sub_spec (base : Residues (ruint.Uint BITS LIMBS)) [NeZero base.modulus.val]
    (a b : ruint.Uint BITS LIMBS) (ha : canonical base a) (hb : canonical base b) :
    sub base a b ⦃ result => canonical base result ∧
      repr base.modulus.val result = repr base.modulus.val a - repr base.modulus.val b ⦄ := by
  apply spec_mono (sub_word_spec base a b ha hb)
  intro result hresult
  have reduced : canonical base result := by
    change result.val < base.modulus.val
    rw [hresult]
    exact Nat.mod_lt _ (NeZero.pos _)
  exact ⟨reduced, Fin.ext (by rw [repr_val reduced, Fin.val_sub, repr_val ha, repr_val hb, hresult])⟩

theorem mul_spec (base : Residues (ruint.Uint BITS LIMBS)) [NeZero base.modulus.val]
    (a b : ruint.Uint BITS LIMBS) (ha : canonical base a) (hb : canonical base b) :
    mul base a b ⦃ result => canonical base result ∧
      repr base.modulus.val result = repr base.modulus.val a * repr base.modulus.val b ⦄ := by
  unfold mul ruint.modular.Uint.mul_mod
  apply (spec_ok _).mpr
  have hp := NeZero.pos base.modulus.val
  have hmod := Nat.mod_lt (a.val * b.val) hp
  have hwrap : (RuintModel.wrap BITS LIMBS (a.val * b.val % base.modulus.val)).val =
      a.val * b.val % base.modulus.val := Nat.mod_eq_of_lt (hmod.trans (radix_bound base.modulus))
  rw [ite_eq_right (Nat.ne_of_gt hp)]
  have reduced : canonical base (RuintModel.wrap BITS LIMBS (a.val * b.val % base.modulus.val)) := by
    change (RuintModel.wrap BITS LIMBS (a.val * b.val % base.modulus.val)).val < base.modulus.val
    rwa [hwrap]
  exact ⟨reduced, Fin.ext (by rw [repr_val reduced, Fin.val_mul, repr_val ha, repr_val hb, hwrap])⟩

theorem add_mul_spec (base : Residues (ruint.Uint BITS LIMBS)) [NeZero base.modulus.val]
    (sum a b : ruint.Uint BITS LIMBS) (hsum : canonical base sum)
    (ha : canonical base a) (hb : canonical base b) :
    (wideOps BITS LIMBS).add_mul base sum a b ⦃ result => canonical base result ∧
      repr base.modulus.val result =
        repr base.modulus.val sum + repr base.modulus.val a * repr base.modulus.val b ⦄ := by
  change (do
    let product ← mul base a b
    add base sum product) ⦃ _ ⦄
  apply spec_bind (mul_spec base a b ha hb)
  rintro product ⟨valid, value⟩
  apply spec_mono (add_spec base sum product hsum valid)
  intro result hresult
  simpa only [value] using hresult

theorem arithmetic_laws (base : Residues (ruint.Uint BITS LIMBS)) [NeZero base.modulus.val] :
    CanonicalArithmetic (wideOps BITS LIMBS) base (repr base.modulus.val) (canonical base) := by
  constructor
  · exact zero_spec base
  · exact add_spec base
  · exact sub_spec base
  · exact mul_spec base
  · exact add_mul_spec base
  · intro x hx
    exact (spec_ok _).mpr ⟨hx, rfl⟩
  · intro x y hx hy
    have values : repr base.modulus.val x = repr base.modulus.val y ↔ x.val = y.val := by
      constructor
      · intro h
        exact (repr_val hx).symm.trans ((congrArg Fin.val h).trans (repr_val hy))
      · intro h
        exact Fin.ext (by rw [repr_val hx, repr_val hy, h])
    unfold wideOps FieldTower.coefficients.ResiduesUint.Insts.Field_towerBaseUint
    change (do
      let same ← ruint.Uint.Insts.CoreCmpPartialEqUint.eq x y
      Result.ok (!same)) ⦃ different => different = decide (repr base.modulus.val x ≠ repr base.modulus.val y) ⦄
    unfold ruint.Uint.Insts.CoreCmpPartialEqUint.eq
    rw [Aeneas.Std.bind_ok]
    apply (spec_ok _).mpr
    by_cases h : x.val = y.val
    · simp [h, values.mpr h]
    · simp [h, mt values.mp h]

end FieldTowerVerification.Wide
