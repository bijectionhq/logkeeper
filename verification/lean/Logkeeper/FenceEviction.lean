import Logkeeper.HeadAnnex
import Logkeeper.Ideal.Theorems
import Logkeeper.Keeper.Retention
import Logkeeper.LocalSegments
import Logkeeper.WriterLifecycle

namespace Logkeeper.FenceEviction

open LocalSegments

structure HeadView where
  epoch : Option SegmentId
  split : Bool

inductive HeadRefusal where
  | fenced | ended | readFailed
  deriving DecidableEq

/-- The result of the fresh register read is the only input to the head
gate. Missing and non-Hot heads have no writer epoch. -/
def checkWriterEpoch (read : Except HeadRefusal HeadView) (seg : SegmentId) :
    Except HeadRefusal Unit :=
  match read with
  | .error e => .error e
  | .ok head =>
    if head.split then .error .ended
    else if head.epoch = some seg then .ok () else .error .fenced

theorem head_check_requires_exact_hot_epoch {read : Except HeadRefusal HeadView} {seg : SegmentId}
    (admitted : checkWriterEpoch read seg = .ok ()) :
    read = .ok ⟨some seg, false⟩ := by
  cases read with
  | error e => simp [checkWriterEpoch] at admitted
  | ok head =>
    cases head with
    | mk epoch split =>
      cases split
      · by_cases same : epoch = some seg
        · simp [same]
        · simp [checkWriterEpoch, same] at admitted
      · simp [checkWriterEpoch] at admitted

/-- Projection of the start of WriterCore::append. The head gate runs before
the lifecycle gate and all lane enqueues. Some keys means both gates passed. -/
def appendKeys (read : Except HeadRefusal HeadView) (seg : SegmentId)
    (state : WriterLifecycle.Lifecycle Keys) (rollDue : Bool) : Option Keys :=
  match checkWriterEpoch read seg with
  | .error _ => none
  | .ok () =>
    match WriterLifecycle.appendGate state rollDue with
    | .error _ => none
    | .ok keys => some keys

theorem enqueue_requires_observed_hot_epoch {read : Except HeadRefusal HeadView} {seg : SegmentId}
    {state : WriterLifecycle.Lifecycle Keys} {rollDue : Bool} {keys : Keys}
    (enqueued : appendKeys read seg state rollDue = some keys) :
    read = .ok ⟨some seg, false⟩ := by
  cases gate : checkWriterEpoch read seg with
  | error why => simp [appendKeys, gate] at enqueued
  | ok unit =>
    cases unit
    exact head_check_requires_exact_hot_epoch gate

theorem annex_preserves_append_authority (record : HeadAnnex.Record HeadView) (annex : HeadAnnex.Bytes)
    (seg : SegmentId) (state : WriterLifecycle.Lifecycle Keys) (rollDue : Bool) :
    appendKeys (.ok (HeadAnnex.annexCandidate record annex).head) seg state rollDue =
      appendKeys (.ok record.head) seg state rollDue := rfl

/-- Used IDs are the installed generations in register order. Installing a
fresh genesis has a fresh segment ID under the header identity premise. Cold
and End heads have no active writer. An annex write changes neither field. -/
structure EpochState where
  current : Option SegmentId
  used : List SegmentId

inductive HeadStep : EpochState → EpochState → Prop
  | annex (s : EpochState) : HeadStep s s
  | close (s : EpochState) : HeadStep s ⟨none, s.used⟩
  | install (s : EpochState) (seg : SegmentId) (fresh : seg ∉ s.used) :
      HeadStep s ⟨some seg, seg :: s.used⟩

inductive HeadRun (start : EpochState) : EpochState → Prop
  | refl : HeadRun start start
  | extend {before after : EpochState} (run : HeadRun start before)
      (step : HeadStep before after) : HeadRun start after

def Retired (s : EpochState) (seg : SegmentId) : Prop :=
  seg ∈ s.used ∧ s.current ≠ some seg

private theorem retired_step {before after : EpochState} {seg : SegmentId}
    (retired : Retired before seg) (step : HeadStep before after) : Retired after seg := by
  cases step with
  | annex => exact retired
  | close => exact ⟨retired.1, by simp⟩
  | install newSeg fresh =>
    refine ⟨List.mem_cons_of_mem _ retired.1, ?_⟩
    intro reopened
    have same : newSeg = seg := Option.some.inj reopened
    exact fresh (same.symm ▸ retired.1)

theorem retired_stays_excluded {before after : EpochState} {seg : SegmentId}
    (retired : Retired before seg) (run : HeadRun before after) : Retired after seg := by
  induction run with
  | refl => exact retired
  | extend _ step ih => exact retired_step ih step

theorem retired_end_cannot_reauthorize {before after : EpochState} {seg : SegmentId}
    (retired : Retired before seg) (run : HeadRun before after) (split : Bool)
    (state : WriterLifecycle.Lifecycle Keys) (rollDue : Bool) :
    appendKeys (.ok ⟨after.current, split⟩) seg state rollDue = none := by
  have excluded := (retired_stays_excluded retired run).2
  cases split <;> simp [appendKeys, checkWriterEpoch, excluded]

/-- Log::install starts a core after the CAS. Its return path marks the core
fenced and cancels its tasks if the local map refuses registration. -/
def registerWriter (s : Local) (seg : SegmentId) (writer : Writer)
    (core : WriterLifecycle.Core Keys) : Local × WriterLifecycle.Core Keys :=
  let (installed, localState) := LocalSegments.install s seg writer
  (localState, if installed then core else
    { lifecycle := WriterLifecycle.breakWith core.lifecycle .fenced, stopRequested := true })

theorem delayed_registration_keeps_retirement {s : Local} {seg : SegmentId} {e : Lsn}
    (fenced : s.entries seg = some (.fenced e)) (writer : Writer) (keys : Keys) :
    registerWriter s seg writer ⟨.live keys, false⟩ =
      (s, (⟨.broken .fenced keys, true⟩ : WriterLifecycle.Core Keys)) := by
  simp [registerWriter, install_preserves_fence fenced, WriterLifecycle.breakWith]

theorem delayed_registration_returns_fenced_capability {s : Local} {seg : SegmentId} {e : Lsn}
    (fenced : s.entries seg = some (.fenced e)) (writer : Writer) (keys : Keys) (rollDue : Bool) :
    let (localState, core) := registerWriter s seg writer ⟨.live keys, false⟩
    localState.entries seg = some (.fenced e) ∧ localState.fifo = s.fifo ∧
      core.stopRequested = true ∧ WriterLifecycle.appendGate core.lifecycle rollDue = .error .fenced := by
  rw [delayed_registration_keeps_retirement fenced]
  exact ⟨fenced, rfl, rfl, rfl⟩

/-- The reference writer checks the head before its preflight and rechecks
with the world lock held before changing records. Project the admission to
record mutation, with the second observation taken inside that lock. -/
def referenceMayTouchRecords (initial locked : HeadView) (seg : SegmentId) : Bool :=
  match checkWriterEpoch (.ok initial) seg, checkWriterEpoch (.ok locked) seg with
  | .ok (), .ok () => true
  | _, _ => false

theorem reference_locked_check_excludes_retired_writer
    {before after : EpochState} {seg : SegmentId} (retired : Retired before seg)
    (run : HeadRun before after) (initial : HeadView) (split : Bool) :
    referenceMayTouchRecords initial ⟨after.current, split⟩ seg = false := by
  have excluded := (retired_stays_excluded retired run).2
  have inactive : checkWriterEpoch (.ok ⟨after.current, split⟩) seg =
      .error (if split then .ended else .fenced) := by
    cases split <;> simp [checkWriterEpoch, excluded]
  cases initialCheck : checkWriterEpoch (.ok initial) seg with
  | error e => simp [referenceMayTouchRecords, initialCheck, inactive]
  | ok unit => cases unit; simp [referenceMayTouchRecords, initialCheck, inactive]

theorem read_only_caches_a_retired_head_end {cap : Nat} {s : Local} {epoch : Option SegmentId}
    {seg : SegmentId} {source : ReadEvidence} {e : Lsn} (emptySlot : s.entries seg = none)
    (cached : (learnEnd cap s epoch seg source).entries seg = some (.fenced e)) :
    epoch ≠ some seg ∧
      ∃ cut, source = .predecessor true cut ∨ source = .terminalHead cut := by
  have excluded : epoch ≠ some seg := by
    intro current
    cases source with
    | predecessor verified cut => cases verified <;> simp [learnEnd, rememberRetiredEnd, current, emptySlot] at cached
    | terminalHead cut => simp [learnEnd, rememberRetiredEnd, current, emptySlot] at cached
    | keeperReport cut => simp [learnEnd, emptySlot] at cached
  refine ⟨excluded, ?_⟩
  cases source with
  | predecessor verified cut =>
    cases verified
    · simp [learnEnd, emptySlot] at cached
    · exact ⟨cut, Or.inl rfl⟩
  | terminalHead cut => exact ⟨cut, Or.inr rfl⟩
  | keeperReport cut => simp [learnEnd, emptySlot] at cached

theorem cas_only_caches_a_retired_head_end {cap : Nat} {s : Local} {won : Bool}
    {current : Option SegmentId} {seg : SegmentId} {recovered : Option Lsn} {e : Lsn}
    (emptySlot : s.entries seg = none)
    (cached : (afterSealCAS won cap s current seg recovered).2.entries seg = some (.fenced e)) :
    won = true ∧ current ≠ some seg ∧ ∃ endAt, recovered = some endAt := by
  cases won
  · simp [afterSealCAS, emptySlot] at cached
  · refine ⟨rfl, ?_, ?_⟩
    · intro same
      simp [afterSealCAS, settle, same, emptySlot] at cached
    · cases recovered with
      | some endAt => exact ⟨endAt, rfl⟩
      | none =>
        by_cases same : current = some seg <;>
          simp [afterSealCAS, settle, same, release, emptySlot] at cached

section InFlight

open Logkeeper.Ideal
open Logkeeper.Keeper.Retention

/-- A read that preceded the head CAS may already have passed the gate.
T1(c) bounds its committed positions by the certified cut. -/
theorem in_flight_commit_at_most_fence_end {K W R D X : Type} [DecidableEq K]
    {H : D → R → D} {d0 : D} (injective : ChainInjective H) {s : Sys K W R X}
    (reached : Reachable H d0 s) {seg pos : Nat} {fence : SealRec K}
    (sealed : s.sealed seg = some fence) (committed : Committed s seg pos) :
    pos ≤ fence.E :=
  t1c_committed_le_end injective reached sealed committed

/-- A new post-fence store cannot form a quorum while the original fence
voters keep their refusal state or a durable retirement floor. -/
theorem in_flight_append_cannot_form_new_post_fence_quorum {K : Type} {members : List K}
    {fenced accepted : K → Bool} {issued : Nat} (floor : K → Nat) (slot : K → SlotStatus)
    (fence : Quorum members fenced)
    (protection : ∀ k ∈ members, fenced k = true → Protected issued (floor k) (slot k))
    (stores : ∀ k ∈ members, accepted k = true → admitsAppend (slot k)) :
    ¬ Quorum members accepted :=
  fence_quorum_still_blocks floor slot fence protection stores

theorem retired_genesis_floor_survives_replay
    (point : Logkeeper.Keeper.Checkpoint.CrashPoint) (seg issued wall floor : Nat)
    (tail : List (Logkeeper.Keeper.Checkpoint.Change Slot)) :
    ¬ admitsAbsent issued wall
      (Logkeeper.Keeper.Checkpoint.recoverFloor point floor
        [Logkeeper.Keeper.Retention.forget seg issued] tail) := by
  have recovered : Logkeeper.Keeper.Checkpoint.recoverFloor point floor
      [Logkeeper.Keeper.Retention.forget (Slot := Slot) seg issued] tail =
      Logkeeper.Keeper.Checkpoint.replayFloor floor
        (Logkeeper.Keeper.Retention.forget seg issued :: tail) := by
    cases point <;> simp [Logkeeper.Keeper.Checkpoint.recoverFloor,
      Logkeeper.Keeper.Checkpoint.keepsOldCut, ← Logkeeper.Keeper.Checkpoint.replayFloor_append]
  rw [recovered]
  exact retired_genesis_refused seg issued floor wall tail

end InFlight

/-- At capacity, a current-epoch cut cannot evict even one entry. Once a
won CAS retires the writer, two insertions can age out its cached end but the
fresh append check still produces Fenced and cannot supply enqueue keys. -/
theorem retirement_eviction_controls :
    let before := rememberRetiredEnd 1 empty (some 1) 2 6
    let attempted := rememberRetiredEnd 1 before (some 1) 1 7
    let settled := (afterSealCAS true 1 attempted none 1 (some 7)).2
    let evicted := rememberRetiredEnd 1 settled none 3 8
    attempted.entries 1 = none ∧ attempted.entries 2 = some (.fenced 6) ∧
      settled.entries 1 = some (.fenced 7) ∧ evicted.entries 1 = none ∧
      checkWriterEpoch (.ok ⟨none, false⟩) 1 = .error .fenced ∧
      appendKeys (.ok ⟨none, false⟩) 1 (.live (4 : Nat)) false = none := by
  exact ⟨rfl, rfl, rfl, rfl, rfl, rfl⟩

theorem delayed_install_control :
    let observed := rememberRetiredEnd 1 empty none 1 7
    let (localState, core) := registerWriter observed 1 9
      (⟨.live (4 : Nat), false⟩ : WriterLifecycle.Core Nat)
    localState.entries 1 = some (.fenced 7) ∧ localState.fifo = [1] ∧
      core.stopRequested = true ∧ WriterLifecycle.appendGate core.lifecycle false = .error .fenced := by
  exact ⟨rfl, rfl, rfl, rfl⟩

end Logkeeper.FenceEviction
