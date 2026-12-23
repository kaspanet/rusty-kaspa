import TowerBlocks
import TowerSparse
import TowerShape
import TowerLaws

namespace TowerSpec

universe u
variable {R : Type u}

namespace Tower

private def fromFlatFrom (lower : Tower R) : List (Nat × List R) → Option (Tower R)
  | [] => some lower
  | (k, flat) :: rest =>
    if 2 ≤ k ∧ k ≤ 255 ∧ flat.length = k * lower.width then
      fromFlatFrom (.step lower (blocks lower.width k flat)) rest
    else none

/-- Build from decoded reduction coefficients in descriptor order, starting from the base. -/
def fromFlat (descriptor : List (Nat × List R)) : Option (Tower R) :=
  fromFlatFrom .base descriptor

def toFlat : Tower R → List (Nat × List R)
  | .base => []
  | .step lower rows => lower.toFlat ++ [(rows.length, rows.flatten)]

private theorem fromFlatFrom_success {descriptor : List (Nat × List R)} {lower t : Tower R}
    (h : fromFlatFrom lower descriptor = some t) (valid : lower.Valid) :
    t.Valid ∧ t.toFlat = lower.toFlat ++ descriptor := by
  induction descriptor generalizing lower with
  | nil =>
    have he : lower = t := Option.some.inj h
    subst t
    simp [valid]
  | cons entry rest ih =>
    obtain ⟨k, flat⟩ := entry
    by_cases shape : 2 ≤ k ∧ k ≤ 255 ∧ flat.length = k * lower.width
    · simp [fromFlatFrom, shape] at h
      have stepValid : (Tower.step lower (blocks lower.width k flat)).Valid := by
        simp only [Valid, blocks_length]
        exact ⟨valid, shape.1, shape.2.1, blocks_uniform shape.2.2⟩
      obtain ⟨ht, htFlat⟩ := ih h stepValid
      exact ⟨ht, by simpa [toFlat, blocks_length, blocks_flatten shape.2.2, List.append_assoc] using htFlat⟩
    · simp [fromFlatFrom, shape] at h

private theorem fromFlatFrom_append (lower : Tower R) (xs ys : List (Nat × List R)) :
    fromFlatFrom lower (xs ++ ys) = (fromFlatFrom lower xs).bind (fun next => fromFlatFrom next ys) := by
  induction xs generalizing lower with
  | nil => rfl
  | cons entry rest ih =>
    obtain ⟨k, flat⟩ := entry
    by_cases shape : 2 ≤ k ∧ k ≤ 255 ∧ flat.length = k * lower.width
    · simp [fromFlatFrom, shape, ih]
    · simp [fromFlatFrom, shape]

private theorem uniform_flat_length {rows : List (List R)} {width : Nat}
    (h : ∀ row ∈ rows, row.length = width) : rows.flatten.length = rows.length * width := by
  induction rows with
  | nil => simp
  | cons row rows ih =>
    have hhead := h row (List.mem_cons_self ..)
    have htail := ih (fun r hr => h r (List.mem_cons_of_mem row hr))
    simp [hhead, htail, Nat.succ_mul, Nat.add_comm]

theorem fromFlat_toFlat {t : Tower R} (h : t.Valid) : fromFlat t.toFlat = some t := by
  induction t with
  | base => rfl
  | step lower rows ih =>
    have hvalidLower : lower.Valid := h.1
    have hrows : ∀ row ∈ rows, row.length = lower.width := h.2.2.2
    have shape : 2 ≤ rows.length ∧ rows.length ≤ 255 ∧ rows.flatten.length = rows.length * lower.width :=
      ⟨h.2.1, h.2.2.1, uniform_flat_length hrows⟩
    change fromFlatFrom .base (lower.toFlat ++ [(rows.length, rows.flatten)]) = some (.step lower rows)
    rw [fromFlatFrom_append]
    change (fromFlat lower.toFlat).bind _ = _
    rw [ih hvalidLower]
    simp [fromFlatFrom, shape, blocks_of_rows hrows]

theorem fromFlat_eq_some_iff {descriptor : List (Nat × List R)} {t : Tower R} :
    fromFlat descriptor = some t ↔ t.Valid ∧ t.toFlat = descriptor := by
  constructor
  · intro h
    simpa [toFlat] using fromFlatFrom_success h (lower := Tower.base) (by trivial)
  · rintro ⟨h, rfl⟩
    exact fromFlat_toFlat h

/-- At each valid layer, sparse lookup recovers the decoded flat reduction coefficients. -/
theorem step_sparse_flatten [Zero R] [DecidableEq R] {lower : Tower R} {rows : List (List R)}
    (h : (Tower.step lower rows).Valid) :
    ((List.range rows.length).map (sparseLookup lower.width (sparse rows))).flatten = rows.flatten :=
  congrArg List.flatten (sparse_reconstruct rows lower.width h.2.2.2)

end Tower

theorem sparse_reduction_bounds [Zero R] [DecidableEq R]
    {rows : List (List R)} {m i : Nat} {c : List R}
    (retained : (i, c) ∈ sparse rows) (hm : rows.length ≤ m) (hm64 : m < 2 ^ 64) :
    m - rows.length + i < m ∧ m - rows.length + i < 2 ^ 64 ∧ m - rows.length < 2 ^ 64 :=
  TowerLaws.reductionIndexBounds m rows.length i (sparse_lt retained) hm hm64

end TowerSpec

#print axioms TowerSpec.Tower.fromFlat_eq_some_iff
#print axioms TowerSpec.Tower.step_sparse_flatten
#print axioms TowerSpec.sparse_reduction_bounds
