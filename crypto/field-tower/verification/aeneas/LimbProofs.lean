import Muladd

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP

private theorem wide_bound (x y z w : U64) :
    x.val * y.val + z.val + w.val < 2 ^ 128 := by
  have bound (a : U64) : a.val ≤ 2 ^ 64 - 1 := Nat.le_sub_one_of_lt (UScalar.hBounds a)
  have := Nat.mul_le_mul (bound x) (bound y)
  have := bound z
  have := bound w
  omega

private theorem split_wide (hi a : U128) (h : hi.val = a.val >>> 64) :
    (UScalar.cast .U64 hi).val * 2 ^ 64 + (UScalar.cast .U64 a).val = a.val := by
  rw [UScalar.cast_val_eq, UScalar.cast_val_eq, h, Nat.shiftRight_eq_div_pow]
  have : a.val < 2 ^ 128 := UScalar.hBounds a
  change (a.val / 2 ^ 64 % 2 ^ 64) * 2 ^ 64 + a.val % 2 ^ 64 = a.val
  omega

theorem muladdcarry_spec (x y z w : U64) :
    Reduction.uint.modular.reduction.muladdcarry x y z w ⦃ result =>
      result.1.val * 2 ^ 64 + result.2.val = x.val * y.val + z.val + w.val ⦄ := by
  unfold Reduction.uint.modular.reduction.muladdcarry
  step*
  rw [i7_post, i8_post, split_wide _ _ i6_post]
  subst_vars
  simp only [core.num.U128.wrapping_add_val_eq, core.num.U128.wrapping_mul_val_eq, U64.cast_U128_val_eq]
  have := wide_bound x y z w
  simp only [UScalar.size_def]
  change ((x.val * y.val % 2 ^ 128 + z.val) % 2 ^ 128 + w.val) % 2 ^ 128 = _
  omega

theorem limb_adc_spec (x y carry : U64) :
    Reduction.limb.add.Limb.adc x y carry ⦃ result =>
      result.2.val * 2 ^ 64 + result.1.val = x.val + y.val + carry.val ⦄ := by
  unfold Reduction.limb.add.Limb.adc Reduction.limb.Limb.BITS
  step*

theorem limb_mac_spec (a b c carry : U64) :
    Reduction.limb.mul.Limb.mac a b c carry ⦃ result =>
      result.2.val * 2 ^ 64 + result.1.val = a.val + b.val * c.val + carry.val ⦄ := by
  have := wide_bound b c a carry
  unfold Reduction.limb.mul.Limb.mac Reduction.limb.Limb.BITS
  step*

end FieldTowerVerification
