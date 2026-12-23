import Mod17

open Aeneas Aeneas.Std FieldTowerVerification
open Aeneas.Std.alloc.vec (Vec)

namespace FieldTowerExecutionChecks

private def checkAccumulateSquare (label : String) (levels : Slice (Usize × Vec (Usize × Vec (Fin 17))))
    (depth : Usize) (input out scratch : Slice (Fin 17)) (expected : List (Fin 17)) : IO Unit := do
  let accumulator := FieldTower.Tower.add_product mod17 mod17.corecloneCloneInst mod17.corecmpPartialEqInst
    () levels depth input input out scratch
  match accumulator.match with
  | .ok (result, _) =>
    unless result.val == expected do
      throw (IO.userError s!"{label}: expected {expected}, got {result.val}")
  | .vis (.fail err) _ => throw (IO.userError s!"{label}: {repr err}")
  | .div => throw (IO.userError s!"{label}: diverged")

-- Same recursive fixture as TowerSpec.Tower.mod17_multiply.
#eval do
  let levels := Slice.from [
    (2#usize, Vec.from [(0#usize, Vec.from [3] (by simp; scalar_tac))] (by simp; scalar_tac)),
    (2#usize, Vec.from [(0#usize, Vec.from [1, 1] (by simp; scalar_tac))] (by simp; scalar_tac))
  ] (by simp; scalar_tac)
  checkAccumulateSquare "recursive Mod17" levels 2#usize
    (Slice.from [0, 0, 0, 1] (by simp; scalar_tac))
    (Slice.from [2, 4, 6, 8] (by simp; scalar_tac))
    (Slice.from [11, 11, 11] (by simp; scalar_tac)) [5, 7, 6, 8]

-- X³ = 1 + X², hence X⁴ = 1 + X + X².
#eval do
  let one := Vec.from [1] (by simp; scalar_tac)
  let terms := Vec.from [(0#usize, one), (2#usize, one)] (by simp; scalar_tac)
  let levels := Slice.from [(3#usize, terms)] (by simp; scalar_tac)
  checkAccumulateSquare "sparse cubic Mod17" levels 1#usize
    (Slice.from [0, 0, 1] (by simp; scalar_tac))
    (Slice.from [16, 5, 7] (by simp; scalar_tac))
    (Slice.from [11, 11] (by simp; scalar_tac)) [0, 6, 8]

end FieldTowerExecutionChecks
