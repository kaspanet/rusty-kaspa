import Mod17
import ResidueSpec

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

private def checkBytes (desc a b : Slice U8) (op : FieldTower.FieldOp)
    (expected : Except FieldTower.TowerError (List U8)) : IO Unit := do
  match (runTower mod17 () desc op a b).match, expected with
  | .ok (.Ok out), .ok bytes =>
    unless out.val == bytes do
      throw (IO.userError s!"Expected {bytes.map UScalar.val}, got {out.val.map UScalar.val}")
  | .ok (.Err .DegreeOverflow), .error .DegreeOverflow
  | .ok (.Err .MalformedExtension), .error .MalformedExtension
  | .ok (.Err .InvalidOperandWidth), .error .InvalidOperandWidth
  | .ok (.Err .NonCanonicalElement), .error .NonCanonicalElement => pure ()
  | _, _ => throw (IO.userError "Unexpected result from the generated tower byte API")

#eval do
  let desc := Slice.from [2#u8, 3#u8, 0#u8, 2#u8, 1#u8, 1#u8, 0#u8, 0#u8] (by simp; scalar_tac)
  let top := Slice.from [0#u8, 0#u8, 0#u8, 1#u8] (by simp; scalar_tac)
  let pair := Slice.from [1#u8, 2#u8] (by simp; scalar_tac)
  let scalar := Slice.from [3#u8] (by simp; scalar_tac)
  let bad := Slice.from [17#u8] (by simp; scalar_tac)
  let short := Slice.from [2#u8, 17#u8] (by simp; scalar_tac)
  let excessDegree := Slice.from [3#u8, 0#u8, 0#u8, 0#u8, 86#u8] (by simp; scalar_tac)
  let wrong := Slice.from [1#u8, 2#u8, 3#u8] (by simp; scalar_tac)
  checkBytes desc top top .Mul (.ok [3#u8, 3#u8, 0#u8, 0#u8])
  checkBytes desc scalar pair .Mul (.ok [3#u8, 6#u8])
  checkBytes desc pair top .Add (.ok [1#u8, 2#u8, 0#u8, 1#u8])
  checkBytes desc pair top .Sub (.ok [1#u8, 2#u8, 0#u8, 16#u8])
  checkBytes desc top pair .Sub (.ok [16#u8, 15#u8, 0#u8, 1#u8])
  checkBytes short bad wrong .Mul (.error .MalformedExtension)
  checkBytes excessDegree bad wrong .Mul (.error .DegreeOverflow)
  checkBytes desc bad wrong .Add (.error .InvalidOperandWidth)
  checkBytes desc pair bad .Sub (.error .NonCanonicalElement)

-- Exercise the actual dispatch at the native accumulator boundary and the
-- first wide modulus. For p = 2^n + 1, squaring 2^n must give 1.
private def checkSquare (p x : Slice U8) (expected : List U8) : IO Unit := do
  let base := Slice.from [] (by simp)
  match (runResidues p base .Mul x x).match with
  | .ok (some (.Ok out)) =>
    unless out.val == expected do
      throw (IO.userError s!"Expected {expected.map UScalar.val}, got {out.val.map UScalar.val}")
  | _ => throw (IO.userError "Residue tower rejected a valid square")

#eval do
  checkSquare (Slice.from [10#u8] (by simp; scalar_tac))
    (Slice.from [7#u8] (by simp; scalar_tac)) [9#u8]
  checkSquare (Slice.from [1#u8, 0#u8, 0#u8, 0#u8, 1#u8] (by simp; scalar_tac))
    (Slice.from [0#u8, 0#u8, 0#u8, 0#u8, 1#u8] (by simp; scalar_tac))
    [1#u8, 0#u8, 0#u8, 0#u8, 0#u8]
  checkSquare (Slice.from [1#u8, 0#u8, 0#u8, 0#u8, 0#u8, 0#u8, 0#u8, 0#u8, 1#u8] (by simp; scalar_tac))
    (Slice.from [0#u8, 0#u8, 0#u8, 0#u8, 0#u8, 0#u8, 0#u8, 0#u8, 1#u8] (by simp; scalar_tac))
    [1#u8, 0#u8, 0#u8, 0#u8, 0#u8, 0#u8, 0#u8, 0#u8, 0#u8]

end FieldTowerExecutionChecks
