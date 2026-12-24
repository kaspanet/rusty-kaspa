import CodecResidue

namespace FieldTowerVerification.Native

open Aeneas Aeneas.Std Aeneas.Std.WP

private theorem fromLEBytes_value (bytes : List U8) :
    (BitVec.fromLEBytes (bytes.map U8.bv)).toNat = littleEndianValue bytes := by
  induction bytes with
  | nil => rfl
  | cons byte bytes ih =>
    let width := 8 * ((bytes.map U8.bv).length + 1)
    change (byte.bv.setWidth width ||| ((BitVec.fromLEBytes (bytes.map U8.bv)).setWidth width <<< 8)).toNat = _
    rw [BitVec.toNat_or, BitVec.toNat_shiftLeft]
    rw [BitVec.toNat_setWidth_of_le (by omega), BitVec.toNat_setWidth_of_le (by omega)]
    have fits : (BitVec.fromLEBytes (bytes.map U8.bv)).toNat <<< 8 <
        2 ^ (8 * ((bytes.map U8.bv).length + 1)) := by
      rw [Nat.shiftLeft_eq, Nat.mul_add, Nat.mul_one, Nat.pow_add]
      exact Nat.mul_lt_mul_of_pos_right (BitVec.isLt _) (by decide)
    rw [Nat.mod_eq_of_lt fits, Nat.or_comm, ← Nat.shiftLeft_add_eq_or_of_lt byte.bv.isLt,
      Nat.shiftLeft_eq, ih]
    change littleEndianValue bytes * 256 + byte.val = byte.val + 256 * littleEndianValue bytes
    omega

private theorem u32_from_bytes (buf : Array U8 4#usize) :
    lift (core.num.U32.from_le_bytes buf) ⦃ word => word.val = littleEndianValue buf.val ⦄ := by
  apply spec_mono (core.num.U32.from_le_bytes.step_spec buf)
  intro word hword
  change word.bv.toNat = _
  rw [hword, BitVec.toNat_cast, fromLEBytes_value]

private theorem u64_from_bytes (buf : Array U8 8#usize) :
    lift (core.num.U64.from_le_bytes buf) ⦃ word => word.val = littleEndianValue buf.val ⦄ := by
  apply spec_mono (core.num.U64.from_le_bytes.step_spec buf)
  intro word hword
  change word.bv.toNat = _
  rw [hword, BitVec.toNat_cast, fromLEBytes_value]

private theorem u64_to_bytes (word : U64) :
    lift (core.num.U64.to_le_bytes word) ⦃ bytes => bytes.val = littleEndianBytes 8 word.val ⦄ := by
  apply spec_mono (core.num.U64.to_le_bytes.step_spec word)
  intro bytes hbytes
  have bits : bytes.val.map U8.bv = word.bv.toLEBytes := by
    rw [hbytes, List.map_map]
    exact List.map_id _
  have value : littleEndianValue bytes.val = word.val := by
    rw [← fromLEBytes_value, bits, BitVec.fromLEBytes_toLEBytes (by decide), BitVec.toNat_cast]
    rfl
  have width : bytes.val.length = 8 := by simp
  exact (littleEndianBytes_value bytes.val).symm.trans (congrArg₂ littleEndianBytes width value)

private theorem array_from_slice (width : Usize) (bytes : Slice U8) (shape : bytes.val.length = width.val) :
    core.array.TryFromArrayCopySlice.try_from width core.marker.CopyU8 bytes ⦃ result =>
      ∃ a, result = .Ok a ∧ a.val = bytes.val ⦄ := by
  apply spec_mono (core.array.TryFromArrayCopySlice.try_from.step width core.marker.CopyU8 bytes)
  intro result hr
  cases result with
  | Ok a => exact ⟨a, rfl, hr.1⟩
  | Err err =>
    cases err
    exact (hr shape).elim

/-- The extracted `word` returns the low-first integer for every slice of up to eight bytes. -/
theorem word_spec (bytes : Slice U8) (fits : bytes.val.length ≤ 8) :
    FieldTower.coefficients.word bytes ⦃ word => word.val = littleEndianValue bytes.val ⦄ := by
  unfold FieldTower.coefficients.word
  dsimp only
  split
  · rename_i shape
    apply spec_bind (array_from_slice 4#usize bytes shape)
    rintro _ ⟨buf, rfl, hbuf⟩
    rw [core.result.Result.unwrap, Aeneas.Std.bind_ok]
    apply spec_bind (u32_from_bytes buf)
    intro word hword
    apply (spec_ok _).mpr
    change (word.bv.setWidth 64).toNat = _
    rw [BitVec.toNat_setWidth_of_le (by decide)]
    change word.val = littleEndianValue bytes.val
    simpa only [hbuf] using hword
  · rename_i shape
    apply spec_bind (array_from_slice 8#usize bytes shape)
    rintro _ ⟨buf, rfl, hbuf⟩
    rw [core.result.Result.unwrap, Aeneas.Std.bind_ok]
    simpa only [lift, hbuf] using u64_from_bytes buf
  · let data := Array.repeat 8#usize (0#u8)
    apply spec_bind (Array.index_mut_SliceIndexRangeToUsizeSlice data ⟨bytes.len⟩ (by simpa using fits))
    rintro ⟨target, back⟩ ⟨_, hlen, hback⟩
    rw [Aeneas.Std.uncurry_apply_pair]
    apply spec_bind (core.slice.Slice.copy_from_slice.step_spec core.marker.CopyU8 target bytes hlen)
    intro copied hc
    rw [hc]
    have filled : (back bytes).val = bytes.val ++ List.replicate (8 - bytes.val.length) (0#u8) := by
      rw [hback, Array.repeat_val]
      change (List.replicate 8 (0#u8)).setSlice! 0 bytes.val = _
      simp only [List.setSlice!, List.take_zero, List.length_replicate, Nat.sub_zero, Nat.min_eq_left fits,
        List.take_length, Nat.zero_add, List.nil_append, List.drop_replicate]
    simpa only [lift, filled, littleEndianValue_append_zero] using u64_from_bytes (back bytes)

/-- The native constructor saves the encoded byte width and the decoded modulus. -/
theorem new_spec (modulus : Slice U8) (fits : modulus.val.length ≤ 8) :
    FieldTower.coefficients.ResiduesU64.new modulus ⦃ base =>
      base.width.val = modulus.val.length ∧ base.modulus.val = littleEndianValue modulus.val ∧
        base.modulus.val < 256 ^ base.width.val ⦄ := by
  unfold FieldTower.coefficients.ResiduesU64.new
  apply spec_bind (word_spec modulus fits)
  intro word hword
  apply (spec_ok _).mpr
  exact ⟨rfl, hword, hword ▸ littleEndianValue_lt modulus.val⟩

open FieldTower.coefficients.ResiduesU64.Insts in
theorem width_spec (base : FieldTower.coefficients.Residues U64) :
    Field_towerBaseU64.width base ⦃ width => width.val = base.width.val ⦄ :=
  (spec_ok _).mpr rfl

open FieldTower.coefficients.ResiduesU64.Insts in
/-- The native decoder agrees with the canonical residue decoder and every
returned word is below the stored modulus. -/
theorem decode_spec (base : FieldTower.coefficients.Residues U64) (bytes : Slice U8)
    (fits : bytes.val.length ≤ 8) :
    Field_towerBaseU64.decode base bytes ⦃ decoded =>
      decoded.map UScalar.val = (decodeResidue base.modulus.val bytes.val).map Fin.val ∧
      ∀ x, decoded = some x → x.val < base.modulus.val ⦄ := by
  unfold Field_towerBaseU64.decode
  apply spec_bind (word_spec bytes fits)
  intro word hw
  by_cases accepts : word < base.modulus
  · have lt : word.val < base.modulus.val := accepts
    rw [ite_eq_left accepts]
    apply (spec_ok _).mpr
    refine ⟨?_, ?_⟩
    · unfold decodeResidue
      rw [dite_eq_left (hw ▸ lt)]
      simp [hw]
    · intro x hx
      simpa only [← Option.some.inj hx] using lt
  · have not_lt : ¬ word.val < base.modulus.val := accepts
    rw [ite_eq_right accepts]
    apply (spec_ok _).mpr
    refine ⟨?_, by simp⟩
    unfold decodeResidue
    rw [dite_eq_right (hw ▸ not_lt)]
    rfl

open FieldTower.coefficients.ResiduesU64.Insts in
/-- The native encoder appends the selected low bytes of the word in order. -/
theorem encode_spec (base : FieldTower.coefficients.Residues U64) (value : U64) (bytes : alloc.vec.Vec U8)
    (widthFits : base.width.val ≤ 8) (capacity : bytes.val.length + base.width.val ≤ Usize.max) :
    Field_towerBaseU64.encode base value bytes ⦃ encoded =>
      encoded.val = bytes.val ++ littleEndianBytes base.width.val value.val ⦄ := by
  unfold Field_towerBaseU64.encode
  apply spec_bind (u64_to_bytes value)
  intro a ha
  rw [Array.index_SliceIndexRangeToUsizeSlice]
  have inBounds : base.width ≤ a.to_slice.length := by simpa [Array.to_slice] using widthFits
  apply spec_bind (core.slice.index.SliceIndexRangeToUsizeSlice.index.step_spec ⟨base.width⟩ a.to_slice inBounds)
  intro piece ⟨content, hlen⟩
  have capacity' : bytes.val.length + piece.val.length ≤ Usize.max := by
    change piece.val.length = base.width.val at hlen
    rwa [hlen]
  unfold alloc.vec.Vec.extend_from_slice
  rw [dite_eq_left capacity']
  apply spec_bind (List.clone_spec (fun _ _ => rfl))
  intro cloned hcloned
  apply (spec_ok _).mpr
  simp only [alloc.vec.Vec.from_val, hcloned.1, content, Array.to_slice, Slice.from_val,
    List.slice, List.drop_zero, Nat.sub_zero, ha, littleEndianBytes_take widthFits]

open FieldTower.coefficients.ResiduesU64.Insts in
/-- With the native modulus fitting its byte width, the bytes appended by
the encoder decode back to the same canonical coefficient. -/
theorem encode_canonical (base : FieldTower.coefficients.Residues U64) (value : U64) (bytes : alloc.vec.Vec U8)
    (widthFits : base.width.val ≤ 8) (capacity : bytes.val.length + base.width.val ≤ Usize.max)
    (canonical : value.val < base.modulus.val) (modulusFits : base.modulus.val ≤ 256 ^ base.width.val) :
    Field_towerBaseU64.encode base value bytes ⦃ encoded =>
      encoded.val = bytes.val ++ littleEndianBytes base.width.val value.val ∧
      decodeResidue base.modulus.val (encoded.val.drop bytes.val.length) = some ⟨value.val, canonical⟩ ⦄ := by
  apply spec_mono (encode_spec base value bytes widthFits capacity)
  intro encoded hencoded
  refine ⟨hencoded, ?_⟩
  rw [hencoded, List.drop_append_length, decodeResidue_eq_some_iff]
  exact littleEndianValue_bytes (canonical.trans_le modulusFits)

end FieldTowerVerification.Native
