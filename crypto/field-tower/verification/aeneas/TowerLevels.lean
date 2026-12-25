import LevelProof
import TowerShape

namespace TowerSpec.Tower

universe u
variable {R : Type u}

theorem IsPrefix.depth_le {p t : Tower R} (h : p.IsPrefix t) : p.depth ≤ t.depth := by
  induction h with
  | refl => exact Nat.le_refl _
  | step _ ih => exact Nat.le_succ_of_le ih

theorem IsPrefix.of_depth_le {p q t : Tower R} (hp : p.IsPrefix t) (hq : q.IsPrefix t)
    (hle : p.depth ≤ q.depth) : p.IsPrefix q := by
  induction t generalizing p q with
  | base =>
    cases hq
    exact hp
  | step lower coeffs ih =>
    cases hq with
    | refl => exact hp
    | step hq =>
      cases hp with
      | refl =>
        have := hq.depth_le
        simp only [depth] at hle
        omega
      | step hp => exact ih hp hq hle

end TowerSpec.Tower

namespace FieldTowerVerification

open Aeneas.Std TowerSpec

universe u
variable {R : Type u}

/-- Search the mathematical prefixes for the requested byte width. -/
def prefixByByteWidth (coefficientWidth operandWidth : Nat) : Tower R → Option (Tower R)
  | .base => if coefficientWidth = operandWidth then some .base else none
  | .step lower coeffs =>
    if (Tower.step lower coeffs).width * coefficientWidth = operandWidth then some (.step lower coeffs)
    else prefixByByteWidth coefficientWidth operandWidth lower

theorem prefixByByteWidth_eq_some_iff {t p : Tower R} (ht : t.Valid)
    {coefficientWidth operandWidth : Nat} (hw : 0 < coefficientWidth) :
    prefixByByteWidth coefficientWidth operandWidth t = some p ↔
      p.IsPrefix t ∧ p.width * coefficientWidth = operandWidth := by
  induction t with
  | base =>
    by_cases h : coefficientWidth = operandWidth
    · simp only [prefixByByteWidth, h, ite_true, Option.some.injEq]
      constructor
      · rintro rfl
        exact ⟨.refl, by simp [Tower.width]⟩
      · rintro ⟨hp, _⟩
        cases hp
        rfl
    · simp only [prefixByByteWidth, h, ite_false, reduceCtorEq, false_iff]
      rintro ⟨hp, hwidth⟩
      cases hp
      exact h (by simpa [Tower.width] using hwidth)
  | step lower coeffs ih =>
    by_cases h : (Tower.step lower coeffs).width * coefficientWidth = operandWidth
    · rw [prefixByByteWidth, ite_eq_left h]
      constructor
      · rintro ⟨rfl⟩
        exact ⟨.refl, h⟩
      · rintro ⟨hp, hwidth⟩
        apply congrArg some
        exact hp.eq_of_width_eq .refl ht (Nat.eq_of_mul_eq_mul_right hw (hwidth.trans h.symm)) |>.symm
    · rw [prefixByByteWidth, ite_eq_right h, ih ht.1]
      constructor
      · rintro ⟨hp, hwidth⟩
        exact ⟨.step hp, hwidth⟩
      · rintro ⟨hp, hwidth⟩
        cases hp with
        | refl => exact (h hwidth).elim
        | step hp => exact ⟨hp, hwidth⟩

private def advanceDegree (limit degree : Nat) : List Nat → Nat
  | [] => degree
  | k :: ks => advanceDegree limit (min limit (degree * k)) ks

private theorem advanceDegree_append (limit degree : Nat) (a b : List Nat) :
    advanceDegree limit degree (a ++ b) = advanceDegree limit (advanceDegree limit degree a) b := by
  induction a generalizing degree with
  | nil => rfl
  | cons k ks ih => exact ih _

private theorem scanLevels_snoc (limit cw ow depth degree : Nat) (found : Option (Nat × Nat))
    (ks : List Nat) (extra : Nat) :
    scanLevels limit cw ow depth degree found (ks ++ [extra]) =
      let next := min limit (advanceDegree limit degree ks * extra)
      if min limit (next * cw) = ow then some (depth + ks.length + 1, next)
      else scanLevels limit cw ow depth degree found ks := by
  induction ks generalizing depth degree found with
  | nil => rfl
  | cons k ks ih =>
    simp only [List.cons_append, scanLevels, advanceDegree, ih, List.length_cons]
    rw [show depth + 1 + ks.length + 1 = depth + (ks.length + 1) + 1 by omega]
    rfl

private theorem advanceDegree_of_levels [Zero R] [DecidableEq R] (t : Tower R) (ht : t.Valid)
    (limit : Nat) (fits : t.width ≤ limit) :
    advanceDegree limit 1 ((levelsOf t).map Prod.fst) = t.width := by
  induction t with
  | base => rfl
  | step lower coeffs ih =>
    have fitsLower : lower.width ≤ limit := (Tower.width_lt_step ht).le.trans fits
    rw [levelsOf, List.map_append, advanceDegree_append, ih ht.1 fitsLower, List.map_singleton, advanceDegree]
    rw [advanceDegree]
    simpa [Tower.width, Nat.mul_comm] using Nat.min_eq_right fits

@[simp] theorem levelsOf_length [Zero R] [DecidableEq R] (t : Tower R) :
    (levelsOf t).length = t.depth := by
  induction t with
  | base => rfl
  | step lower coeffs ih => simp [levelsOf, Tower.depth, ih]

/-- When the total byte width fits, the implementation's saturating scan
agrees with the mathematical lookup through actual prefix towers. -/
theorem findLevel_matches_prefix [Zero R] [DecidableEq R] (t : Tower R) (ht : t.Valid)
    (coefficientWidth operandWidth : Nat) (hw : 0 < coefficientWidth)
    (fits : t.width * coefficientWidth ≤ Usize.max) :
    findLevel coefficientWidth operandWidth ((levelsOf t).map Prod.fst) =
      (prefixByByteWidth coefficientWidth operandWidth t).map (fun p => (p.depth, p.width)) := by
  induction t with
  | base =>
    have hf : coefficientWidth ≤ Usize.max := by simpa [Tower.width] using fits
    simp only [levelsOf, List.map_nil, findLevel, scanLevels, Nat.one_mul, Nat.min_eq_right hf,
      prefixByByteWidth]
    split <;> rfl
  | step lower coeffs ih =>
    have hwidth : (Tower.step lower coeffs).width ≤ Usize.max := by
      have hmul := Nat.mul_le_mul_left (Tower.step lower coeffs).width (Nat.succ_le_of_lt hw)
      rw [Nat.mul_one] at hmul
      exact hmul.trans fits
    have hprevious : lower.width ≤ (Tower.step lower coeffs).width := (Tower.width_lt_step ht).le
    have fitsLower := (Nat.mul_le_mul_right coefficientWidth hprevious).trans fits
    rw [levelsOf, List.map_append, List.map_singleton, findLevel, scanLevels_snoc,
      advanceDegree_of_levels lower ht.1 _ (hprevious.trans hwidth)]
    simp only [List.length_map, levelsOf_length, Nat.zero_add]
    rw [Nat.mul_comm lower.width coeffs.length]
    change (if min Usize.max (min Usize.max ((Tower.step lower coeffs).width) * coefficientWidth) = operandWidth
      then some (lower.depth + 1, min Usize.max ((Tower.step lower coeffs).width))
      else findLevel coefficientWidth operandWidth ((levelsOf lower).map Prod.fst)) = _
    rw [Nat.min_eq_right hwidth, Nat.min_eq_right fits, ih ht.1 fitsLower, prefixByByteWidth]
    split <;> rfl

theorem findLevel_eq_some_iff [Zero R] [DecidableEq R] (t : Tower R) (ht : t.Valid)
    (coefficientWidth operandWidth depth degree : Nat) (hw : 0 < coefficientWidth)
    (fits : t.width * coefficientWidth ≤ Usize.max) :
    findLevel coefficientWidth operandWidth ((levelsOf t).map Prod.fst) = some (depth, degree) ↔
      ∃ p : Tower R, p.IsPrefix t ∧ p.depth = depth ∧ p.width = degree ∧ p.width * coefficientWidth = operandWidth := by
  rw [findLevel_matches_prefix t ht coefficientWidth operandWidth hw fits]
  constructor
  · intro h
    cases hp : prefixByByteWidth coefficientWidth operandWidth t with
    | none => simp [hp] at h
    | some p =>
      have heq := Option.some.inj (by simpa only [hp, Option.map_some] using h)
      obtain ⟨hprefix, hbytes⟩ := (prefixByByteWidth_eq_some_iff ht hw).mp hp
      exact ⟨p, hprefix, congrArg Prod.fst heq, congrArg Prod.snd heq, hbytes⟩
  · rintro ⟨p, hp, rfl, rfl, hbytes⟩
    rw [(prefixByByteWidth_eq_some_iff ht hw).mpr ⟨hp, hbytes⟩]
    rfl

theorem findLevel_success_width [Zero R] [DecidableEq R] {t : Tower R} (ht : t.Valid)
    {coefficientWidth operandWidth depth degree : Nat} (hw : 0 < coefficientWidth)
    (fits : t.width * coefficientWidth ≤ Usize.max)
    (found : findLevel coefficientWidth operandWidth ((levelsOf t).map Prod.fst) = some (depth, degree)) :
    operandWidth = degree * coefficientWidth := by
  obtain ⟨p, _, _, rfl, hbytes⟩ := (findLevel_eq_some_iff t ht _ _ _ _ hw fits).mp found
  exact hbytes.symm

theorem findLevel_base_degree [Zero R] [DecidableEq R] {t : Tower R} (ht : t.Valid)
    {coefficientWidth operandWidth degree : Nat} (hw : 0 < coefficientWidth)
    (fits : t.width * coefficientWidth ≤ Usize.max)
    (found : findLevel coefficientWidth operandWidth ((levelsOf t).map Prod.fst) = some (0, degree)) :
    degree = 1 := by
  obtain ⟨p, _, hdepth, hdegree, _⟩ := (findLevel_eq_some_iff t ht _ _ _ _ hw fits).mp found
  cases p with
  | base => exact hdegree.symm
  | step lower coeffs => simp [Tower.depth] at hdepth

theorem findLevel_eq_none_iff [Zero R] [DecidableEq R] (t : Tower R) (ht : t.Valid)
    (coefficientWidth operandWidth : Nat) (hw : 0 < coefficientWidth)
    (fits : t.width * coefficientWidth ≤ Usize.max) :
    findLevel coefficientWidth operandWidth ((levelsOf t).map Prod.fst) = none ↔
      ∀ p : Tower R, p.IsPrefix t → p.width * coefficientWidth ≠ operandWidth := by
  constructor
  · intro hnone p hp hbytes
    have hs := (findLevel_eq_some_iff t ht coefficientWidth operandWidth p.depth p.width hw fits).mpr
      ⟨p, hp, rfl, rfl, hbytes⟩
    rw [hnone] at hs
    contradiction
  · intro h
    cases hfound : findLevel coefficientWidth operandWidth ((levelsOf t).map Prod.fst) with
    | none => rfl
    | some level =>
      obtain ⟨depth, degree⟩ := level
      obtain ⟨p, hp, _, _, hbytes⟩ := (findLevel_eq_some_iff t ht coefficientWidth operandWidth depth degree hw fits).mp hfound
      exact (h p hp hbytes).elim

@[simp] theorem indicesOf_length [Zero R] [DecidableEq R] (coefficientWidth : Nat) (t : Tower R) :
    (indicesOf coefficientWidth t).length = t.depth := by
  induction t with
  | base => rfl
  | step lower coeffs ih => simp [indicesOf, Tower.depth, ih]

private theorem scanIndex_snoc (operandWidth depth : Nat) (index : List (Nat × Nat × Nat))
    (bytes degree products : Nat) :
    scanIndex operandWidth depth (index ++ [(bytes, degree, products)]) =
      (scanIndex operandWidth depth index).orElse (fun _ =>
        if bytes = operandWidth then some (depth + index.length + 1, degree, products) else none) := by
  induction index generalizing depth with
  | nil => simp [scanIndex]
  | cons entry index ih =>
    obtain ⟨entryBytes, entryDegree, entryProducts⟩ := entry
    by_cases h : entryBytes = operandWidth
    · simp [scanIndex, h]
    · simp [scanIndex, h, ih, show depth + 1 + index.length + 1 = depth + (index.length + 1) + 1 by omega]

private theorem cachedLevel_snoc (coefficientWidth operandWidth : Nat)
    (index : List (Nat × Nat × Nat)) (bytes degree products : Nat) :
    cachedLevel coefficientWidth operandWidth (index ++ [(bytes, degree, products)]) =
      (cachedLevel coefficientWidth operandWidth index).orElse (fun _ =>
        if bytes = operandWidth then some (index.length + 1, degree, products) else none) := by
  by_cases h : operandWidth = coefficientWidth
  · simp [cachedLevel, h]
  · simp [cachedLevel, h, scanIndex_snoc]

/-- The cached lookup agrees with the mathematical prefix lookup. It also
returns the scheduled multiplication count of the selected prefix. -/
theorem cachedLevel_matches_prefix [Zero R] [DecidableEq R] (t : Tower R) (ht : t.Valid)
    (coefficientWidth operandWidth : Nat) (hw : 0 < coefficientWidth) :
    cachedLevel coefficientWidth operandWidth (indicesOf coefficientWidth t) =
      (prefixByByteWidth coefficientWidth operandWidth t).map
        (fun p => (p.depth, p.width, productsAt p)) := by
  induction t with
  | base => simp [cachedLevel, indicesOf, prefixByByteWidth, scanIndex, Tower.width, Tower.depth, productsAt, eq_comm]
  | step lower coeffs ih =>
    rw [indicesOf, cachedLevel_snoc, ih ht.1, indicesOf_length, prefixByByteWidth]
    by_cases hbytes : (Tower.step lower coeffs).width * coefficientWidth = operandWidth
    · have hnone : prefixByByteWidth coefficientWidth operandWidth lower = none := by
        cases he : prefixByByteWidth coefficientWidth operandWidth lower with
        | none => rfl
        | some p =>
          obtain ⟨hp, hbytesP⟩ := (prefixByByteWidth_eq_some_iff ht.1 hw).mp he
          have hlt := Nat.mul_lt_mul_of_pos_right (Tower.width_lt_step ht) hw
          have hle := Nat.mul_le_mul_right coefficientWidth (hp.width_le ht.1)
          omega
      simp [hnone, hbytes, Tower.depth]
    · simp [hbytes]

open Aeneas Aeneas.Std.WP

universe v w

theorem level_matches_findLevel {B : Type v} {E : Type w} [Zero R] [DecidableEq R]
    (base : FieldTower.Base B E) (self : FieldTower.Tower B E)
    (codec : CoefficientCodec R) (t : Tower R) (ht : t.Valid)
    (hWidth : self.width.val = codec.width) (hIndex : representedIndex self.index = indicesOf codec.width t)
    (fits : t.width * codec.width ≤ Usize.max) (operandWidth : Usize) :
    FieldTower.Tower.level base base.corecloneCloneInst base.corecmpPartialEqInst self operandWidth ⦃ result =>
      let expected := findLevel codec.width operandWidth.val ((levelsOf t).map Prod.fst)
      match result with
      | .Ok (depth, degree, _) => expected = some (depth.val, degree.val)
      | .Err err => err = .InvalidOperandWidth ∧ expected = none ⦄ := by
  apply spec_mono (level_matches_spec base self operandWidth)
  intro result hr
  dsimp only at hr ⊢
  rw [hWidth, hIndex] at hr
  have searched :
      (cachedLevel codec.width operandWidth.val (indicesOf codec.width t)).map (fun (d, k, _) => (d, k)) =
        findLevel codec.width operandWidth.val ((levelsOf t).map Prod.fst) := by
    rw [cachedLevel_matches_prefix t ht _ _ codec.width_pos,
      findLevel_matches_prefix t ht _ _ codec.width_pos fits, Option.map_map]
    rfl
  rw [← searched]
  cases result with
  | Ok entry =>
    obtain ⟨d, k, products⟩ := entry
    exact congrArg (Option.map (fun (d, k, _) => (d, k))) hr
  | Err err => exact ⟨hr.1, by rw [hr.2]; rfl⟩

theorem level_matches_tower_prefix {B : Type v} {E : Type w} [Zero R] [DecidableEq R]
    (base : FieldTower.Base B E) (self : FieldTower.Tower B E)
    (codec : CoefficientCodec R) (t : Tower R) (ht : t.Valid)
    (hWidth : self.width.val = codec.width) (hIndex : representedIndex self.index = indicesOf codec.width t)
    (fits : t.width * codec.width ≤ Usize.max) (operandWidth : Usize) :
    FieldTower.Tower.level base base.corecloneCloneInst base.corecmpPartialEqInst self operandWidth ⦃ result =>
      match result with
      | .Ok (depth, degree, _) => ∃ p : Tower R, p.IsPrefix t ∧ p.depth = depth.val ∧
          p.width = degree.val ∧ p.width * codec.width = operandWidth.val
      | .Err err => err = .InvalidOperandWidth ∧
          ∀ p : Tower R, p.IsPrefix t → p.width * codec.width ≠ operandWidth.val ⦄ := by
  apply spec_mono (level_matches_findLevel base self codec t ht hWidth hIndex fits operandWidth)
  intro result hr
  cases result with
  | Ok result =>
    obtain ⟨depth, degree, _⟩ := result
    exact (findLevel_eq_some_iff t ht _ _ _ _ codec.width_pos fits).mp hr
  | Err err => exact ⟨hr.1, (findLevel_eq_none_iff t ht _ _ codec.width_pos fits).mp hr.2⟩

open Aeneas.Std.core.result.Result.Insts in
theorem operation_counts_matches_prefix {B : Type v} {E : Type w} [Zero R] [DecidableEq R]
    (base : FieldTower.Base B E) (self : FieldTower.Tower B E)
    (codec : CoefficientCodec R) (t : Tower R) (ht : t.Valid)
    (hWidth : self.width.val = codec.width) (hIndex : representedIndex self.index = indicesOf codec.width t)
    (op : FieldTower.FieldOp) (operandWidth : Usize) :
    FieldTower.Tower.operation_counts base base.corecloneCloneInst base.corecmpPartialEqInst
      self op operandWidth ⦃ result =>
        match result with
        | .Ok (degree, count) => ∃ p : Tower R, p.IsPrefix t ∧ p.width = degree.val ∧
            p.width * codec.width = operandWidth.val ∧
            count.val = (match op with | .Mul => productsAt p | _ => 0)
        | .Err err => err = .InvalidOperandWidth ∧
            ∀ p : Tower R, p.IsPrefix t → p.width * codec.width ≠ operandWidth.val ⦄ := by
  unfold FieldTower.Tower.operation_counts
  apply spec_bind (level_matches_spec base self operandWidth)
  intro result hr
  dsimp only at hr
  rw [hWidth, hIndex, cachedLevel_matches_prefix t ht _ _ codec.width_pos] at hr
  cases result with
  | Ok entry =>
    obtain ⟨depth, degree, products⟩ := entry
    obtain ⟨p, hp, eq⟩ := Option.map_eq_some_iff.mp hr
    obtain ⟨hprefix, size⟩ := (prefixByByteWidth_eq_some_iff ht codec.width_pos).mp hp
    obtain ⟨width, count⟩ := Prod.mk.inj (Prod.mk.inj eq).2
    cases op <;> simp only [CoreOpsTry.branch, bind_ok, Aeneas.Std.uncurry_apply_pair, spec_ok] <;>
      exact ⟨p, hprefix, width, size, by first | rfl | exact count.symm⟩
  | Err err =>
    obtain ⟨rfl, absent⟩ := hr
    simp only [CoreOpsTry.branch, bind_ok, CoreOpsTry_traitFromResidualResult.from_residual, bind_tc_ok, spec_ok]
    refine ⟨rfl, ?_⟩
    intro p hprefix size
    have found := (prefixByByteWidth_eq_some_iff ht codec.width_pos).mpr ⟨hprefix, size⟩
    rw [found] at absent
    contradiction

end FieldTowerVerification
