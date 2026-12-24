import BaseSpec
import CodecResidue
import MontgomeryProofs
import LimbDecode

/-!
# Model backend for the generated tower

Each coefficient stores a reduced Montgomery value for one fixed modulus.
All operations in this backend are Lean integer models of the historical
Montgomery implementation.
-/

namespace FieldTowerVerification.Montgomery

open Aeneas Aeneas.Std Aeneas.Std.WP

private theorem reduced_input_bound (params : Parameters) (raw : Fin params.modulus) :
    raw.val < params.modulus * params.scale :=
  Nat.lt_of_lt_of_le raw.isLt (Nat.le_mul_of_pos_right _ (Nat.pow_pos params.radix_pos))

/-- Retrieve a coefficient from its Montgomery representation. -/
def repr (params : Parameters) (raw : Fin params.modulus) : Fin params.modulus :=
  ⟨params.reduce raw.val, (reduce_spec params raw.val (reduced_input_bound params raw)).1⟩

def storeFin (params : Parameters) (a : Fin params.modulus) : Fin params.modulus :=
  ⟨params.store a.val, store_bound params a.val⟩

theorem repr_store (params : Parameters) (a : Fin params.modulus) :
    repr params (storeFin params a) = a :=
  Fin.ext (retrieve_correct params a.val a.isLt)

theorem store_repr (params : Parameters) (raw : Fin params.modulus) :
    storeFin params (repr params raw) = raw := by
  apply Fin.ext
  change params.reduce raw.val * params.scale % params.modulus = raw.val
  have heq : params.reduce raw.val * params.scale % params.modulus = raw.val % params.modulus :=
    (reduce_spec params raw.val (reduced_input_bound params raw)).2
  exact heq.trans (Nat.mod_eq_of_lt raw.isLt)

private theorem store_mod (params : Parameters) (a : Nat) :
    params.store (a % params.modulus) = params.store a :=
  (Nat.mod_modEq _ _).mul_right _

private def addStored (params : Parameters) (a b : Fin params.modulus) : Fin params.modulus :=
  ⟨(a.val + b.val) % params.modulus, Nat.mod_lt _ params.modulus_pos⟩

private def subStored (params : Parameters) (a b : Fin params.modulus) : Fin params.modulus :=
  ⟨subtractMod params.modulus a.val b.val, Nat.mod_lt _ params.modulus_pos⟩

private theorem raw_product_bound (params : Parameters) (a b : Fin params.modulus) :
    a.val * b.val < params.modulus * params.scale :=
  Nat.lt_of_le_of_lt (Nat.mul_le_mul_right _ a.isLt.le)
    (Nat.mul_lt_mul_of_pos_left (Nat.lt_of_lt_of_le b.isLt params.modulus_fits) params.modulus_pos)

private def mulStored (params : Parameters) (a b : Fin params.modulus) : Fin params.modulus :=
  ⟨params.reduce (a.val * b.val), (reduce_spec params _ (raw_product_bound params a b)).1⟩

/-- A witness for the contracts of the generated tower with the Montgomery
model as its coefficient implementation. -/
def modelBase (params : Parameters) (width : Usize) : FieldTower.Base Unit (Fin params.modulus) where
  corecloneCloneInst := BuiltinClone _
  corecmpPartialEqInst := ⟨fun a b => .ok (a == b), fun a b => .ok (a != b)⟩
  width _ := .ok width
  decode _ bytes := .ok ((decodeResidue params.modulus bytes.val).map (storeFin params))
  encode _ raw out :=
    let bytes := out.val ++ littleEndianBytes width.val (repr params raw).val
    if h : bytes.length ≤ Usize.max then .ok (alloc.vec.Vec.from bytes h) else .fail .panic
  zero _ := .ok ⟨0, params.modulus_pos⟩
  add _ a b := .ok (addStored params a b)
  sub _ a b := .ok (subStored params a b)
  mul _ a b := .ok (mulStored params a b)
  add_mul _ sum a b := .ok (addStored params sum (mulStored params a b))

private theorem represent_eq (params : Parameters) {a b : Fin params.modulus} :
    repr params a = repr params b ↔ a = b := by
  constructor
  · intro h
    simpa only [store_repr] using congrArg (storeFin params) h
  · exact congrArg (repr params)

private theorem repr_zero (params : Parameters) [NeZero params.modulus] :
    repr params ⟨0, params.modulus_pos⟩ = 0 := by
  have h : storeFin params 0 = (⟨0, params.modulus_pos⟩ : Fin params.modulus) :=
    Fin.ext (by simp [storeFin, Parameters.store])
  rw [← h, repr_store]

private theorem repr_add (params : Parameters) (a b : Fin params.modulus) :
    repr params (addStored params a b) = repr params a + repr params b := by
  have h : addStored params a b = storeFin params (repr params a + repr params b) := by
    apply Fin.ext
    change (a.val + b.val) % params.modulus = params.store _
    have ha := congrArg Fin.val (store_repr params a)
    have hb := congrArg Fin.val (store_repr params b)
    change params.store (repr params a).val = a.val at ha
    change params.store (repr params b).val = b.val at hb
    rw [← ha, ← hb, Fin.val_add, store_mod]
    exact add_correct params _ _
  rw [h, repr_store]

private theorem repr_sub (params : Parameters) (a b : Fin params.modulus) :
    repr params (subStored params a b) = repr params a - repr params b := by
  have h : subStored params a b = storeFin params (repr params a - repr params b) := by
    apply Fin.ext
    change subtractMod params.modulus a.val b.val = params.store _
    have ha := congrArg Fin.val (store_repr params a)
    have hb := congrArg Fin.val (store_repr params b)
    change params.store (repr params a).val = a.val at ha
    change params.store (repr params b).val = b.val at hb
    rw [← ha, ← hb, Fin.val_sub]
    have hle := (repr params b).isLt
    rw [show params.modulus - (repr params b).val + (repr params a).val =
      (repr params a).val + params.modulus - (repr params b).val by omega]
    exact sub_correct params _ _ hle
  rw [h, repr_store]

private theorem repr_mul (params : Parameters) (a b : Fin params.modulus) :
    repr params (mulStored params a b) = repr params a * repr params b := by
  have h : mulStored params a b = storeFin params (repr params a * repr params b) := by
    apply Fin.ext
    change params.reduce (a.val * b.val) = params.store _
    have ha := congrArg Fin.val (store_repr params a)
    have hb := congrArg Fin.val (store_repr params b)
    change params.store (repr params a).val = a.val at ha
    change params.store (repr params b).val = b.val at hb
    rw [← ha, ← hb, Fin.val_mul, store_mod]
    exact mul_correct params _ _
  rw [h, repr_store]

theorem model_arithmetic_laws (params : Parameters) (width : Usize) [NeZero params.modulus] :
    ArithmeticLaws (modelBase params width) () (repr params) := by
  constructor
  · exact (spec_ok _).mpr (repr_zero params)
  · intro a b
    exact (spec_ok _).mpr (repr_add params a b)
  · intro a b
    exact (spec_ok _).mpr (repr_sub params a b)
  · intro a b
    exact (spec_ok _).mpr (repr_mul params a b)
  · intro sum a b
    apply (spec_ok _).mpr
    rw [repr_add, repr_mul]
  · intro a
    exact (spec_ok _).mpr rfl
  · intro a b
    apply (spec_ok _).mpr
    by_cases h : a = b
    · simp [h]
    · have hr : repr params a ≠ repr params b := mt (represent_eq params).mp h
      simp [h, hr]

theorem model_codec_laws (params : Parameters) (width : Usize)
    (hwidth : 0 < width.val) (hfit : params.modulus ≤ 256 ^ width.val) :
    CodecLaws (modelBase params width) () (repr params)
      (residueCodec params.modulus width.val hwidth hfit) := by
  constructor
  · exact (spec_ok _).mpr rfl
  · intro bytes _
    apply (spec_ok _).mpr
    change ((decodeResidue params.modulus bytes.val).map (storeFin params)).map (repr params) =
      decodeResidue params.modulus bytes.val
    cases decodeResidue params.modulus bytes.val <;> simp [repr_store]
  · intro raw out hlen
    change out.val.length + width.val ≤ Usize.max at hlen
    have hlen' : (out.val ++ littleEndianBytes width.val (repr params raw).val).length ≤ Usize.max := by
      simpa using hlen
    simp only [modelBase, dite_eq_left hlen']
    apply (spec_ok _).mpr
    simp [residueCodec]

/-- Connect the extracted integer reader to the model of the range check
and conversion into Montgomery form for the zero-padded input buffer. -/
theorem read_padded_montgomery (params : Parameters) (n : Usize)
    (bytes : List U8) (buffer : Slice U8) (fits : bytes.length ≤ 8 * n.val)
    (padded : buffer.val = bytes ++ List.replicate (8 * n.val - bytes.length) (0#u8)) :
    Reduction.uint.encoding.Uint.from_le_slice n buffer ⦃ result =>
      let value := littleEndianLimbs result.limbs.val
      value = littleEndianValue bytes ∧
        (if value < params.modulus then
          some (params.reduce (value * (params.scale ^ 2 % params.modulus))) else none) =
          (decodeResidue params.modulus bytes).map (fun a => params.store a.val) ⦄ := by
  have shape : buffer.val.length = 8 * n.val := by
    rw [padded, List.length_append, List.length_replicate]
    omega
  apply spec_mono (uint_from_le_slice_spec n buffer shape)
  intro result h
  have value := h.2
  rw [padded, littleEndianValue_append_zero] at value
  refine ⟨value, ?_⟩
  simp only [value, decodeResidue]
  split
  · rename_i hlt
    simp only [Option.map_some, new_correct params _ hlt]
  · rfl

end FieldTowerVerification.Montgomery
