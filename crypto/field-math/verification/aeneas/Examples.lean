import FieldMath

open Aeneas Aeneas.Std
open Aeneas.Std.alloc.vec (Vec)

namespace FieldMathExecutionChecks

private def mod17 : FieldMath.Base Unit (Fin 17) where
  corecloneCloneInst := BuiltinClone _
  corecmpPartialEqInst := ⟨fun a b => .ok (a == b), fun a b => .ok (a != b)⟩
  width _ := .ok 1#usize
  decode _ bytes := .ok (match bytes.val with
    | [b] => if h : b.val < 17 then some ⟨b.val, h⟩ else none
    | _ => none)
  encode _ a bytes := bytes.push (U8.ofNat a.val (by have := a.isLt; scalar_tac))
  zero _ := .ok 0
  add _ a b := .ok (a + b)
  sub _ a b := .ok (a - b)
  mul _ a b := .ok (a * b)

private def checkSquare (label : String) (tower : FieldMath.Tower Unit (Fin 17))
    (depth : Usize) (input scratch : Slice (Fin 17)) (expected : List (Fin 17)) : IO Unit := do
  let out := Slice.from (List.replicate input.leng 0) (by simpa using input.bound)
  let product := FieldMath.Tower.mul_into mod17 mod17.corecloneCloneInst mod17.corecmpPartialEqInst
    tower depth input input out scratch
  match product.match with
  | .ok (result, _) =>
    unless result.val == expected do
      throw (IO.userError s!"{label}: expected {expected}, got {result.val}")
  | .vis (.fail err) _ => throw (IO.userError s!"{label}: {repr err}")
  | .div => throw (IO.userError s!"{label}: diverged")

-- Same recursive fixture as TowerSpec.Tower.mod17_multiply.
#eval do
  let levels := Vec.from [
    (2#usize, Vec.from [(0#usize, Vec.from [3] (by simp; scalar_tac))] (by simp; scalar_tac)),
    (2#usize, Vec.from [(0#usize, Vec.from [1, 1] (by simp; scalar_tac))] (by simp; scalar_tac))
  ] (by simp; scalar_tac)
  checkSquare "recursive Mod17" ⟨(), levels⟩ 2#usize
    (Slice.from [0, 0, 0, 1] (by simp; scalar_tac)) (Slice.from (List.replicate 16 0) (by simp; scalar_tac)) [3, 3, 0, 0]

-- X³ = 1 + X², hence X⁴ = 1 + X + X².
#eval do
  let one := Vec.from [1] (by simp; scalar_tac)
  let terms := Vec.from [(0#usize, one), (2#usize, one)] (by simp; scalar_tac)
  let levels := Vec.from [(3#usize, terms)] (by simp; scalar_tac)
  checkSquare "sparse cubic Mod17" ⟨(), levels⟩ 1#usize
    (Slice.from [0, 0, 1] (by simp; scalar_tac)) (Slice.from (List.replicate 12 0) (by simp; scalar_tac)) [1, 1, 1]

end FieldMathExecutionChecks
