import Logkeeper.Kernel.Keeper
import Logkeeper.Kernel.Quorum

namespace Logkeeper.Kernel.Outcome

set_option autoImplicit false
set_option warningAsError true

inductive Vote where
  | ok
  | fenced (promise : Ballot)
  | active (quietMs : Nat)
  | unauthorized
  | ended (size : Lsn)
  | missing
  | unavailable
  deriving DecidableEq, Repr

inductive Result where
  | ok
  | fenced (promise : Ballot)
  | active (quietMs : Nat)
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
  | .active quietMs => .active quietMs
  | .unauthorized => .unauthorized
  | .ended size => .ended size
  | .departed | .gone => .missing
  | _ => .unavailable

def fenceWitness (requested : Ballot) : Option Vote → Option Ballot
  | some (.fenced promise) =>
      if requested.epoch ≤ promise.epoch ∧ promise ≠ requested then some promise else none
  | _ => none

/-- Select the greatest item by a strict comparison, preserving list order for ties. -/
def bestBy {Item : Type} (less : Item → Item → Bool) : List Item → Option Item
  | [] => none
  | item :: rest =>
    match bestBy less rest with
    | none => some item
    | some later => if less item later then some later else some item

theorem bestBy_mem {Item : Type} {less : Item → Item → Bool} {items : List Item} {best : Item}
    (found : bestBy less items = some best) : best ∈ items := by
  induction items with
  | nil => simp [bestBy] at found
  | cons item rest ih =>
    cases later : bestBy less rest with
    | none => simp_all [bestBy]
    | some candidate =>
      by_cases better : less item candidate = true
      · have same : candidate = best := by simpa [bestBy, later, better] using found
        subst best
        exact List.mem_cons_of_mem _ (ih later)
      · simp_all [bestBy]

theorem bestBy_maximal {Item : Type} {less : Item → Item → Bool}
    (irrefl : ∀ item, less item item = false)
    (flip : ∀ a b, less a b = true → less b a = false)
    (trans : ∀ a b c, less a b = false → less b c = false → less a c = false)
    {items : List Item} {best candidate : Item} (found : bestBy less items = some best)
    (member : candidate ∈ items) : less best candidate = false := by
  induction items generalizing best with
  | nil => simp at member
  | cons item rest ih =>
    cases later : bestBy less rest with
    | none =>
      have empty : rest = [] := by
        cases rest with
        | nil => rfl
        | cons first tail =>
          cases h : bestBy less tail <;> simp [bestBy, h] at later
          split at later <;> contradiction
      simp_all [bestBy]
    | some picked =>
      by_cases better : less item picked = true
      · have same : picked = best := by simpa [bestBy, later, better] using found
        subst best
        rcases List.mem_cons.mp member with rfl | inRest
        · exact flip _ _ better
        · exact ih later inRest
      · have same : item = best := by simpa [bestBy, later, better] using found
        subst best
        rcases List.mem_cons.mp member with rfl | inRest
        · exact irrefl _
        · exact trans _ _ _ (by simpa using better) (ih later inRest)

def fencedCurrent (requested : Ballot) (ensemble : Ensemble) (votes : Votes) : Option Ballot :=
  bestBy (fun left right => left.epoch < right.epoch)
    ((keepers ensemble).filterMap (fun keeper => fenceWitness requested (votes keeper)))

theorem fenced_current_witnessed (requested : Ballot) (ensemble : Ensemble) (votes : Votes)
    (current : Ballot) (fenced : fencedCurrent requested ensemble votes = some current) :
    (∃ keeper ∈ keepers ensemble, votes keeper = some (.fenced current)) ∧
      requested.epoch ≤ current.epoch ∧ current ≠ requested := by
  obtain ⟨keeper, member, witness⟩ := List.mem_filterMap.mp (bestBy_mem fenced)
  cases vote : votes keeper with
  | none => simp [fenceWitness, vote] at witness
  | some reply =>
    cases reply <;> simp [fenceWitness, vote] at witness
    obtain ⟨eligible, rfl⟩ := witness
    exact ⟨⟨keeper, member, vote⟩, eligible⟩

theorem fenced_current_is_maximum (requested : Ballot) (ensemble : Ensemble) (votes : Votes)
    (current other : Ballot) (fenced : fencedCurrent requested ensemble votes = some current)
    (keeper : KeeperId) (member : keeper ∈ keepers ensemble)
    (witness : fenceWitness requested (votes keeper) = some other) : other.epoch ≤ current.epoch := by
  have best := bestBy_maximal (less := fun l r : Ballot => decide (l.epoch < r.epoch))
    (by simp) (by simp; omega) (by simp; omega) fenced (List.mem_filterMap.mpr ⟨keeper, member, witness⟩)
  simpa using best

def reportsFenced (requested : Ballot) (ensemble : Ensemble) (votes : Votes) : Bool :=
  majority ensemble (fun keeper => (fenceWitness requested (votes keeper)).isSome)

def activity : Option Vote → Option Nat
  | some (.active quietMs) => some quietMs
  | _ => none

def activityVote (requested : Ballot) (vote : Option Vote) : Bool :=
  (activity vote).isSome || (decide (requested.tenure = .custody) && (fenceWitness requested vote).isSome)

def reportsActive (requested : Ballot) (ensemble : Ensemble) (votes : Votes) : Bool :=
  let eligible := keepers ensemble
  eligible.all (fun keeper => (votes keeper).isSome) &&
    eligible.any (fun keeper => (activity (votes keeper)).isSome) &&
    majority ensemble (fun keeper => activityVote requested (votes keeper))

def activityDuration (ensemble : Ensemble) (votes : Votes) : Option Nat :=
  bestBy (fun earlier later => earlier < later)
    ((keepers ensemble).filterMap fun keeper => activity (votes keeper))

theorem reports_active_duration_exists (requested : Ballot) (ensemble : Ensemble) (votes : Votes)
    (reported : reportsActive requested ensemble votes = true) :
    ∃ ms, activityDuration ensemble votes = some ms := by
  have explicit := (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp reported).1).2
  obtain ⟨keeper, member, seen⟩ := List.any_eq_true.mp explicit
  obtain ⟨ms, witnessed⟩ := Option.isSome_iff_exists.mp seen
  have received : ms ∈ (keepers ensemble).filterMap (fun keeper => activity (votes keeper)) :=
    List.mem_filterMap.mpr ⟨keeper, member, witnessed⟩
  unfold activityDuration
  generalize copied : ((keepers ensemble).filterMap fun keeper => activity (votes keeper)) = replies at received ⊢
  cases replies with
  | nil => simp at received
  | cons first rest =>
    cases later : bestBy (fun (left right : Nat) => decide (left < right)) rest <;>
      simp [bestBy, later]
    split <;> simp

theorem activity_duration_witness {ensemble : Ensemble} {votes : Votes} {quietMs : Nat}
    (duration : activityDuration ensemble votes = some quietMs) :
    ∃ keeper ∈ keepers ensemble, votes keeper = some (.active quietMs) := by
  obtain ⟨keeper, member, selected⟩ := List.mem_filterMap.mp (bestBy_mem duration)
  have exactReply (reply : Option Vote) : activity reply = some quietMs → reply = some (.active quietMs) := by
    intro selected
    cases reply with
    | none => simp [activity] at selected
    | some result => cases result <;> simp_all [activity]
  exact ⟨keeper, member, exactReply (votes keeper) selected⟩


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
  else if reportsActive requested ensemble votes then (activityDuration ensemble votes).map Result.active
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
  | .active quietMs => reportsActive requested ensemble votes = true ∧
      activityDuration ensemble votes = some quietMs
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
      cases duration : activityDuration ensemble votes with
      | none => simp [duration] at classified
      | some quietMs =>
        simp [duration] at classified
        subst result
        exact ⟨active, duration⟩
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

theorem writer_activity_requires_majority {requested : Ballot} {ensemble : Ensemble} {votes : Votes}
    (writer : requested.tenure = .writer) (reported : reportsActive requested ensemble votes = true) :
    majority ensemble (fun keeper => (activity (votes keeper)).isSome) = true := by
  have enough := (Bool.and_eq_true_iff.mp reported).2
  simpa [activityVote, writer] using enough

#print axioms bestBy_mem
#print axioms bestBy_maximal
#print axioms fenced_current_witnessed
#print axioms fenced_current_is_maximum
#print axioms definite_requires_quorum
#print axioms active_requires_no_pending

end Logkeeper.Kernel.Outcome
