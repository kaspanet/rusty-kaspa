import BaseSpec

namespace FieldTowerVerification

universe u

variable {E : Type u} {P : E → Prop} {xs ys : List E} {x : E}

namespace AllCoeffs

theorem getElem (h : AllCoeffs P xs) {i : Nat} (hi : i < xs.length) : P (xs[i]'hi) :=
  h _ (List.getElem_mem hi)

theorem nil : AllCoeffs P [] := by simp [AllCoeffs]

theorem cons (hx : P x) (hxs : AllCoeffs P xs) : AllCoeffs P (x :: xs) := by
  intro y hy
  rcases List.mem_cons.mp hy with rfl | h
  · exact hx
  · exact hxs _ h

theorem take (h : AllCoeffs P xs) (n : Nat) : AllCoeffs P (xs.take n) :=
  fun _ hy => h _ (List.mem_of_mem_take hy)

theorem drop (h : AllCoeffs P xs) (n : Nat) : AllCoeffs P (xs.drop n) :=
  fun _ hy => h _ (List.mem_of_mem_drop hy)

theorem slice (h : AllCoeffs P xs) (start stop : Nat) : AllCoeffs P (xs.slice start stop) :=
  (h.drop start).take _

theorem append (hx : AllCoeffs P xs) (hy : AllCoeffs P ys) : AllCoeffs P (xs ++ ys) :=
  fun _ hz => (List.mem_append.mp hz).elim (hx _) (hy _)

theorem append_left (h : AllCoeffs P (xs ++ ys)) : AllCoeffs P xs :=
  fun _ hi => h _ (List.mem_append_left _ hi)

theorem append_right (h : AllCoeffs P (xs ++ ys)) : AllCoeffs P ys :=
  fun _ hi => h _ (List.mem_append_right _ hi)

theorem set (h : AllCoeffs P xs) (i : Nat) (hx : P x) : AllCoeffs P (xs.set i x) := by
  rw [List.set_eq_take_append_cons_drop]
  split
  · exact (h.take i).append (cons hx (h.drop _))
  · exact h

theorem setSlice (hx : AllCoeffs P xs) (i : Nat) (hy : AllCoeffs P ys) :
    AllCoeffs P (xs.setSlice! i ys) := by
  unfold List.setSlice!
  exact ((hx.take i).append (hy.take _)).append (hx.drop _)

end AllCoeffs

end FieldTowerVerification
