import Logkeeper.Generated.Verus
import Logkeeper.Legacy.StreamProposer
import Logkeeper.Kernel.Observe
import Logkeeper.Liveness.Machine

set_option warningAsError true
set_option autoImplicit false
set_option linter.unusedSimpArgs false

namespace Logkeeper.Generated

open Logkeeper.Legacy

namespace stream_proposer

theorem link_matches_ticket (issued received : Nat) :
    matches_ticket issued received ↔ StreamProposer.MatchesTicket issued received := by
  rfl

theorem link_next_ticket (previous : Nat) (width : previous < 2^64) :
    next_ticket previous = StreamProposer.NextTicket previous := by
  by_cases terminal : previous = 2^64 - 1
  · simp [next_ticket, StreamProposer.NextTicket, terminal]
  · have within : previous + 1 < 2^64 := by omega
    simp only [next_ticket, StreamProposer.NextTicket]
    change (if previous = 2^64 - 1 then none else some (clipUnsigned 64 ((previous : Int) + 1))) = _
    have castAdd : (previous : Int) + 1 = ((previous + 1 : Nat) : Int) := by omega
    rw [ite_eq_right terminal, ite_eq_right terminal, castAdd, clipUnsigned_nat 64 _ within]

end stream_proposer

end Logkeeper.Generated

namespace Logkeeper.Generated.stream_proposer

open Logkeeper.Kernel
open Logkeeper.Liveness

set_option autoImplicit false

private def confirmingVote (state : Observe.State) (ballot : Option Ballot) (target : Nat)
    (keeper : KeeperId) : Bool :=
  (Observe.samples state keeper).any (Observe.confirmable state ballot target)

private theorem best_present {Item : Type} (less : Item → Item → Bool)
    {items : List Item} (present : items ≠ []) : (Outcome.bestBy less items).isSome = true := by
  cases items with
  | nil => contradiction
  | cons item rest =>
    cases restBest : Outcome.bestBy less rest <;> simp [Outcome.bestBy, restBest]
    split <;> rfl

/-- The confirming arm needs the known quorum and every discovered quorum,
    counting only samples that cover the pinned target under its ballot. -/
theorem link_observe_result (state : Observe.State) (caller ballot : Option Ballot) (target : Nat)
    (known : Ensemble) (named : List Ensemble)
    (groups : Observe.required state = known :: named)
    (mode : state.mode = .linearizable caller) (phase : state.phase = .confirming ballot target)
    (contacted : ∀ keeper ∈ Outcome.keepers known, confirmingVote state ballot target keeper →
      keeper ∈ state.contacted) :
    let voted := confirmingVote state ballot target
    result (Outcome.majority known voted) (named.all (fun e => Outcome.majority e voted)) true true true ↔
      (Observe.result state).isSome = true := by
  dsimp only
  simp only [Observe.result, mode, phase]
  let select := Observe.confirmable state ballot target
  let copies := state.contacted.filterMap fun keeper => do
    let sample ← Observe.samples state keeper
    if select sample then some (keeper, sample) else none
  let compare := fun (previous next : KeeperId × Observe.Sample) => decide (previous.2.cut < next.2.cut)
  change result (Outcome.majority known (confirmingVote state ballot target))
      (named.all fun e => Outcome.majority e (confirmingVote state ballot target)) true true true ↔
    (if !Outcome.quorate (Observe.required state) (confirmingVote state ballot target) then none else do
      let (keeper, sample) ← Outcome.bestBy compare copies
      some (keeper, Observe.view state.known caller sample)).isSome = true
  rw [groups]
  have reflected : Outcome.quorate (known :: named) (confirmingVote state ballot target) =
      (Outcome.majority known (confirmingVote state ballot target) &&
       named.all fun e => Outcome.majority e (confirmingVote state ballot target)) := by
    simp [Outcome.quorate]
  rw [reflected]
  by_cases enough : Outcome.majority known (confirmingVote state ballot target) = true ∧
      named.all (fun e => Outcome.majority e (confirmingVote state ballot target)) = true
  · have counts : Majority (Outcome.keepers known) (confirmingVote state ballot target) :=
      of_decide_eq_true enough.1
    have positive : 0 < (Outcome.keepers known).countP (confirmingVote state ballot target) := by
      unfold Majority Logkeeper.Kernel.majority at counts
      omega
    obtain ⟨keeper, member, votes⟩ := List.countP_pos_iff.mp positive
    have called := contacted keeper member votes
    cases receipt : Observe.samples state keeper with
    | none => simp [confirmingVote, receipt] at votes
    | some sample =>
      have qualifies : select sample = true := by
        simpa [confirmingVote, receipt, select] using votes
      have selected : (keeper, sample) ∈ copies := by
        exact List.mem_filterMap.mpr ⟨keeper, called, by simp [receipt, qualifies]⟩
      have existsCopy : copies ≠ [] := by
        intro empty
        simp [empty] at selected
      have nonempty := best_present compare existsCopy
      cases chosen : Outcome.bestBy compare copies with
      | none => simp [chosen] at nonempty
      | some observed => simp [result, enough.1, enough.2]
  · have blocked : (Outcome.majority known (confirmingVote state ballot target) &&
        named.all (fun e => Outcome.majority e (confirmingVote state ballot target))) = false := by
      cases both : (Outcome.majority known (confirmingVote state ballot target) &&
          named.all (fun e => Outcome.majority e (confirmingVote state ballot target))) with
      | false => rfl
      | true =>
        exfalso
        apply enough
        simpa only [Bool.and_eq_true] using both
    simp only [blocked, result, Bool.not_false, ite_true, Option.isSome_none, Bool.false_eq_true,
      not_true_eq_false, false_or, and_true]
    exact iff_false_intro enough

private def ticketCount (measure : Nat × (Nat × Nat)) : Nat := measure.2.2

/-- Each publication retry spends one ticket in the current work batch. -/
theorem link_ticket_measure (remaining : Nat) (bounded : remaining < 2 ^ 32) :
    spend_retry remaining =
      if ticketCount (Machine.μ [[remaining]]) = 0 then none
      else some (ticketCount (Machine.μ (Work.spend [[remaining]]))) := by
  cases remaining with
  | zero => rfl
  | succ previous =>
    have within : previous < 2 ^ 32 := by omega
    simp [spend_retry, ticketCount, Machine.μ, Work.μ, Work.spend, clipUnsigned_nat 32 previous within]

end Logkeeper.Generated.stream_proposer
