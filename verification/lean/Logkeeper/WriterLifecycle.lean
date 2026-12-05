import Std

namespace Logkeeper.WriterLifecycle

inductive Cas where
  | won | lost | ambiguous
  deriving DecidableEq

inductive Refusal where
  | fenced | expired | unreachable | notWriter
  deriving DecidableEq

inductive Lifecycle (Keys : Type) where
  | live (keys : Keys)
  | degraded (keys : Keys)
  | broken (refusal : Refusal) (keys : Keys)
  | released

structure Core (Keys : Type) where
  lifecycle : Lifecycle Keys
  stopRequested : Bool

/-- In seal_attempt, a prepared writer reaches Log::install through
after_cas.install and law::installs. WriterCore::start creates the tasks
with a live state and a fresh cancellation token. -/
def start (prepared : Option Keys) (cas : Cas) : Option (Core Keys) :=
  match prepared, cas with
  | some keys, .won => some ⟨.live keys, false⟩
  | _, _ => none

theorem start_requires_own_won_cas {prepared : Option Keys} {result : Cas} {core : Core Keys}
    (started : start prepared result = some core) :
    result = .won ∧ ∃ keys, prepared = some keys ∧ core = ⟨.live keys, false⟩ := by
  cases prepared with
  | none => simp [start] at started
  | some keys =>
    cases result with
    | won => exact ⟨rfl, keys, rfl, (Option.some.inj started).symm⟩
    | lost => simp [start] at started
    | ambiguous => simp [start] at started

def Lifecycle.keys : Lifecycle Keys → Option Keys
  | .live keys | .degraded keys | .broken _ keys => some keys
  | .released => none

def breakWith (state : Lifecycle Keys) (why : Refusal) : Lifecycle Keys :=
  match state with
  | .live keys | .degraded keys => .broken why keys
  | .broken old keys => if why = .fenced then .broken why keys else .broken old keys
  | .released => .released

def degrade (state : Lifecycle Keys) : Lifecycle Keys :=
  match state with
  | .live keys => .degraded keys
  | _ => state

theorem break_with_preserves_keys (state : Lifecycle Keys) (why : Refusal) :
    (breakWith state why).keys = state.keys := by
  by_cases fenced : why = .fenced <;> cases state <;> simp [breakWith, Lifecycle.keys, fenced]

theorem degrade_preserves_keys (state : Lifecycle Keys) : (degrade state).keys = state.keys := by
  cases state <;> rfl

/-- The append gate once preflight has reached the state lock. The position
and payload checks can still refuse a Live writer before it enqueues. -/
def appendGate (state : Lifecycle Keys) (rollDue : Bool) : Except Refusal Keys :=
  match state with
  | .broken why _ => .error why
  | .released => .error .notWriter
  | .degraded _ => if rollDue then .error .expired else .error .unreachable
  | .live keys => if rollDue then .error .expired else .ok keys

theorem only_live_writer_can_enqueue {state : Lifecycle Keys} {rollDue : Bool} {keys : Keys}
    (passed : appendGate state rollDue = .ok keys) : state = .live keys ∧ rollDue = false := by
  cases state with
  | live original =>
    cases rollDue
    · have eq : original = keys := Except.ok.inj passed
      exact ⟨by rw [eq], rfl⟩
    · simp [appendGate] at passed
  | degraded _ => cases rollDue <;> simp [appendGate] at passed
  | broken _ _ => simp [appendGate] at passed
  | released => simp [appendGate] at passed

theorem live_without_roll_passes_gate (keys : Keys) : appendGate (.live keys) false = .ok keys := rfl

theorem broken_keeps_evidence_and_refusal (keys : Keys) (why : Refusal) (rollDue : Bool) :
    (Lifecycle.broken why keys).keys = some keys ∧
      appendGate (.broken why keys) rollDue = .error why := ⟨rfl, rfl⟩

/-- A beacon may take the signer only under the lock, while Live or Degraded.
The due flag and segment lifetime decide whether it actually queues a beacon. -/
def beaconGate (state : Lifecycle Keys) (expired due : Bool) : Option Keys :=
  match state with
  | .live keys | .degraded keys => if !expired && due then some keys else none
  | _ => none

theorem degraded_can_beacon (keys : Keys) :
    beaconGate (.degraded keys) false true = some keys ∧
      appendGate (.degraded keys) false = .error .unreachable := ⟨rfl, rfl⟩

inductive Reply where
  | unchanged | degrade | breakWith (why : Refusal)

def onReply (state : Lifecycle Keys) (reply : Reply) : Lifecycle Keys :=
  match reply with
  | .unchanged => state
  | .degrade => degrade state
  | .breakWith why => breakWith state why

theorem reply_preserves_evidence (state : Lifecycle Keys) (reply : Reply) :
    (onReply state reply).keys = state.keys := by
  cases reply with
  | unchanged => rfl
  | degrade => exact degrade_preserves_keys state
  | breakWith why => exact break_with_preserves_keys state why

private theorem fenced_step (keys : Keys) (reply : Reply) :
    onReply (.broken .fenced keys) reply = .broken .fenced keys := by
  cases reply with
  | unchanged => rfl
  | degrade => rfl
  | breakWith why => by_cases same : why = .fenced <;> simp [onReply, breakWith, same]

theorem fenced_survives_late_replies (keys : Keys) (replies : List Reply) :
    replies.foldl onReply (.broken .fenced keys) = .broken .fenced keys := by
  induction replies with
  | nil => rfl
  | cons reply suffix ih => simpa [List.foldl, fenced_step] using ih

theorem expiration_cannot_override_fenced (keys : Keys) :
    appendGate (onReply (.broken .fenced keys) (.breakWith .expired)) true = .error .fenced := by
  simp [fenced_step, appendGate]

/-- Drop cancels the shared token, replaces the lifecycle, then releases the
local slot. A lane can still complete an in-flight call. Late reply handlers
use the lifecycle transitions after acquiring the state lock. -/
def release (_core : Core Keys) : Core Keys := ⟨.released, true⟩

theorem release_cancels_and_discards_keys (core : Core Keys) :
    (release core).stopRequested = true ∧ (release core).lifecycle.keys = none := ⟨rfl, rfl⟩

private theorem released_step (reply : Reply) :
    onReply (.released : Lifecycle Keys) reply = .released := by
  cases reply <;> rfl

private def applyCoreReply (core : Core Keys) (reply : Reply) : Core Keys :=
  { core with lifecycle := onReply core.lifecycle reply }

theorem released_absorbs_late_replies (core : Core Keys) (replies : List Reply) :
    replies.foldl applyCoreReply (release core) = release core := by
  induction replies with
  | nil => rfl
  | cons reply suffix ih => simpa [List.foldl, applyCoreReply, release, released_step] using ih

theorem released_cannot_sign_or_enqueue (core : Core Keys) (expired due rollDue : Bool) :
    beaconGate (release core).lifecycle expired due = none ∧
      appendGate (release core).lifecycle rollDue = .error .notWriter := ⟨rfl, rfl⟩

abbrev Capability := Nat

inductive SealReport where
  | hot (newWriter : Capability)
  | settled
  | endedRefusal
  | otherRefusal

inductive ResealPath where
  | readFailed | ended | moved
  | current (sent : Bool) (outcome : SealReport)

inductive Disposition where
  | replacement (writer : Capability)
  | refused (retained : Option Capability)

/-- Log::reseal_segment classifies the head read and the attempt's sticky
sent flag. WriterHandle::reseal returns the input handle in Retain. -/
def reseal (old : Capability) (path : ResealPath) : Disposition :=
  match path with
  | .readFailed | .moved => .refused (some old)
  | .ended | .current _ .endedRefusal | .current _ .settled => .refused none
  | .current _ (.hot newWriter) => .replacement newWriter
  | .current sent .otherRefusal => if sent then .refused none else .refused (some old)

def permitsRetain : ResealPath → Prop
  | .readFailed | .moved | .current false .otherRefusal => True
  | _ => False

theorem reseal_returns_original_exactly_on_permitted_refusal
    (old returned : Capability) (path : ResealPath) :
    reseal old path = .refused (some returned) ↔ returned = old ∧ permitsRetain path := by
  cases path with
  | readFailed => simp [reseal, permitsRetain, eq_comm]
  | ended => simp [reseal, permitsRetain]
  | moved => simp [reseal, permitsRetain, eq_comm]
  | current sent outcome =>
    cases outcome <;> cases sent <;> simp [reseal, permitsRetain, eq_comm]

theorem reseal_after_send_returns_no_old_writer (old : Capability) (report : SealReport)
    (returned : Capability) : reseal old (.current true report) ≠ .refused (some returned) := by
  cases report <;> simp [reseal]

/-- These checks fail if expiration replaces a fence or a late reply restores
the released state. The host regression exercises the same lifecycle methods. -/
theorem writer_lifecycle_controls :
    appendGate (onReply (.broken .fenced (7 : Nat)) (.breakWith .expired)) true = .error .fenced ∧
      (onReply (.released : Lifecycle Nat) (.breakWith .fenced)).keys = none ∧
      (onReply (.released : Lifecycle Nat) .degrade).keys = none :=
  ⟨expiration_cannot_override_fenced 7, rfl, rfl⟩

end Logkeeper.WriterLifecycle
