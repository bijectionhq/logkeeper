import Logkeeper.Generated.Verus
import Logkeeper.Kernel.Holder

namespace Logkeeper.Generated.kernel_holder

open Logkeeper.Kernel

set_option autoImplicit false

private def voteAt {Payload : Type} (state : Holder.State Payload) (index : Nat)
    (keeper : KeeperId) : Bool := index < Holder.voteLength state keeper

/-- At the next position after a covered prefix, both voters of a move
    must cover that position for `chosen` to advance past it. -/
theorem link_holder_chosen {Payload : Type} (state : Holder.State Payload) (index : Nat)
    (outgoing incoming : Ensemble) (before after : List Nat)
    (position : index = state.inheritedCut + before.length)
    (suffix : (List.range state.issued.length).drop state.inheritedCut = before ++ index :: after)
    (covered : ∀ i ∈ before, Holder.covered state (Holder.voteLength state) i)
    (voting : voters state.genesis state.issued index = [outgoing, incoming]) :
    let voted := voteAt state index
    entry_has_majorities (Outcome.majority outgoing voted) (Outcome.majority incoming voted) ↔
      index < Holder.chosen state := by
  dsimp only
  rw [Holder.chosen, suffix, List.takeWhile_append_of_pos covered]
  have exactCoverage : Holder.covered state (Holder.voteLength state) index = true ↔
      entry_has_majorities (Outcome.majority outgoing (voteAt state index))
        (Outcome.majority incoming (voteAt state index)) := by
    have aligned : voteAt state index = (fun keeper => decide (index < Holder.voteLength state keeper)) := rfl
    simp [Holder.covered, voting, Outcome.quorate, entry_has_majorities, aligned]
  by_cases hasVote : Holder.covered state (Holder.voteLength state) index = true
  · rw [← exactCoverage]
    simp [hasVote]
    omega
  · rw [← exactCoverage]
    simp [hasVote]
    omega

private def acknowledgedLearner (lane : Holder.Lane) : Option Nat :=
  if lane.vote == some .ok then some lane.acked else none

theorem link_holder_barrier_ready {Payload : Type} (state : Holder.State Payload)
    (destination : Holder.Destination) :
    let lane := state.lanes destination.member.keeper
    barrier_ready (acknowledgedLearner lane) state.issued.length ↔
      Holder.barrierReady state destination = true := by
  dsimp only
  unfold Holder.barrierReady
  cases vote : ((state.lanes destination.member.keeper).vote == some Outcome.Vote.ok) <;>
    simp [barrier_ready, acknowledgedLearner, vote]

private def projectRefusal : Option Holder.Refusal → SubmitDecision
  | some (.tooLarge _) => .TooLarge
  | some (.conflict _) => .Conflict
  | some (.trimmed _) => .Trimmed
  | some (.full _) => .Full
  | _ => .Admit

/-- The append factors after the writer and argument checks, before any send.
    End is a separate arm with its own committed cut witness. -/
theorem link_holder_refusal {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]
    (state : Holder.State Payload) (first : Lsn) (batch : List Payload)
    (writer : state.ballot.tenure = .writer) (nonempty : batch.isEmpty = false)
    (positive : first ≠ 0) (bounded : first + batch.length - 1 < 2 ^ 64 - 1)
    (live : endSize (links state.issued) = none)
    (withinQuota : Holder.retainedBytes state ≤ state.genesis.params.quotaBytes) :
    let params := state.genesis.params
    let head := Holder.head state
    let overlap := min batch.length (head + 1 - first)
    let added := (batch.drop overlap).map PayloadSize.byteSize |>.sum
    let oversized := decide (batch.length > 4096) ||
      batch.any (fun payload => params.maxRecordBytes < PayloadSize.byteSize payload) ||
      decide (1 < batch.length ∧ params.maxBatchBytes < (batch.map PayloadSize.byteSize).sum)
    let conflict := decide (head + 1 < first ∨ (0 < overlap ∧ (first < state.firstOwnLsn ∨
      ((records state.issued).drop (first - 1)).take overlap ≠ batch.take overlap)))
    refusal oversized conflict (decide (first < state.floor)) (Holder.retainedBytes state) added
      params.quotaBytes = projectRefusal (Holder.refusal state first batch) := by
  dsimp only
  have lengthOk : ¬ 2 ^ 64 - 1 ≤ first + batch.length - 1 := Nat.not_le.mpr bounded
  let overlap := min batch.length (Holder.head state + 1 - first)
  let added := (List.map PayloadSize.byteSize (batch.drop overlap)).sum
  have fullEq : (0 < added ∧ (state.genesis.params.quotaBytes : Int) <
      (Holder.retainedBytes state : Int) + (added : Int)) ↔
      overlap < batch.length ∧ state.genesis.params.quotaBytes < Holder.retainedBytes state + added := by
    constructor
    · intro ⟨nonzero, tooMuch⟩
      refine ⟨?_, by omega⟩
      apply Nat.lt_of_not_ge
      intro h
      have empty := List.drop_eq_nil_of_le (as := batch) (h := h)
      have zero : added = 0 := by simp [added, empty]
      omega
    · intro ⟨_, tooMuch⟩
      exact ⟨by omega, by omega⟩
  by_cases count : 4096 < batch.length
  · simp [Holder.refusal, refusal, writer, nonempty, positive, lengthOk, count, projectRefusal]
  by_cases record : ∃ payload ∈ batch, state.genesis.params.maxRecordBytes < PayloadSize.byteSize payload
  · simp [Holder.refusal, refusal, writer, nonempty, positive, lengthOk, count, record, projectRefusal]
  by_cases total : 1 < batch.length ∧ state.genesis.params.maxBatchBytes < (batch.map PayloadSize.byteSize).sum
  · simp [Holder.refusal, refusal, writer, nonempty, positive, lengthOk, count, record, total, projectRefusal]
  by_cases trimmed : first < state.floor
  · simp [Holder.refusal, refusal, writer, nonempty, positive, lengthOk, count, record, total, trimmed, projectRefusal]
  by_cases conflict : Holder.head state + 1 < first ∨ (0 < overlap ∧ (first < state.firstOwnLsn ∨
    ((records state.issued).drop (first - 1)).take overlap ≠ batch.take overlap))
  · simp [Holder.refusal, refusal, writer, nonempty, positive, lengthOk, count, record, total, trimmed,
      conflict, overlap, projectRefusal]
  simp [Holder.refusal, refusal, writer, nonempty, positive, lengthOk, count, record, total, trimmed,
    conflict, live, projectRefusal, overlap]
  simp only [added, overlap, List.map_drop] at fullEq
  simp only [← fullEq]
  split <;> rfl

end Logkeeper.Generated.kernel_holder
