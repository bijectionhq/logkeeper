import Logkeeper.Kernel.Durable.Engine
import Logkeeper.Kernel.Durable.Replay

namespace Logkeeper.Kernel.Durable.Witness

set_option warningAsError true

open Disk Engine

/-- A monotone promise register. `none` is loss, not an empty register. -/
def promises : Interpreter (Option Nat) Nat (Option Nat) where
  step image ballot :=
    let next := image.map (max ballot)
    (next, next)
  gone := none
  isGone := Option.isNone
  gone_iff := by intro i; cases i <;> simp
  goneReply := fun _ => none

abbrev Example := State Bool (Option Nat) Nat (Option Nat)
abbrev Output := Held Bool Nat (Option Nat)

def initial : Example := .initial (fun _ => some 0)
def firstPlan := initial.extend promises [(false, .request 1)]
def firstWrite := firstPlan.1.complete (.written 1)
def firstSync := firstWrite.1.complete (.synced 1)
def firstRename := firstSync.1.complete (.renamed 1)
def firstPublish := firstRename.1.complete (.published 1)
def secondPlan := firstPublish.1.extend promises [(false, .request 2)]
def secondWrite := secondPlan.1.complete (.written 2)
def secondSync := secondWrite.1.complete (.synced 2)
def secondRename := secondSync.1.complete (.renamed 2)

def firstReply : Output := ⟨⟨false, 1, 0, some 1⟩, 1⟩
def secondReply : Output := ⟨⟨false, 2, 1, some 2⟩, 2⟩

private theorem firstPlan_reachable : Reachable promises firstPlan.1 :=
  .step (.initial _) (.plan rfl rfl rfl rfl)

private theorem firstRename_reachable : Reachable promises firstRename.1 :=
  .step (.step (.step firstPlan_reachable (.complete (by decide))) (.complete (by decide)))
    (.complete (by decide))

private theorem firstPublish_reachable : Reachable promises firstPublish.1 :=
  .step firstRename_reachable (.complete (by decide))

private theorem secondWrite_reachable : Reachable promises secondWrite.1 :=
  .step (.step firstPublish_reachable (.plan rfl rfl rfl rfl)) (.complete (by decide))

private theorem secondRename_reachable : Reachable promises secondRename.1 :=
  .step (.step secondWrite_reachable (.complete (by decide))) (.complete (by decide))

/-- The first promise was released. The next one reached the file and was
    dropped on restart because its marker was never renamed. -/
theorem crash_drops_unpublished_witness :
    Reachable promises secondWrite.1 ∧
    Gate.Effect.release [firstReply] ∈ firstPublish.2 ∧
    firstReply.cover = secondWrite.1.gate.published ∧
    firstReply.cover < secondWrite.1.gate.written ∧
    Next promises secondWrite.1 (.restart 1 []) (secondWrite.1.boot 1 []) [] ∧
    image promises (secondWrite.1.boot 1 []).disk 1 false = some 1 :=
  ⟨secondWrite_reachable, by decide, rfl, by decide, .restart (.published rfl), rfl⟩

/-- The second promise survives even though its sender received no reply.
    The renamed marker is a permissible observation before directory sync. -/
theorem crash_keeps_renamed_unreleased_witness :
    Reachable promises secondRename.1 ∧
    Gate.Effect.release [firstReply] ∈ firstPublish.2 ∧
    secondRename.2 = [.syncDirectory 2] ∧
    firstReply.cover < secondRename.1.gate.written ∧
    Next promises secondRename.1 (.restart 2 []) (secondRename.1.boot 2 []) [] ∧
    image promises (secondRename.1.boot 2 []).disk 2 false = some 2 :=
  ⟨secondRename_reachable, by decide, rfl, by decide, .restart (.renamed rfl), rfl⟩

private def pairedPlan := initial.extend promises [(false, .request 1), (true, .request 8)]
private def pairedWrite := pairedPlan.1.complete (.written 2)
private def pairedSync := pairedWrite.1.complete (.synced 2)
private def pairedRename := pairedSync.1.complete (.renamed 2)
private def pairedPublish := pairedRename.1.complete (.published 2)

private theorem pairedPublish_reachable : Reachable promises pairedPublish.1 :=
  .step (.step (.step (.step (.step (.initial _) (.plan rfl rfl rfl rfl)) (.complete (by decide)))
    (.complete (by decide))) (.complete (by decide))) (.complete (by decide))

/-- The two streams shared a published group. Recovering a damaged frame marks
    its owner Gone before service and preserves its neighbor's exact promise. -/
theorem body_damage_keeps_neighbor_witness :
    let frames : List (StreamWAL.Frame Bool Nat) := [.lost false, .whole (true, 8)]
    let result := Replay.singlePass frames (fun _ => false)
    let reopened := pairedPublish.1.boot 2 [false]
    result.refused = false ∧ result.streams false = .gone ∧ result.streams true = .openStream false [8] ∧
    Replay.checkedBoot pairedPublish.1 2 frames = some reopened ∧
    Reachable promises reopened ∧
    image promises reopened.disk reopened.gate.published false = none ∧
    image promises reopened.disk reopened.gate.published true = some 8 :=
  ⟨rfl, rfl, rfl, rfl, .step pairedPublish_reachable (.restart (.published rfl)), rfl, rfl⟩

private theorem promise_never_rewinds (stream : Bool) (atLeast : Nat) (rows : List (Row Bool Nat)) :
    replay promises stream (some atLeast) rows = none ∨
    ∃ ending, replay promises stream (some atLeast) rows = some ending ∧ atLeast ≤ ending := by
  induction rows generalizing atLeast with
  | nil => exact Or.inr ⟨atLeast, rfl, Nat.le_refl _⟩
  | cons row later ih =>
    simp only [replay, List.foldl_cons]
    obtain ⟨owner, op⟩ := row
    by_cases same : owner = stream
    · subst owner
      cases op with
      | lose =>
        left
        change _ = promises.gone
        simpa [applyRow, applyLife, replay] using replay_gone promises stream later
      | request ballot =>
        have applied : applyRow promises stream (some atLeast) (stream, .request ballot) =
            some (max ballot atLeast) := by simp [applyRow, applyLife, Interpreter.decide, promises]
        rw [applied]
        rcases ih (max ballot atLeast) with lost | ⟨ending, kept, range⟩
        · exact Or.inl lost
        · exact Or.inr ⟨ending, kept, Nat.le_trans (Nat.le_max_right _ _) range⟩
    · have unchanged : applyRow promises stream (some atLeast) (owner, op) = some atLeast := by
        simp [applyRow, same]
      rw [unchanged]
      exact ih _

private theorem impossible_rewind (stream : Bool) {old new : Nat} (rewinds : new < old) :
    ¬ (some new = promises.gone ∨
      ∃ suffix, some new = replay promises stream (some old) suffix) := by
  intro possible
  rcases possible with gone | ⟨suffix, kept⟩
  · cases gone
  · rcases promise_never_rewinds stream old suffix with lost | ⟨ending, equal, range⟩
    · rw [lost] at kept
      cases kept
    · rw [equal] at kept
      have := Option.some.inj kept
      omega

/-- The early-release mutant pays the reply before directory publication. A
    permitted crash on the old end then rewinds the acknowledged promise. -/
theorem early_release_breaks_DU6 :
    let premature := Gate.releaseCovered { secondWrite.1.gate with published := 2 }
    let reopened := secondWrite.1.boot 1 []
    Gate.Effect.release [secondReply] ∈ premature.2 ∧
    Next promises secondWrite.1 (.restart 1 []) reopened [] ∧
    ¬ (image promises reopened.disk reopened.gate.published false = promises.gone ∨
      ∃ suffix, image promises reopened.disk reopened.gate.published false =
        replay promises false (image promises secondWrite.1.disk secondReply.cover false) suffix) :=
  ⟨by decide, .restart (.published rfl), impossible_rewind false (by decide)⟩

/-- After a file sync fails, a success callback from a retry cannot vouch for
    the old user-space buffer. The mutant ignores the failure and continues
    from the saved plan, releasing a promise absent from a permitted boot. -/
theorem publish_after_fail_breaks_DU6 :
    let failed := secondWrite.1.complete .failed
    let mutant := secondRename.1.complete (.published 2)
    let reopened := failed.1.boot 1 []
    Next promises secondWrite.1 (.complete .failed) failed.1 failed.2 ∧
    failed.1.gate.halted = true ∧
    FailedSyncObservation secondWrite.1.disk.log reopened.disk.log 1 ∧
    Gate.Effect.release [secondReply] ∈ mutant.2 ∧
    Next promises failed.1 (.restart 1 []) reopened [] ∧
    ¬ (image promises reopened.disk reopened.gate.published false = promises.gone ∨
      ∃ suffix, image promises reopened.disk reopened.gate.published false =
        replay promises false (image promises mutant.1.disk secondReply.cover false) suffix) :=
  ⟨.complete (by decide), rfl, rfl, by decide, .restart (.published rfl), impossible_rewind false (by decide)⟩

/-- Skipping only a damaged data frame preserves an older vote under the same
    identity. That is a rewind even though an intact neighbor remains readable. -/
theorem frame_only_loss_breaks_DU6 :
    let frames : List (StreamWAL.Frame Bool Nat) := [.whole (false, 1), .lost false, .whole (true, 8)]
    let mutant := frames.filter fun frame => match frame with | .lost _ => false | _ => true
    (Replay.singlePass mutant (fun _ => false)).streams false = .openStream false [1] ∧
    ¬ (some 1 = promises.gone ∨ ∃ suffix, some 1 = replay promises false (some 2) suffix) :=
  ⟨rfl, impossible_rewind false (by decide)⟩

end Logkeeper.Kernel.Durable.Witness
