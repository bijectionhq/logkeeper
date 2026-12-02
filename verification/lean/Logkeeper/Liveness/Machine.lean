import Logkeeper.Kernel.Seal
import Logkeeper.Kernel.Holder
import Logkeeper.Kernel.Observe

namespace Logkeeper.Liveness

open Kernel

/-- Each phase owns a finite list of batches, and each batch owns a finite
list of ticket or timer events. A new named-ensemble pass or transfer chunk
uses a batch already reserved for this invocation. -/
abbrev Work := List (List Nat)

def Work.μ (work : Work) : Nat × (Nat × Nat) :=
  let current := work.headD []
  (work.length, current.length, current.headD 0)

namespace Machine

abbrev μ := Work.μ

end Machine

def Work.cost (work : Work) : Nat :=
  (work.map fun phase => (phase.map (· + 1)).sum + 1).sum

def Work.spend : Work → Work
  | [] => []
  | [] :: phases => phases
  | (0 :: batches) :: phases => batches :: phases
  | ((tickets + 1) :: batches) :: phases => (tickets :: batches) :: phases

abbrev Earlier := Prod.Lex Nat.lt (Prod.Lex Nat.lt Nat.lt)

theorem Work.spend_decreases {work : Work} (pending : work ≠ []) :
    Earlier work.spend.μ work.μ := by
  cases work with
  | nil => contradiction
  | cons phase phases =>
    cases phase with
    | nil =>
      apply Prod.Lex.left
      simp [Work.spend]
    | cons tickets batches =>
      cases tickets with
      | zero =>
        apply Prod.Lex.right
        apply Prod.Lex.left
        simp [Work.spend]
      | succ tickets =>
        apply Prod.Lex.right
        apply Prod.Lex.right
        simp [Work.spend]

theorem Work.spend_cost {work : Work} (pending : work ≠ []) :
    work.spend.cost + 1 ≤ work.cost := by
  cases work with
  | nil => contradiction
  | cons phase phases =>
    cases phase with
    | nil => simp [Work.spend, Work.cost]; omega
    | cons tickets batches =>
      cases tickets <;> simp [Work.spend, Work.cost] <;> omega

/-- One driver invocation owns its budget. Returning or exhausting that
budget ends this call, including an individual call on a long-lived Holder. -/
structure Driver (Machine : Type) where
  machine : Machine
  work : Work

inductive Dispatch (Machine Effect : Type) where
  | exhausted
  | advanced (next : Driver Machine) (effects : List Effect)

def Driver.advance {Machine Event Effect : Type}
    (machineAdvance : Machine → Event → Machine × List Effect)
    (driver : Driver Machine) (event : Event) : Dispatch Machine Effect :=
  if driver.work.isEmpty then .exhausted
  else
    let (machine, effects) := machineAdvance driver.machine event
    .advanced ⟨machine, driver.work.spend⟩ effects

/-- These are the W6 transitions, driven with a finite budget per invocation.
Even an expiry, a duplicate, or a stale event consumes the reserved work. -/
def sealAdvance {Payload : Type} [DecidableEq Payload] :=
  @Driver.advance (Seal.State Payload) (Seal.Event Payload) (Seal.Effect Payload) Seal.advance

def observeAdvance {Payload : Type} :=
  @Driver.advance Observe.State (Observe.Event Payload) (Observe.Effect Payload) Observe.advance

def holderAdvance {Payload : Type} [DecidableEq Payload] [PayloadSize Payload] :=
  @Driver.advance (Holder.State Payload) (Holder.Event Payload) (Holder.Effect Payload) Holder.advance

theorem dispatch_step {Machine Event Effect : Type}
    {machineAdvance : Machine → Event → Machine × List Effect}
    {driver next : Driver Machine} {event : Event} {effects : List Effect}
    (stepped : driver.advance machineAdvance event = .advanced next effects) :
    machineAdvance driver.machine event = (next.machine, effects) ∧
      Earlier next.work.μ driver.work.μ ∧ next.work.cost + 1 ≤ driver.work.cost := by
  unfold Driver.advance at stepped
  split at stepped
  · contradiction
  · rename_i pending
    have nonempty : driver.work ≠ [] := by simpa using pending
    cases actual : machineAdvance driver.machine event with
    | mk machine emitted =>
      simp only [actual, Dispatch.advanced.injEq] at stepped
      obtain ⟨rfl, rfl⟩ := stepped
      exact ⟨rfl, Work.spend_decreases nonempty, Work.spend_cost nonempty⟩

/-- LV1. Each dispatched event strictly decreases the call's lexicographic
measure. The total work also bounds the length of any sequence of advances,
independently of whether a kernel result occurs earlier. -/
theorem machine_terminates {Machine Event Effect : Type}
    (machineAdvance : Machine → Event → Machine × List Effect)
    (states : Nat → Driver Machine) (count : Nat)
    (run : ∀ i < count, ∃ event effects,
      (states i).advance machineAdvance event = .advanced (states (i + 1)) effects) :
    (states count).work.cost + count ≤ (states 0).work.cost := by
  induction count with
  | zero => simp
  | succ i ih =>
    obtain ⟨event, effects, stepped⟩ := run i (Nat.lt_succ_self _)
    have thisStep := (dispatch_step stepped).2.2
    have earlier := ih (fun j hj => run j (by omega))
    omega

def SealCompleted {Payload : Type} (effects : List (Seal.Effect Payload)) : Prop :=
  ∃ holder head floor ensemble ended,
    .complete (.sealed holder head floor ensemble ended) ∈ effects

def MoveCompleted {Payload : Type} (effects : List (Holder.Effect Payload)) : Prop :=
  ∃ head, .moveDone (.ok head) ∈ effects

def ObserveCompleted {Payload : Type} (effects : List (Observe.Effect Payload))
    (view : Observe.View) : Prop :=
  ∃ source, .complete (.ok source view) ∈ effects



/-- The successful Seal round is enabled exactly once the installed seed is
published. The final machine advance reports that seed and its record head. -/
theorem finish_seal {Payload : Type} [DecidableEq Payload]
    {state : Seal.State Payload} {holder : Holder.State Payload}
    (installing : state.phase = .installing holder)
    (published : holder.issued.length ≤ Holder.published holder) :
    SealCompleted (Seal.advance state (.finish : Seal.Event Payload)).2 := by
  refine ⟨holder, Holder.head holder, holder.floor, Holder.governing holder,
    endSize (links holder.issued), ?_⟩
  simp [Seal.advance, Seal.phaseNext, installing, published]

/-- At the barrier the holder issues just the move link, under the ballot it
already holds. This transition has no network send and opens no ballot. -/
theorem issue_move_under_holder {Payload : Type} {state : Holder.State Payload}
    {destination : Holder.Destination} (holding : state.moving = .holding destination)
    (learnerCaughtUp : Holder.barrierReady state destination = true)
    (valid : Holder.moveAdmissible state destination = true) (opened : state.closed = false) :
    let next := Holder.issueMove state
    next.1.ballot = state.ballot ∧
      next.1.issued = state.issued ++ [.link (destination.link state.ballot.epoch (Holder.head state))] ∧
      next.2 = [] := by
  simp [Holder.issueMove, holding, learnerCaughtUp, valid, opened]



/-- An operation runs on the same long-lived holder. A per-operation budget
exhaustion can be returned separately without closing the holder. -/
def resolvesAppend {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]
    (state : Holder.State Payload) (ticket : Holder.Ticket) (last : Lsn) : Prop :=
  Holder.Effect.resolve ticket (.ok last) ∈ (Holder.advance state (.finish ticket)).2

def resolvesMove {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]
    (state : Holder.State Payload) : Prop :=
  MoveCompleted (Holder.advance state .finishMove).2

def resolvesTrim {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]
    (state : Holder.State Payload) (through : Lsn) (replies : List (KeeperId × Lsn)) : Prop :=
  max state.floor (through + 1) ≤ (Holder.advance state (.trimmed through replies)).1.floor

def resolvesHead {Payload : Type} (state : Observe.State) (view : Observe.View) : Prop :=
  ObserveCompleted (Observe.advance state (.evaluate : Observe.Event Payload)).2 view

inductive WriterOperation (Payload : Type) where
  | append (holder : Nat → Holder.State Payload) (ticket : Holder.Ticket) (last : Lsn)
  | trim (holder : Nat → Holder.State Payload) (through : Lsn) (replies : Nat → List (KeeperId × Lsn))
  | head (observer : Nat → Observe.State) (caller : Option Ballot) (view : Observe.View)

def WriterOperation.completed {Payload : Type} [DecidableEq Payload] [PayloadSize Payload] :
    WriterOperation Payload → Nat → Prop
  | .append holder ticket last, t => resolvesAppend (holder t) ticket last
  | .trim holder through replies, t => resolvesTrim (holder t) through (replies t)
  | .head observer caller view, t =>
    (observer t).mode = .linearizable caller ∧ resolvesHead (Payload := Payload) (observer t) view

end Logkeeper.Liveness
