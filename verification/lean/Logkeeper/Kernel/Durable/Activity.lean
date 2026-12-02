import Logkeeper.Kernel.Durable.Atomic
import Logkeeper.Kernel.Durable.Keeper

namespace Logkeeper.Kernel.Durable

set_option warningAsError true

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

abbrev KeeperEngine (Payload : Type) := Engine.State Member (Life Payload) (Invocation Payload) (KReply Payload)
abbrev KeeperEffect (Payload : Type) := Engine.Effect Member (Invocation Payload) (KReply Payload)
abbrev KeeperWalRow (Payload : Type) := Disk.Row Member (Invocation Payload)

/-- The clock sample is supplied by the shell. A loss decision consumes no request sample. -/
inductive RoundWork (Payload : Type) where
  | request (invocation : Invocation Payload) (now : Nat)
  | lose (member : Member)

def planKeeperWork (state : Plan.RoundState Member (Life Payload)) : RoundWork Payload →
    Plan.RoundState Member (Life Payload) × KeeperWalRow Payload
  | .request invocation now =>
    let work : Plan.Work Member (Invocation Payload) := ⟨invocation.context.member, now, invocation⟩
    let (next, decision) := Plan.decideNext guardedInvocation state work
    (next, (work.stream, .request (invocation.atIdle decision.idle)))
  | .lose member =>
    ({state with images := Atomic.applyImages keeperInterpreter state.images (member, .lose)}, (member, .lose))

/-- Each row carries the context sampled by the same step that updated the
    speculative image and activity table for the next request in the round. -/
def planKeeperRound (state : Plan.RoundState Member (Life Payload)) : List (RoundWork Payload) →
    Plan.RoundState Member (Life Payload) × List (KeeperWalRow Payload)
  | [] => (state, [])
  | work :: rest =>
    let (next, row) := planKeeperWork state work
    let (ending, rows) := planKeeperRound next rest
    (ending, row :: rows)

private theorem planKeeperWork_replays (state : Plan.RoundState Member (Life Payload)) (work : RoundWork Payload) :
    (planKeeperWork state work).1.images =
      Atomic.applyImages keeperInterpreter state.images (planKeeperWork state work).2 := by
  cases work with
  | lose => rfl
  | request invocation now =>
    funext member
    by_cases same : member = invocation.context.member
    · subst member
      simp only [planKeeperWork, Plan.decideNext, Atomic.applyImages, Disk.applyRow, ite_true,
        Disk.applyLife, invocation_replays_with_sample]
    · simp [planKeeperWork, Plan.decideNext, Atomic.applyImages, Disk.applyRow, same, Ne.symm same]

/-- The activity-aware planner and storage replay agree on the image. -/
theorem planKeeperRound_replays (state : Plan.RoundState Member (Life Payload)) (work : List (RoundWork Payload)) :
    (planKeeperRound state work).1.images =
      Atomic.replayImages keeperInterpreter state.images (planKeeperRound state work).2 := by
  induction work generalizing state with
  | nil => rfl
  | cons first rest ih =>
    change (planKeeperRound (planKeeperWork state first).1 rest).1.images =
      Atomic.replayImages keeperInterpreter state.images
        ((planKeeperWork state first).2 :: (planKeeperRound (planKeeperWork state first).1 rest).2)
    rw [ih, planKeeperWork_replays]
    rfl

private theorem planKeeperWork_touched_mono (state : Plan.RoundState Member (Life Payload))
    (work : RoundWork Payload) (member : Member) :
    state.touched member ≤ (planKeeperWork state work).1.touched member := by
  cases work with
  | lose => exact Nat.le_refl _
  | request invocation now =>
    unfold planKeeperWork Plan.decideNext Plan.noteActivity
    dsimp only
    split
    · exact Nat.le_max_right _ _
    · exact Nat.le_refl _

theorem planKeeperRound_touched_mono (state : Plan.RoundState Member (Life Payload))
    (work : List (RoundWork Payload)) (member : Member) :
    state.touched member ≤ (planKeeperRound state work).1.touched member := by
  induction work generalizing state with
  | nil => exact Nat.le_refl _
  | cons first rest ih => exact Nat.le_trans (planKeeperWork_touched_mono state first member) (ih _)

theorem planKeeperRound_append (state : Plan.RoundState Member (Life Payload))
    (first rest : List (RoundWork Payload)) :
    planKeeperRound state (first ++ rest) =
      let (middle, rows) := planKeeperRound state first
      let (ending, later) := planKeeperRound middle rest
      (ending, rows ++ later) := by
  induction first generalizing state with
  | nil => simp [planKeeperRound]
  | cons work earlier ih => simp [planKeeperRound, ih]

/-- The next row samples the activity table produced by its preceding work,
    including earlier requests whose replies are still held by the gate. -/
theorem keeper_guard_sees_prior_activity (state : Plan.RoundState Member (Life Payload))
    (earlier : List (RoundWork Payload)) (invocation : Invocation Payload) (now : Nat) :
    (planKeeperRound state (earlier ++ [.request invocation now])).2 =
      (planKeeperRound state earlier).2 ++
        [(invocation.context.member, .request (invocation.atIdle
          (now - (planKeeperRound state earlier).1.touched invocation.context.member)))] := by
  rw [planKeeperRound_append]
  rfl

/-- The volatile table is beside the engine. Checkpoints still contain only the durable image. -/
structure KeeperState (Payload : Type) where
  engine : KeeperEngine Payload
  touched : Member → Nat

def KeeperState.plan (s : KeeperState Payload) (work : List (RoundWork Payload)) :
    Plan.RoundState Member (Life Payload) × List (KeeperWalRow Payload) :=
  planKeeperRound ⟨Disk.image keeperInterpreter s.engine.disk s.engine.disk.log.length, s.touched⟩ work

inductive KeeperEvent (Payload : Type) where
  | plan (work : List (RoundWork Payload))
  | complete (completion : Engine.Completion)
  | recover (ending : Nat) (lost : List Member) (now : Member → Nat)
  | checkpoint (boundary : Nat)

def KeeperEvent.storage (event : KeeperEvent Payload) (s : KeeperState Payload) :
    Engine.Event Member (Invocation Payload) :=
  match event with
  | .plan work => .plan (s.plan work).2
  | .complete completion => .complete completion
  | .recover ending lost _ => .restart ending lost
  | .checkpoint boundary => .checkpoint boundary

def KeeperEvent.touchedAfter (event : KeeperEvent Payload) (s : KeeperState Payload) : Member → Nat :=
  match event with
  | .plan work => (s.plan work).1.touched
  | .recover _ _ now => now
  | _ => s.touched

def KeeperEvent.BootClock (event : KeeperEvent Payload) (touched : Member → Nat) : Prop :=
  match event with
  | .recover _ _ now => ∀ member, touched member ≤ now member
  | _ => True

/-- Each concrete step couples the gate and disk to the shell's activity table.
    A-mono supplies the local clock bound when recovery resets that table. -/
structure KeeperNext (before : KeeperState Payload) (event : KeeperEvent Payload)
    (after : KeeperState Payload) (effects : List (KeeperEffect Payload)) : Prop where
  storage : Engine.Next keeperInterpreter before.engine (event.storage before) after.engine effects
  touch : after.touched = event.touchedAfter before
  bootClock : event.BootClock before.touched
theorem KeeperNext.touched_mono {before after : KeeperState Payload} {event : KeeperEvent Payload} {effects}
    (next : KeeperNext before event after effects) (member : Member) : before.touched member ≤ after.touched member := by
  rw [next.touch]
  cases event with
  | plan work =>
    exact planKeeperRound_touched_mono
      ⟨Disk.image keeperInterpreter before.engine.disk before.engine.disk.log.length, before.touched⟩ work member
  | recover => exact next.bootClock member
  | complete | checkpoint => exact Nat.le_refl _

theorem KeeperNext.plan_starts_at_published {before after : KeeperState Payload}
    {work : List (RoundWork Payload)} {effects} (next : KeeperNext before (.plan work) after effects) :
    before.engine.gate.published = before.engine.disk.log.length := by
  have starts {s t : KeeperEngine Payload} {rows effects}
      (step : Engine.Next keeperInterpreter s (.plan rows) t effects) : s.gate.published = s.disk.log.length := by
    cases step with
    | plan _ _ written stable => exact stable.symm.trans written
  exact starts next.storage

end Logkeeper.Kernel.Durable
