import Logkeeper.Plain.Payload

namespace Logkeeper.Plain.CoveredWal

open Logkeeper.Ideal (BatchSeal)

/-- `check_covered_frame` uses a slice only when the entire signed span is
present in the frame. Older prefixes of partial batches were already checked
against the slot image, which supplies the restored slot state. -/
def completeBatch (frameFirst : Nat) (records : List C) («seal» : BatchSeal D) : Option (List C) :=
  let first := «seal».previousLast + 1
  if frameFirst ≤ first ∧ frameFirst ≤ «seal».last ∧ first ≤ «seal».last + 1 ∧
      «seal».last < frameFirst + records.length then
    some ((records.drop (first - frameFirst)).take («seal».last - «seal».previousLast))
  else none

def matchesRoot [DecidableEq D] (hash : HashInput C D → D) («seal» : BatchSeal D) (batch : List C) : Bool :=
  decide (batch.length = «seal».last - «seal».previousLast ∧ batch.length ≤ 4096 ∧
    merkle hash ((atPositions («seal».previousLast + 1) batch).map
      (fun leaf => hash (.leaf leaf.1 leaf.2))) = «seal».plainRoot)

def coveredFrameValid [DecidableEq D] (hash : HashInput C D → D) (frameFirst : Nat)
    (records : List C) (seals : List (BatchSeal D)) : Bool :=
  seals.all fun «seal» => match completeBatch frameFirst records «seal» with
  | none => true
  | some batch => matchesRoot hash «seal» batch

inductive Refusal where
  | rootMismatch | invalidSignature

/-- `Change::apply` checks complete batches before handling the advance
envelope. A signature is checked against the embedded genesis when the
slot update is skipped. `published` represents the feed before this frame. -/
def replayCovered [DecidableEq D] (hash : HashInput C D → D) (frameFirst : Nat)
    (records : List C) (seals : List (BatchSeal D)) (published : List E)
    (advance : Option (E × Bool)) : Except Refusal (List E) :=
  if !coveredFrameValid hash frameFirst records seals then .error .rootMismatch
  else match advance with
    | none => .ok published
    | some (entry, authentic) => if authentic then .ok (published ++ [entry]) else .error .invalidSignature

theorem covered_replay_checks_every_complete_batch [DecidableEq D] {hash : HashInput C D → D}
    {frameFirst : Nat} {records : List C} {seals : List (BatchSeal D)} {published after : List E}
    {advance : Option (E × Bool)}
    (replayed : replayCovered hash frameFirst records seals published advance = .ok after)
    {«seal» : BatchSeal D} (present : «seal» ∈ seals) {batch : List C}
    (complete : completeBatch frameFirst records «seal» = some batch) : matchesRoot hash «seal» batch = true := by
  cases valid : coveredFrameValid hash frameFirst records seals with
  | false => simp [replayCovered, valid] at replayed
  | true =>
    have all := List.all_eq_true.mp (show
        seals.all (fun «seal» => match completeBatch frameFirst records «seal» with
        | none => true
        | some batch => matchesRoot hash «seal» batch) = true from valid)
    have one := all «seal» present
    simpa only [complete] using one

theorem complete_batch_mismatch_refuses_reopen [DecidableEq D] (hash : HashInput C D → D)
    (frameFirst : Nat) (records : List C) (seals : List (BatchSeal D)) (published : List E)
    (advance : Option (E × Bool)) {«seal» : BatchSeal D} (present : «seal» ∈ seals) {batch : List C}
    (complete : completeBatch frameFirst records «seal» = some batch) (mismatch : matchesRoot hash «seal» batch = false) :
    replayCovered hash frameFirst records seals published advance = .error .rootMismatch := by
  have rejects : coveredFrameValid hash frameFirst records seals = false := by
    cases h : coveredFrameValid hash frameFirst records seals with
    | false => rfl
    | true =>
      have all := List.all_eq_true.mp (show
          seals.all (fun «seal» => match completeBatch frameFirst records «seal» with
          | none => true
          | some batch => matchesRoot hash «seal» batch) = true from h)
      have one := all «seal» present
      simp [complete, mismatch] at one
  simp [replayCovered, rejects]

private def fixtureHash : HashInput Nat Nat → Nat
  | .leaf _ commitment => commitment
  | .empty => 0
  | .node _ _ => 0

private def fixtureSeal : BatchSeal Nat := ⟨1, 0, 0, 7, 42, 0⟩

/-- Dropping the covered-frame check would publish this authenticated
advance. The signed root still commits to 42, while the frame now stores 43. -/
theorem skip_slot_does_not_skip_root_control :
    replayCovered fixtureHash 1 [43] [fixtureSeal] ([] : List Nat) (some (1, true)) = .error .rootMismatch := by
  exact complete_batch_mismatch_refuses_reopen fixtureHash 1 [43] [fixtureSeal] []
    (some (1, true)) («seal» := fixtureSeal) (batch := [43])
    (List.mem_cons_self ..) (by rfl)
    (by simp [matchesRoot, merkle, atPositions, fixtureSeal, fixtureHash])

end Logkeeper.Plain.CoveredWal
