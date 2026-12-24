import CodecSpec

namespace FieldTowerVerification.CoefficientCodec

open Aeneas.Std

universe u
variable {R : Type u} (codec : CoefficientCodec R)

@[simp] theorem decodeBytes_nil : codec.decodeBytes [] = some [] := by
  rw [decodeBytes]

theorem decodeBytes_nonempty (bytes : List U8) (h : bytes ≠ []) :
    codec.decodeBytes bytes = (do
      let head ← codec.decodeCoeff (bytes.take codec.width)
      let tail ← codec.decodeBytes (bytes.drop codec.width)
      some (head :: tail)) := by
  cases bytes with
  | nil => exact (h rfl).elim
  | cons a tail => rw [decodeBytes]

@[simp] theorem encodeBytes_cons (c : R) (cs : List R) :
    codec.encodeBytes (c :: cs) = codec.encodeCoeff c ++ codec.encodeBytes cs := rfl

@[simp] theorem encodeBytes_append (cs ds : List R) :
    codec.encodeBytes (cs ++ ds) = codec.encodeBytes cs ++ codec.encodeBytes ds := by
  simp [encodeBytes]

@[simp] theorem encodeBytes_length (cs : List R) :
    (codec.encodeBytes cs).length = cs.length * codec.width := by
  induction cs with
  | nil => simp [encodeBytes]
  | cons c cs ih =>
    rw [encodeBytes_cons, List.length_append, codec.encode_length, ih, List.length_cons,
      Nat.add_mul, Nat.one_mul, Nat.add_comm]

theorem decodeBytes_encodeBytes (cs : List R) :
    codec.decodeBytes (codec.encodeBytes cs) = some cs := by
  induction cs with
  | nil => exact codec.decodeBytes_nil
  | cons c cs ih =>
    rw [encodeBytes_cons]
    have nonempty : codec.encodeCoeff c ++ codec.encodeBytes cs ≠ [] := by
      intro h
      have := congrArg List.length h
      simp only [List.length_append, codec.encode_length, List.length_nil] at this
      have := codec.width_pos
      omega
    rw [codec.decodeBytes_nonempty _ nonempty]
    have ht : (codec.encodeCoeff c ++ codec.encodeBytes cs).take codec.width =
        codec.encodeCoeff c := by
      rw [← codec.encode_length c, List.take_left]
    have hd : (codec.encodeCoeff c ++ codec.encodeBytes cs).drop codec.width =
        codec.encodeBytes cs := by
      rw [← codec.encode_length c, List.drop_append_length]
    rw [ht, hd, (codec.canonical _ c (codec.encode_length c)).mpr rfl, ih]
    rfl

private theorem encodeBytes_of_decodeBytes (bytes : List U8) (cs : List R)
    (hw : codec.width ∣ bytes.length) (hcs : codec.decodeBytes bytes = some cs) :
    bytes = codec.encodeBytes cs := by
  by_cases hempty : bytes = []
  · subst bytes
    simp only [decodeBytes_nil, Option.some.injEq] at hcs
    subst cs
    rfl
  · have hpos : 0 < bytes.length := List.length_pos_iff.mpr hempty
    have hle : codec.width ≤ bytes.length := Nat.le_of_dvd hpos hw
    have hlength : (bytes.take codec.width).length = codec.width := by
      rw [List.length_take, Nat.min_eq_left hle]
    rw [codec.decodeBytes_nonempty _ hempty] at hcs
    cases hhead : codec.decodeCoeff (bytes.take codec.width) with
    | none => simp [hhead] at hcs
    | some c =>
      cases htail : codec.decodeBytes (bytes.drop codec.width) with
      | none => simp [hhead, htail] at hcs
      | some tail =>
        simp [hhead, htail] at hcs
        subst cs
        have hw' : codec.width ∣ (bytes.drop codec.width).length := by
          rw [List.length_drop]
          exact Nat.dvd_sub hw (Nat.dvd_refl codec.width)
        have heq := encodeBytes_of_decodeBytes (bytes.drop codec.width) tail hw' htail
        rw [encodeBytes_cons, ← heq, ← (codec.canonical _ c hlength).mp hhead,
          List.take_append_drop]
termination_by bytes.length
decreasing_by
  have := codec.width_pos
  rw [List.length_drop]
  omega

theorem decodeBytes_eq_some_iff (bytes : List U8) (cs : List R)
    (hw : codec.width ∣ bytes.length) :
    codec.decodeBytes bytes = some cs ↔ bytes = codec.encodeBytes cs := by
  refine ⟨codec.encodeBytes_of_decodeBytes bytes cs hw, ?_⟩
  rintro rfl
  exact codec.decodeBytes_encodeBytes cs

theorem decodeBytes_length (bytes : List U8) (cs : List R) (n : Nat)
    (hb : bytes.length = n * codec.width) (hc : codec.decodeBytes bytes = some cs) :
    cs.length = n := by
  have heq := (codec.decodeBytes_eq_some_iff bytes cs (by rw [hb, Nat.mul_comm]; exact Nat.dvd_mul_right ..)).mp hc
  apply Nat.eq_of_mul_eq_mul_right codec.width_pos
  rw [← codec.encodeBytes_length, ← heq, hb]

end FieldTowerVerification.CoefficientCodec
