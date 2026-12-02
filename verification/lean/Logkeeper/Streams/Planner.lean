import Logkeeper.Streams.WAL

namespace Logkeeper.Streams

set_option warningAsError true

open Kernel Kernel.Durable

inductive Work (Payload : Type) where
  | request (stream : StreamId) (invocation : Invocation Payload) (now : Nat)
  | lose (stream : StreamId)

def Work.stream : Work Payload → StreamId
  | .request stream _ _ | .lose stream => stream

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

private def planWork (state : Plan.RoundState StreamId (Life Payload)) :
    Work Payload → Plan.RoundState StreamId (Life Payload) × Disk.Row StreamId (Invocation Payload)
  | .request stream invocation now =>
    let (next, decision) := Plan.decideNext guardedInvocation state ⟨stream, now, invocation⟩
    (next, (stream, .request (invocation.atIdle decision.idle)))
  | .lose stream =>
    ({state with images := Atomic.applyImages keeperInterpreter state.images (stream, .lose)}, (stream, .lose))

/-- The order of the shared round determines the idle sample in each row.
An earlier request affects a later request's sample only if it is on the same stream. -/
def planRound (state : Plan.RoundState StreamId (Life Payload)) :
    List (Work Payload) → Plan.RoundState StreamId (Life Payload) × List (Disk.Row StreamId (Invocation Payload))
  | [] => (state, [])
  | work :: rest =>
    let (next, row) := planWork state work
    let (ending, rows) := planRound next rest
    (ending, row :: rows)

private theorem planWork_other (state : Plan.RoundState StreamId (Life Payload)) (other : StreamId)
    (work : Work Payload) (distinct : other ≠ work.stream) :
    (planWork state work).1.images other = state.images other ∧
      (planWork state work).1.touched other = state.touched other := by
  cases work with
  | request stream invocation now =>
    change other ≠ stream at distinct
    simp [planWork, Plan.decideNext, Plan.noteActivity, distinct, Ne.symm distinct]
  | lose stream =>
    change other ≠ stream at distinct
    simp [planWork, Atomic.applyImages, Disk.applyRow, Ne.symm distinct]

theorem planRound_other (state : Plan.RoundState StreamId (Life Payload)) (other : StreamId)
    (work : List (Work Payload)) (outside : ∀ task ∈ work, other ≠ task.stream) :
    (planRound state work).1.images other = state.images other ∧
      (planRound state work).1.touched other = state.touched other := by
  induction work generalizing state with
  | nil => exact ⟨rfl, rfl⟩
  | cons first rest ih =>
    have head := planWork_other state other first (outside first List.mem_cons_self)
    have tail := ih (planWork state first).1 (fun task member => outside task (List.mem_cons_of_mem _ member))
    exact ⟨tail.1.trans head.1, tail.2.trans head.2⟩

private theorem planWork_touched_mono (state : Plan.RoundState StreamId (Life Payload))
    (work : Work Payload) (stream : StreamId) :
    state.touched stream ≤ (planWork state work).1.touched stream := by
  cases work with
  | lose => exact Nat.le_refl _
  | request =>
    unfold planWork Plan.decideNext Plan.noteActivity
    dsimp only
    split
    · exact Nat.le_max_right _ _
    · exact Nat.le_refl _

theorem planRound_touched_mono (state : Plan.RoundState StreamId (Life Payload))
    (work : List (Work Payload)) (stream : StreamId) :
    state.touched stream ≤ (planRound state work).1.touched stream := by
  induction work generalizing state with
  | nil => exact Nat.le_refl _
  | cons first rest ih => exact Nat.le_trans (planWork_touched_mono state first stream) (ih _)

/-- The volatile activity table belongs to the keeper's stream routes.
Its checkpoint and WAL contents are the engine's durable state. -/
structure SharedKeeper (Payload : Type) where
  wal : SharedWAL Payload
  touched : StreamId → Nat

def SharedKeeper.initial : SharedKeeper Payload :=
  ⟨.initial fun _ => .absent, fun _ => 0⟩

def SharedKeeper.plan (keeper : SharedKeeper Payload) (work : List (Work Payload)) :=
  planRound ⟨Disk.image keeperInterpreter keeper.wal.disk keeper.wal.disk.log.length, keeper.touched⟩ work

inductive KeeperEvent (Payload : Type) where
  | plan (work : List (Work Payload))
  | complete (completion : Engine.Completion)
  | recover (ending : Nat) (lost : List StreamId) (now : StreamId → Nat)
  | checkpoint (boundary : Nat)

def KeeperEvent.storage (event : KeeperEvent Payload) (keeper : SharedKeeper Payload) : WALEvent Payload :=
  match event with
  | .plan work => .plan (keeper.plan work).2
  | .complete completion => .complete completion
  | .recover ending lost _ => .restart ending lost
  | .checkpoint boundary => .checkpoint boundary

/-- The gate selects the durable actions from the shared row positions. -/
def KeeperEvent.schedule (event : KeeperEvent Payload) (before after : SharedKeeper Payload) :
    List (WALAction Payload) :=
  Atomic.schedule keeperInterpreter before.wal after.wal (event.storage before)

def KeeperEvent.touchedAfter (event : KeeperEvent Payload) (keeper : SharedKeeper Payload) : StreamId → Nat :=
  match event with
  | .plan work => (keeper.plan work).1.touched
  | .recover _ _ now => now
  | _ => keeper.touched

def KeeperEvent.BootClock (event : KeeperEvent Payload) (keeper : SharedKeeper Payload) : Prop :=
  match event with
  | .recover _ _ now => ∀ stream, keeper.touched stream ≤ now stream
  | _ => True

structure KeeperNext (before : SharedKeeper Payload) (event : KeeperEvent Payload)
    (after : SharedKeeper Payload) (effects : List (WALEffect Payload)) : Prop where
  storage : Engine.Next keeperInterpreter before.wal (event.storage before) after.wal effects
  touch : after.touched = event.touchedAfter before
  bootClock : event.BootClock before

theorem KeeperNext.touched_mono {before after : SharedKeeper Payload} {event : KeeperEvent Payload} {effects}
    (transition : KeeperNext before event after effects) (stream : StreamId) :
    before.touched stream ≤ after.touched stream := by
  rw [transition.touch]
  cases event with
  | plan work =>
    exact planRound_touched_mono
      ⟨Disk.image keeperInterpreter before.wal.disk before.wal.disk.log.length, before.touched⟩ work stream
  | recover => exact transition.bootClock stream
  | complete | checkpoint => exact Nat.le_refl _

theorem KeeperNext.plan_other_activity {before after : SharedKeeper Payload} {work : List (Work Payload)} {effects}
    (transition : KeeperNext before (.plan work) after effects) (stream : StreamId)
    (outside : ∀ task ∈ work, stream ≠ task.stream) : after.touched stream = before.touched stream := by
  rw [transition.touch]
  exact (planRound_other _ stream work outside).2

end Logkeeper.Streams
