import Logkeeper.Kernel.Outcome

namespace Logkeeper.Kernel.Observe

set_option autoImplicit false
set_option warningAsError true

inductive Mode where
  | acknowledged
  | linearizable (caller : Option Ballot)
  deriving DecidableEq, Repr

structure Sample where
  len : Nat
  cut : Nat
  floor : Lsn
  promised : Option Ballot
  synced : Option Ballot
  ended : Bool
  retainedBytes : Nat
  links : List Link
  deriving DecidableEq, Repr

structure View where
  cut : Nat
  head : Lsn
  floor : Lsn
  epoch : Option Nat
  tenure : Option Tenure
  mine : Bool
  ended : Bool
  retainedBytes : Nat
  deriving DecidableEq, Repr

inductive Answer where
  | observed (sample : Sample)
  | refused (vote : Outcome.Vote)
  deriving DecidableEq, Repr

inductive Phase where
  | sampling
  | confirming (ballot : Option Ballot) (target : Nat)
  | done
  deriving DecidableEq, Repr

inductive Slot where
  | pending (rpc : Nat)
  | answered (answer : Answer)
  deriving DecidableEq, Repr

structure State where
  genesis : Genesis
  known : List Link
  mode : Mode
  retries : Nat
  phase : Phase := .sampling
  discovered : List (List Link) := []
  contacted : List KeeperId := []
  slots : KeeperId → Option Slot := fun _ => none
  nextRpc : Nat := 0

inductive Result where
  | ok (source : KeeperId) (view : View)
  | locate
  | unauthorized
  | unavailable
  deriving DecidableEq, Repr

inductive Effect (Payload : Type) where
  | send (rpc : Nat) (keeper : KeeperId) (request : KRequest Payload)
  | complete (result : Result)
  deriving DecidableEq, Repr

inductive Event (Payload : Type) where
  | contact (keeper : KeeperId)
  | reply (rpc : Nat) (keeper : KeeperId) (reply : KReply Payload)
  | expired (rpc : Nat) (keeper : KeeperId)
  | evaluate
  | exhaust
  deriving DecidableEq, Repr

abbrev Transition (Payload : Type) := State × List (Effect Payload)

variable {Payload : Type}

def start (genesis : Genesis) (known : List Link) (mode : Mode) (retries : Nat) : State :=
  { genesis, known, mode, retries }

def required (state : State) : List Ensemble :=
  namedEnsembles state.genesis state.known state.discovered

def samples (state : State) (keeper : KeeperId) : Option Sample :=
  match state.slots keeper with
  | some (.answered (.observed sample)) => some sample
  | _ => none

def votes (state : State) : Outcome.Votes := fun keeper =>
  match state.slots keeper with
  | some (.answered (.observed _)) => some .ok
  | some (.answered (.refused vote)) => some vote
  | _ => none

/-- The entry position of a link counts both preceding records (its `at`
header) and preceding links. Accepted links past the cut stay discovery-only. -/
def committedChain (known : List Link) (sample : Sample) : List Link :=
  ((known ++ sample.links).zipIdx.takeWhile (fun (link, index) => link.at + index < sample.cut)).map Prod.fst

private def lastSeal (chain : List Link) : Option Link :=
  chain.reverse.find? fun link => match link with | .seal .. => true | _ => false

def view (known : List Link) (caller : Option Ballot) (sample : Sample) : View :=
  let chain := committedChain known sample
  let sealLink := lastSeal chain
  let tenure := sealLink.bind fun link => match link with | .seal _ _ _ tenure => some tenure | _ => none
  let mine := caller.any fun ballot =>
    sample.promised == some ballot && sample.synced == some ballot && sealLink.any (Link.isSeal ballot)
  ⟨sample.cut, sample.cut - chain.length, sample.floor, sealLink.map Link.epoch, tenure, mine,
    sample.ended, sample.retainedBytes⟩

private def usable (state : State) (sample : Sample) : Bool :=
  let head := (view state.known none sample).head
  0 < sample.floor && sample.floor ≤ head + 1 && sample.cut ≤ sample.len

private def picked (state : State) (eligible : Sample → Bool) : List (KeeperId × Sample) :=
  state.contacted.filterMap fun keeper => do
    let sample ← samples state keeper
    if eligible sample then some (keeper, sample) else none

private def best (better : Sample → Sample → Bool) : List (KeeperId × Sample) → Option (KeeperId × Sample)
  | [] => none
  | item :: rest =>
    match best better rest with
    | none => some item
    | some later => if better later.2 item.2 then some item else some later

def eligible (ballot : Option Ballot) (sample : Sample) : Bool :=
  sample.promised == ballot && sample.synced == ballot

private def quorum (state : State) (select : Sample → Bool) : Bool :=
  Outcome.quorate (required state) (fun keeper => (samples state keeper).any select)

def sampleTarget (state : State) : Option (Option Ballot × Nat) := do
  let (_, newest) ← best (fun previous next =>
    compare (previous.promised.map Ballot.epoch) (next.promised.map Ballot.epoch) == .lt)
    (picked state fun _ => true)
  let ballot := newest.promised
  if quorum state (eligible ballot) then
    let target := (picked state (eligible ballot)).foldl (fun cut (_, sample) => max cut sample.len) 0
    some (ballot, target)
  else none

def acknowledged (state : State) : Option (KeeperId × View) := do
  if !quorum state (usable state) then none else do
    let (keeper, sample) ← best (fun previous next => previous.cut < next.cut) (picked state (usable state))
    some (keeper, view state.known none sample)

def confirmable (state : State) (ballot : Option Ballot) (target : Nat) (sample : Sample) : Bool :=
  eligible ballot sample && usable state sample && target ≤ sample.cut

def confirmed (state : State) (caller ballot : Option Ballot) (target : Nat) : Option (KeeperId × View) := do
  let select := confirmable state ballot target
  if !quorum state select then none else do
    let (keeper, sample) ← best (fun previous next => previous.cut < next.cut) (picked state select)
    some (keeper, view state.known caller sample)

/-- A confirming round can advance publication past the pinned target but does
not move the target to a newly sampled, still uncommitted tail. -/
def result (state : State) : Option (KeeperId × View) :=
  match state.mode, state.phase with
  | .acknowledged, .sampling => acknowledged state
  | .linearizable caller, .sampling =>
    (sampleTarget state).bind fun (ballot, target) => confirmed state caller ballot target
  | .linearizable caller, .confirming ballot target => confirmed state caller ballot target
  | _, _ => none

private def contact (state : State) (keeper : KeeperId) : Transition Payload :=
  if (state.slots keeper).isSome || !(required state).any (fun group => (Outcome.keepers group).contains keeper) then
    (state, [])
  else
    let rpc := state.nextRpc
    let ballot := match state.mode with | .acknowledged => none | .linearizable caller => caller
    let next := { state with
      contacted := keeper :: state.contacted
      slots := Outcome.put state.slots keeper (some (.pending rpc))
      nextRpc := rpc + 1 }
    (next, [.send rpc keeper (.observe ballot state.known.length)])

private def receive (state : State) (rpc : Nat) (keeper : KeeperId)
    (reply : Option (KReply Payload)) : State :=
  if state.slots keeper ≠ some (.pending rpc) then state else
    let answer := match reply with
      | some (.observed len cut floor promised synced ended retainedBytes _ links) =>
        Answer.observed ⟨len, cut, floor, promised, synced, ended, retainedBytes, links⟩
      | _ => .refused ((reply.map Outcome.refusal).getD .unavailable)
    let next := { state with slots := Outcome.put state.slots keeper (some (.answered answer)) }
    match answer with
    | .refused _ => next
    | .observed sample =>
      let found := namedEnsembles state.genesis state.known [sample.links]
      if found.any (fun ensemble => !(required state).contains ensemble) then
        { next with phase := .sampling, discovered := sample.links :: state.discovered }
      else next

private def settle (state : State) (result : Result) : Transition Payload :=
  ({ state with phase := .done }, [.complete result])

private def allSettled (state : State) : Bool :=
  (required state).all fun ensemble => (Outcome.keepers ensemble).all fun keeper => (votes state keeper).isSome

private def retry (state : State) (phase : Phase) : Transition Payload :=
  if state.retries = 0 then settle state .unavailable else
    ({ state with
      phase := phase
      retries := state.retries - 1
      slots := fun _ => none
      contacted := [] }, [])

private def evaluate (state : State) : Transition Payload :=
  if let some (keeper, view) := result state then settle state (.ok keeper view)
  else if Outcome.missingMajority (state.known.foldl applyLink state.genesis.members) (votes state) then
    settle state .locate
  else if (required state).any (fun ensemble => Outcome.reportsUnauthorized ensemble (votes state)) then
    settle state .unauthorized
  else if !allSettled state then (state, [])
  else
    match state.mode, state.phase with
    | .acknowledged, _ => settle state .unavailable
    | .linearizable _, .sampling =>
      match sampleTarget state with
      | some (ballot, target) => retry state (.confirming ballot target)
      | none => retry state .sampling
    | .linearizable _, .confirming ballot target =>
      -- A higher promise may never publish the older ballot. Re-sample only
      -- when this round has evidence that it must use a later ballot.
      let higher := (picked state fun sample =>
        compare (ballot.map Ballot.epoch) (sample.promised.map Ballot.epoch) == .lt).isEmpty == false
      retry state (if higher then .sampling else .confirming ballot target)
    | _, .done => (state, [])

def advance (state : State) (event : Event Payload) : Transition Payload :=
  if state.phase = .done then (state, []) else
    match event with
    | .contact keeper => contact state keeper
    | .reply rpc keeper reply => (receive state rpc keeper (some reply), [])
    | .expired rpc keeper => (receive state rpc keeper (none : Option (KReply Payload)), [])
    | .evaluate => evaluate state
    | .exhaust => settle state .unavailable

def Step (before : State) (event : Event Payload) (after : State) (effects : List (Effect Payload)) : Prop :=
  advance before event = (after, effects)

theorem acknowledged_needs_majorities (state : State) (keeper : KeeperId) (answer : View)
    (observed : acknowledged state = some (keeper, answer)) : quorum state (usable state) = true := by
  cases majority : quorum state (usable state) <;> simp_all [acknowledged]

theorem confirmation_needs_publication (state : State) (caller ballot : Option Ballot) (target : Nat)
    (keeper : KeeperId) (answer : View)
    (observed : confirmed state caller ballot target = some (keeper, answer)) :
    quorum state (confirmable state ballot target) = true := by
  cases majority : quorum state (confirmable state ballot target) <;> simp_all [confirmed]

theorem contact_is_read_only (state : State) (keeper target : KeeperId) (rpc : Nat)
    (request : KRequest Payload) (send : Effect.send rpc target request ∈ (contact state keeper).2) :
    ∃ ballot, request = .observe ballot state.known.length := by
  unfold contact at send
  split at send
  · simp at send
  · simp only [List.mem_singleton, Effect.send.injEq] at send
    exact ⟨_, send.2.2⟩

#print axioms acknowledged_needs_majorities
#print axioms confirmation_needs_publication
#print axioms contact_is_read_only

end Logkeeper.Kernel.Observe
