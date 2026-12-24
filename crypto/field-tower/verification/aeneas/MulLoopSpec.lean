import BaseSpec

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP

universe u v w

variable {B : Type u} {E : Type v} {R : Type w}

/-- The rectangular block for one polynomial coefficient, in low-first order. -/
def coefficientBlock (width index : Nat) (polynomial : List R) : List R :=
  polynomial.slice (index * width) ((index + 1) * width)

def addCoefficientBlock [Add R] (width index : Nat) (polynomial value : List R) : List R :=
  polynomial.setSlice! (index * width) (List.zipWith (· + ·) (coefficientBlock width index polynomial) value)

/-- Visit the remaining right-hand coefficients for one left-hand coefficient. -/
def convolveRightCoeffs [Add R] (product : List R → List R → List R)
    (width leftIndex : Nat) (left right : List R) : Nat → Nat → List R → List R
  | 0, _, polynomial => polynomial
  | remaining + 1, rightIndex, polynomial =>
    let value := product (coefficientBlock width leftIndex left) (coefficientBlock width rightIndex right)
    convolveRightCoeffs product width leftIndex left right remaining (rightIndex + 1)
      (addCoefficientBlock width (leftIndex + rightIndex) polynomial value)

/-- Visit the remaining left-hand coefficients and all right-hand coefficients. -/
def convolveLeftCoeffs [Add R] (product : List R → List R → List R)
    (degree width : Nat) (left right : List R) : Nat → Nat → List R → List R
  | 0, _, polynomial => polynomial
  | remaining + 1, leftIndex, polynomial =>
    let next := convolveRightCoeffs product width leftIndex left right degree 0 polynomial
    convolveLeftCoeffs product degree width left right remaining (leftIndex + 1) next

/-- Apply the stored terms of the reduction rule to the live prefix below one
high coefficient. The shift is the high exponent minus the layer degree. -/
def reduceTerms [Add R] (product : List R → List R → List R)
    (width shift : Nat) (high : List R) : List (Nat × List R) → List R → List R
  | [], low => low
  | (i, coefficient) :: terms, low =>
    reduceTerms product width shift high terms
      (addCoefficientBlock width (shift + i) low (product coefficient high))

/-- Descend through the unreduced high coefficients. The scratch suffix is
preserved at each step and the final result is taken from the live prefix. -/
def reduceBlocks [Add R] (product : List R → List R → List R)
    (degree width : Nat) (terms : List (Nat × List R)) : Nat → List R → List R
  | 0, polynomial => polynomial
  | remaining + 1, polynomial =>
    let boundary := (degree + remaining) * width
    let low := polynomial.take boundary
    let high := polynomial.drop boundary
    let reduced := reduceTerms product width remaining (high.take width) terms low
    reduceBlocks product degree width terms remaining (reduced ++ high)

def genericProduct [Zero R] [Add R] (product : List R → List R → List R)
    (degree width : Nat) (terms : List (Nat × List R)) (x y accumulator : List R) : List R :=
  let initial := accumulator ++ List.replicate ((degree - 1) * width) 0
  let raw := convolveLeftCoeffs product degree width x y degree 0 initial
  (reduceBlocks product degree width terms (degree - 1) raw).take (degree * width)

/-- The induction hypothesis used by a parent frame. A call at a strictly
lower level adds the product to the input accumulator and preserves scratch
capacity for arbitrary initial scratch contents. -/
def ProductAt [Add R] (ops : FieldTower.Base B E) (base : B)
    (levels : Slice (Usize × alloc.vec.Vec (Usize × alloc.vec.Vec E))) (repr : E → R) (P : E → Prop)
    (level width : Nat) (product : List R → List R → List R) : Prop :=
  ∀ (t : Usize) (x y out scratch : Slice E), t.val = level →
    x.length = width → y.length = width → out.length = width → width - 1 ≤ scratch.length →
    AllCoeffs P x.val → AllCoeffs P y.val → AllCoeffs P out.val →
    FieldTower.Tower.add_product ops ops.corecloneCloneInst ops.corecmpPartialEqInst base levels t x y out scratch
      ⦃ result => result.1.length = width ∧ result.2.length = scratch.length ∧
        AllCoeffs P result.1.val ∧
        result.1.val.map repr = List.zipWith (· + ·) (out.val.map repr) (product (x.val.map repr) (y.val.map repr)) ⦄

end FieldTowerVerification
