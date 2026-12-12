import Logkeeper.Ideal.System
import Logkeeper.Keeper.Checkpoint

namespace Logkeeper.Keeper.Retention

open Logkeeper.Ideal

def genesisTtlMs : Nat := 24 * 60 * 60 * 1000
def futureWindowMs : Nat := 10 * 60 * 1000

/-- Absent-ID guard of `Segments::durable_step`. The caller has already
passed the format and scope checks. `Nat` subtraction saturates at zero. -/
def admitsAbsent (issued wall floor : Nat) : Prop :=
  floor < issued ∧ wall - issued < genesisTtlMs ∧ issued ≤ min (2^64 - 1) (wall + futureWindowMs)

theorem absent_genesis_in_window {issued wall floor : Nat}
    (admitted : admitsAbsent issued wall floor) :
    floor < issued ∧ wall < issued + genesisTtlMs ∧ issued ≤ wall + futureWindowMs := by
  obtain ⟨afterFloor, fresh, future⟩ := admitted
  have ttl : 0 < genesisTtlMs := by decide
  exact ⟨afterFloor, by omega, Nat.le_trans future (Nat.min_le_right _ _)⟩

def retirementDue (issued wall floor : Nat) : Prop :=
  issued ≤ floor ∨ genesisTtlMs ≤ wall - issued

theorem retirement_due_at_deadline {issued wall floor : Nat}
    (due : issued + genesisTtlMs ≤ wall ∨ issued ≤ floor) : retirementDue issued wall floor := by
  rcases due with age | already
  · exact Or.inr (by omega)
  · exact Or.inl already

/-- `Change::Forget` carries the removal and its floor contribution together.
The floor field also applies when the slot image already covers the removal. -/
def forget (id issued : Nat) : Checkpoint.Change Slot := ⟨id, fun _ => none, issued⟩

private theorem replay_floor_monotone (floor : Nat) (later : List (Checkpoint.Change Slot)) :
    floor ≤ Checkpoint.replayFloor floor later := by
  induction later generalizing floor with
  | nil => exact Nat.le_refl _
  | cons event rest ih =>
    exact Nat.le_trans (Nat.le_max_left floor event.retiredThrough) (ih _)

theorem forget_removes_and_advances (id issued floor : Nat) (slot : Option Slot) :
    Checkpoint.replaySlot id slot [forget id issued] = none ∧
    issued ≤ Checkpoint.replayFloor floor [forget (Slot := Slot) id issued] := by
  exact ⟨by simp [Checkpoint.replaySlot, forget], Nat.le_max_right _ _⟩

/-- Any wall time, including a rollback, gives the same refusal after the
retirement record. The checkpoint may carry this floor after unlinking WAL. -/
theorem retired_genesis_refused (id issued floor wall : Nat) (later : List (Checkpoint.Change Slot)) :
    ¬ admitsAbsent issued wall (Checkpoint.replayFloor floor (forget id issued :: later)) := by
  intro admitted
  have covered := Nat.le_trans (Nat.le_max_right floor issued)
    (replay_floor_monotone (max floor issued) later)
  exact (Nat.not_lt_of_ge covered) admitted.1

/-- A later wall clock can make the original Genesis fresh again. The same
input would be admitted if the floor conjunct were dropped. -/
theorem missing_floor_control :
    ¬ admitsAbsent 1000 1000 1000 ∧
      1000 - 1000 < genesisTtlMs ∧ 1000 ≤ min (2^64 - 1) (1000 + futureWindowMs) := by
  unfold admitsAbsent
  decide

/-- Issue time is part of the canonical header. Under the segment hash
collision premise, changing it changes the ID signed by a Batch token. -/
theorem changed_time_cannot_replay_batch {Header D W : Type} (issued id : Header → Nat)
    (bindsTime : ∀ a b, id a = id b → issued a = issued b)
    {a b : Header} (changed : issued a ≠ issued b) (batch : BatchSeal D) (key : W) :
    batch.signedPayload key (id a) ≠ batch.signedPayload key (id b) := by
  intro sig
  exact changed (bindsTime a b (batch_signature_binds_fields sig).1)

inductive SlotStatus where
  | live | fenced | tombstone | absent

def admitsAppend : SlotStatus → Prop
  | .live => True
  | _ => False

/-- A fence voter either retains its refusal state or has an absent ID
protected by the durable floor. No wall time permits recreation in that case. -/
def Protected (issued floor : Nat) : SlotStatus → Prop
  | .fenced | .tombstone => True
  | .absent => issued ≤ floor
  | .live => False

theorem protected_refuses_append {issued floor : Nat} {slot : SlotStatus}
    (protection : Protected issued floor slot) :
    ¬ admitsAppend slot ∧ (slot = .absent → ∀ wall, ¬ admitsAbsent issued wall floor) := by
  cases slot with
  | live => exact False.elim protection
  | fenced => exact ⟨id, fun h => by cases h⟩
  | tombstone => exact ⟨id, fun h => by cases h⟩
  | absent => exact ⟨id, fun _ _ h => (Nat.not_lt_of_ge protection) h.1⟩

theorem fence_quorum_still_blocks {K : Type} {members : List K} {fenced accepted : K → Bool}
    {issued : Nat} (floor : K → Nat) (slot : K → SlotStatus) (hf : Quorum members fenced)
    (protection : ∀ k ∈ members, fenced k = true → Protected issued (floor k) (slot k))
    (stores : ∀ k ∈ members, accepted k = true → admitsAppend (slot k)) :
    ¬ Quorum members accepted := by
  intro ha
  obtain ⟨k, hk, hfk, hak⟩ := quorum_intersect hf ha
  exact (protected_refuses_append (protection k hk hfk)).1 (stores k hk hak)

/-- SEALREC-v1 uses the exact cut of archived evidence. The checkpoint check
reads the segment's sealed or committed history and no keeper-retention state. -/
theorem retired_anchor_at_exact_evidence {K W R D X : Type} [DecidableEq K]
    {H : D → R → D} {d0 : D} {s : Sys K W R X} {c : Logkeeper.Ideal.Checkpoint D R}
    (verified : c.Verified H d0 s) :
    (∃ S sr, c.evidence = .sealed S ∧ s.sealed S = some sr ∧ c.through = sr.E) ∨
    (∃ S batch, c.evidence = .committed S batch ∧ c.through = batch.last ∧ c.through ≤ batch.commit) := by
  cases evidence : c.evidence with
  | sealed S =>
    obtain ⟨sr, hsr, hend, _⟩ := (show ∃ sr, s.sealed S = some sr ∧ sr.E = c.through ∧
        chainTo H d0 (s.log S) c.through = c.chain from by
      simpa only [evidence] using verified.2)
    exact Or.inl ⟨S, sr, rfl, hsr, hend.symm⟩
  | committed S batch =>
    have h := verified.2
    rw [evidence] at h
    exact Or.inr ⟨S, batch, rfl, h.1.symm, h.2.1⟩

inductive AppendRefusal where
  | fenced | expired | unknown

/-- The missing reply supplies no evidence by itself. `recordedFence` means
the verified `find_recorded_end` result, while `peerFence` is a direct refusal. -/
def postSend (mayHold peerFence missing recordedFence expired : Bool) : AppendRefusal :=
  if mayHold then .unknown
  else if peerFence || (missing && recordedFence) then .fenced
  else if expired then .expired else .unknown

theorem missing_slot_fenced_needs_evidence (mayHold peerFence missing recordedFence expired : Bool)
    (refused : postSend mayHold peerFence missing recordedFence expired = .fenced) :
    mayHold = false ∧ (peerFence = true ∨ (missing = true ∧ recordedFence = true)) := by
  cases mayHold <;> cases peerFence <;> cases missing <;> cases recordedFence <;> cases expired <;>
    simp_all [postSend]

theorem possible_hold_stays_unknown (peerFence missing recordedFence expired : Bool) :
    postSend true peerFence missing recordedFence expired = .unknown := rfl

end Logkeeper.Keeper.Retention
