import CodecSpec

namespace FieldTowerVerification

open Aeneas Aeneas.Std

@[simp] theorem littleEndianBytes_length (width value : Nat) :
    (littleEndianBytes width value).length = width := by
  induction width generalizing value with
  | zero => rfl
  | succ width ih => simp [littleEndianBytes, ih]

theorem littleEndianValue_lt (bytes : List U8) : littleEndianValue bytes < 256 ^ bytes.length := by
  induction bytes with
  | nil => decide
  | cons b bytes ih =>
    have hb := U8.lt_succ_max b
    simp only [littleEndianValue, List.length_cons, Nat.pow_succ]
    rw [Nat.mul_comm (256 ^ bytes.length)]
    omega

theorem littleEndianValue_append_zero (bytes : List U8) (n : Nat) :
    littleEndianValue (bytes ++ List.replicate n (0#u8)) = littleEndianValue bytes := by
  induction bytes with
  | nil =>
    simp only [List.nil_append]
    induction n with
    | zero => rfl
    | succ n ih => simp [littleEndianValue, List.replicate_succ, ih]
  | cons b bytes ih => simp [littleEndianValue, ih]

theorem littleEndianBytes_take {width capacity value : Nat} (h : width ≤ capacity) :
    (littleEndianBytes capacity value).take width = littleEndianBytes width value := by
  induction width generalizing capacity value with
  | zero => rfl
  | succ width ih =>
    cases capacity with
    | zero => omega
    | succ capacity => simp [littleEndianBytes, ih (Nat.le_of_succ_le_succ h)]

theorem littleEndianBytes_value (bytes : List U8) :
    littleEndianBytes bytes.length (littleEndianValue bytes) = bytes := by
  induction bytes with
  | nil => rfl
  | cons b bytes ih =>
    have hb := U8.lt_succ_max b
    have hdiv : (b.val + 256 * littleEndianValue bytes) / 256 = littleEndianValue bytes := by
      rw [Nat.add_mul_div_left _ _ (by decide), Nat.div_eq_of_lt hb, Nat.zero_add]
    simp only [List.length_cons, littleEndianValue, littleEndianBytes, hdiv, ih, List.cons.injEq,
      and_true]
    apply UScalar.eq_of_val_eq
    simp [Nat.mod_eq_of_lt hb]

theorem littleEndianValue_bytes {width value : Nat} (h : value < 256 ^ width) :
    littleEndianValue (littleEndianBytes width value) = value := by
  induction width generalizing value with
  | zero =>
    have : value = 0 := by simpa using h
    simp [littleEndianBytes, littleEndianValue, this]
  | succ width ih =>
    have hdiv : value / 256 < 256 ^ width := (Nat.div_lt_iff_lt_mul (by decide)).mpr (by
      simpa [Nat.pow_succ] using h)
    simp only [littleEndianBytes, littleEndianValue, ih hdiv]
    exact Nat.mod_add_div _ _

theorem decodeResidue_eq_some_iff (p : Nat) (bytes : List U8) (value : Fin p) :
    decodeResidue p bytes = some value ↔ littleEndianValue bytes = value.val := by
  constructor
  · intro h
    unfold decodeResidue at h
    split at h
    · exact congrArg Fin.val (Option.some.inj h)
    · contradiction
  · intro h
    have hlt : littleEndianValue bytes < p := h ▸ value.isLt
    rw [decodeResidue, dite_eq_left hlt]
    exact congrArg some (Fin.ext h)

theorem decodeResidue_eq_none_iff (p : Nat) (bytes : List U8) :
    decodeResidue p bytes = none ↔ p ≤ littleEndianValue bytes := by
  unfold decodeResidue
  split <;> simp_all

/-- Padding the high bytes of the limb buffer preserves acceptance and value. -/
theorem decodeResidue_padded (p capacity : Nat) (bytes : List U8) :
    decodeResidue p (bytes ++ List.replicate (capacity - bytes.length) (0#u8)) = decodeResidue p bytes := by
  unfold decodeResidue
  rw [littleEndianValue_append_zero]

/-- The low-first, fixed-width codec for canonical residues in `[0,p)`.
This model proves byte conversion with natural numbers. Connecting it to the
Montgomery adapter also requires the limb encoding and residue conversion laws. -/
def residueCodec (p width : Nat) (hw : 0 < width) (hp : p ≤ 256 ^ width) : CoefficientCodec (Fin p) where
  width := width
  width_pos := hw
  decodeCoeff := decodeResidue p
  encodeCoeff c := littleEndianBytes width c.val
  encode_length c := littleEndianBytes_length width c.val
  canonical bytes c hlen := by
    rw [decodeResidue_eq_some_iff]
    constructor
    · intro hval
      rw [← hval, ← hlen, littleEndianBytes_value]
    · rintro rfl
      exact littleEndianValue_bytes (Nat.lt_of_lt_of_le c.isLt hp)

/-- The selected coefficient width reads the low prefix of the limb encoding. -/
theorem residueCodec_encode_limb_prefix (p width capacity : Nat) (hw : 0 < width)
    (hfit : p ≤ 256 ^ width) (hcapacity : width ≤ capacity) (c : Fin p) :
    (littleEndianBytes capacity c.val).take width = (residueCodec p width hw hfit).encodeCoeff c :=
  littleEndianBytes_take hcapacity

end FieldTowerVerification
