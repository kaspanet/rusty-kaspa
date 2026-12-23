import FieldTower

namespace FieldTowerVerification

open Aeneas Aeneas.Std

def mod17 : FieldTower.Base Unit (Fin 17) where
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
  add_mul _ sum a b := .ok (sum + a * b)

end FieldTowerVerification
