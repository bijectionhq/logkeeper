import Logkeeper.Generated.Verus
import Logkeeper.Legacy.StreamProposer
import Logkeeper.Kernel.Observe
import Logkeeper.Liveness.Machine
import Logkeeper.Generated.Areas.stream_proposer.Projection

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

theorem link_observe_frontier (state : Observe.State) (target : Observe.Target)
    (sample : Observe.Sample) (eligible : Observe.eligible target.ballot sample = true)
    (positive : 0 < sample.floor) (retained : sample.floor ≤ (Observe.view state.known none sample).head + 1)
    (published : sample.cut ≤ sample.len) :
    covers_frontier target.cut target.floor sample.cut sample.floor ↔
      Observe.confirmable state target sample = true := by
  change _ ↔ (Observe.eligible target.ballot sample &&
    (decide (0 < sample.floor) && decide (sample.floor ≤ (Observe.view state.known none sample).head + 1) &&
      decide (sample.cut ≤ sample.len)) && decide (target.cut ≤ sample.cut) &&
    decide (target.floor ≤ sample.floor)) = true
  simp [covers_frontier, eligible, positive, retained, published]

private theorem best_present {Item : Type} (less : Item → Item → Bool)
    {items : List Item} (present : items ≠ []) : (Outcome.bestBy less items).isSome = true := by
  cases items with
  | nil => contradiction
  | cons item rest =>
    cases restBest : Outcome.bestBy less rest <;> simp [Outcome.bestBy, restBest]
    split <;> rfl

/-- Every named ensemble is sampled. The selected committed ensemble must
    publish both the cut and floor of the confirming sample. -/
theorem link_observe_result (state : Observe.State) (caller : Option Ballot)
    (target : Observe.Target) (known : Ensemble) (named : List Ensemble)
    (groups : Observe.required state = known :: named)
    (mode : state.mode = .linearizable caller) (phase : state.phase = .confirming target) :
    let voted := fun keeper => (Observe.samples state keeper).isSome
    result (Outcome.majority known voted) (named.all (fun e => Outcome.majority e voted))
      true true (!(confirmingCopies state target).isEmpty) ↔ (Observe.result state).isSome = true := by
  dsimp only
  simp only [Observe.result, mode, phase]
  let voted := fun keeper => (Observe.samples state keeper).isSome
  let compare := fun (previous next : KeeperId × Observe.Sample) =>
    decide (previous.2.floor < next.2.floor) ||
      (previous.2.floor == next.2.floor && decide (previous.2.cut < next.2.cut))
  let copies := confirmingCopies state target
  change result (Outcome.majority known voted) (named.all (fun e => Outcome.majority e voted))
      true true (!copies.isEmpty) ↔
    (if !Outcome.quorate (Observe.required state) voted then none else do
      let (keeper, sample) ← Outcome.bestBy compare copies
      some (keeper, Observe.view state.known caller sample)).isSome = true
  rw [groups]
  have reflected : Outcome.quorate (known :: named) voted =
      (Outcome.majority known voted && named.all fun e => Outcome.majority e voted) := by
    simp [Outcome.quorate]
  rw [reflected]
  by_cases enough : Outcome.majority known voted = true ∧ named.all (fun e => Outcome.majority e voted) = true
  · by_cases present : copies = []
    · simp [result, enough.1, enough.2, present, Outcome.bestBy]
    · have nonempty := best_present compare present
      cases chosen : Outcome.bestBy compare copies with
      | none => simp [chosen] at nonempty
      | some observed => simp [result, enough.1, enough.2, present]
  · have blocked : (Outcome.majority known voted && named.all (fun e => Outcome.majority e voted)) = false := by
      cases both : (Outcome.majority known voted && named.all (fun e => Outcome.majority e voted)) with
      | false => rfl
      | true =>
        exfalso
        apply enough
        simpa only [Bool.and_eq_true] using both
    simp only [blocked, result, Bool.not_false, ite_true, Option.isSome_none, Bool.false_eq_true,
      not_true_eq_false, false_or, true_and]
    exact iff_false_intro (fun ready => enough ready.1)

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
