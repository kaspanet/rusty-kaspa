import LimbProofs
import LimbSub
import LimbDecode

/-!
# Extracted historical crypto-bigint primitives on x86-64

The first function returns the high word first. The Limb methods return the
low word first. The final subtraction result includes the library's borrow mask.
-/

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP

example (x y z w : U64) :
    Reduction.uint.modular.reduction.muladdcarry x y z w ⦃ result =>
      result.1.val * 2 ^ 64 + result.2.val = x.val * y.val + z.val + w.val ⦄ :=
  muladdcarry_spec x y z w

example (x y carry : U64) :
    Reduction.limb.add.Limb.adc x y carry ⦃ result =>
      result.2.val * 2 ^ 64 + result.1.val = x.val + y.val + carry.val ⦄ :=
  limb_adc_spec x y carry

example (a b c carry : U64) :
    Reduction.limb.mul.Limb.mac a b c carry ⦃ result =>
      result.2.val * 2 ^ 64 + result.1.val = a.val + b.val * c.val + carry.val ⦄ :=
  limb_mac_spec a b c carry

example (x y borrow : U64) :
    Reduction.limb.sub.Limb.sbb x y borrow ⦃ result =>
      let subtrahend := y.val + borrow.val / 2 ^ 63
      result.1.val + subtrahend = x.val + (if x.val < subtrahend then 2 ^ 64 else 0) ∧
        result.2.val = (if x.val < subtrahend then 2 ^ 64 - 1 else 0) ⦄ :=
  limb_sbb_spec x y borrow

-- The caller supplies exactly the array width in bytes.
example (n : Usize) (bytes : Slice U8)
    (shape : bytes.val.length = 8 * n.val) :
    Reduction.uint.encoding.Uint.from_le_slice n bytes ⦃ result =>
      (∀ i < n.val,
        (result.limbs.val[i]?).map UScalar.val = some (littleEndianValue ((bytes.val.drop (8 * i)).take 8))) ∧
      littleEndianLimbs result.limbs.val = littleEndianValue bytes.val ⦄ :=
  uint_from_le_slice_spec n bytes shape

end FieldTowerVerification
