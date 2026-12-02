import Logkeeper.Generated.Verus
import Logkeeper.Time.Stamp

set_option warningAsError true
set_option autoImplicit false

namespace Logkeeper.Generated.time_stamp

open Logkeeper.Time

private abbrev Row := Nat × Nat × Nat

private def modelMembers (rows : List Row) : List (Kernel.KeeperId × Bounds) :=
  rows.map fun (keeper, lower, upper) => (keeper, ⟨lower, upper⟩)

private def modelBounds (verified : VerifiedStamps) : Nat × Nat :=
  (verified.bound.lower, verified.bound.upper)

private theorem indexOf {α : Type} [Nonempty α] {rows : List α} {i : Int}
    (nonnegative : 0 ≤ i) (within : i < rows.length) :
    seqIndex rows i = rows[i.toNat]'(by omega) := by
  have inside : i.toNat < rows.length := by omega
  simp [seqIndex, nonnegative, List.getElem?_eq_getElem inside]

private theorem index_mem {rows : List Row} {i : Int}
    (nonnegative : 0 ≤ i) (within : i < rows.length) :
    seqIndex rows i ∈ rows := by
  rw [indexOf nonnegative within]
  exact List.getElem_mem _

private theorem index_witness {rows : List Row} {row : Row} (present : row ∈ rows) :
    ∃ i : Int, 0 ≤ i ∧ i < rows.length ∧ seqIndex rows i = row := by
  obtain ⟨i, within, eq⟩ := List.mem_iff_getElem.mp present
  have nonnegative : (0 : Int) ≤ i := by omega
  have withinInt : (i : Int) < rows.length := by omega
  exact ⟨i, nonnegative, withinInt, by simpa [indexOf nonnegative withinInt] using eq⟩

private theorem distinct_keepers (rows : List Row) :
    (rows.map Prod.fst).Nodup ↔
      ∀ i j : Int, 0 ≤ i ∧ i < j ∧ j < rows.length →
        (seqIndex rows i).1 ≠ (seqIndex rows j).1 := by
  simp only [List.nodup_iff_pairwise_ne, List.pairwise_iff_getElem,
    List.length_map, List.getElem_map]
  constructor
  · intro distinct i j h
    obtain ⟨nonnegative, ordered, within⟩ := h
    have nonnegativeJ : 0 ≤ j := by omega
    have withinI : i < rows.length := by omega
    rw [indexOf nonnegative withinI, indexOf nonnegativeJ within]
    exact distinct i.toNat j.toNat (by omega) (by omega) (by omega)
  · intro distinct i j withinI withinJ ordered
    have lo : (0 : Int) ≤ i := by omega
    have hi : (0 : Int) ≤ j := by omega
    have upperI : (i : Int) < rows.length := by omega
    have upperJ : (j : Int) < rows.length := by omega
    simpa [indexOf lo upperI, indexOf hi upperJ] using
      distinct i j ⟨lo, by omega, upperJ⟩

private theorem admissible (roster : List Kernel.KeeperId) (rows : List Row) (f : Nat)
    (configured : ∀ row ∈ rows, row.1 ∈ roster) :
    spec_admitted rows f ↔
      ((modelMembers rows).map Prod.fst).Nodup ∧ f + 1 ≤ (modelMembers rows).length ∧
        (modelMembers rows).all
          (fun (keeper, b) => roster.contains keeper && 0 < b.lower && b.lower ≤ b.upper) = true := by
  simp only [spec_admitted, modelMembers, List.map_map, Function.comp_def,
    List.length_map, List.all_eq_true, List.forall_mem_map]
  constructor
  · rintro ⟨⟨enough, intervals⟩, unique⟩
    refine ⟨(distinct_keepers rows).mpr unique, by omega, ?_⟩
    intro row present
    obtain ⟨i, lo, hi, eq⟩ := index_witness present
    have valid := intervals i ⟨lo, hi⟩
    rw [eq] at valid
    simp [configured row present, valid.1, valid.2]
  · rintro ⟨unique, enough, intervals⟩
    refine ⟨⟨by omega, ?_⟩, (distinct_keepers rows).mp unique⟩
    intro i hi
    have present := index_mem hi.1 hi.2
    have valid := intervals _ present
    simp_all

theorem link_accept_bound (roster : List Kernel.KeeperId) (rows : List Row) (f : Nat)
    (configured : ∀ row ∈ rows, row.1 ∈ roster) :
    spec_accept_bound rows f ((acceptBound roster f (modelMembers rows)).map modelBounds) := by
  have admitted := admissible roster rows f configured
  unfold acceptBound
  split
  · rename_i checks
    have good := admitted.mpr checks
    have enough := checks.2.1
    let lows := (modelMembers rows).map fun (_, bound) => bound.lower
    let highs := (modelMembers rows).map fun (_, bound) => bound.upper
    have positive : 0 < (modelMembers rows).length := by omega
    have lowPositive : 0 < lows.length := by simpa [lows] using positive
    have highPositive : 0 < highs.length := by simpa [highs] using positive
    have lowsNonempty : lows ≠ [] := by
      intro empty
      simp [empty] at lowPositive
    have highsNonempty : highs ≠ [] := by
      intro empty
      simp [empty] at highPositive
    cases hlo : lows.min? with
    | none => exact (lowsNonempty (List.min?_eq_none_iff.mp hlo)).elim
    | some lower =>
      cases hhi : highs.max? with
      | none => exact (highsNonempty (List.max?_eq_none_iff.mp hhi)).elim
      | some upper =>
        have loOk := List.min?_eq_some_iff.mp hlo
        have hiOk := List.max?_eq_some_iff.mp hhi
        simp only [lows, highs] at hlo hhi
        simp only [spec_accept_bound]
        refine ⟨⟨⟨good, ?_⟩, ?_⟩, ?_⟩
        · intro i hi
          have row := index_mem hi.1 hi.2
          have member := List.mem_map_of_mem
            (f := fun ((k, lo, hi) : Row) => ((k, ⟨lo, hi⟩) : Kernel.KeeperId × Bounds)) row
          exact ⟨loOk.2 _ (List.mem_map_of_mem member), hiOk.2 _ (List.mem_map_of_mem member)⟩
        · have loMember : lower ∈ rows.map (fun row => row.2.1) := by
            simpa [lows, modelMembers, List.map_map, Function.comp_def] using loOk.1
          obtain ⟨row, present, heq⟩ := List.mem_map.mp loMember
          obtain ⟨i, lo, hi, eq⟩ := index_witness present
          exact ⟨i, ⟨lo, hi⟩, by rw [eq, heq]⟩
        · have hiMember : upper ∈ rows.map (fun row => row.2.2) := by
            simpa [highs, modelMembers, List.map_map, Function.comp_def] using hiOk.1
          obtain ⟨row, present, heq⟩ := List.mem_map.mp hiMember
          obtain ⟨i, lo, hi, eq⟩ := index_witness present
          exact ⟨i, ⟨lo, hi⟩, by rw [eq, heq]⟩
  · rename_i bad
    exact fun admitted' => bad (admitted.mp admitted')

end Logkeeper.Generated.time_stamp
