import BaseSpec
import MulReduction

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP
open Aeneas.Std.alloc.vec (Vec)

universe u v w

variable {B : Type u} {E : Type v} {R : Type w}

/-- One complete generic multiplication frame, with the child call governed by
the induction hypothesis. Only the high coefficients consume this frame's
scratch. Low coefficients accumulate directly into the initial output. -/
theorem mul_generic_frame_spec [Lean.Grind.CommRing R] [DecidableEq R]
    (ops : FieldTower.Base B E) (base : B) (levels : Slice (Usize × Vec (Usize × Vec E))) (repr : E → R)
    {P : E → Prop} (laws : CanonicalArithmetic ops base repr P) (t k : Usize) (width : Nat)
    (product : List R → List R → List R) (child : ProductAt ops base levels repr P (t.val - 1) width product)
    (terms : Vec (Usize × Vec E)) (x y out scratch : Slice E) (ht : 0 < t.val)
    (hk : 2 ≤ k.val) (widthPos : 0 < width)
    (hterms : ∀ entry ∈ terms.val, entry.1.val < k.val ∧ entry.2.val.length = width)
    (hx : x.length = k.val * width) (hy : y.length = k.val * width)
    (hout : out.length = k.val * width) (words : 2 * out.length ≤ Usize.max)
    (space : out.length - 1 ≤ scratch.length)
    (validTerms : ValidTerms P terms) (validX : AllCoeffs P x.val)
    (validY : AllCoeffs P y.val) (validOut : AllCoeffs P out.val) :
    FieldTower.Tower.add_product_generic ops ops.corecloneCloneInst ops.corecmpPartialEqInst
      base levels t x y out scratch (k, terms) ⦃ result =>
        result.1.length = out.length ∧ result.2.length = scratch.length ∧
        AllCoeffs P result.1.val ∧
        result.1.val.map repr = genericProduct product k.val width (representedTerms repr terms)
          (x.val.map repr) (y.val.map repr) (out.val.map repr) ⦄ := by
  rw [FieldTower.Tower.add_product_generic.eq_1]
  simp only [Aeneas.Std.uncurry_apply_pair]
  apply spec_bind (Usize.div_spec x.len (y := k) (by omega))
  intro s hs
  have sVal : s.val = width := by rw [hs, Slice.len_val, hx, Nat.mul_div_cancel_left _ (by omega)]
  subst width
  obtain ⟨partition, splitFits, childFits⟩ := multiplication_frame_bounds hk widthPos (hout ▸ space)
  have scratchLimit : scratch.length ≤ Usize.max := scratch.length_ineq
  have lowerDegree : (1#usize).val ≤ k.val := by simpa using show 1 ≤ k.val by omega
  apply spec_bind (Usize.sub_spec lowerDegree)
  intro highCount hhighCount
  have highCountVal : highCount.val = k.val - 1 := by simpa using hhighCount.1
  apply spec_bind (Usize.mul_spec (x := highCount) (y := s) (by rw [highCountVal]; omega))
  intro slots hslots
  have slotsVal : slots.val = (k.val - 1) * s.val := by simpa [highCountVal] using hslots
  have splitOk : slots ≤ scratch.length := by omega
  apply spec_bind (core.slice.Slice.split_at_mut.spec scratch slots splitOk)
  rintro ⟨⟨high, rest⟩, join⟩ ⟨highLen, restLen, _, _, joinSpec⟩
  change high.length = slots.val at highLen
  change rest.length = scratch.length - slots.val at restLen
  apply spec_bind (mul_scratch_zero_spec ops base repr laws.zero high)
  intro initialized ⟨validInitialized, zeros⟩
  have zeroLength : initialized.length = (k.val - 1) * s.val := by
    simpa [highLen, slotsVal] using congrArg List.length zeros
  have polynomialSize : out.length + initialized.length = (2 * k.val - 1) * s.val := by
    rw [hout, zeroLength, ← Nat.add_mul, show k.val + (k.val - 1) = 2 * k.val - 1 by omega]
  have wordFits : out.length + initialized.length ≤ Usize.max := by omega
  have degreeFits : 2 * k.val ≤ Usize.max := by
    have smaller : k.val * 1 ≤ k.val * s.val := Nat.mul_le_mul_left _ (by omega)
    omega
  apply spec_bind (mul_convolve_left_coeffs_spec ops base levels repr t k s product child x y
    out initialized rest 0#usize ht degreeFits hx hy hout polynomialSize wordFits (by omega)
    validX validY validOut validInitialized)
  rintro ⟨out1, high1, rest1⟩ ⟨out1Size, high1Size, rest1Size, convValid, convValues⟩
  change out1.length = out.length at out1Size
  change high1.length = initialized.length at high1Size
  change rest1.length = rest.length at rest1Size
  have timesTwo : (2#usize).val * k.val ≤ Usize.max := by simpa using degreeFits
  apply spec_bind (Usize.mul_spec timesTwo)
  intro double hdouble
  have doubleVal : double.val = 2 * k.val := by simpa using hdouble
  have subOne : (1#usize).val ≤ double.val := by simpa using show 1 ≤ double.val by omega
  apply spec_bind (Usize.sub_spec subOne)
  intro count hcount
  have countVal : count.val = 2 * k.val - 1 := by simpa [doubleVal] using hcount.1
  have convolved : count.val * s.val ≤ out1.length + high1.length := by
    rw [countVal, out1Size, high1Size, polynomialSize]
  apply spec_bind (mul_reduce_blocks_spec ops base levels repr t k s product child terms count
    out1 high1 rest1 ht (by omega) convolved (by omega) hterms (by omega)
    validTerms convValid.append_left convValid.append_right)
  rintro ⟨out2, high2, rest2⟩ ⟨out2Size, high2Size, rest2Size, redValid, redValues⟩
  change out2.length = out1.length at out2Size
  change high2.length = high1.length at high2Size
  change rest2.length = rest1.length at rest2Size
  obtain ⟨_, scratchSize⟩ := joinSpec high2 rest2 (by omega) (by omega)
  refine (spec_ok _).mpr ⟨out2Size.trans out1Size, scratchSize, redValid.append_left, ?_⟩
  have steps : count.val - k.val = k.val - 1 := by omega
  have outputValues := congrArg (List.take (k.val * s.val)) redValues
  change ((out2.val ++ high2.val).map repr).take (k.val * s.val) = _ at outputValues
  have takeLen : (out2.val.map repr).length = k.val * s.val := by simpa using out2Size.trans (out1Size.trans hout)
  rw [List.map_append, List.take_left' takeLen] at outputValues
  change (out1.val ++ high1.val).map repr = _ at convValues
  rw [outputValues, convValues, steps, List.map_append, zeros, highLen, slotsVal]
  simp [genericProduct]

end FieldTowerVerification
