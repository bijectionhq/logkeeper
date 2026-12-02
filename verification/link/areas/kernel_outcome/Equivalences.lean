import Logkeeper.Generated.Verus
import Logkeeper.Kernel.Outcome

namespace Logkeeper.Generated.kernel_outcome

open Logkeeper.Kernel

set_option autoImplicit false

private def activeOrFenced (requested : Ballot) (votes : Outcome.Votes) (keeper : KeeperId) : Bool :=
  votes keeper == some .active || (Outcome.fenceWitness requested (votes keeper)).isSome

private def pendingGrant (ensemble : Ensemble) (votes : Outcome.Votes) : Bool :=
  !(Outcome.keepers ensemble).all (fun keeper => (votes keeper).isSome)

private theorem majority_count (ensemble : Ensemble) (voted : KeeperId → Bool) :
    Outcome.majority ensemble voted = true ↔
      (Outcome.keepers ensemble).length / 2 + 1 ≤ (Outcome.keepers ensemble).countP voted := by
  unfold Outcome.majority
  rw [decide_eq_true_eq]
  change ((Outcome.keepers ensemble).length < 2 * (Outcome.keepers ensemble).countP voted) ↔ _
  omega

private theorem activeCounter (requested : Ballot) (ensemble : Ensemble) (votes : Outcome.Votes) :
    let configured := Outcome.keepers ensemble
    (configured.countP (activeOrFenced requested votes) ≥ configured.length / 2 + 1 ∧
      (configured.any (fun keeper => votes keeper == some .active) = true) ∧
      ¬(pendingGrant ensemble votes = true)) ↔
      Outcome.reportsActive requested ensemble votes = true := by
  dsimp only
  rw [pendingGrant, Outcome.reportsActive]
  simp only [Bool.and_eq_true, majority_count]
  cases grant : (Outcome.keepers ensemble).all (fun keeper => (votes keeper).isSome) <;>
    cases activity : (Outcome.keepers ensemble).any (fun keeper => votes keeper == some .active) <;>
    simp [*] <;> rfl

private def reportsActivePending (ensemble : Ensemble) (votes : Outcome.Votes) : Bool :=
  pendingGrant ensemble votes

theorem link_reports_active (requested : Ballot) (ensemble : Ensemble) (votes : Outcome.Votes) :
    let configured := Outcome.keepers ensemble
    reports_active (configured.countP (activeOrFenced requested votes))
      (configured.length / 2 + 1) (configured.any (fun keeper => votes keeper == some .active))
      (reportsActivePending ensemble votes) ↔
      Outcome.reportsActive requested ensemble votes = true := by
  have positive : (Outcome.keepers ensemble).length / 2 + 1 > 0 := by omega
  simpa only [reports_active, reportsActivePending, positive, and_assoc, true_and] using
    activeCounter requested ensemble votes

private def fencePair (_requested : Ballot) (ballot : Ballot) : Nat × Bool :=
  (ballot.epoch, ballot.tenure == .custody)

/-- The Rust left fold and Lean's list selection retain the greatest
    witnessed epoch, with the original tenure and first-witness tie break. -/
theorem link_fenced_current (requested : Ballot) (ensemble : Ensemble) (votes : Outcome.Votes) :
    let witnesses := (Outcome.keepers ensemble).filterMap (fun keeper =>
      Outcome.fenceWitness requested (votes keeper))
    witnesses.foldl (fun (best : Option (Nat × Bool)) ballot =>
      some (fenced_current best (ballot.epoch, ballot.tenure == .custody) requested.epoch)) none =
      (Outcome.fencedCurrent requested ensemble votes).map (fencePair requested) := by
  let pair := fun (ballot : Ballot) => (ballot.epoch, ballot.tenure == .custody)
  have projection : fencePair requested = pair := rfl
  let combine := fun (left right : Option (Nat × Bool)) =>
    right.elim left (fun witness => some (fenced_current left witness requested.epoch))
  have identity (pair : Option (Nat × Bool)) : combine none pair = pair := by
    cases pair <;> rfl
  have associate (left mid right : Option (Nat × Bool)) :
      combine (combine left mid) right = combine left (combine mid right) := by
    cases left with
    | none => simp only [identity]
    | some a =>
      cases mid with
      | none =>
        rw [identity]
        rfl
      | some b =>
        cases right with
        | none => rfl
        | some c =>
          rcases a with ⟨aEpoch, aTenure⟩
          rcases b with ⟨bEpoch, bTenure⟩
          rcases c with ⟨cEpoch, cTenure⟩
          by_cases ab : aEpoch ≥ bEpoch <;>
            by_cases ac : aEpoch ≥ cEpoch <;>
            by_cases bc : bEpoch ≥ cEpoch <;>
            simp [combine, fenced_current, ab, ac, bc] <;> omega
  let compares := fun (left right : Ballot) => decide (left.epoch < right.epoch)
  have choose (first : Ballot) (rest : List Ballot) :
      (Outcome.bestBy compares (first :: rest)).map pair =
        combine (some (pair first)) ((Outcome.bestBy compares rest).map pair) := by
    cases picked : Outcome.bestBy compares rest with
    | none => simp [Outcome.bestBy, picked, combine]
    | some ballot =>
      by_cases after : first.epoch < ballot.epoch
      · have before : ¬first.epoch ≥ ballot.epoch := by omega
        simp [Outcome.bestBy, picked, compares, combine, fenced_current, pair, after, before]
      · have before : first.epoch ≥ ballot.epoch := by omega
        simp [Outcome.bestBy, picked, compares, combine, fenced_current, pair, after, before]
  have folds (copies : List Ballot) (initial : Option (Nat × Bool)) :
      copies.foldl (fun best ballot => combine best (some (pair ballot))) initial =
        combine initial ((Outcome.bestBy compares copies).map pair) := by
    induction copies generalizing initial with
    | nil => rfl
    | cons first rest ih => rw [List.foldl_cons, ih, associate, ← choose]
  unfold Outcome.fencedCurrent
  rw [projection]
  simpa only [combine, Option.elim_some, identity] using
    folds ((Outcome.keepers ensemble).filterMap (fun keeper => Outcome.fenceWitness requested (votes keeper))) none

private def outcomeTag : Outcome.Result → Decision
  | .ok => .Ok
  | .fenced _ => .Fenced
  | .active => .Active
  | .unauthorized => .Unauthorized
  | .ended _ => .Ended
  | .unavailable => .Unavailable

private theorem fencing_has_witness (requested : Ballot) (ensemble : Ensemble) (votes : Outcome.Votes)
    (fenced : Outcome.reportsFenced requested ensemble votes = true) :
    (Outcome.fencedCurrent requested ensemble votes).isSome := by
  let witness := fun keeper => Outcome.fenceWitness requested (votes keeper)
  have enough := (majority_count ensemble (fun keeper => (witness keeper).isSome)).mp fenced
  have positive : 0 < (Outcome.keepers ensemble).countP (fun keeper => (witness keeper).isSome) := by omega
  obtain ⟨keeper, configured, response⟩ := List.countP_pos_iff.mp positive
  obtain ⟨promise, witnessed⟩ := Option.isSome_iff_exists.mp response
  have present : promise ∈ (Outcome.keepers ensemble).filterMap witness :=
    List.mem_filterMap.mpr ⟨keeper, configured, witnessed⟩
  unfold Outcome.fencedCurrent
  change (Outcome.bestBy (fun left right => decide (left.epoch < right.epoch))
    ((Outcome.keepers ensemble).filterMap witness)).isSome = true
  generalize copied : (Outcome.keepers ensemble).filterMap witness = replies at present ⊢
  cases replies with
  | nil => simp at present
  | cons first rest =>
    cases later : Outcome.bestBy (fun (left right : Ballot) => decide (left.epoch < right.epoch)) rest <;>
      simp [Outcome.bestBy, later]
    split <;> rfl

/-- Each ensemble gets its own refusal classification. Success can be
    supplied only after the operation has checked every required ensemble. -/
theorem link_outcome_classify (requested : Ballot) (ensemble : Ensemble) (votes : Outcome.Votes)
    (allowEnded : Bool) :
    let keepers := Outcome.keepers ensemble
    let granted := Outcome.majority ensemble (fun keeper => votes keeper == some .ok)
    let ended := allowEnded && (Outcome.endedSize [ensemble] votes).isSome
    let fenced := keepers.countP (fun keeper => (Outcome.fenceWitness requested (votes keeper)).isSome)
    let unauthorized := keepers.countP (fun keeper => votes keeper == some .unauthorized)
    classify granted ended (keepers.length / 2 + 1) fenced unauthorized
      (keepers.countP (activeOrFenced requested votes))
      (keepers.any (fun keeper => votes keeper == some .active))
      (pendingGrant ensemble votes) false false =
      outcomeTag (Outcome.classify requested [ensemble] votes allowEnded) := by
  dsimp only
  have fence := majority_count ensemble (fun keeper => (Outcome.fenceWitness requested (votes keeper)).isSome)
  have fencesGuard : (Outcome.keepers ensemble).countP
    (fun keeper => (Outcome.fenceWitness requested (votes keeper)).isSome) ≥
      (Outcome.keepers ensemble).length / 2 + 1 ↔ Outcome.reportsFenced requested ensemble votes = true :=
    fence.symm
  have authorized := majority_count ensemble (fun keeper => votes keeper == some .unauthorized)
  have authorizedGuard : (Outcome.keepers ensemble).countP (fun keeper => votes keeper == some .unauthorized) ≥
      (Outcome.keepers ensemble).length / 2 + 1 ↔ Outcome.reportsUnauthorized ensemble votes = true :=
    authorized.symm
  have positive : (Outcome.keepers ensemble).length / 2 + 1 > 0 := by omega
  unfold classify Outcome.classify Outcome.quorate
  simp only [List.isEmpty_cons, Bool.not_false, Bool.true_and, List.all_cons, List.all_nil,
    Bool.and_true, Bool.false_eq_true, not_false_eq_true, and_true, positive, true_and, and_assoc] at *
  simp only [fencesGuard, authorizedGuard, activeCounter requested ensemble votes]
  by_cases granted : Outcome.majority ensemble (fun keeper => votes keeper == some .ok) = true
  · simp [granted, outcomeTag]
  simp only [granted]
  cases ending : Outcome.endedSize [ensemble] votes <;> cases allowEnded <;>
    simp only [Option.isSome_none, Option.isSome_some, Bool.false_and, Bool.true_and,
      Bool.false_eq_true, ite_false, ite_true, outcomeTag]
  all_goals
    by_cases fences : Outcome.reportsFenced requested ensemble votes = true
    · have fenceExists := fencing_has_witness requested ensemble votes fences
      cases current : Outcome.fencedCurrent requested ensemble votes <;>
        simp [Outcome.blocked, fences, current] at *
    · by_cases activity : Outcome.reportsActive requested ensemble votes = true
      · simp [Outcome.blocked, fences, activity]
      · by_cases permission : Outcome.reportsUnauthorized ensemble votes = true <;>
          simp [Outcome.blocked, fences, activity, permission]

end Logkeeper.Generated.kernel_outcome
