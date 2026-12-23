import Lean

namespace TowerSpec

universe u
variable {R : Type u} [Zero R] [DecidableEq R]

/-- Retain every block with a nonzero coefficient, together with its original index. -/
def sparse (rows : List (List R)) : List (Nat × List R) :=
  (rows.zipIdx.filter (fun p => p.1.any (fun x => decide (x ≠ 0)))).map Prod.swap

theorem sparse_mem_iff {rows : List (List R)} {i : Nat} {c : List R} :
    (i, c) ∈ sparse rows ↔ rows[i]? = some c ∧ ∃ x ∈ c, x ≠ 0 := by
  unfold sparse
  constructor
  · intro h
    obtain ⟨⟨row, index⟩, hmem, hpair⟩ := List.mem_map.mp h
    simp only [Prod.swap, Prod.mk.injEq] at hpair
    obtain ⟨rfl, rfl⟩ := hpair
    obtain ⟨hrow, hnonzero⟩ := List.mem_filter.mp hmem
    exact ⟨List.mk_mem_zipIdx_iff_getElem?.mp hrow, by simpa using hnonzero⟩
  · rintro ⟨hrow, hnonzero⟩
    exact List.mem_map.mpr ⟨(c, i),
      List.mem_filter.mpr ⟨List.mk_mem_zipIdx_iff_getElem?.mpr hrow, by simpa using hnonzero⟩, rfl⟩

theorem sparse_lt {rows : List (List R)} {i : Nat} {c : List R}
    (h : (i, c) ∈ sparse rows) : i < rows.length := by
  obtain ⟨hi, _⟩ := List.getElem?_eq_some_iff.mp (sparse_mem_iff.mp h).1
  exact hi

private theorem zipIdx_sorted {A : Type u} (xs : List A) (start : Nat) :
    (xs.zipIdx start).Pairwise (fun a b => a.2 < b.2) := by
  induction xs generalizing start with
  | nil => simp
  | cons x xs ih =>
    rw [List.zipIdx_cons, List.pairwise_cons]
    exact ⟨fun _ h => List.le_snd_of_mem_zipIdx h, ih (start + 1)⟩

/-- Strictly increasing indices preserve the order of the descriptor. -/
theorem sparse_sorted (rows : List (List R)) :
    (sparse rows).Pairwise (fun a b => a.1 < b.1) := by
  exact ((zipIdx_sorted rows 0).filter _).map Prod.swap (fun _ _ h => h)

theorem sparse_unique (rows : List (List R)) :
    ((sparse rows).map Prod.fst).Nodup :=
  (sparse_sorted rows).map Prod.fst (fun _ _ h => Nat.ne_of_lt h)

/-- A missing block represents a zero block of the coefficient width. -/
def sparseLookup (width : Nat) (entries : List (Nat × List R)) (i : Nat) : List R :=
  ((entries.find? (fun p => p.1 == i)).map Prod.snd).getD (List.replicate width 0)

theorem sparse_lookup {rows : List (List R)} {width i : Nat} {c : List R}
    (hwidth : ∀ row ∈ rows, row.length = width) (hrow : rows[i]? = some c) :
    sparseLookup width (sparse rows) i = c := by
  cases hfind : (sparse rows).find? (fun p => p.1 == i) with
  | none =>
    have hzero : c = List.replicate width 0 := by
      apply List.eq_replicate_iff.mpr
      refine ⟨hwidth c (List.mem_of_getElem? hrow), ?_⟩
      intro x hx
      by_cases he : x = 0
      · exact he
      · have hm := sparse_mem_iff.mpr ⟨hrow, x, hx, he⟩
        exact False.elim (List.find?_eq_none.mp hfind (i, c) hm (by simp))
    simpa [sparseLookup, hfind] using hzero.symm
  | some entry =>
    obtain ⟨j, row⟩ := entry
    have hj : j = i := by simpa using List.find?_some hfind
    subst j
    have hfound := (sparse_mem_iff.mp (List.mem_of_find?_eq_some hfind)).1
    have heq : row = c := Option.some.inj (hfound.symm.trans hrow)
    simpa [sparseLookup, hfind] using heq

theorem sparse_reconstruct (rows : List (List R)) (width : Nat)
    (hwidth : ∀ row ∈ rows, row.length = width) :
    (List.range rows.length).map (sparseLookup width (sparse rows)) = rows := by
  apply List.ext_getElem
  · simp
  · intro i _ hi
    rw [List.getElem_map, List.getElem_range]
    exact sparse_lookup hwidth (List.getElem?_eq_some_iff.mpr ⟨hi, rfl⟩)

end TowerSpec

#print axioms TowerSpec.sparse_mem_iff
#print axioms TowerSpec.sparse_lt
#print axioms TowerSpec.sparse_sorted
#print axioms TowerSpec.sparse_unique
#print axioms TowerSpec.sparse_lookup
#print axioms TowerSpec.sparse_reconstruct
