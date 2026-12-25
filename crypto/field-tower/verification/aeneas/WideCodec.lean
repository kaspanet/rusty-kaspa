import CodecResidue
import WideArithmetic

namespace FieldTowerVerification.Wide

open Aeneas Aeneas.Std Aeneas.Std.WP
open FieldTower.coefficients (Residues)
open FieldTower.coefficients.ResiduesUint.Insts.Field_towerBaseUint (decode encode width)

private theorem readBytes_eq (bytes : List U8) : RuintModel.readBytes bytes = littleEndianValue bytes := by
  induction bytes with
  | nil => rfl
  | cons b bs ih => simp [RuintModel.readBytes, littleEndianValue, ih]

private theorem writeBytes_eq (count value : Nat) :
    RuintModel.writeBytes count value = littleEndianBytes count value := by
  induction count generalizing value with
  | zero => rfl
  | succ count ih => simp [RuintModel.writeBytes, littleEndianBytes, ih]

private theorem from_le_slice_spec (bits limbs : Usize) (bytes : Slice U8)
    (fits : bytes.val.length * 8 ≤ bits.val) :
    ruint.bytes.Uint.from_le_slice bits limbs bytes ⦃ value => value.val = littleEndianValue bytes.val ⦄ := by
  unfold ruint.bytes.Uint.from_le_slice
  dsimp only
  have widthFits : bytes.val.length ≤ RuintModel.byteWidth bits := by
    unfold RuintModel.byteWidth
    omega
  have valueFits : RuintModel.readBytes bytes.val < RuintModel.radix bits := by
    rw [readBytes_eq, RuintModel.radix]
    apply (littleEndianValue_lt bytes.val).trans_le
    rw [show 256 = 2 ^ 8 by decide, ← Nat.pow_mul]
    exact Nat.pow_le_pow_right (by decide) (by omega)
  rw [dite_eq_left ⟨widthFits, valueFits⟩]
  exact (spec_ok _).mpr (readBytes_eq bytes.val)

/-- The extracted constructor uses the external reader, then retains the input
byte width and the modulus represented by its little-endian bytes. -/
theorem new_spec (bits limbs : Usize) (modulus : Slice U8) (fits : modulus.val.length * 8 ≤ bits.val) :
    FieldTower.coefficients.ResiduesUint.new bits limbs modulus ⦃ base =>
      base.width.val = modulus.val.length ∧ base.modulus.val = littleEndianValue modulus.val ∧
        base.modulus.val < 256 ^ base.width.val ⦄ := by
  unfold FieldTower.coefficients.ResiduesUint.new
  apply spec_bind (from_le_slice_spec bits limbs modulus fits)
  intro word hword
  apply (spec_ok _).mpr
  exact ⟨rfl, hword, hword ▸ littleEndianValue_lt modulus.val⟩

theorem width_spec {bits limbs : Usize} (base : Residues (ruint.Uint bits limbs)) :
    width base ⦃ result => result.val = base.width.val ⦄ :=
  (spec_ok _).mpr rfl

/-- The extracted range check establishes the reduced-residue invariant and
agrees with the mathematical decoder. -/
theorem decode_spec {bits limbs : Usize} (base : Residues (ruint.Uint bits limbs))
    (bytes : Slice U8) (fits : bytes.val.length * 8 ≤ bits.val) :
    decode base bytes ⦃ decoded =>
      decoded.map Fin.val = (decodeResidue base.modulus.val bytes.val).map Fin.val ∧
      ∀ x, decoded = some x → canonical base x ⦄ := by
  unfold decode
  apply spec_bind (from_le_slice_spec bits limbs bytes fits)
  intro word hword
  simp only [ruint.Uint.Insts.CoreCmpPartialOrdUint.lt, Aeneas.Std.bind_ok, decide_eq_true_eq]
  by_cases accepts : word.val < base.modulus.val
  · rw [ite_eq_left accepts]
    apply (spec_ok _).mpr
    refine ⟨?_, ?_⟩
    · unfold decodeResidue
      rw [dite_eq_left (hword ▸ accepts)]
      simp [hword]
    · intro x hx
      change x.val < base.modulus.val
      simpa only [← Option.some.inj hx] using accepts
  · rw [ite_eq_right accepts]
    apply (spec_ok _).mpr
    refine ⟨?_, by simp⟩
    unfold decodeResidue
    rw [dite_eq_right (hword ▸ accepts)]
    rfl

/-- The adapter appends exactly the low `width` bytes of the integer view. -/
theorem encode_spec {bits limbs : Usize} (base : Residues (ruint.Uint bits limbs))
    (value : ruint.Uint bits limbs) (bytes : alloc.vec.Vec U8)
    (fits : base.width.val * 8 ≤ bits.val) (capacity : bytes.val.length + base.width.val ≤ Usize.max) :
    encode base value bytes ⦃ output =>
      output.val = bytes.val ++ littleEndianBytes base.width.val value.val ⦄ := by
  unfold encode
  simp only [ruint.bytes.Uint.as_le_bytes, Aeneas.Std.bind_ok, alloc.borrow.Cow.Insts.CoreOpsDerefDeref.deref]
  rw [Slice.index_SliceIndexRangeToUsizeSliceInst]
  have widthFits : base.width.val ≤ RuintModel.byteWidth bits := by
    unfold RuintModel.byteWidth
    omega
  apply spec_bind (core.slice.index.SliceIndexRangeToUsizeSlice.index.step_spec ⟨base.width⟩ _ (by
    simpa only [Slice.length, Slice.from_val, RuintModel.writeBytes_length] using widthFits))
  intro piece ⟨contents, hlen⟩
  have capacity' : bytes.val.length + piece.val.length ≤ Usize.max := by
    change piece.val.length = base.width.val at hlen
    rwa [hlen]
  unfold alloc.vec.Vec.extend_from_slice
  rw [dite_eq_left capacity']
  apply spec_bind (List.clone_spec (fun _ _ => rfl))
  intro cloned hcloned
  apply (spec_ok _).mpr
  simp only [alloc.vec.Vec.from_val, hcloned.1, contents, Slice.from_val, List.slice, List.drop_zero,
    Nat.sub_zero, writeBytes_eq, littleEndianBytes_take widthFits]

theorem codec_laws {bits limbs : Usize} (base : Residues (ruint.Uint bits limbs))
    [NeZero base.modulus.val] (hw : 0 < base.width.val) (widthFits : base.width.val * 8 ≤ bits.val)
    (modulusFits : base.modulus.val ≤ 256 ^ base.width.val) :
    CanonicalCodec (wideOps bits limbs) base (repr base.modulus.val)
      (residueCodec base.modulus.val base.width.val hw modulusFits) (canonical base) := by
  constructor
  · exact width_spec base
  · intro bytes shape
    change bytes.val.length = base.width.val at shape
    apply spec_mono (decode_spec base bytes (by rwa [shape]))
    intro decoded ⟨values, valid⟩
    refine ⟨valid, ?_⟩
    change decoded.map (repr base.modulus.val) = decodeResidue base.modulus.val bytes.val
    apply Option.map_injective (f := Fin.val) (fun _ _ h => Fin.ext h)
    rw [Option.map_map]
    cases decoded with
    | none => exact values
    | some x =>
      have hx := valid x rfl
      simpa only [Option.map_some, Function.comp_def, repr_val hx] using values
  · intro value bytes valid capacity
    apply spec_mono (encode_spec base value bytes widthFits capacity)
    intro output houtput
    change output.val = bytes.val ++ littleEndianBytes base.width.val (repr base.modulus.val value).val
    rw [repr_val valid]
    exact houtput

end FieldTowerVerification.Wide
