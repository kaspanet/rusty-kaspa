import Aeneas
import CodecResidue
import MontgomerySpec

namespace FieldTowerVerification.Montgomery

private theorem digit_exact {radix modulus negInv : Nat} (value : Nat)
    (hinverse : radix ∣ 1 + negInv * modulus) :
    reductionDigit radix modulus negInv value * radix =
      value + ((value % radix * negInv) % radix) * modulus := by
  let digit := (value % radix * negInv) % radix
  have hdigit : digit ≡ value * negInv [MOD radix] :=
    (Nat.mod_modEq _ _).trans ((Nat.mod_modEq _ _).mul_right _)
  have hsum : value + digit * modulus ≡ value + (value * negInv) * modulus [MOD radix] :=
    (Nat.ModEq.refl value).add (hdigit.mul_right modulus)
  have hzero : value + (value * negInv) * modulus ≡ 0 [MOD radix] := by
    rw [show value + value * negInv * modulus = value * (1 + negInv * modulus) by ring]
    exact Nat.modEq_zero_iff_dvd.mpr (dvd_mul_of_dvd_right hinverse _)
  exact Nat.div_mul_cancel (Nat.modEq_zero_iff_dvd.mp (hsum.trans hzero))

private theorem rounds_spec {radix modulus negInv : Nat} (limbs value : Nat)
    (hinverse : radix ∣ 1 + negInv * modulus) :
    reductionRounds radix modulus negInv limbs value * radix ^ limbs ≡ value [MOD modulus] := by
  induction limbs generalizing value with
  | zero => simpa [reductionRounds] using Nat.ModEq.refl (n := modulus) value
  | succ limbs ih =>
    rw [reductionRounds, pow_succ, ← Nat.mul_assoc]
    apply ((ih _).mul_right radix).trans
    rw [digit_exact value hinverse]
    simp [Nat.ModEq]

private theorem rounds_bound {radix modulus negInv : Nat} (limbs value : Nat)
    (hradix : 0 < radix)
    (hinverse : radix ∣ 1 + negInv * modulus)
    (hvalue : value < modulus * radix ^ limbs + modulus) :
    reductionRounds radix modulus negInv limbs value < modulus + modulus := by
  induction limbs generalizing value with
  | zero => simpa [reductionRounds] using hvalue
  | succ limbs ih =>
    rw [reductionRounds]
    apply ih
    apply Nat.lt_of_mul_lt_mul_right (a := radix)
    rw [digit_exact value hinverse, Nat.add_mul, Nat.mul_assoc, ← pow_succ]
    have hdigit : ((value % radix * negInv) % radix) * modulus + modulus ≤ modulus * radix := by
      rw [← Nat.succ_mul, Nat.mul_comm modulus radix]
      exact Nat.mul_le_mul_right modulus (Nat.mod_lt _ hradix)
    omega

/-- The model returns a reduced residue. Scaling that residue recovers the
input modulo the modulus. One final subtraction suffices under the wide
input bound. -/
theorem reduce_spec (params : Parameters) (value : Nat)
    (hvalue : value < params.modulus * params.scale) :
    params.reduce value < params.modulus ∧
      params.reduce value * params.scale ≡ value [MOD params.modulus] := by
  have hbound := rounds_bound params.limbs value params.radix_pos
    params.inverse (Nat.lt_of_lt_of_le hvalue (Nat.le_add_right _ _))
  have hrounds := rounds_spec params.limbs value params.inverse
  unfold Parameters.reduce reduce
  dsimp only
  by_cases hge : params.modulus ≤ reductionRounds params.radix params.modulus params.negInv params.limbs value
  · simp only [ite_eq_left hge]
    constructor
    · omega
    · have hcongruent :
          reductionRounds params.radix params.modulus params.negInv params.limbs value - params.modulus ≡
            reductionRounds params.radix params.modulus params.negInv params.limbs value
              [MOD params.modulus] := by
        simpa using (Nat.ModEq.refl
          (reductionRounds params.radix params.modulus params.negInv params.limbs value)).sub
            hge (Nat.zero_le _) (Nat.modEq_zero_iff_dvd.mpr (dvd_refl params.modulus))
      exact (hcongruent.mul_right params.scale).trans hrounds
  · simp only [ite_eq_right hge]
    exact ⟨Nat.lt_of_not_ge hge, hrounds⟩

private theorem reduce_unique (params : Parameters) (value candidate : Nat)
    (hvalue : value < params.modulus * params.scale) (hcandidate : candidate < params.modulus)
    (hcongruent : candidate * params.scale ≡ value [MOD params.modulus]) :
    params.reduce value = candidate := by
  obtain ⟨hbound, hspec⟩ := reduce_spec params value hvalue
  have heq := (hspec.trans hcongruent.symm).cancel_right_of_coprime
    (params.coprime.pow_right params.limbs)
  unfold Nat.ModEq at heq
  rwa [Nat.mod_eq_of_lt hbound, Nat.mod_eq_of_lt hcandidate] at heq

private theorem scale_pos (params : Parameters) : 0 < params.scale :=
  Nat.pow_pos params.radix_pos

private theorem product_input_bound (params : Parameters) {a b : Nat}
    (ha : a < params.modulus) (hb : b < params.modulus) :
    a * b < params.modulus * params.scale := by
  have hb' := Nat.lt_of_lt_of_le hb params.modulus_fits
  have h1 := Nat.mul_le_mul_right b (Nat.le_of_lt ha)
  have h2 := Nat.mul_lt_mul_of_pos_left hb' params.modulus_pos
  exact Nat.lt_of_le_of_lt h1 h2

theorem store_bound (params : Parameters) (a : Nat) :
    params.store a < params.modulus :=
  Nat.mod_lt _ params.modulus_pos

/-- Retiring the Montgomery factor recovers the original reduced coefficient. -/
theorem retrieve_correct (params : Parameters) (a : Nat) (ha : a < params.modulus) :
    params.reduce (params.store a) = a := by
  apply reduce_unique params _ a
  · have hbound := Nat.le_mul_of_pos_right params.modulus (scale_pos params)
    exact Nat.lt_of_lt_of_le (store_bound params a) hbound
  · exact ha
  · exact (Nat.mod_modEq _ _).symm

/-- Multiplication by the reduced square of the scale converts a reduced
coefficient into Montgomery form after one reduction. -/
theorem new_correct (params : Parameters) (a : Nat) (ha : a < params.modulus) :
    params.reduce (a * (params.scale ^ 2 % params.modulus)) = params.store a := by
  apply reduce_unique
  · exact product_input_bound params ha (Nat.mod_lt _ params.modulus_pos)
  · exact store_bound params a
  · unfold Parameters.store
    apply ((Nat.mod_modEq _ _).mul_right params.scale).trans
    rw [pow_two, Nat.mul_assoc]
    exact ((Nat.mod_modEq _ _).mul_left a).symm

theorem mul_correct (params : Parameters) (a b : Nat) :
    params.reduce (params.store a * params.store b) = params.store (a * b) := by
  apply reduce_unique
  · exact product_input_bound params (store_bound params a) (store_bound params b)
  · exact store_bound params _
  · unfold Parameters.store
    apply ((Nat.mod_modEq _ _).mul_right params.scale).trans
    rw [show a * b * params.scale * params.scale = a * params.scale * (b * params.scale) by ring]
    exact ((Nat.mod_modEq _ _).mul (Nat.mod_modEq _ _)).symm

theorem add_correct (params : Parameters) (a b : Nat) :
    (params.store a + params.store b) % params.modulus = params.store (a + b) := by
  unfold Parameters.store
  rw [Nat.add_mul]
  exact (Nat.mod_modEq _ _).add (Nat.mod_modEq _ _)

private theorem subtract_add (modulus left right : Nat) (hright : right ≤ left + modulus) :
    subtractMod modulus left right + right ≡ left [MOD modulus] := by
  unfold subtractMod
  apply ((Nat.mod_modEq _ _).add (Nat.ModEq.refl right)).trans
  rw [Nat.sub_add_cancel hright]
  simp [Nat.ModEq]

theorem sub_correct (params : Parameters) (a b : Nat) (hb : b < params.modulus) :
    subtractMod params.modulus (params.store a) (params.store b) =
      params.store (subtractMod params.modulus a b) := by
  let left := subtractMod params.modulus (params.store a) (params.store b)
  let right := params.store (subtractMod params.modulus a b)
  have hleft : left + params.store b ≡ params.store a [MOD params.modulus] :=
    subtract_add _ _ _ (Nat.le_add_left_of_le (Nat.le_of_lt (store_bound params b)))
  have hright : right + params.store b ≡ params.store a [MOD params.modulus] := by
    rw [show right + params.store b = params.store (subtractMod params.modulus a b) + params.store b by rfl]
    unfold Parameters.store
    apply ((Nat.mod_modEq _ _).add (Nat.mod_modEq _ _)).trans
    rw [← Nat.add_mul]
    exact ((subtract_add _ _ _ (Nat.le_add_left_of_le (Nat.le_of_lt hb))).mul_right
      params.scale).trans (Nat.mod_modEq _ _).symm
  have heq : left ≡ right [MOD params.modulus] :=
    (Nat.ModEq.refl (params.store b)).add_right_cancel (hleft.trans hright.symm)
  unfold Nat.ModEq at heq
  have hl : left < params.modulus := Nat.mod_lt _ params.modulus_pos
  have hr : right < params.modulus := store_bound params _
  simpa only [Nat.mod_eq_of_lt hl, Nat.mod_eq_of_lt hr] using heq

/-- A power-of-two limb radix is coprime to every odd modulus. This includes
the 32- and 64-bit limb widths. -/
theorem coprime_of_odd {modulus : Nat} (wordBits : Nat) (oddModulus : Odd modulus) :
    modulus.Coprime (2 ^ wordBits) :=
  (Nat.coprime_two_right.mpr oddModulus).pow_right wordBits

/-- A low-limb parameter with the required cancellation property exists.
The library's computation of that parameter needs its own proof. -/
theorem exists_negative_inverse {radix modulus : Nat} (hradix : 0 < radix)
    (hcoprime : modulus.Coprime radix) :
    ∃ negInv < radix, radix ∣ 1 + negInv * modulus := by
  let r : Int := radix
  let m : Int := modulus
  let a := modulus.gcdA radix
  let b := modulus.gcdB radix
  let inv := (-a) % r
  have hr : 0 < r := by
    change (0 : Int) < (radix : Int)
    exact_mod_cast hradix
  have hinv : 0 ≤ inv := Int.emod_nonneg _ (ne_of_gt hr)
  have hbezout : (1 : Int) = m * a + r * b := by
    simpa [hcoprime.gcd_eq_one, m, r, a, b] using Nat.gcd_eq_gcd_ab modulus radix
  refine ⟨inv.toNat, (Int.toNat_lt hinv).mpr (Int.emod_lt_of_pos _ hr), ?_⟩
  apply Int.ofNat_dvd.mp
  push_cast
  rw [Int.toNat_of_nonneg hinv]
  refine ⟨b - m * ((-a) / r), ?_⟩
  change 1 + inv * m = r * (b - m * ((-a) / r))
  rw [hbezout]
  unfold inv
  rw [Int.emod_def]
  ring

open Aeneas.Std

theorem decode_correct (params : Parameters) (bytes : List U8) :
    (decodeResidue params.modulus bytes).map
      (fun a => params.reduce (a.val * (params.scale ^ 2 % params.modulus))) =
      if littleEndianValue bytes < params.modulus then some (params.store (littleEndianValue bytes)) else none := by
  unfold decodeResidue
  split
  · rename_i h
    simp only [Option.map_some]
    rw [new_correct params _ h]
  · simp

theorem canonical_bytes_roundtrip (params : Parameters) (width : Nat) (bytes : List U8)
    (hwidth : bytes.length = width) (hcanonical : littleEndianValue bytes < params.modulus) :
    littleEndianBytes width (params.reduce (params.store (littleEndianValue bytes))) = bytes := by
  rw [retrieve_correct params _ hcanonical, ← hwidth]
  exact littleEndianBytes_value bytes

end FieldTowerVerification.Montgomery
