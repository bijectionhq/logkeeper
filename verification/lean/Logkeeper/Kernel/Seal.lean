import Logkeeper.Kernel.Holder

namespace Logkeeper.Kernel.Seal

set_option autoImplicit false
set_option warningAsError true

variable {Payload : Type}

open Holder (Ticket)

structure Grant where
  synced : Option Ballot
  len : Nat
  cut : Nat
  floor : Lsn
  deriving DecidableEq, Repr

inductive Lane (Payload : Type) where
  | promising (rpc : Ticket)
  | fetching (rpc : Ticket) (grant : Grant) (fetched : List (Entry Payload)) (requested : Nat)
  | ready (grant : Grant) (log : List (Entry Payload))
  | refused (vote : Outcome.Vote)
  deriving DecidableEq, Repr

structure Recovery (Payload : Type) where
  winner : KeeperId
  grant : Grant
  adopted : List (Entry Payload)
  seed : List (Entry Payload)
  inheritedCut : Nat
  floor : Lsn
  deriving DecidableEq, Repr

inductive Phase (Payload : Type) where
  | recovering
  | installing (holder : Holder.State Payload)
  | done

structure State (Payload : Type) where
  genesis : Genesis
  known : List Link
  ballot : Ballot
  guard : Guard
  fetchLimit : Nat
  phase : Phase Payload := .recovering
  lanes : KeeperId → Option (Lane Payload) := fun _ => none
  contacted : List KeeperId := []
  nextRpc : Ticket := 0

inductive Result (Payload : Type) where
  | sealed (holder : Holder.State Payload) (head floor : Lsn) (ensemble : Ensemble) (ended : Option Lsn)
  | fenced (promise : Ballot)
  | active (quietMs : Nat)
  | unauthorized
  | locate
  | unavailable

inductive Effect (Payload : Type) where
  | send (rpc : Ticket) (keeper : KeeperId) (request : KRequest Payload)
  | seeded (recovery : Recovery Payload)
  | complete (result : Result Payload)

inductive Event (Payload : Type) where
  | contact (keeper : KeeperId)
  | reply (rpc : Ticket) (keeper : KeeperId) (reply : KReply Payload)
  | expired (rpc : Ticket) (keeper : KeeperId)
  | elect
  | drive (keeper : KeeperId) (maxEntries : Nat)
  | renew (keeper : KeeperId)
  | finish
  | exhaust

abbrev Transition (Payload : Type) := State Payload × List (Effect Payload)

def start (genesis : Genesis) (known : List Link) (ballot : Ballot) (guard : Guard) (fetchLimit : Nat) :
    State Payload :=
  { genesis, known, ballot, guard, fetchLimit := max 1 fetchLimit }

def readyCopies (state : State Payload) : List (KeeperId × Grant × List (Entry Payload)) :=
  state.contacted.filterMap fun keeper =>
    match state.lanes keeper with
    | some (.ready grant log) => some (keeper, grant, log)
    | _ => none

/-- Keep the discoveries from every fetched copy, including copies that lose
rank election. Each suffix is interpreted starting at the known ensemble. -/
def required (state : State Payload) : List Ensemble :=
  namedEnsembles state.genesis state.known <|
    (readyCopies state).map fun (_, _, log) => (links log).drop state.known.length

def votes (state : State Payload) : Outcome.Votes := fun keeper =>
  match state.lanes keeper with
  | some (.ready ..) => some .ok
  | some (.refused vote) => some vote
  | _ => none

private def replacing (state : State Payload) (keeper : KeeperId) (lane : Lane Payload) : State Payload :=
  { state with lanes := Outcome.put state.lanes keeper (some lane) }

private def contact (state : State Payload) (keeper : KeeperId) : Transition Payload :=
  if (state.lanes keeper).isSome || !(required state).any (fun group => (Outcome.keepers group).contains keeper) then
    (state, [])
  else
    let rpc := state.nextRpc
    let next := { state with contacted := keeper :: state.contacted, nextRpc := rpc + 1 }
    (replacing next keeper (.promising rpc), [.send rpc keeper (.promise state.ballot state.guard)])

private def fetch (state : State Payload) (keeper : KeeperId) (grant : Grant)
    (fetched : List (Entry Payload)) : Transition Payload :=
  if fetched.length = grant.len then (replacing state keeper (.ready grant fetched), [])
  else
    let rpc := state.nextRpc
    let requested := min state.fetchLimit (grant.len - fetched.length)
    let next := replacing { state with nextRpc := rpc + 1 } keeper (.fetching rpc grant fetched requested)
    (next, [.send rpc keeper (.fetch state.ballot fetched.length requested)])

private def receive (state : State Payload) (rpc : Ticket) (keeper : KeeperId)
    (reply : Option (KReply Payload)) : Transition Payload :=
  let refused := (replacing state keeper (.refused ((reply.map Outcome.refusal).getD .unavailable)), [])
  match state.lanes keeper with
  | some (.promising pending) =>
    if rpc ≠ pending then (state, [])
    else
      match reply with
      | some (.promised synced len cut floor) =>
        if cut ≤ len then fetch state keeper ⟨synced, len, cut, floor⟩ [] else refused
      | _ => refused
  | some (.fetching pending grant fetched requested) =>
    if rpc ≠ pending then (state, [])
    else
      match reply with
      | some (.entries offset entries) =>
        if offset = fetched.length && !entries.isEmpty && entries.length ≤ requested then
          fetch state keeper grant (fetched ++ entries)
        else refused
      | _ => refused
  | _ => (state, [])

private def epochKey : Option Nat → Nat
  | none => 0
  | some epoch => epoch + 1

def rankBefore (left right : Grant) : Bool :=
  let (leftEpoch, leftLen) := rank left.synced left.len
  let (rightEpoch, rightLen) := rank right.synced right.len
  decide (epochKey leftEpoch < epochKey rightEpoch ∨
    (epochKey leftEpoch = epochKey rightEpoch ∧ leftLen < rightLen))

abbrev Copy (Payload : Type) := KeeperId × Grant × List (Entry Payload)

/-- Unranked learners can supply links for discovery but cannot supply an
accepted history. Keep one empty-history candidate for a fresh stream. -/
def rankableCopies (copies : List (Copy Payload)) : List (Copy Payload) :=
  copies.map fun (keeper, grant, log) =>
    if grant.synced.isSome then (keeper, grant, log)
    else (keeper, { grant with len := 0, cut := 0 }, [])

def winner (copies : List (Copy Payload)) : Option (Copy Payload) :=
  Outcome.bestBy (fun first second => rankBefore first.2.1 second.2.1) (rankableCopies copies)

theorem winner_rank_maximal (copies : List (Copy Payload)) (elected contender : Copy Payload)
    (selected : winner copies = some elected) (present : contender ∈ rankableCopies copies) :
    rankBefore elected.2.1 contender.2.1 = false := by
  apply Outcome.bestBy_maximal (less := fun (first second : Copy Payload) => rankBefore first.2.1 second.2.1)
    _ _ _ selected present
  · simp [rankBefore, rank]
  · intro left right ordered
    dsimp only [rankBefore, rank] at ordered ⊢
    have ascends := of_decide_eq_true ordered
    apply decide_eq_false
    omega
  · intro left middle right first second
    dsimp only [rankBefore, rank] at first second ⊢
    have leftBound := of_decide_eq_false first
    have rightBound := of_decide_eq_false second
    apply decide_eq_false
    omega

private def witnessedCut [DecidableEq Payload] (adopted : List (Entry Payload)) (copy : Copy Payload) : Nat :=
  let (_, grant, log) := copy
  if log.take grant.cut = adopted.take grant.cut && grant.cut ≤ adopted.length then grant.cut else 0

def promiseMajorities (state : State Payload) : Bool :=
  Outcome.quorate (required state) (fun keeper => votes state keeper == some .ok)

private def settled (state : State Payload) : Bool :=
  (required state).all fun group => (Outcome.keepers group).all fun keeper => (votes state keeper).isSome

def recover [DecidableEq Payload] (state : State Payload) : Option (Recovery Payload) := do
  if !promiseMajorities state || !settled state then none else do
    let copies := readyCopies state
    let (keeper, grant, adopted) ← winner copies
    if (links adopted).take state.known.length ≠ state.known then none else do
      let size := (records adopted).length
      let ballot := state.ballot
      let sealLink := Link.seal ballot.epoch size ballot.proposal ballot.tenure
      let fresh := decide (ValidNext state.genesis adopted sealLink)
      -- An identical retry can finish an interrupted seal whose own link is
      -- already the final entry. It cannot issue again after that link.
      if !fresh && (grant.synced ≠ some ballot || adopted.getLast? ≠ some (.link sealLink)) then none else do
        let seed := if fresh then adopted ++ [.link sealLink] else adopted
        let knownCut := (state.known.getLast?.map (fun link => link.at + state.known.length)).getD 0
        let inheritedCut := copies.foldl (fun cut copy => max cut (witnessedCut adopted copy)) knownCut
        let floor := copies.foldl (fun floor (_, grant, _) => max floor grant.floor) 1
        if inheritedCut ≤ adopted.length && floor ≤ size + 1 then
          some ⟨keeper, grant, adopted, seed, min inheritedCut (seed.length - 1), floor⟩
        else none

/-- Links commit the proposal and tenure. At an equal epoch those fields must
distinguish the published ballot, since the link omits transport identity. -/
def excludesBallot (requested : Ballot) : Link → Bool
  | .seal epoch _ proposal tenure =>
      decide (requested.epoch < epoch ∨ (requested.epoch = epoch ∧
        (requested.proposal ≠ proposal ∨ requested.tenure ≠ tenure)))
  | _ => false

def knownFence (state : State Payload) : Bool :=
  state.known.any (excludesBallot state.ballot)

def report (state : State Payload) : Option (Result Payload) :=
  match state.phase with
  | .recovering =>
    if (required state).any (fun ensemble => Outcome.missingMajority ensemble (votes state)) then some .locate
    else
      match Outcome.classify state.ballot (required state) (votes state) false with
      | .fenced promise => if knownFence state then some (.fenced promise) else some .locate
      | .active quietMs => some (.active quietMs)
      | .unauthorized => some .unauthorized
      | _ => if settled state then some .unavailable else none
  | _ => none

private def elect [DecidableEq Payload] (state : State Payload) : Transition Payload :=
  match recover state with
  | some recovery =>
    let holder := Holder.ofSeed state.genesis state.ballot recovery.seed recovery.inheritedCut recovery.floor
      state.guard
    let holder := { holder with nextRpc := state.nextRpc }
    ({ state with phase := .installing holder }, [.seeded recovery])
  | none =>
    match report state with
    | some result => ({ state with phase := .done }, [.complete result])
    | none => (state, [])

private def install (state : State Payload) (transition : Holder.Transition Payload) : Transition Payload :=
  let (holder, effects) := transition
  ({ state with phase := .installing holder }, effects.filterMap fun effect =>
    match effect with
    | .send rpc keeper request => some (.send rpc keeper request)
    | _ => none)

def phaseNext [DecidableEq Payload] (state : State Payload) (event : Event Payload) : Transition Payload :=
  match state.phase, event with
  | .recovering, .contact keeper => contact state keeper
  | .recovering, .reply rpc keeper reply => receive state rpc keeper (some reply)
  | .recovering, .expired rpc keeper => receive state rpc keeper none
  | .recovering, .elect => elect state
  | .installing holder, .drive keeper limit => install state (Holder.drive holder keeper limit)
  | .installing holder, .renew keeper => install state (Holder.renew holder keeper)
  | .installing holder, .reply rpc keeper reply => install state (Holder.receive holder rpc keeper (some reply))
  | .installing holder, .expired rpc keeper => install state (Holder.receive holder rpc keeper none)
  | .installing holder, .finish =>
    if holder.issued.length ≤ Holder.published holder then
      let result := Result.sealed holder (Holder.head holder) holder.floor (Holder.governing holder)
        (endSize (links holder.issued))
      ({ state with phase := .done }, [.complete result])
    else (state, [])
  | .done, _ => (state, [])
  | _, .exhaust => ({ state with phase := .done }, [.complete .unavailable])
  | _, _ => (state, [])

def advance [DecidableEq Payload] (state : State Payload) (event : Event Payload) : Transition Payload :=
  phaseNext state event

def Step [DecidableEq Payload] (before : State Payload) (event : Event Payload)
    (after : State Payload) (effects : List (Effect Payload)) : Prop :=
  advance before event = (after, effects)

theorem seal_needs_majorities [DecidableEq Payload] (state : State Payload) (recovery : Recovery Payload)
    (recovered : recover state = some recovery) (ensemble : Ensemble) (named : ensemble ∈ required state) :
    Majority (Outcome.keepers ensemble) (fun keeper => votes state keeper == some .ok) := by
  have quorate : promiseMajorities state = true := by
    cases enough : promiseMajorities state <;> simp_all [recover]
  simp only [promiseMajorities, Outcome.quorate, Bool.and_eq_true, List.all_eq_true] at quorate
  exact of_decide_eq_true (quorate.2 ensemble named)

theorem contact_carries_guard (state : State Payload) (keeper : KeeperId)
    (rpc : Ticket) (target : KeeperId) (request : KRequest Payload)
    (sent : Effect.send rpc target request ∈ (contact state keeper).2) :
    target = keeper ∧ request = .promise state.ballot state.guard := by
  dsimp only [contact] at sent
  split at sent
  · simp at sent
  · simp only [List.mem_singleton, Effect.send.injEq] at sent
    exact sent.2

theorem no_definite_report_during_install (state : State Payload) (holder : Holder.State Payload)
    (installing : state.phase = .installing holder) : report state = none := by
  simp [report, installing]

theorem reported_fence_requires_known_seal (state : State Payload) (promise : Ballot)
    (reported : report state = some (.fenced promise)) :
    ∃ link ∈ state.known, excludesBallot state.ballot link = true := by
  have witnessed : knownFence state = true := by
    cases phase : state.phase <;> simp only [report, phase] at reported
    · split at reported
      · simp at reported
      · split at reported
        · split at reported
          · assumption
          · simp at reported
        · simp at reported
        · simp at reported
        · split at reported <;> simp at reported
    · simp at reported
    · simp at reported
  exact List.any_eq_true.mp witnessed

theorem reported_activity_witness (state : State Payload) (quietMs : Nat)
    (reported : report state = some (.active quietMs)) :
    ∃ ensemble ∈ required state, ∃ keeper ∈ Outcome.keepers ensemble,
      votes state keeper = some (.active quietMs) := by
  have classified : Outcome.classify state.ballot (required state) (votes state) false = .active quietMs := by
    cases phase : state.phase <;> simp only [report, phase] at reported
    · split at reported
      · simp at reported
      · split at reported
        · split at reported <;> simp at reported
        · rename_i duration actual
          cases reported
          exact actual
        · simp at reported
        · split at reported <;> simp at reported
    · simp at reported
    · simp at reported
  have evidence := Outcome.definite_requires_quorum state.ballot (required state) (votes state) false
  rw [classified] at evidence
  obtain ⟨ensemble, named, _, duration⟩ := evidence
  obtain ⟨keeper, member, voted⟩ := Outcome.activity_duration_witness duration
  exact ⟨ensemble, named, keeper, member, voted⟩

#print axioms winner_rank_maximal
#print axioms seal_needs_majorities
#print axioms contact_carries_guard
#print axioms no_definite_report_during_install
#print axioms reported_fence_requires_known_seal

end Logkeeper.Kernel.Seal
