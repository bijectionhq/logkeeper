import Logkeeper.Generated.Verus
import Logkeeper.Generated.Areas.history_merkle.Reference

set_option warningAsError true
set_option autoImplicit false

namespace Logkeeper.Generated.history_merkle

open Areas.history_merkle
open Attest.Merkle

private theorem floor_power_eq (n : Nat) : floor_power n = 2 ^ n.log2 := by
  rw [floor_power, Nat.log2_def]
  by_cases large : 2 ≤ n
  · have notSmall : ¬ n ≤ 1 := by omega
    rw [ite_eq_right notSmall, ite_eq_left large, Nat.pow_succ, floor_power_eq (n / 2)]
    exact Nat.mul_comm _ _
  · have small : n ≤ 1 := by omega
    simp [small, large]
termination_by n
decreasing_by omega

private theorem sub_nat (a b : Nat) (bound : b ≤ a) :
    asNatural ((a : Int) - (b : Int)) = a - b := by
  unfold asNatural
  split <;> omega

private theorem split_width_eq (size : Nat) (branch : 2 ≤ size) :
    split_width size = Attest.Merkle.split size := by
  unfold split_width Attest.Merkle.split
  have sub : asNatural ((size : Int) - 1) = size - 1 :=
    sub_nat size 1 (by omega)
  rw [sub, floor_power_eq]

theorem link_split (size : Nat) (branch : 2 ≤ size) :
    spec_split size = Reference.split size := by
  simpa only [spec_split, Reference.split] using split_width_eq size branch

private theorem split_bounds {size : Nat} (branch : 2 ≤ size) :
    0 < Attest.Merkle.split size ∧ Attest.Merkle.split size < size := by
  refine ⟨?_, (split_spec branch).2.1⟩
  exact Nat.pow_pos (by decide)

theorem link_inclusion_root (node : Reference.Digest → Reference.Digest → Reference.Digest)
    (index size : Nat) (leaf : Reference.Digest) (path : List Reference.Digest) :
    spec_inclusion_root node index size leaf path =
      Reference.inclusionRoot node index size leaf path := by
  unfold Reference.inclusionRoot
  rw [spec_inclusion_root, Attest.Merkle.inclusion]
  by_cases branch : 2 ≤ size
  · have nonSingleton : ¬ size ≤ 1 := by omega
    simp only [ite_eq_right nonSingleton, dite_eq_left branch]
    rw [split_width_eq size branch]
    have bounds := split_bounds branch
    have mid : ¬ ((Attest.Merkle.split size = 0 ∨ Attest.Merkle.split size ≥ size) ∨
        asNatural ((size : Int) - (Attest.Merkle.split size : Int)) ≥ size) := by
      rw [sub_nat _ _ (by omega : Attest.Merkle.split size ≤ size)]
      omega
    rw [ite_eq_right mid]
    by_cases left : index < Attest.Merkle.split size
    · simp only [ite_eq_left left]
      rw [link_inclusion_root node index (Attest.Merkle.split size) leaf path]
      unfold Reference.inclusionRoot
      cases replay : Attest.Merkle.inclusion (Reference.hash node) index
        (Attest.Merkle.split size) leaf path with
      | none => rfl
      | some found =>
        rcases found with ⟨child, rest⟩
        cases rest with
        | nil => rfl
        | cons sibling suffix => simp [seqIndex, seqDrop, seqSubrange, Reference.hash, Option.bind] <;> omega
    · simp only [ite_eq_right left, sub_nat _ _ (by omega : Attest.Merkle.split size ≤ index),
        sub_nat _ _ (by omega : Attest.Merkle.split size ≤ size)]
      rw [link_inclusion_root node (index - Attest.Merkle.split size)
        (size - Attest.Merkle.split size) leaf path]
      unfold Reference.inclusionRoot
      cases replay : Attest.Merkle.inclusion (Reference.hash node) (index - Attest.Merkle.split size)
        (size - Attest.Merkle.split size) leaf path with
      | none => rfl
      | some found =>
        rcases found with ⟨child, rest⟩
        cases rest with
        | nil => rfl
        | cons sibling suffix => simp [seqIndex, seqDrop, seqSubrange, Reference.hash, Option.bind] <;> omega
  · have singleton : size ≤ 1 := by omega
    simp [singleton, branch]
termination_by size
decreasing_by all_goals omega

theorem link_consistency_roots (node : Reference.Digest → Reference.Digest → Reference.Digest)
    (earlier size : Nat) (known : Option Reference.Digest) (path : List Reference.Digest)
    (valid : 0 < earlier ∧ earlier ≤ size) :
    spec_consistency_roots node earlier size known path =
      Reference.consistencyRoots node earlier size known path := by
  unfold Reference.consistencyRoots
  rw [spec_consistency_roots.eq_def, Attest.Merkle.consistency.eq_def]
  by_cases same : earlier = size
  · have noBranch : ¬ (earlier < size ∧ 0 < earlier) := by omega
    simp only [ite_eq_left same, dite_eq_right noBranch]
    cases known <;> cases path <;> simp [seqIndex, seqDrop, seqSubrange] <;> omega
  · have branch : earlier < size ∧ 0 < earlier := by omega
    have sizeBound : 2 ≤ size := by omega
    simp only [ite_eq_right same, dite_eq_left branch]
    rw [split_width_eq size sizeBound]
    have bounds := split_bounds sizeBound
    have mid : ¬ ((Attest.Merkle.split size = 0 ∨ Attest.Merkle.split size ≥ size) ∨
        asNatural ((size : Int) - (Attest.Merkle.split size : Int)) ≥ size) := by
      rw [sub_nat _ _ (by omega : Attest.Merkle.split size ≤ size)]
      omega
    rw [ite_eq_right mid]
    by_cases left : earlier ≤ Attest.Merkle.split size
    · simp only [ite_eq_left left]
      rw [link_consistency_roots node earlier (Attest.Merkle.split size) known path (by omega)]
      unfold Reference.consistencyRoots
      cases replay : Attest.Merkle.consistency (Reference.hash node) earlier
        (Attest.Merkle.split size) known path with
      | none => rfl
      | some found =>
        rcases found with ⟨before, after, rest⟩
        cases rest with
        | nil => rfl
        | cons sibling suffix => simp [seqIndex, seqDrop, seqSubrange, Reference.hash, Option.bind] <;> omega
    · simp only [ite_eq_right left, sub_nat _ _ (by omega : Attest.Merkle.split size ≤ earlier),
        sub_nat _ _ (by omega : Attest.Merkle.split size ≤ size)]
      rw [link_consistency_roots node (earlier - Attest.Merkle.split size)
        (size - Attest.Merkle.split size) none path (by omega)]
      unfold Reference.consistencyRoots
      cases replay : Attest.Merkle.consistency (Reference.hash node) (earlier - Attest.Merkle.split size)
        (size - Attest.Merkle.split size) none path with
      | none => rfl
      | some found =>
        rcases found with ⟨before, after, rest⟩
        cases rest with
        | nil => rfl
        | cons sibling suffix => simp [seqIndex, seqDrop, seqSubrange, Reference.hash, Option.bind] <;> omega
termination_by size
decreasing_by all_goals omega

end Logkeeper.Generated.history_merkle
