import Muladd

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP

private theorem split_wrapping_difference (a b : Nat) (ha : a < 2 ^ 64) (hb : b ≤ 2 ^ 64) :
    let wide := (a + (2 ^ 128 - b)) % 2 ^ 128
    wide % 2 ^ 64 + b = a + (if a < b then 2 ^ 64 else 0) ∧
      wide / 2 ^ 64 = (if a < b then 2 ^ 64 - 1 else 0) := by
  dsimp only
  by_cases hborrow : a < b
  · simp only [ite_eq_left hborrow]
    have hwide : a + (2 ^ 128 - b) < 2 ^ 128 := by omega
    rw [Nat.mod_eq_of_lt hwide]
    have hshift : a + (2 ^ 128 - b) =
        (2 ^ 64 + a - b) + (2 ^ 64 - 1) * 2 ^ 64 := by omega
    rw [hshift, Nat.add_mul_mod_self_right, Nat.add_mul_div_right _ _ (by decide)]
    have hlo : 2 ^ 64 + a - b < 2 ^ 64 := by omega
    rw [Nat.mod_eq_of_lt hlo, Nat.div_eq_of_lt hlo]
    omega
  · simp only [ite_eq_right hborrow]
    have hwide : a + (2 ^ 128 - b) = a - b + 2 ^ 128 := by omega
    rw [hwide, Nat.add_mod_right]
    have hlo : a - b < 2 ^ 64 := by omega
    rw [Nat.mod_eq_of_lt (show a - b < 2 ^ 128 by omega), Nat.mod_eq_of_lt hlo,
      Nat.div_eq_of_lt hlo]
    omega

/-- The incoming borrow is the top bit of the input word. The returned
borrow mask is zero or all ones, and the low word is the wrapped difference. -/
theorem limb_sbb_spec (x y borrow : U64) :
    Reduction.limb.sub.Limb.sbb x y borrow ⦃ result =>
      let subtrahend := y.val + borrow.val / 2 ^ 63
      result.1.val + subtrahend = x.val + (if x.val < subtrahend then 2 ^ 64 else 0) ∧
        result.2.val = (if x.val < subtrahend then 2 ^ 64 - 1 else 0) ⦄ := by
  unfold Reduction.limb.sub.Limb.sbb
  rw [Reduction.limb.Limb.BITS]
  simp only [lift, Aeneas.Std.bind_ok]
  have hx : x.val < 2 ^ 64 := UScalar.hBounds x
  have hy : y.val < 2 ^ 64 := UScalar.hBounds y
  have hborrow : borrow.val < 2 ^ 64 := UScalar.hBounds borrow
  apply spec_bind (Usize.sub_spec (x := 64#usize) (y := 1#usize) (by simp))
  intro shift hshift
  have hshift' : shift.val = 63 := by simpa using hshift.1
  apply spec_bind (U64.ShiftRight_spec borrow shift (by omega))
  intro bit hbit
  have hbit' : bit.val = borrow.val / 2 ^ 63 := by
    simpa only [hshift', Nat.shiftRight_eq_div_pow] using hbit.1
  have hbitBound : bit.val ≤ 1 := by omega
  have hadd : (UScalar.cast .U128 y).val + (UScalar.cast .U128 bit).val ≤ U128.max := by
    simp
    scalar_tac
  apply spec_bind (U128.add_spec hadd)
  intro subtrahend hsubtrahend
  have hsub : subtrahend.val = y.val + borrow.val / 2 ^ 63 := by
    simpa [hbit'] using hsubtrahend
  have hsubBound : subtrahend.val ≤ 2 ^ 64 := by omega
  let wide := core.num.U128.wrapping_sub (UScalar.cast .U128 x) subtrahend
  have hwide : wide.val = (x.val + (2 ^ 128 - subtrahend.val)) % 2 ^ 128 := by
    simp [wide, UScalar.size_def]
  have hsplit := split_wrapping_difference x.val subtrahend.val hx hsubBound
  dsimp only at hsplit
  rw [← hwide] at hsplit
  apply spec_bind (U128.ShiftRight_spec wide (64#usize) (by simp))
  intro high hhigh
  have hhigh' : high.val = wide.val / 2 ^ 64 := by
    simpa [Nat.shiftRight_eq_div_pow] using hhigh.1
  have hhighBound : high.val < 2 ^ 64 := by
    rw [hhigh', hsplit.2]
    split <;> decide
  apply (spec_ok _).mpr
  change (UScalar.cast .U64 wide).val + _ = _ ∧ (UScalar.cast .U64 high).val = _
  rw [UScalar.cast_val_eq, UScalar.cast_val_eq, UScalarTy.U64_numBits_eq,
    Nat.mod_eq_of_lt hhighBound, hhigh', ← hsub]
  exact hsplit

end FieldTowerVerification
