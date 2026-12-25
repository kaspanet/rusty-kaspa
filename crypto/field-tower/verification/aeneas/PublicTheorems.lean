import EndToEnd

/-!
# Guarantees for the extracted Rust byte API

Read PublicSpec.lean for the two byte postconditions. These total correctness
statements require successful execution of the generated computation, including
when the Rust return value reports a descriptor or operand error.
-/

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP TowerSpec
open Aeneas.Std.alloc.vec (Vec)

universe u v w
variable {B : Type u} {E : Type v} {R : Type w} {P : (coeff : E) → Prop}
variable [Lean.Grind.CommRing R] [DecidableEq R]
variable (base : FieldTower.Base B E) (backend : B) (repr : (coeff : E) → R) (codec : CoefficientCodec R)
variable (desc a b : Slice U8) (op : FieldTower.FieldOp)

-- Constructor validation supplies all sizes for arbitrary byte slices.
example (encoding : CanonicalCodec base backend repr codec P) (laws : CanonicalArithmetic base backend repr P) :
    runTower base backend desc op a b ⦃ PublicResult codec desc.val op a.val b.val ⦄ :=
  new_apply_canonical base backend repr codec encoding laws desc op a b

-- An error from either validation stage needs no operand or scratch bound.
example (encoding : CanonicalCodec base backend repr codec P) (laws : CanonicalArithmetic base backend repr P)
    (e : FieldTower.TowerError)
    (bad : (match parseDescriptor codec desc.val with
      | .error err => .error err
      | .ok t => checkOperands codec ((levelsOf t).map Prod.fst) a.val b.val) =
        (Except.error e : Except FieldTower.TowerError (DecodedOperands R))) :
    runTower base backend desc op a b ⦃ result => result = .Err e ⦄ :=
  new_apply_error base backend repr codec encoding laws desc op a b e bad

-- No backend hypotheses for the Lean implementation of integers modulo 17.
example : runTower mod17 () desc op a b ⦃ PublicResult mod17Codec desc.val op a.val b.val ⦄ :=
  mod17_new_apply desc op a b

-- The same tower can be used again, even after an operand error.
example (self : FieldTower.Tower B E) (encoding : CanonicalCodec base self.base repr codec P)
    (laws : CanonicalArithmetic base self.base repr P) (t : Tower R) (ht : t.Valid)
    (width : self.width.val = codec.width) (levels : representedLevels repr self = levelsOf t)
    (index : representedIndex self.index = indicesOf codec.width t)
    (cap : t.width ≤ 256) (fits : t.width * codec.width ≤ Usize.max) (buffers : BufferShape self t.width)
    (valid : ValidLevels P self.levels.val) :
    FieldTower.Tower.apply base base.corecloneCloneInst base.corecmpPartialEqInst self op a b
      ⦃ result => ByteResult codec t op a.val b.val result.1 ∧ Reusable self result.2 t.width ⦄ :=
  apply_matches_tower base self repr codec encoding laws t ht width levels index cap fits buffers valid op a b

-- Mixed multiplication works block by block at the smaller depth.
example (b : B)
    (levels : Slice (Usize × Vec (Usize × Vec E)))
    (repr : (coeff : E) → R) (laws : CanonicalArithmetic base b repr P)
    (p q : Tower R) (hpq : p.IsPrefix q) (hq : q.Valid)
    (table : (levels.val.map (fun (k, terms) => (k.val, representedTerms repr terms))).take p.depth = levelsOf p)
    (depth : Usize) (hd : depth.val = p.depth) (short wide out scratch : Slice E)
    (hs : short.val.length = p.width) (hw : wide.val.length = q.width) (ho : out.val.length = q.width)
    (cap : p.width ≤ 256) (space : p.width - 1 ≤ scratch.val.length)
    (valid : ValidLevels P levels.val) (vs : AllCoeffs P short.val) (vw : AllCoeffs P wide.val) :
    FieldTower.Tower.mul base base.corecloneCloneInst base.corecmpPartialEqInst
      b levels depth short wide out scratch ⦃ z =>
        z.1.val.length = q.width ∧ z.2.val.length = scratch.val.length ∧ AllCoeffs P z.1.val ∧
        ∀ (S : Type w) [Lean.Grind.CommRing S] (f : RingMap R S) (g : (index : Nat) → S),
          q.Realizes f g →
            q.eval f g (z.1.val.map repr) = p.eval f g (short.val.map repr) * q.eval f g (wide.val.map repr) ⦄ :=
  mul_matches_tower base b levels repr laws p q hpq hq table depth hd short wide out scratch
    hs hw ho cap space valid vs vw

-- The recursive kernel preserves reduced coefficients in the accumulator.
-- The initial scratch contents are unrestricted.
example (ops : FieldTower.Base B E) (base : B)
    (levels : Slice (Usize × Vec (Usize × Vec E)))
    (repr : (coeff : E) → R) (laws : CanonicalArithmetic ops base repr P)
    (p : Tower R) (hp : p.Valid)
    (hlevels : (levels.val.map (fun (k, terms) => (k.val, representedTerms repr terms))).take p.depth = levelsOf p)
    (t : Usize) (ht : t.val = p.depth) (x y out scratch : Slice E)
    (hx : x.length = p.width) (hy : y.length = p.width) (hout : out.length = p.width)
    (wordBound : 2 * p.width ≤ Usize.max) (hscratch : p.width - 1 ≤ scratch.length)
    (validLevels : ValidLevels P levels.val) (validX : AllCoeffs P x.val)
    (validY : AllCoeffs P y.val) (validOut : AllCoeffs P out.val) :
    FieldTower.Tower.add_product ops ops.corecloneCloneInst ops.corecmpPartialEqInst
      base levels t x y out scratch ⦃ result =>
        result.1.length = p.width ∧ result.2.length = scratch.length ∧
          AllCoeffs P result.1.val ∧
          result.1.val.map repr = (p.addElement ⟨out.val.map repr, by simpa using hout⟩
            (p.multiply hp ⟨x.val.map repr, by simpa using hx⟩
              ⟨y.val.map repr, by simpa using hy⟩)).val ⦄ :=
  add_product_canonical ops base levels repr laws p hp hlevels t ht x y out scratch hx hy hout wordBound hscratch
    validLevels validX validY validOut

end FieldTowerVerification
