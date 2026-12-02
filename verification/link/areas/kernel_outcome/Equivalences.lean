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

/-- The first witnessed promise seeds the fold. Later witnesses keep their
    own epoch and tenure if they replace that maximum. -/
theorem link_fenced_current (requested observed : Ballot) (member : Member) (zone : Zone)
    (higher : requested.epoch ≤ observed.epoch) (distinct : observed ≠ requested) :
    some (fenced_current none (observed.epoch, observed.tenure == .custody) requested.epoch) =
      (Outcome.fencedCurrent requested [(member, zone)] (fun _ => some (.fenced observed))).map (fencePair requested) := by
  simp [fenced_current, Outcome.fencedCurrent, Outcome.keepers, members, Outcome.fenceWitness,
    higher, distinct, Outcome.bestBy, fencePair]

private def outcomeTag : Outcome.Result → Decision
  | .ok => .Ok
  | .fenced _ => .Fenced
  | .active => .Active
  | .unauthorized => .Unauthorized
  | .ended _ => .Ended
  | .unavailable => .Unavailable

/-- Each ensemble gets its own refusal classification. Success can be
    supplied only after the operation has checked every required ensemble. -/
theorem link_outcome_classify (requested : Ballot) (ensemble : Ensemble) (votes : Outcome.Votes)
    (allowEnded : Bool)
    (witnessed : Outcome.reportsFenced requested ensemble votes = true →
      (Outcome.fencedCurrent requested ensemble votes).isSome) :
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
    · have fenceExists := witnessed fences
      cases current : Outcome.fencedCurrent requested ensemble votes <;>
        simp [Outcome.blocked, fences, current] at *
    · by_cases activity : Outcome.reportsActive requested ensemble votes = true
      · simp [Outcome.blocked, fences, activity]
      · by_cases permission : Outcome.reportsUnauthorized ensemble votes = true <;>
          simp [Outcome.blocked, fences, activity, permission]

end Logkeeper.Generated.kernel_outcome
