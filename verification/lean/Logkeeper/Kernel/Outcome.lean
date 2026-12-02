import Logkeeper.Kernel.Keeper
import Logkeeper.Kernel.Quorum

namespace Logkeeper.Kernel.Outcome

set_option autoImplicit false
set_option warningAsError true

inductive Vote where
  | ok
  | fenced (promise : Ballot)
  | active
  | unauthorized
  | ended (size : Lsn)
  | missing
  | unavailable
  deriving DecidableEq, Repr

inductive Result where
  | ok
  | fenced (promise : Ballot)
  | active
  | unauthorized
  | ended (size : Lsn)
  | unavailable
  deriving DecidableEq, Repr

/-- `none` is an outstanding ticket. Expiry is `some .unavailable`. Looking up
by keeper makes duplicate deliveries incapable of adding a vote. -/
abbrev Votes := KeeperId → Option Vote

def put {Value : Type} (previous : KeeperId → Value) (keeper : KeeperId) (value : Value) :
    KeeperId → Value :=
  fun queried => if queried = keeper then value else previous queried

def keepers (ensemble : Ensemble) : List KeeperId :=
  (members ensemble).map Member.keeper

/-- All ensembles interpreted from a valid chain have distinct keeper IDs. -/
def majority (ensemble : Ensemble) (voted : KeeperId → Bool) : Bool :=
  decide (Majority (keepers ensemble) voted)

def quorate (required : List Ensemble) (voted : KeeperId → Bool) : Bool :=
  !required.isEmpty && required.all (fun ensemble => majority ensemble voted)

def missingMajority (ensemble : Ensemble) (votes : Votes) : Bool :=
  majority ensemble (fun keeper => votes keeper == some .missing)

/-- Only use `ok` after matching the reply to its request and checking coverage.
The keeper step supplies the committed-prefix provenance of `ended`. -/
def refusal {Payload : Type} : KReply Payload → Vote
  | .fenced (some promise) => .fenced promise
  | .active _ => .active
  | .unauthorized => .unauthorized
  | .ended size => .ended size
  | .departed | .gone => .missing
  | _ => .unavailable

def fenceWitness (requested : Ballot) : Option Vote → Option Ballot
  | some (.fenced promise) =>
      if requested.epoch ≤ promise.epoch ∧ promise ≠ requested then some promise else none
  | _ => none

private def highest (left right : Ballot) : Ballot :=
  if left.epoch < right.epoch then right else left

def fencedCurrent (requested : Ballot) (ensemble : Ensemble) (votes : Votes) : Option Ballot :=
  ((keepers ensemble).filterMap (fun keeper => fenceWitness requested (votes keeper))).foldl
    (fun best promise => some (best.elim promise (fun previous => highest previous promise))) none

def reportsFenced (requested : Ballot) (ensemble : Ensemble) (votes : Votes) : Bool :=
  majority ensemble (fun keeper => (fenceWitness requested (votes keeper)).isSome)

def reportsActive (requested : Ballot) (ensemble : Ensemble) (votes : Votes) : Bool :=
  let eligible := keepers ensemble
  eligible.all (fun keeper => (votes keeper).isSome) &&
    eligible.any (fun keeper => votes keeper == some .active) &&
    majority ensemble (fun keeper =>
      votes keeper == some .active || (fenceWitness requested (votes keeper)).isSome)

def reportsUnauthorized (ensemble : Ensemble) (votes : Votes) : Bool :=
  majority ensemble (fun keeper => votes keeper == some .unauthorized)

def endedSize (required : List Ensemble) (votes : Votes) : Option Lsn :=
  required.findSome? fun ensemble => (keepers ensemble).findSome? fun keeper =>
    match votes keeper with
    | some (.ended size) => some size
    | _ => none

def blocked (requested : Ballot) (votes : Votes) (ensemble : Ensemble) : Option Result :=
  if reportsFenced requested ensemble votes then
    (fencedCurrent requested ensemble votes).map Result.fenced
  else if reportsActive requested ensemble votes then some .active
  else if reportsUnauthorized ensemble votes then some .unauthorized
  else none

/-- Success covers every required ensemble. A definite refusal can be witnessed
by one required ensemble that precludes success. The caller also establishes
that the operation could not have taken effect (e.g. it sent no Accept). -/
def classify (requested : Ballot) (required : List Ensemble) (votes : Votes)
    (allowEnded : Bool := true) : Result :=
  if quorate required (fun keeper => votes keeper == some .ok) then .ok
  else if let some size := if allowEnded then endedSize required votes else none then .ended size
  else (required.findSome? (blocked requested votes)).getD .unavailable

def Blocks (requested : Ballot) (votes : Votes) (ensemble : Ensemble) : Result → Prop
  | .fenced promise => reportsFenced requested ensemble votes = true ∧
      fencedCurrent requested ensemble votes = some promise
  | .active => reportsActive requested ensemble votes = true
  | .unauthorized => reportsUnauthorized ensemble votes = true
  | _ => False

def Definite (requested : Ballot) (required : List Ensemble) (votes : Votes) : Result → Prop
  | .ok => quorate required (fun keeper => votes keeper == some .ok) = true
  | .ended size => endedSize required votes = some size
  | .unavailable => True
  | result => ∃ ensemble ∈ required, Blocks requested votes ensemble result

private theorem blocked_definite (requested : Ballot) (votes : Votes) (ensemble : Ensemble)
    (result : Result) (classified : blocked requested votes ensemble = some result) :
    Blocks requested votes ensemble result := by
  unfold blocked at classified
  split at classified
  · rename_i fenced
    cases witness : fencedCurrent requested ensemble votes with
    | none => simp [witness] at classified
    | some ballot =>
      simp [witness] at classified
      subst result
      exact ⟨fenced, witness⟩
  · split at classified
    · rename_i active
      cases classified
      exact active
    · split at classified
      · rename_i authorized
        cases classified
        exact authorized
      · contradiction

theorem definite_requires_quorum (requested : Ballot) (required : List Ensemble)
    (votes : Votes) (allowEnded : Bool) :
    Definite requested required votes (classify requested required votes allowEnded) := by
  unfold classify
  split
  · assumption
  · split
    · cases allowEnded <;> simp_all [Definite]
    · cases found : required.findSome? (blocked requested votes) with
      | none => trivial
      | some result =>
        obtain ⟨prior, ensemble, later, listEq, reports, _⟩ := List.findSome?_eq_some_iff.mp found
        have member : ensemble ∈ required := by simp [listEq]
        have sound := blocked_definite requested votes ensemble result reports
        cases result <;> first | contradiction | exact ⟨ensemble, member, sound⟩

theorem active_requires_no_pending (requested : Ballot) (ensemble : Ensemble) (votes : Votes)
    (reported : reportsActive requested ensemble votes = true) :
    ∀ keeper ∈ keepers ensemble, (votes keeper).isSome = true := by
  simp only [reportsActive, Bool.and_eq_true, List.all_eq_true] at reported
  exact reported.1.1

#print axioms definite_requires_quorum
#print axioms active_requires_no_pending

end Logkeeper.Kernel.Outcome
