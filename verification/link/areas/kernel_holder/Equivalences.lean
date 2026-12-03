import Logkeeper.Generated.Verus
import Logkeeper.Kernel.Holder
import Logkeeper.Generated.Areas.kernel_holder.Projection

namespace Logkeeper.Generated.kernel_holder

open Logkeeper.Kernel

set_option autoImplicit false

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
