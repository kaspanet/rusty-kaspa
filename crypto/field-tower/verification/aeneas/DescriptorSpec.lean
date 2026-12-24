import CodecSpec
import BaseSpec
import TowerSpec
import TowerSparse

namespace FieldTowerVerification

open Aeneas Aeneas.Std
open TowerSpec

universe u v w
variable {B : Type u} {E : Type v} {R : Type w}

/-- A byte descriptor starts with the lowest extension and gives the dense
reduction polynomial at each extension, in increasing order of powers.
An overflowing degree has priority over a malformed body. A complete
body with a noncanonical coefficient is rejected before reading the next
extension. -/
def parseDescriptorFrom (codec : CoefficientCodec R) (limit : Nat)
    (lower : Tower R) (desc : List U8) : Except FieldTower.TowerError (Tower R) :=
  match desc with
  | [] => .ok lower
  | k :: rest =>
    let degree := k.val * lower.width
    let bytes := degree * codec.width
    if limit < degree then .error .DegreeOverflow
    else if k.val < 2 ∨ rest.length < bytes then .error .MalformedExtension
    else
      match codec.decodeBytes (rest.take bytes) with
      | none => .error .NonCanonicalElement
      | some coefficients =>
        parseDescriptorFrom codec limit
          (.step lower (blocks lower.width k.val coefficients)) (rest.drop bytes)
termination_by desc.length
decreasing_by simp

def parseDescriptor (codec : CoefficientCodec R) (desc : List U8) :
    Except FieldTower.TowerError (Tower R) :=
  parseDescriptorFrom codec 256 .base desc

/-- The low-to-high sparse layers required by the decoded mathematical tower. -/
def levelsOf [Zero R] [DecidableEq R] (t : Tower R) :
    List (Nat × List (Nat × List R)) :=
  match t with
  | .base => []
  | .step lower coeffs => levelsOf lower ++ [(coeffs.length, sparse coeffs)]

/-- Interpret the saved levels and every retained coefficient of a Rust tower. -/
def representedTerms (repr : (coeff : E) → R)
    (terms : alloc.vec.Vec (Usize × alloc.vec.Vec E)) : List (Nat × List R) :=
  terms.val.map (fun (i, coeff) => (i.val, coeff.val.map repr))

def representedLevels (repr : (coeff : E) → R) (tower : FieldTower.Tower B E) :
    List (Nat × List (Nat × List R)) :=
  tower.levels.val.map (fun (k, terms) => (k.val, representedTerms repr terms))

/-- The number of scheduled base multiplications at one level. Each layer
uses one product per convolution pair and per nonzero reduction term per
high power. The estimate saturates at the Rust counter's maximum. -/
def productsAt [Zero R] [DecidableEq R] (t : Tower R) : Nat :=
  match t with
  | .base => 1
  | .step lower coeffs =>
    let k := coeffs.length
    min U128.max (productsAt lower * (k * k + (k - 1) * (sparse coeffs).length))

/-- Cached triples contain the encoded width, coefficient count and
estimated multiplication count, ordered from the first extension. -/
def indicesOf [Zero R] [DecidableEq R] (coefficientWidth : Nat) (t : Tower R) :
    List (Nat × Nat × Nat) :=
  match t with
  | .base => []
  | .step lower _coeffs =>
    indicesOf coefficientWidth lower ++ [(t.width * coefficientWidth, t.width, productsAt t)]

def representedIndex (index : alloc.vec.Vec FieldTower.LevelIndex) : List (Nat × Nat × Nat) :=
  index.val.map (fun row => (row.width.val, row.degree.val, row.products.val))

/-- The three working buffers cover the entire tower. Each recursive level
reserves only the difference between its width and the preceding width. -/
def BufferShape (tower : FieldTower.Tower B E) (degree : Nat) : Prop :=
  tower.lhs.val.length = degree ∧ tower.rhs.val.length = degree ∧
    tower.result.val.length = degree ∧ tower.scratch.val.length = degree - 1

/-- A successful construction preserves the backend and stores the parsed
tower. A rejected descriptor returns the first error of the byte spec. -/
def DescriptorResult [Zero R] [DecidableEq R]
    (b : B) (repr : (coeff : E) → R) (coefficientWidth : Nat) (P : (coeff : E) → Prop)
    (expected : Except FieldTower.TowerError (Tower R))
    (result : core.result.Result (FieldTower.Tower B E) FieldTower.TowerError) : Prop :=
  match result with
  | .Ok rust => ∃ t, expected = .ok t ∧ rust.base = b ∧
      rust.width.val = coefficientWidth ∧ representedLevels repr rust = levelsOf t ∧
      representedIndex rust.index = indicesOf coefficientWidth t ∧ t.Valid ∧
      t.width ≤ 256 ∧ t.width * coefficientWidth ≤ Usize.max ∧ BufferShape rust t.width ∧
      ValidLevels P rust.levels.val
  | .Err error => expected = .error error

/-- Lookup gives the base width priority, then returns the first matching
cached extension index. Each accepted descriptor has distinct widths. -/
def scanIndex (operandWidth depth : Nat) (index : List (Nat × Nat × Nat)) :
    Option (Nat × Nat × Nat) :=
  match index with
  | [] => none
  | (bytes, degree, products) :: tail =>
    if bytes = operandWidth then some (depth + 1, degree, products)
    else scanIndex operandWidth (depth + 1) tail

def cachedLevel (coefficientWidth operandWidth : Nat) (index : List (Nat × Nat × Nat)) :
    Option (Nat × Nat × Nat) :=
  if operandWidth = coefficientWidth then some (0, 1, 1)
  else scanIndex operandWidth 0 index

/-- Search all prefixes in increasing depth, using the limit to model saturating
machine multiplication in both the coefficient count and the byte width.
On a repeated byte width, the highest matching level is returned. -/
def scanLevels (limit coefficientWidth operandWidth : Nat)
    (depth degree : Nat) (previous : Option (Nat × Nat)) (degrees : List Nat) :
    Option (Nat × Nat) :=
  match degrees with
  | [] =>
    if min limit (degree * coefficientWidth) = operandWidth then
      some (depth, degree)
    else previous
  | k :: ks =>
    let matchHere :=
      if min limit (degree * coefficientWidth) = operandWidth then
        some (depth, degree)
      else previous
    scanLevels limit coefficientWidth operandWidth (depth + 1)
      (min limit (degree * k)) matchHere ks

def findLevel (coefficientWidth operandWidth : Nat) (degrees : List Nat) :
    Option (Nat × Nat) :=
  scanLevels Usize.max coefficientWidth operandWidth 0 1 none degrees

end FieldTowerVerification
