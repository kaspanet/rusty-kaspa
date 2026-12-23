import Lean

namespace TowerSpec

universe u
variable {R : Type u}

/-- Take consecutive rows from the low end, in the original order.
A short input gives short or empty rows, and input after the last row is ignored. -/
def blocks (width : Nat) : Nat → List R → List (List R)
  | 0, _ => []
  | count + 1, xs => xs.take width :: blocks width count (xs.drop width)

theorem blocks_length (width count : Nat) (xs : List R) :
    (blocks width count xs).length = count := by
  induction count generalizing xs with
  | zero => rfl
  | succ count ih => simp only [blocks, List.length_cons, ih]

private theorem length_drop_block {width count : Nat} {xs : List R}
    (h : xs.length = (count + 1) * width) :
    (xs.drop width).length = count * width := by
  rw [List.length_drop, h, Nat.succ_mul, Nat.add_sub_cancel]

theorem blocks_flatten {width count : Nat} {xs : List R}
    (h : xs.length = count * width) : (blocks width count xs).flatten = xs := by
  induction count generalizing xs with
  | zero =>
    have empty : xs = [] := List.length_eq_zero_iff.mp (by simpa using h)
    subst xs
    rfl
  | succ count ih =>
    rw [blocks, List.flatten_cons, ih (length_drop_block h), List.take_append_drop]

theorem blocks_uniform {width count : Nat} {xs : List R}
    (h : xs.length = count * width) :
    ∀ row ∈ blocks width count xs, row.length = width := by
  induction count generalizing xs with
  | zero => simp [blocks]
  | succ count ih =>
    intro row member
    simp only [blocks, List.mem_cons] at member
    rcases member with rfl | member
    · apply List.length_take_of_le
      rw [h, Nat.succ_mul]
      exact Nat.le_add_left _ _
    · exact ih (length_drop_block h) row member

theorem blocks_of_rows {width : Nat} {rows : List (List R)}
    (h : ∀ row ∈ rows, row.length = width) :
    blocks width rows.length rows.flatten = rows := by
  induction rows with
  | nil => rfl
  | cons row rows ih =>
    have rowWidth : row.length = width := h row (List.mem_cons_self ..)
    have tailWidth : ∀ r ∈ rows, r.length = width :=
      fun r member => h r (List.mem_cons_of_mem row member)
    have takeRow : (row ++ rows.flatten).take width = row :=
      rowWidth ▸ List.take_append_length
    have dropRow : (row ++ rows.flatten).drop width = rows.flatten :=
      rowWidth ▸ List.drop_append_length
    rw [List.length_cons, List.flatten_cons, blocks, takeRow, dropRow, ih tailWidth]

theorem blocks_pad [Zero R] {xs : List R} (n : Nat) :
    blocks xs.length (n + 1) (xs ++ List.replicate (n * xs.length) 0) =
      xs :: List.replicate n (List.replicate xs.length 0) := by
  have rowWidths :
      ∀ row ∈ xs :: List.replicate n (List.replicate xs.length (0 : R)),
        row.length = xs.length := by
    intro row member
    rcases List.mem_cons.mp member with rfl | member
    · rfl
    · rw [(List.mem_replicate.mp member).2, List.length_replicate]
  simpa only [List.length_cons, List.length_replicate, List.flatten_cons,
    List.flatten_replicate_replicate] using blocks_of_rows rowWidths

#print axioms blocks_length
#print axioms blocks_flatten
#print axioms blocks_uniform
#print axioms blocks_of_rows
#print axioms blocks_pad

end TowerSpec
