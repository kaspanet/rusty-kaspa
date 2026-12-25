import ApplySpec
import TowerShape
import TowerSubtraction
import TowerProduct

/-!
# Meaning of a byte-level operation

The descriptor determines the available prefixes. Each operand has the width
of one prefix. In every ring satisfying the relations of the larger prefix,
the result must evaluate to the indicated operation on the original operands.
-/

namespace FieldTowerVerification

open Aeneas Aeneas.Std TowerSpec

universe u v w
variable {R : Type w}

/-- A call may change the contents of working buffers, even on a decoding
error. The backend, level data, index, and buffer sizes are preserved. -/
def Reusable {B : Type u} {E : Type v} (before after : FieldTower.Tower B E) (n : Nat) : Prop :=
  after.base = before.base ∧ after.width = before.width ∧ after.levels = before.levels ∧
    after.index = before.index ∧ BufferShape after n

def evalOp {S : Type w} [Lean.Grind.CommRing S] (op : FieldTower.FieldOp) (x y : S) : S :=
  match op with
  | .Add => x + y
  | .Sub => x - y
  | .Mul => x * y

def hasWidth (codec : CoefficientCodec R) (t : Tower R) (a : List U8) : Prop :=
  ∃ p : Tower R, p.IsPrefix t ∧ p.width * codec.width = a.length

/-- Invalid widths take priority over noncanonical coefficients on either side. -/
def OperandError (codec : CoefficientCodec R) (t : Tower R) (a b : List U8)
    (error : FieldTower.TowerError) : Prop :=
  (error = .InvalidOperandWidth ∧ (¬ hasWidth codec t a ∨ ¬ hasWidth codec t b)) ∨
  (error = .NonCanonicalElement ∧ hasWidth codec t a ∧ hasWidth codec t b ∧
    (codec.decodeBytes a = none ∨ codec.decodeBytes b = none))

/-- Compose the two extracted methods, propagating a construction error immediately. -/
def runTower {B : Type u} {E : Type v} (base : FieldTower.Base B E) (backend : B)
    (desc : Slice U8) (op : FieldTower.FieldOp) (a b : Slice U8) :
    Result (core.result.Result (alloc.vec.Vec U8) FieldTower.TowerError) := do
  let tower ← FieldTower.Tower.new base base.corecloneCloneInst base.corecmpPartialEqInst backend desc
  match tower with
  | .Err e => .ok (.Err e)
  | .Ok self =>
    let (status, _) ← FieldTower.Tower.apply base base.corecloneCloneInst base.corecmpPartialEqInst self op a b
    .ok status

variable [Lean.Grind.CommRing R]

def promoteElement (t : Tower R) (xs : List R) (h : xs.length ≤ t.width) : t.Element :=
  ⟨promoteCoefficients t.width xs, by simp [promoteCoefficients]; omega⟩

def operate (t : Tower R) (ht : t.Valid) (op : FieldTower.FieldOp) (x y : t.Element) : t.Element :=
  match op with
  | .Add => t.addElement x y
  | .Sub => t.subElement x y
  | .Mul => t.multiply ht x y

/-- The result is the exact coefficient list from the standalone operation
after padding both operands to the larger level. -/
def ExactCoefficients (t : Tower R) (op : FieldTower.FieldOp) (x y z : List R) : Prop :=
  ∃ (ht : t.Valid) (hx : x.length ≤ t.width) (hy : y.length ≤ t.width),
    z = (operate t ht op (promoteElement t x hx) (promoteElement t y hy)).val

def ByteResult (codec : CoefficientCodec R) (t : Tower R) (op : FieldTower.FieldOp)
    (a b : List U8) (result : core.result.Result (alloc.vec.Vec U8) FieldTower.TowerError) : Prop :=
  match result with
  | .Err error => OperandError codec t a b error
  | .Ok bytes =>
    ∃ (p q target : Tower R) (x y z : List R),
      p.IsPrefix target ∧ q.IsPrefix target ∧ target.IsPrefix t ∧
      target.depth = max p.depth q.depth ∧
      x.length = p.width ∧ y.length = q.width ∧ z.length = target.width ∧
      a = codec.encodeBytes x ∧ b = codec.encodeBytes y ∧ bytes.val = codec.encodeBytes z ∧
      bytes.val.length = max a.length b.length ∧
      ExactCoefficients target op x y z ∧
      ∀ (S : Type w) [Lean.Grind.CommRing S] (f : RingMap R S) (g : (index : Nat) → S),
        target.Realizes f g →
          target.eval f g z = evalOp op (p.eval f g x) (q.eval f g y)

/-- First construct the Rust tower, then apply it to both byte slices. -/
def PublicResult (codec : CoefficientCodec R) (desc : List U8) (op : FieldTower.FieldOp)
    (a b : List U8) (result : core.result.Result (alloc.vec.Vec U8) FieldTower.TowerError) : Prop :=
  match parseDescriptor codec desc with
  | .error e => result = .Err e
  | .ok t => t.Valid ∧ t.width ≤ 256 ∧ ByteResult codec t op a b result

end FieldTowerVerification
