import CodecProofs
import VectorProofs

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP

universe u v w
variable {B : Type u} {E : Type v} {R : Type w} {P : E → Prop}

theorem CodecLaws.canonical {base : FieldTower.Base B E} {b : B} {repr : E → R} {codec : CoefficientCodec R}
    (laws : CodecLaws base b repr codec) : CanonicalCodec base b repr codec (fun _ => True) where
  width := laws.width
  decode bytes h := spec_mono (laws.decode bytes h) (fun _ h => ⟨fun _ _ => trivial, h⟩)
  encode e out _ := laws.encode e out

private theorem decode_loop_spec (base : FieldTower.Base B E) (b : B)
    (repr : E → R) (codec : CoefficientCodec R) (laws : CanonicalCodec base b repr codec P)
    (width : Usize) (bytes : Slice U8) (out : Slice E) (index : Usize)
    (hw : width.val = codec.width) (hi : index.val ≤ out.val.length)
    (shape : bytes.val.length = (out.val.length - index.val) * codec.width) :
    FieldTower.Tower.decode_loop base b width bytes out index ⦃ result =>
      result.2.val.length = out.val.length ∧
      (∀ i < index.val, result.2.val[i]? = out.val[i]?) ∧
      match result.1 with
      | .Ok _ => AllCoeffs P (result.2.val.drop index.val) ∧ some ((result.2.val.drop index.val).map repr) = codec.decodeBytes bytes.val
      | .Err err => err = .NonCanonicalElement ∧ codec.decodeBytes bytes.val = none ⦄ := by
  have hp := codec.width_pos
  rw [FieldTower.Tower.decode_loop.eq_1]
  by_cases go : index.val < out.val.length
  · rw [ite_eq_left (show index < out.len from go)]
    have room : width.val ≤ bytes.val.length := by
      rw [hw, shape]
      simpa using Nat.mul_le_mul_right codec.width (show 1 ≤ out.val.length - index.val by omega)
    rw [ite_eq_left (show width ≤ bytes.len from room)]
    apply spec_bind (core.slice.Slice.split_at.spec bytes width room)
    rintro ⟨chunk, rest⟩ ⟨hchunk, hrest, htake, hdrop⟩
    rw [Aeneas.Std.uncurry_apply_pair]
    change chunk.val.length = width.val at hchunk
    change rest.val.length = bytes.val.length - width.val at hrest
    apply spec_bind (laws.decode chunk (hchunk.trans hw))
    rintro coeff ⟨valid, hc⟩
    have nonempty : bytes.val ≠ [] := List.length_pos_iff.mp (by omega)
    have hdecode := codec.decodeBytes_nonempty bytes.val nonempty
    rw [← hw, ← htake, ← hdrop, ← hc] at hdecode
    cases coeff with
    | none =>
      apply (spec_ok _).mpr
      exact ⟨rfl, fun _ _ => rfl, rfl, hdecode⟩
    | some c =>
      apply slice_write_spec out index c go
      have lim := out.property
      have incBound : index.val + (1#usize).val ≤ Usize.max := by
        change index.val + 1 ≤ Usize.max
        omega
      apply spec_bind (Usize.add_spec incBound)
      intro next hn
      have hn' : next.val = index.val + 1 := by simpa using hn
      have hset : (out.set index c).val.length = out.val.length := by simp
      have remaining : out.val.length - index.val = out.val.length - next.val + 1 := by omega
      have shape' : rest.val.length = ((out.set index c).val.length - next.val) * codec.width := by
        rw [hrest, shape, hw, remaining, Nat.add_mul, Nat.one_mul, Nat.add_sub_cancel, hset]
      apply spec_mono (decode_loop_spec base b repr codec laws width rest (out.set index c) next hw (by omega) shape')
      intro result ⟨hresult, unchanged, status⟩
      have before : ∀ i < index.val, result.2.val[i]? = out.val[i]? := by
        intro i hib
        rw [unchanged i (by omega), Slice.set_val_eq, List.getElem?_set_ne (by omega)]
      refine ⟨hresult.trans hset, before, ?_⟩
      cases hstatus : result.1 with
      | Err err =>
        rw [hstatus] at status
        exact ⟨status.1, by simp [hdecode, status.2]⟩
      | Ok _ =>
        rw [hstatus] at status
        have slot : result.2.val[index.val]? = some c := by
          rw [unchanged index.val (by omega), Slice.set_val_eq, List.getElem?_set_self go]
        have tail : result.2.val.drop index.val = c :: result.2.val.drop next.val := by
          rw [List.drop_eq_getElem?_toList_append, slot, hn']
          rfl
        rw [tail]
        refine ⟨?_, ?_⟩
        · intro x hx
          rcases List.mem_cons.mp hx with rfl | h
          · exact valid _ rfl
          · exact status.1 x h
        · rw [List.map_cons, hdecode, ← status.2]
          rfl
  · rw [ite_eq_right (show ¬ index < out.len from go)]
    have done : index.val = out.val.length := by omega
    have empty : bytes.val = [] := List.length_eq_zero_iff.mp (by simp [shape, done])
    apply (spec_ok _).mpr
    refine ⟨rfl, fun _ _ => rfl, ?_⟩
    simp [AllCoeffs, empty, List.drop_of_length_le (Nat.le_of_not_gt go)]
termination_by out.val.length - index.val
decreasing_by omega

/-- For an exact-width buffer, every chunk is decoded in increasing order.
Noncanonical coefficients produce the Rust error; the output size stays fixed. -/
theorem decode_matches_codec (base : FieldTower.Base B E) (b : B)
    (repr : E → R) (codec : CoefficientCodec R) (laws : CanonicalCodec base b repr codec P)
    (width : Usize) (bytes : Slice U8) (out : Slice E) (hw : width.val = codec.width)
    (hshape : bytes.val.length = out.val.length * codec.width) :
    FieldTower.Tower.decode base base.corecloneCloneInst base.corecmpPartialEqInst b width bytes out ⦃ result =>
      result.2.val.length = out.val.length ∧
      match result.1 with
      | .Ok _ => AllCoeffs P result.2.val ∧ some (result.2.val.map repr) = codec.decodeBytes bytes.val
      | .Err err => err = .NonCanonicalElement ∧ codec.decodeBytes bytes.val = none ⦄ := by
  unfold FieldTower.Tower.decode
  have hnz : width ≠ 0#usize := by
    intro heq
    have hz : width.val = 0 := by rw [heq]; simp
    exact Nat.ne_of_gt codec.width_pos (hw.symm.trans hz)
  apply spec_bind (massert_spec _ (by simpa using hnz))
  intro _ _
  apply spec_mono (decode_loop_spec base b repr codec laws width bytes out 0#usize hw (by simp) (by simpa using hshape))
  rintro ⟨status, out'⟩ ⟨hlen, _, hstatus⟩
  refine ⟨hlen, ?_⟩
  cases status <;> simpa using hstatus

private theorem encode_loop_spec (base : FieldTower.Base B E) (b : B)
    (repr : E → R) (codec : CoefficientCodec R) (laws : CanonicalCodec base b repr codec P)
    (values : Slice E) (bytes : alloc.vec.Vec U8) (index : Usize) (valid : AllCoeffs P values.val)
    (hsize : bytes.val.length + (values.val.length - index.val) * codec.width ≤ Usize.max) :
    FieldTower.Tower.encode_loop base b values bytes index ⦃ result =>
      result.val = bytes.val ++ codec.encodeBytes ((values.val.drop index.val).map repr) ⦄ := by
  rw [FieldTower.Tower.encode_loop.eq_1]
  by_cases hi : index.val < values.val.length
  · have hib : index < values.len := by simpa using hi
    rw [ite_eq_left hib]
    apply spec_bind (Slice.index_usize_spec values index hi)
    intro c hc
    have hremaining : (values.val.length - index.val) * codec.width =
        (values.val.length - (index.val + 1)) * codec.width + codec.width := by
      rw [show values.val.length - index.val = values.val.length - (index.val + 1) + 1 by omega,
        Nat.add_mul, Nat.one_mul]
    apply spec_bind (laws.encode c bytes (by rw [hc]; exact valid _ (List.getElem_mem hi)) (by omega))
    intro next hn
    have hnextLength := congrArg List.length hn
    rw [List.length_append, codec.encode_length] at hnextLength
    have hbound : index.val + (1#usize).val ≤ Usize.max := by
      have := values.property
      simpa using (show index.val + 1 ≤ Usize.max by omega)
    apply spec_bind (Usize.add_spec hbound)
    intro nextIndex hnextIndex
    have hnextIndex' : nextIndex.val = index.val + 1 := by simpa using hnextIndex
    have hnextSize : next.val.length + (values.val.length - nextIndex.val) * codec.width ≤ Usize.max := by
      rw [hnextIndex']
      omega
    apply spec_mono (encode_loop_spec base b repr codec laws values next nextIndex valid hnextSize)
    intro result hr
    have hdrop : values.val.drop index.val = c :: values.val.drop nextIndex.val := by
      rw [List.drop_eq_getElem?_toList_append, List.getElem?_eq_getElem hi, ← hc, hnextIndex']
      rfl
    rw [hr, hn, hdrop, List.map_cons, CoefficientCodec.encodeBytes_cons, List.append_assoc]
  · have hn : ¬ index < values.len := by simpa using hi
    rw [ite_eq_right hn]
    apply (spec_ok _).mpr
    rw [List.drop_of_length_le (Nat.le_of_not_gt hi)]
    simp [CoefficientCodec.encodeBytes]
termination_by values.val.length - index.val
decreasing_by omega

theorem encode_matches_codec (base : FieldTower.Base B E) (b : B)
    (repr : E → R) (codec : CoefficientCodec R) (laws : CanonicalCodec base b repr codec P)
    (values : Slice E) (capacity : Usize) (hsize : values.val.length * codec.width ≤ Usize.max)
    (valid : AllCoeffs P values.val) :
    FieldTower.Tower.encode base base.corecloneCloneInst base.corecmpPartialEqInst b values capacity ⦃ result =>
      result.val = codec.encodeBytes (values.val.map repr) ⦄ := by
  unfold FieldTower.Tower.encode
  have hs : (alloc.vec.Vec.new U8).val.length +
      (values.val.length - (0#usize).val) * codec.width ≤ Usize.max := by simpa using hsize
  apply spec_mono (encode_loop_spec base b repr codec laws values _ _ valid hs)
  intro result hr
  simpa using hr

theorem encode_full_chunks (base : FieldTower.Base B E) (b : B)
    (repr : E → R) (codec : CoefficientCodec R) (laws : CanonicalCodec base b repr codec P)
    (values : Slice E) (capacity : Usize) (hsize : values.val.length * codec.width ≤ Usize.max)
    (valid : AllCoeffs P values.val) :
    FieldTower.Tower.encode base base.corecloneCloneInst base.corecmpPartialEqInst b values capacity ⦃ result =>
      result.val = codec.encodeBytes (values.val.map repr) ∧
        result.val.length = values.val.length * codec.width ⦄ := by
  apply spec_mono (encode_matches_codec base b repr codec laws values capacity hsize valid)
  intro bytes hb
  refine ⟨hb, ?_⟩
  rw [hb, codec.encodeBytes_length, List.length_map]

theorem decode_full_chunks (base : FieldTower.Base B E) (b : B)
    (repr : E → R) (codec : CoefficientCodec R) (laws : CanonicalCodec base b repr codec P)
    (width : Usize) (bytes : Slice U8) (out : Slice E) (hw : width.val = codec.width)
    (shape : bytes.val.length = out.val.length * codec.width) :
    FieldTower.Tower.decode base base.corecloneCloneInst base.corecmpPartialEqInst b width bytes out ⦃ result =>
      result.2.val.length = out.val.length ∧
      match result.1 with
      | .Ok _ => AllCoeffs P result.2.val ∧ bytes.val = codec.encodeBytes (result.2.val.map repr) ∧
          bytes.val.length = result.2.val.length * codec.width
      | .Err err => err = .NonCanonicalElement ∧ ∀ cs, bytes.val ≠ codec.encodeBytes cs ⦄ := by
  have hfull : codec.width ∣ bytes.val.length := by rw [shape]; exact Nat.dvd_mul_left ..
  apply spec_mono (decode_matches_codec base b repr codec laws width bytes out hw shape)
  rintro ⟨status, updated⟩ ⟨hlen, hr⟩
  refine ⟨hlen, ?_⟩
  cases status with
  | Ok _ =>
    have hcanonical := (codec.decodeBytes_eq_some_iff bytes.val _ hfull).mp hr.2.symm
    exact ⟨hr.1, hcanonical, by rw [hlen, shape]⟩
  | Err err =>
    refine ⟨hr.1, ?_⟩
    intro cs hcs
    have hd := (codec.decodeBytes_eq_some_iff bytes.val cs hfull).mpr hcs
    rw [hr.2] at hd
    contradiction

theorem decode_after_encode (base : FieldTower.Base B E) (b : B)
    (repr : E → R) (codec : CoefficientCodec R) (laws : CanonicalCodec base b repr codec P)
    (width capacity : Usize) (values : Slice E) (hw : width.val = codec.width)
    (hsize : values.val.length * codec.width ≤ Usize.max)
    (valid : AllCoeffs P values.val) :
    (do
      let bytes ← FieldTower.Tower.encode base base.corecloneCloneInst base.corecmpPartialEqInst b values capacity
      FieldTower.Tower.decode base base.corecloneCloneInst base.corecmpPartialEqInst b width
        (Slice.from bytes.val bytes.property) values) ⦃ result =>
      result.1 = .Ok () ∧ result.2.val.map repr = values.val.map repr ⦄ := by
  apply spec_bind (encode_full_chunks base b repr codec laws values capacity hsize valid)
  intro bytes ⟨hbytes, hlen⟩
  have shape : (Slice.from bytes.val bytes.property).val.length = values.val.length * codec.width := by
    rw [Slice.from_val, hlen]
  apply spec_mono (decode_matches_codec base b repr codec laws width _ values hw shape)
  rintro ⟨status, decoded⟩ ⟨_, hr⟩
  have hd : codec.decodeBytes (Slice.from bytes.val bytes.property).val = some (values.val.map repr) := by
    rw [Slice.from_val, hbytes, codec.decodeBytes_encodeBytes]
  cases status with
  | Ok u =>
    cases u
    exact ⟨rfl, Option.some.inj (hr.2.trans hd)⟩
  | Err _ =>
    rw [hr.2] at hd
    contradiction

theorem encode_after_decode (base : FieldTower.Base B E) (b : B)
    (repr : E → R) (codec : CoefficientCodec R) (laws : CanonicalCodec base b repr codec P)
    (width : Usize) (bytes : Slice U8) (out : Slice E) (hw : width.val = codec.width)
    (shape : bytes.val.length = out.val.length * codec.width) :
    (do
      let (status, decoded) ← FieldTower.Tower.decode base base.corecloneCloneInst base.corecmpPartialEqInst
        b width bytes out
      match status with
      | .Ok _ =>
        let encoded ← FieldTower.Tower.encode base base.corecloneCloneInst base.corecmpPartialEqInst
          b decoded bytes.len
        Result.ok (core.result.Result.Ok encoded)
      | .Err err => Result.ok (core.result.Result.Err err)) ⦃ result =>
      match result with
      | .Ok encoded => encoded.val = bytes.val
      | .Err err => err = .NonCanonicalElement ∧ ∀ cs, bytes.val ≠ codec.encodeBytes cs ⦄ := by
  apply spec_bind (decode_full_chunks base b repr codec laws width bytes out hw shape)
  rintro ⟨status, decoded⟩ ⟨hlen, hdecoded⟩
  rw [Aeneas.Std.uncurry_apply_pair]
  cases status with
  | Err err => exact (spec_ok _).mpr hdecoded
  | Ok _ =>
    have hsize : decoded.val.length * codec.width ≤ Usize.max := by
      rw [hlen, ← shape]
      exact bytes.property
    apply spec_bind (encode_matches_codec base b repr codec laws decoded bytes.len hsize hdecoded.1)
    intro encoded hencoded
    apply (spec_ok _).mpr
    exact hencoded.trans hdecoded.2.1.symm

end FieldTowerVerification
