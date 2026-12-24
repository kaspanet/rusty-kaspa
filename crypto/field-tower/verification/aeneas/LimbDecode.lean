import Muladd
import CodecSpec

namespace FieldTowerVerification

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

private theorem wordFromBytes (buf : Array U8 8#usize) :
    lift (core.num.U64.from_le_bytes buf) ⦃ word => word.val = littleEndianValue buf.val ⦄ := by
  apply spec_mono (core.num.U64.from_le_bytes.step_spec buf)
  intro word hword
  change word.bv.toNat = _
  rw [hword, BitVec.toNat_cast, fromLEBytes_value]

private theorem fillWord_spec (bytes : Slice U8) (buf : Array U8 8#usize) (i j : Usize)
    (fits : 8 * (i.val + 1) ≤ bytes.val.length)
    (filled : ∀ c < j.val, buf.val[c]? = bytes.val[8 * i.val + c]?) :
    Reduction.uint.encoding.Uint.from_le_slice_loop0_loop0 bytes buf i j ⦃ result =>
      result.val = (bytes.val.drop (8 * i.val)).take 8 ⦄ := by
  have bufSize : buf.val.length = 8 := by simp
  rw [Reduction.uint.encoding.Uint.from_le_slice_loop0_loop0.eq_1, Reduction.limb.Limb.BYTES]
  by_cases go : j < 8#usize
  · rw [ite_eq_left go]
    have jbound : j.val < 8 := by simpa using go
    have bytesBound := bytes.property
    have iFit : i.val * (8#usize).val ≤ Usize.max := by
      change i.val * 8 ≤ Usize.max
      omega
    apply spec_bind (Usize.mul_spec iFit)
    intro start hstart
    have startVal : start.val = 8 * i.val := by simpa [Nat.mul_comm] using hstart
    apply spec_bind (Usize.add_spec (x := start) (y := j) (by omega))
    intro pos hpos
    have posBound : pos.val < bytes.val.length := by omega
    apply spec_bind (Slice.index_usize_spec bytes pos posBound)
    intro byte hbyte
    have bufBound : j.val < buf.val.length := by omega
    apply spec_bind (Array.update_spec buf j byte bufBound)
    intro next hn
    have jFit : j.val + (1#usize).val ≤ Usize.max := by
      change j.val + 1 ≤ Usize.max
      omega
    apply spec_bind (Usize.add_spec jFit)
    intro nextJ hnextJ
    have nextVal : nextJ.val = j.val + 1 := by simpa using hnextJ
    refine fillWord_spec bytes next i nextJ fits ?_
    intro c hc
    rw [hn, Array.set_val_eq]
    by_cases heq : c = j.val
    · subst c
      rw [List.getElem?_set_self (by omega), ← startVal, ← hpos, List.getElem?_eq_getElem posBound]
      exact congrArg some hbyte
    · rw [List.getElem?_set_ne (Ne.symm heq)]
      exact filled _ (by omega)
  · rw [ite_eq_right go]
    have done : 8 ≤ j.val := by simpa using Nat.le_of_not_gt go
    apply (spec_ok _).mpr
    apply List.ext_getElem?
    intro c
    by_cases hc : c < 8
    · rw [List.getElem?_take_of_lt hc, List.getElem?_drop]
      exact filled _ (by omega)
    · rw [List.getElem?_take_eq_none (Nat.le_of_not_gt hc), List.getElem?_eq_none (by omega)]
termination_by 8 - j.val
decreasing_by omega

private def wordAt {n : Usize} (bytes : List U8) (words : Array Reduction.limb.Limb n) (i : Nat) : Prop :=
  (words.val[i]?).map UScalar.val = some (littleEndianValue ((bytes.drop (8 * i)).take 8))

private theorem fillWords_spec (n : Usize) (bytes : Slice U8)
    (words : Array Reduction.limb.Limb n) (buf : Array U8 8#usize) (i : Usize)
    (shape : bytes.val.length = 8 * n.val)
    (filled : ∀ c < i.val, wordAt bytes.val words c) :
    Reduction.uint.encoding.Uint.from_le_slice_loop0 bytes words buf i ⦃ result =>
      ∀ c < n.val, wordAt bytes.val result c ⦄ := by
  rw [Reduction.uint.encoding.Uint.from_le_slice_loop0.eq_1]
  by_cases go : i < n
  · rw [ite_eq_left go]
    have ibound : i.val < n.val := go
    have fits : 8 * (i.val + 1) ≤ bytes.val.length := by omega
    apply spec_bind (fillWord_spec bytes buf i 0#usize fits (by simp))
    intro chunk hchunk
    apply spec_bind (wordFromBytes chunk)
    intro word hword
    have wordBound : i.val < words.length := by simpa [Array.length_eq] using ibound
    apply spec_bind (Array.update_spec words i word wordBound)
    intro next hn
    have nLimit := n.hBounds
    have iFit : i.val + (1#usize).val ≤ Usize.max := by scalar_tac
    apply spec_bind (Usize.add_spec iFit)
    intro nextI hnextI
    have nextVal : nextI.val = i.val + 1 := by simpa using hnextI
    refine fillWords_spec n bytes next chunk nextI shape ?_
    intro c hc
    unfold wordAt
    rw [hn, Array.set_val_eq]
    by_cases heq : c = i.val
    · subst c
      rw [List.getElem?_set_self wordBound]
      simpa only [Option.map_some, hchunk, Option.some.injEq] using hword
    · rw [List.getElem?_set_ne (Ne.symm heq)]
      exact filled _ (by omega)
  · rw [ite_eq_right go]
    have done : n.val ≤ i.val := Nat.le_of_not_gt go
    exact (spec_ok _).mpr fun c hc => filled c (Nat.lt_of_lt_of_le hc done)
termination_by n.val - i.val
decreasing_by omega

private theorem littleEndianValue_append (first rest : List U8) :
    littleEndianValue (first ++ rest) = littleEndianValue first + 256 ^ first.length * littleEndianValue rest := by
  induction first with
  | nil => simp [littleEndianValue]
  | cons byte first ih =>
    simp only [List.cons_append, littleEndianValue, ih, List.length_cons, Nat.pow_succ]
    ring

private theorem chunks_value (words : List U64) (bytes : List U8)
    (shape : bytes.length = 8 * words.length)
    (chunks : ∀ c < words.length,
      (words[c]?).map UScalar.val = some (littleEndianValue ((bytes.drop (8 * c)).take 8))) :
    littleEndianLimbs words = littleEndianValue bytes := by
  induction words generalizing bytes with
  | nil =>
    simp only [List.length_nil, Nat.mul_zero, List.length_eq_zero_iff] at shape
    simp [shape, littleEndianLimbs, littleEndianValue]
  | cons word words ih =>
    have low : word.val = littleEndianValue (bytes.take 8) := by
      simpa using chunks 0 (by simp)
    have tailShape : (bytes.drop 8).length = 8 * words.length := by
      simp only [List.length_drop, List.length_cons] at shape ⊢
      omega
    have tailChunks : ∀ c < words.length,
        (words[c]?).map UScalar.val = some (littleEndianValue (((bytes.drop 8).drop (8 * c)).take 8)) := by
      intro c hc
      rw [List.drop_drop, show 8 + 8 * c = 8 * (c + 1) by omega]
      exact chunks (c + 1) (by simp [hc])
    rw [littleEndianLimbs, low, ih _ tailShape tailChunks]
    have hlen : (bytes.take 8).length = 8 := List.length_take_of_le (by simp only [List.length_cons] at shape; omega)
    have hs := littleEndianValue_append (bytes.take 8) (bytes.drop 8)
    rw [List.take_append_drop, hlen] at hs
    exact hs.symm

/-- The extracted `Uint::from_le_slice` returns consecutive low-first words
and represents exactly the integer encoded by the input. -/
theorem uint_from_le_slice_spec (n : Usize) (bytes : Slice U8)
    (shape : bytes.val.length = 8 * n.val) :
    Reduction.uint.encoding.Uint.from_le_slice n bytes ⦃ result =>
      (∀ i < n.val,
        (result.limbs.val[i]?).map UScalar.val = some (littleEndianValue ((bytes.val.drop (8 * i)).take 8))) ∧
      littleEndianLimbs result.limbs.val = littleEndianValue bytes.val ⦄ := by
  rw [Reduction.uint.encoding.Uint.from_le_slice, Reduction.limb.Limb.BYTES]
  have bounds := bytes.property
  have mulFits : (8#usize).val * n.val ≤ Usize.max := by
    change 8 * n.val ≤ Usize.max
    rwa [← shape]
  apply spec_bind (Usize.mul_spec mulFits)
  intro size hsize
  have same : bytes.len = size := by
    apply UScalar.eq_of_val_eq
    change bytes.val.length = size.val
    exact shape.trans hsize.symm
  apply spec_bind (massert_spec _ same)
  intro _ _
  apply spec_bind (fillWords_spec n bytes _ _ 0#usize shape (by simp))
  intro words hwords
  apply (spec_ok _).mpr
  refine ⟨hwords, chunks_value words.val bytes.val ?_ ?_⟩
  · rw [Array.length_eq, shape]
  · intro c hc
    exact hwords c (by simpa [Array.length_eq] using hc)

end FieldTowerVerification
