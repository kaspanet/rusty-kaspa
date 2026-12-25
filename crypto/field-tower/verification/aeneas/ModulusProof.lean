import Modulus

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP

private theorem last_byte_nonzero_iff (bytes : List U8) (nonempty : bytes ≠ []) :
    bytes.getLast? ≠ some (0#u8) ↔ 256 ^ (bytes.length - 1) ≤ littleEndianValue bytes := by
  induction bytes with
  | nil => exact (nonempty rfl).elim
  | cons byte bytes ih =>
    cases bytes with
    | nil =>
      change some byte ≠ some (0#u8) ↔ 1 ≤ byte.val
      constructor
      · intro nonzero
        by_contra! h
        apply nonzero
        exact congrArg some (UScalar.eq_of_val_eq (by simpa using (show byte.val = 0 by omega)))
      · intro positive equal
        obtain rfl := Option.some.inj equal
        simp at positive
    | cons next bytes =>
      rw [List.getLast?_cons_cons, ih (by simp)]
      change 256 ^ bytes.length ≤ littleEndianValue (next :: bytes) ↔
        256 ^ (bytes.length + 1) ≤ byte.val + 256 * littleEndianValue (next :: bytes)
      rw [Nat.pow_succ, Nat.mul_comm (256 ^ bytes.length) 256]
      have hbyte := U8.lt_succ_max byte
      omega

theorem modulus_accepted_iff (bytes : List U8) (limit : Nat) :
    ModulusAccepted bytes limit ↔
      2 ≤ littleEndianValue bytes ∧ bytes = littleEndianBytes bytes.length (littleEndianValue bytes) ∧
      256 ^ (bytes.length - 1) ≤ littleEndianValue bytes ∧ bytes.length ≤ limit := by
  constructor
  · rintro ⟨nonempty, nonzero, notOne, fits⟩
    have minimal := (last_byte_nonzero_iff bytes nonempty).mp nonzero
    refine ⟨?_, (littleEndianBytes_value bytes).symm, minimal, fits⟩
    cases bytes with
    | nil => exact (nonempty rfl).elim
    | cons byte bytes =>
      cases bytes with
      | nil =>
        change 1 ≤ byte.val at minimal
        change 2 ≤ byte.val
        by_contra! h
        apply notOne
        exact congrArg (fun b => [b]) (UScalar.eq_of_val_eq (by simpa using (show byte.val = 1 by omega)))
      | cons next bytes =>
        have hlen : 1 ≤ (byte :: next :: bytes).length - 1 := by simp
        exact (show 2 ≤ 256 ^ 1 by decide).trans
          ((Nat.pow_le_pow_right (by decide) hlen).trans minimal)
  · rintro ⟨minimum, _, minimal, fits⟩
    have nonempty : bytes ≠ [] := by
      rintro rfl
      simp [littleEndianValue] at minimum
    have notOne : bytes ≠ [1#u8] := by
      rintro rfl
      simp [littleEndianValue] at minimum
    exact ⟨nonempty, (last_byte_nonzero_iff bytes nonempty).mpr minimal, notOne, fits⟩

instance modulusNeZero (m : List U8) [Fact (ModulusAccepted m 512)] : NeZero (littleEndianValue m) :=
  ⟨Nat.ne_of_gt (Nat.lt_of_lt_of_le (by decide : 0 < 2)
    ((modulus_accepted_iff m 512).mp Fact.out).1)⟩

/-- The extracted modulus check accepts exactly the nonempty, minimally
encoded little-endian moduli other than one. -/
theorem valid_modulus_spec (p : Slice U8) :
    FieldTower.coefficients.valid_modulus p ⦃ yes =>
      (yes = true ↔ p.val ≠ [] ∧ p.val.getLast? ≠ some (0#u8) ∧ p.val ≠ [1#u8]) ⦄ := by
  unfold FieldTower.coefficients.valid_modulus
  apply spec_bind (core.slice.Slice.is_empty_spec p)
  intro empty hEmpty
  by_cases nil : p.val = []
  · have emptyTrue : empty = true := by simp [hEmpty, Slice.length, nil]
    simp [emptyTrue, nil, spec_ok]
  · have nonempty : p.length ≠ 0 := fun emptyLength => nil (List.length_eq_zero_iff.mp emptyLength)
    have emptyFalse : empty = false := by
      cases empty <;> simp_all
    simp only [emptyFalse, Bool.false_eq_true, ite_false]
    have positive : 0 < p.val.length := List.length_pos_iff.mpr nil
    have hasByte : (1#usize).val ≤ p.len.val := by
      simpa only [Slice.len_val, show (1#usize).val = 1 by simp] using
        (show 1 ≤ p.val.length by omega)
    apply spec_bind (Usize.sub_spec hasByte)
    intro index hIndex
    have indexVal : index.val = p.val.length - 1 := by simpa using hIndex.1
    have inBounds : index.val < p.val.length := by omega
    apply spec_bind (Slice.index_usize_spec p index inBounds)
    intro last hLast
    have lastValue : p.val.getLast? = some last := by
      rw [List.getLast?_eq_getElem?, ← indexVal, List.getElem?_eq_getElem inBounds, hLast]
    by_cases lastZero : last = 0#u8
    · simp [lastZero, lastValue, spec_ok]
    · simp only [bne_iff_ne, ite_eq_left lastZero]
      by_cases oneByte : p.val.length = 1
      · have widthOne : p.len = 1#usize := UScalar.eq_of_val_eq (by simpa using oneByte)
        simp only [widthOne, ne_eq, not_true_eq_false, ite_false]
        apply spec_bind (Slice.index_usize_spec p (0#usize) (by simpa using positive))
        intro first hFirst
        obtain ⟨byte, singleton⟩ := List.length_eq_one_iff.mp oneByte
        have firstValue : first = byte := by simpa [singleton] using hFirst
        rw [spec_ok, lastValue]
        simp [lastZero, singleton, firstValue]
      · have widthNotOne : p.len ≠ 1#usize := by
          intro same
          apply oneByte
          simpa using congrArg UScalar.val same
        have notOne : p.val ≠ [1#u8] := by
          intro same
          exact oneByte (by simp [same])
        simp [widthNotOne, nil, lastValue, lastZero, notOne, spec_ok]

end FieldTowerVerification
