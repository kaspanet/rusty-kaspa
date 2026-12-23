module
prelude
public import Expected
import Anneal.MirWp
import Init.Omega

namespace Proof

open Trusted.MirAst Trusted.MirSemantics Anneal.MirWp

private abbrev program := Captured.program
private abbrev usizeTy := MirTy.int .isize false
private noncomputable abbrev wrap (value : Int) : BitVec 128 := truncateBits .isize (bvOfInt 128 value)

private theorem valid (x : BitVec 128) (h : x.toNat < 2^64) :
    checkVal (Spec.usizeVal x) usizeTy = true :=
  checkVal_scalar_of_toNat_lt h

private theorem validWrap (value : Int) :
    checkVal (Spec.usizeVal (wrap value)) usizeTy = true :=
  checkVal_scalar_truncateBits .isize false _

private theorem evalSub (m k : BitVec 128) :
    evalBinOp .sub (Spec.usizeVal m) (Spec.usizeVal k) =
      .ok (Spec.usizeVal (wrap
        (Int.ofNat (truncateBits .isize m).toNat - Int.ofNat (truncateBits .isize k).toNat))) := by
  simp [evalBinOp, Spec.usizeVal, decodeScalar, BinOp.isShift, IntWidth.beq]
  delta evalArithOp
  simp [truncateScalar, BinOp.isUnchecked, BinOp.isOverflowing]

private theorem evalAdd (m i : BitVec 128) :
    evalBinOp .add (Spec.usizeVal m) (Spec.usizeVal i) =
      .ok (Spec.usizeVal (wrap
        (Int.ofNat (truncateBits .isize m).toNat + Int.ofNat (truncateBits .isize i).toNat))) := by
  simp [evalBinOp, Spec.usizeVal, decodeScalar, BinOp.isShift, IntWidth.beq]
  delta evalArithOp
  simp [truncateScalar, BinOp.isUnchecked, BinOp.isOverflowing]

private noncomputable abbrev subBits (m k : BitVec 128) :=
  wrap (Int.ofNat (truncateBits .isize m).toNat - Int.ofNat (truncateBits .isize k).toNat)

private noncomputable abbrev resultBits (m k i : BitVec 128) :=
  wrap (Int.ofNat (truncateBits .isize (subBits m k)).toNat + Int.ofNat (truncateBits .isize i).toNat)

set_option linter.unusedSimpArgs false in
private theorem execution (m k i : BitVec 128)
    (hm : m.toNat < 2^64) (hk : k.toNat < 2^64) (hi : i.toNat < 2^64) :
    execProg program 14 (Spec.query m k i)
      (fun outcome => outcome = Spec.returned (resultBits m k i)) := by
  have vm := valid m hm
  have vk := valid k hk
  have vi := valid i hi
  have vargs : ValidEntryArgs Captured.body_0 (Spec.query m k i).args := by
    change (checkVal (Spec.usizeVal m) usizeTy &&
      (checkVal (Spec.usizeVal k) usizeTy &&
        (checkVal (Spec.usizeVal i) usizeTy && true))) = true
    rw [vm, vk, vi]
    rfl
  have hinit := initState_eq_ok (p := program)
    (rfl : Trusted.MirSemantics.getElem? program.bodies program.entryDefId = some Captured.body_0)
    (rfl : BodyStaticAdmitted program Captured.body_0 = true) vargs
  unfold execProg
  have hinit' : initState program (Spec.query m k i) = _ := hinit
  rw [hinit']
  let st := fun stmt ret t4 t5 t6 t7 => mkState 0 stmt
    [ret, .immediate (some (Spec.usizeVal m)), .immediate (some (Spec.usizeVal k)),
      .immediate (some (Spec.usizeVal i)), t4, t5, t6, t7] program.entryDefId
  let unallocated := LocalSlot.dead
  let uninit := LocalSlot.immediate none
  let slot := fun b => LocalSlot.immediate (some (Spec.usizeVal b))
  change execOutcomeState program (fun outcome => outcome = Spec.returned (resultBits m k i))
    (fun _ => False) 14 (st 0 uninit unallocated unallocated unallocated unallocated)
  refine stepV1_exec_step (s' := st 1 uninit uninit unallocated unallocated unallocated) (by rfl) ?_
  refine stepV1_exec_step (s' := st 2 uninit uninit uninit unallocated unallocated) (by rfl) ?_
  refine stepV1_exec_step (s' := st 3 uninit uninit (slot m) unallocated unallocated) ?_ ?_
  · simp [st, slot, unallocated, uninit, evalStep, mkState, activeFrameBody, evalStatement, attachCallers,
      evalRvalue, evalOperandToSlot, evalPrimitiveOperand, writePlace, evalAdd, evalSub,
      Trusted.MirSemantics.getElem?, Trusted.MirSemantics.setElem?, isPrimitiveReadableTy,
      MirTy.beq, IntWidth.beq, program, Captured.program, Captured.body_0,
      deallocateLocal, liveUninitSlot, vm, vk, vi, validWrap] <;> rfl
  refine stepV1_exec_step (s' := st 4 uninit uninit (slot m) uninit unallocated) (by rfl) ?_
  refine stepV1_exec_step (s' := st 5 uninit uninit (slot m) (slot k) unallocated) ?_ ?_
  · simp [st, slot, unallocated, uninit, evalStep, mkState, activeFrameBody, evalStatement, attachCallers,
      evalRvalue, evalOperandToSlot, evalPrimitiveOperand, writePlace, evalAdd, evalSub,
      Trusted.MirSemantics.getElem?, Trusted.MirSemantics.setElem?, isPrimitiveReadableTy,
      MirTy.beq, IntWidth.beq, program, Captured.program, Captured.body_0,
      deallocateLocal, liveUninitSlot, vm, vk, vi, validWrap] <;> rfl
  refine stepV1_exec_step (s' := st 6 uninit (slot (subBits m k)) uninit uninit unallocated) ?_ ?_
  · simp [st, slot, unallocated, uninit, evalStep, mkState, activeFrameBody, evalStatement, attachCallers,
      evalRvalue, evalOperandToSlot, evalPrimitiveOperand, writePlace, evalAdd, evalSub,
      Trusted.MirSemantics.getElem?, Trusted.MirSemantics.setElem?, isPrimitiveReadableTy,
      MirTy.beq, IntWidth.beq, program, Captured.program, Captured.body_0,
      deallocateLocal, liveUninitSlot, vm, vk, vi, validWrap] <;> rfl
  refine stepV1_exec_step (s' := st 7 uninit (slot (subBits m k)) uninit unallocated unallocated) (by rfl) ?_
  refine stepV1_exec_step (s' := st 8 uninit (slot (subBits m k)) unallocated unallocated unallocated) (by rfl) ?_
  refine stepV1_exec_step (s' := st 9 uninit (slot (subBits m k)) unallocated unallocated uninit) (by rfl) ?_
  refine stepV1_exec_step (s' := st 10 uninit (slot (subBits m k)) unallocated unallocated (slot i)) ?_ ?_
  · simp [st, slot, unallocated, uninit, evalStep, mkState, activeFrameBody, evalStatement, attachCallers,
      evalRvalue, evalOperandToSlot, evalPrimitiveOperand, writePlace, evalAdd, evalSub,
      Trusted.MirSemantics.getElem?, Trusted.MirSemantics.setElem?, isPrimitiveReadableTy,
      MirTy.beq, IntWidth.beq, program, Captured.program, Captured.body_0,
      deallocateLocal, liveUninitSlot, vm, vk, vi, validWrap] <;> rfl
  refine stepV1_exec_step (s' := st 11 (slot (resultBits m k i)) uninit unallocated unallocated uninit) ?_ ?_
  · simp [st, slot, unallocated, uninit, evalStep, mkState, activeFrameBody, evalStatement, attachCallers,
      evalRvalue, evalOperandToSlot, evalPrimitiveOperand, writePlace, evalAdd, evalSub,
      Trusted.MirSemantics.getElem?, Trusted.MirSemantics.setElem?, isPrimitiveReadableTy,
      MirTy.beq, IntWidth.beq, program, Captured.program, Captured.body_0,
      deallocateLocal, liveUninitSlot, vm, vk, vi, validWrap] <;> rfl
  refine stepV1_exec_step (s' := st 12 (slot (resultBits m k i)) uninit unallocated unallocated unallocated) (by rfl) ?_
  refine stepV1_exec_step (s' := st 13 (slot (resultBits m k i)) unallocated unallocated unallocated unallocated) (by rfl) ?_
  exact stepV1_exec_done (by rfl) rfl

private theorem wrapOfNat {n : Nat} (bound : n < 2^64) :
    wrap (Int.ofNat n) = BitVec.ofNat 128 n := by
  apply bitVec_eq_of_toNat_eq
  rw [truncateBits_bvOfInt_ofNat_toNat]
  change n % 2^64 = n % 2^128
  rw [Nat.mod_eq_of_lt bound, Nat.mod_eq_of_lt (Nat.lt_trans bound (by decide))]

private theorem resultExact (m k i : BitVec 128)
    (hm : m.toNat < 2^64) (hk : k.toNat ≤ m.toNat) (hi : i.toNat < k.toNat) :
    resultBits m k i = BitVec.ofNat 128 (m.toNat - k.toNat + i.toNat) := by
  have kb : k.toNat < 2^64 := by omega
  have ib : i.toNat < 2^64 := by omega
  have sb : m.toNat - k.toNat < 2^64 := by omega
  have rb : m.toNat - k.toNat + i.toNat < 2^64 := by omega
  have subNat : Int.ofNat m.toNat - Int.ofNat k.toNat = Int.ofNat (m.toNat - k.toNat) := (Int.ofNat_sub hk).symm
  have subToNat : (BitVec.ofNat 128 (m.toNat - k.toNat)).toNat = m.toNat - k.toNat :=
    Nat.mod_eq_of_lt (Nat.lt_trans sb (by decide))
  have subTrunc : truncateBits .isize (BitVec.ofNat 128 (m.toNat - k.toNat)) =
      BitVec.ofNat 128 (m.toNat - k.toNat) := by
    apply truncateBits_of_toNat_lt
    rw [subToNat]
    exact sb
  unfold resultBits subBits
  rw [truncateBits_of_toNat_lt (w := .isize) hm, truncateBits_of_toNat_lt (w := .isize) kb,
    truncateBits_of_toNat_lt (w := .isize) ib, subNat, wrapOfNat sb, subTrunc, subToNat]
  exact wrapOfNat rb

private theorem totalCorrectness : Spec.correct program := by
  intro m k i hm hk hi
  have ex := execution m k i hm (by omega) (by omega)
  rw [resultExact m k i hm hk hi] at ex
  have ⟨post, terminates, out, result, eq⟩ :=
    wellFormed_and_spec_of_wp program (Spec.query m k i) 14 _
      (wpProg_of_execProg ex)
  exact ⟨by omega, post, terminates, eq ▸ result⟩

private theorem decomposeArgs (args : List Val) (valid : ValidEntryArgs Captured.body_0 args) :
    ∃ m k i : BitVec 128,
      args = (Spec.query m k i).args ∧
      m.toNat < 2^64 ∧ k.toNat < 2^64 ∧ i.toNat < 2^64 := by
  change checkArgsMatch args [usizeTy, usizeTy, usizeTy] = true at valid
  let ⟨mv, rest1, hmv, vm, vr1⟩ := checkArgsMatch_cons_iff.mp valid
  let ⟨kv, rest2, hkv, vk, vr2⟩ := checkArgsMatch_cons_iff.mp vr1
  let ⟨iv, rest, hiv, vi, vr⟩ := checkArgsMatch_cons_iff.mp vr2
  subst args
  subst rest1
  subst rest2
  have e := checkArgsMatch_nil_iff.mp vr
  subst rest
  let ⟨m, hme, hm⟩ := checkVal_int_iff.mp vm
  subst hme
  let ⟨k, hke, hk⟩ := checkVal_int_iff.mp vk
  subst hke
  let ⟨i, hie, hi⟩ := checkVal_int_iff.mp vi
  subst hie
  have bound (b : BitVec 128) (hb : truncateBits .isize b = b) : b.toNat < 2^64 := by
    have mod_eq := congrArg BitVec.toNat hb
    rw [toNat_truncateBits] at mod_eq
    exact mod_eq ▸ Nat.mod_lt b.toNat (intWidth_modulus_pos IntWidth.isize)
  exact ⟨m, k, i, rfl, bound m hm, bound k hk, bound i hi⟩

public theorem verify : Expected.claim := by
  refine ⟨rfl, rfl, rfl, rfl, rfl, rfl, ?_, totalCorrectness⟩
  intro id body found
  cases id with
  | zero =>
    have same : program.bodies[0] = body := Option.some.inj found
    subst body
    refine ⟨found, rfl, ?_⟩
    intro args valid _
    let ⟨m, k, i, he, hm, hk, hi⟩ := decomposeArgs args valid
    subst args
    have ⟨post, _⟩ :=
      wellFormed_and_spec_of_wp program (Spec.query m k i) 14 _
        (wpProg_of_execProg (execution m k i hm hk hi))
    exact post.1
  | succ id => cases found

end Proof
