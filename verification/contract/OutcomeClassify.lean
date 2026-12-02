import Logkeeper.Contract.Refinement
import Logkeeper.Kernel.Outcome

namespace Logkeeper.ContractEvidence

open Contract (AggregatedRefusal RefusalEvidence RefusalTally definite_classification)
open Kernel

set_option autoImplicit false
set_option warningAsError true

def projectVote (requested : Ballot) (reply : Option Outcome.Vote) :
    Option AggregatedRefusal :=
  match reply with
  | some (.fenced _) =>
    if (Outcome.fenceWitness requested reply).isSome then some .fenced else none
  | some .unauthorized => some .unauthorized
  | some (.ended size) => some (.ended size)
  | _ => none

def projectResult : Outcome.Result → Option AggregatedRefusal
  | .fenced _ => some .fenced
  | .unauthorized => some .unauthorized
  | .ended size => some (.ended size)
  | _ => none

private theorem projected_fence (requested : Ballot) (reply : Option Outcome.Vote) :
    decide (projectVote requested reply = some .fenced) =
      (Outcome.fenceWitness requested reply).isSome := by
  cases reply with
  | none => rfl
  | some vote =>
    cases vote <;> simp [projectVote, Outcome.fenceWitness]
    split <;> simp_all

private theorem projected_denial (requested : Ballot) (reply : Option Outcome.Vote) :
    decide (projectVote requested reply = some .unauthorized) = (reply == some .unauthorized) := by
  cases reply with
  | none => rfl
  | some vote =>
    cases vote <;> simp [projectVote]

private theorem projected_end (requested : Ballot) (reply : Option Outcome.Vote) :
    (projectVote requested reply).bind AggregatedRefusal.endSize =
      match reply with
      | some (.ended size) => some size
      | _ => none := by
  cases reply with
  | none => rfl
  | some vote =>
    cases vote <;> simp [projectVote, AggregatedRefusal.endSize]

private theorem sent_end {requested : Ballot} {reply : Option Outcome.Vote} {size : Lsn}
    (terminal : projectVote requested reply = some (.ended size)) :
    reply = some (.ended size) := by
  have projected := projected_end requested reply
  rw [terminal] at projected
  cases reply with
  | none => simp [AggregatedRefusal.endSize] at projected
  | some vote =>
    cases vote <;> simp_all [AggregatedRefusal.endSize]

private theorem quorum_tally (ensemble : Ensemble) (voted : KeeperId → Bool)
    (quorum : Outcome.majority ensemble voted = true) :
    (Outcome.keepers ensemble).length / 2 + 1 ≤ (Outcome.keepers ensemble).countP voted := by
  unfold Outcome.majority at quorum
  rw [decide_eq_true_eq] at quorum
  change (Outcome.keepers ensemble).length < 2 * (Outcome.keepers ensemble).countP voted at quorum
  omega

/-- Instantiate CR2 on the model used by the registered `link_outcome_classify`.
    `committedLinks` is the keeper's committed link prefix at the reply event.
    The caller supplies the keeper property for each received terminal vote. -/
theorem outcome_classification (requested : Ballot) (required : List Ensemble)
    (votes : Outcome.Votes) (allowEnded : Bool) (committedLinks : KeeperId → List Link)
    (configured : ∀ ensemble ∈ required, Distinct ensemble)
    (terminalSound : ∀ keeper size, votes keeper = some (.ended size) →
      endSize (committedLinks keeper) = some size)
    {reason : AggregatedRefusal}
    (refused : projectResult (Outcome.classify requested required votes allowEnded) = some reason) :
    ∃ ensemble ∈ required, RefusalEvidence (Outcome.keepers ensemble)
      (fun keeper => projectVote requested (votes keeper))
      (fun keeper => endSize (committedLinks keeper)) reason := by
  have support := Outcome.definite_requires_quorum requested required votes allowEnded
  generalize Outcome.classify requested required votes allowEnded = result at refused support
  have tally : ∃ ensemble ∈ required, RefusalTally (Outcome.keepers ensemble)
      (fun keeper => projectVote requested (votes keeper)) reason := by
    cases result with
    | ok | active | unavailable => simp [projectResult] at refused
    | fenced promise =>
      simp [projectResult] at refused
      subst reason
      obtain ⟨ensemble, present, majority, _⟩ := support
      refine ⟨ensemble, present, ?_⟩
      simpa only [RefusalTally, projected_fence] using
        quorum_tally ensemble (fun keeper => (Outcome.fenceWitness requested (votes keeper)).isSome) majority
    | unauthorized =>
      simp [projectResult] at refused
      subst reason
      obtain ⟨ensemble, present, majority⟩ := support
      refine ⟨ensemble, present, ?_⟩
      simpa only [RefusalTally, projected_denial] using
        quorum_tally ensemble (fun keeper => votes keeper == some .unauthorized) majority
    | ended size =>
      simp [projectResult] at refused
      subst reason
      change (required.findSome? _) = some size at support
      obtain ⟨prior, ensemble, later, ensemblesEq, terminal, _⟩ :=
        List.findSome?_eq_some_iff.mp support
      refine ⟨ensemble, by simp [ensemblesEq], ?_⟩
      simp only [RefusalTally, projected_end]
      rw [← terminal]
      congr 1
  obtain ⟨ensemble, present, counted⟩ := tally
  refine ⟨ensemble, present, definite_classification (configured ensemble present).1 ?_ counted⟩
  intro keeper _ size terminal
  exact terminalSound keeper size (sent_end terminal)

#print axioms outcome_classification

end Logkeeper.ContractEvidence
