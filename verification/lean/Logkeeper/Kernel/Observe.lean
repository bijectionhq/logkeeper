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

structure Target where
  ballot : Option Ballot
  cut : Nat
  floor : Lsn
  deriving DecidableEq, Repr

inductive Phase where
  | sampling
  | confirming (target : Target)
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
  observedCut : Nat := 0
  observedFloor : Lsn := 1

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
  { genesis, known, mode, retries,
    observedCut := (known.getLast?.map (fun link => link.at + known.length)).getD 0 }

/-- Locate can replace the verified chain during one observation. Receipt
tickets and the sampled committed bounds span the whole call. -/
def restart (previous : State) (known : List Link) (retries : Nat) : State :=
  let next := start previous.genesis known previous.mode retries
  { next with
    observedCut := max previous.observedCut next.observedCut
    observedFloor := previous.observedFloor
    nextRpc := previous.nextRpc }

theorem restart_retains_frontier (previous : State) (known : List Link) (retries : Nat) :
    previous.observedCut ≤ (restart previous known retries).observedCut ∧
    (restart previous known retries).observedFloor = previous.observedFloor ∧
    (restart previous known retries).nextRpc = previous.nextRpc :=
  ⟨Nat.le_max_left _ _, rfl, rfl⟩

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

def committedEnsemble (state : State) (sample : Sample) : Ensemble :=
  (committedChain state.known sample).foldl applyLink state.genesis.members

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

def eligible (ballot : Option Ballot) (sample : Sample) : Bool :=
  sample.promised == ballot && sample.synced == ballot

private def quorum (state : State) (select : Sample → Bool) : Bool :=
  Outcome.quorate (required state) (fun keeper => (samples state keeper).any select)

def observedQuorums (state : State) : Bool := quorum state (fun _ => true)

private def samplingCandidate (state : State) (sample : Sample) : Bool :=
  eligible sample.promised sample &&
    Outcome.majority (committedEnsemble state sample) (fun keeper =>
      (samples state keeper).any (eligible sample.promised))

def sampleTarget (state : State) : Option Target := do
  if !observedQuorums state then none else do
    let (_, newest) ← Outcome.bestBy (fun (_, previous) (_, next) =>
      compare (previous.promised.map Ballot.epoch) (next.promised.map Ballot.epoch) == .lt)
      (picked state (samplingCandidate state))
    let copies := picked state (fun _ => true)
    let cut := copies.foldl (fun cut (_, sample) =>
      max cut (if eligible newest.promised sample then sample.len else sample.cut)) 0
    let floor := copies.foldl (fun floor (_, sample) =>
      if eligible newest.promised sample then max floor sample.floor else floor) 1
    some ⟨newest.promised, cut, floor⟩

def acknowledged (state : State) : Option (KeeperId × View) := do
  if !quorum state (usable state) then none else do
    let (keeper, sample) ← Outcome.bestBy (fun (_, previous) (_, next) => previous.cut < next.cut)
      (picked state (usable state))
    some (keeper, view state.known none sample)

def confirmable (state : State) (target : Target) (sample : Sample) : Bool :=
  eligible target.ballot sample && usable state sample && target.cut ≤ sample.cut && target.floor ≤ sample.floor

/-- The selected committed ensemble publishes the cut and floor. Earlier
ensembles are sampled for discovery even after their removed lanes stop advancing. -/
def publicationMajority (state : State) (ballot : Option Ballot) (sample : Sample) : Bool :=
  Outcome.majority (committedEnsemble state sample) (fun keeper =>
    (samples state keeper).any (confirmable state ⟨ballot, sample.cut, sample.floor⟩))

def coversObservedFrontier (state : State) (sample : Sample) : Bool :=
  state.observedCut ≤ sample.cut && state.observedFloor ≤ sample.floor

private def publishable (state : State) (target : Target) (sample : Sample) : Bool :=
  confirmable state target sample && publicationMajority state target.ballot sample &&
    coversObservedFrontier state sample

def confirmed (state : State) (caller : Option Ballot) (target : Target) : Option (KeeperId × View) := do
  if !observedQuorums state then none else do
    let (keeper, sample) ← Outcome.bestBy (fun (_, previous) (_, next) =>
      previous.floor < next.floor || (previous.floor == next.floor && previous.cut < next.cut))
      (picked state (publishable state target))
    some (keeper, view state.known caller sample)

/-- A confirming round can advance publication past the pinned cut and floor.
New accepted entries leave the pinned target unchanged. -/
def result (state : State) : Option (KeeperId × View) :=
  match state.mode, state.phase with
  | .acknowledged, .sampling => acknowledged state
  | .linearizable caller, .sampling => (sampleTarget state).bind (confirmed state caller)
  | .linearizable caller, .confirming target => confirmed state caller target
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

private def noteObservation (state : State) (sample : Sample) : State :=
  match state.mode with
  | .linearizable _ =>
    if usable state sample then
      { state with
        observedCut := max state.observedCut sample.cut
        observedFloor := max state.observedFloor sample.floor }
    else state
  | .acknowledged => state

private theorem noteObservation_slots (state : State) (sample : Sample) :
    (noteObservation state sample).slots = state.slots := by
  cases mode : state.mode <;> simp only [noteObservation, mode]
  split <;> rfl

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
      let next := noteObservation next sample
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
  else if (required state).any (fun ensemble => Outcome.missingMajority ensemble (votes state)) then
    settle state .locate
  else if (required state).any (fun ensemble => Outcome.reportsUnauthorized ensemble (votes state)) then
    settle state .unauthorized
  else if !allSettled state then (state, [])
  else
    match state.mode, state.phase with
    | .acknowledged, _ => settle state .unavailable
    | .linearizable _, .sampling =>
      match sampleTarget state with
      | some target => retry state (.confirming target)
      | none => retry state .sampling
    | .linearizable _, .confirming target =>
      -- A higher promise may never publish the older ballot. Re-sample only
      -- when this round has evidence that it must use a later ballot.
      let higher := (picked state fun sample =>
        compare (target.ballot.map Ballot.epoch) (sample.promised.map Ballot.epoch) == .lt).isEmpty == false
      retry state (if higher then .sampling else .confirming target)
    | _, .done => (state, [])

def advance (state : State) (event : Event Payload) : Transition Payload :=
  if state.phase = .done then (state, []) else
    match event with
    | .contact keeper => contact state keeper
    | .reply rpc keeper reply => (receive state rpc keeper (some reply), [])
    | .expired rpc keeper => (receive state rpc keeper (none : Option (KReply Payload)), [])
    | .evaluate => evaluate state
    | .exhaust => settle state .unavailable

theorem observed_reply_keeps_sample (state : State) (rpc : Nat) (keeper : KeeperId)
    (sample : Sample) (idle : Nat) (active : state.phase ≠ .done)
    (pending : state.slots keeper = some (.pending rpc)) :
    let reply : KReply Payload := .observed sample.len sample.cut sample.floor sample.promised sample.synced
      sample.ended sample.retainedBytes idle sample.links
    samples (advance state (.reply rpc keeper reply)).1 keeper = some sample := by
  dsimp only [advance]
  rw [ite_eq_right active]
  change samples (if state.slots keeper ≠ some (.pending rpc) then _ else _) keeper = _
  rw [ite_eq_right (not_not_intro pending)]
  let accepted := noteObservation
    {state with slots := Outcome.put state.slots keeper (some (.answered (.observed sample)))} sample
  let names := namedEnsembles state.genesis state.known [sample.links]
  change samples
    (if names.any (fun ensemble => !(required state).contains ensemble) then
      {accepted with phase := .sampling, discovered := sample.links :: state.discovered} else accepted)
    keeper = some sample
  have retained : samples accepted keeper = some sample := by
    unfold samples
    simp [accepted, noteObservation_slots, Outcome.put]
  split <;> exact retained

def Step (before : State) (event : Event Payload) (after : State) (effects : List (Effect Payload)) : Prop :=
  advance before event = (after, effects)

theorem acknowledged_needs_majorities (state : State) (keeper : KeeperId) (answer : View)
    (observed : acknowledged state = some (keeper, answer)) : quorum state (usable state) = true := by
  cases majority : quorum state (usable state) <;> simp_all [acknowledged]

private theorem picked_origin (state : State) (eligible : Sample → Bool) (keeper : KeeperId)
    (sample : Sample) (pickedMember : (keeper, sample) ∈ picked state eligible) :
    keeper ∈ state.contacted ∧ samples state keeper = some sample ∧ eligible sample = true := by
  obtain ⟨source, member, selected⟩ := List.mem_filterMap.mp pickedMember
  cases found : samples state source with
  | none => simp [found] at selected
  | some seen =>
    cases admitted : eligible seen <;> simp [found, admitted] at selected
    obtain ⟨rfl, rfl⟩ := selected
    exact ⟨member, found, admitted⟩

theorem acknowledged_origin (state : State) (keeper : KeeperId) (answer : View)
    (observed : acknowledged state = some (keeper, answer)) :
    ∃ sample, samples state keeper = some sample ∧ answer = view state.known none sample := by
  unfold acknowledged at observed
  split at observed
  · contradiction
  · rename_i enough
    generalize selected : Outcome.bestBy (fun (previous next : KeeperId × Sample) => previous.2.cut < next.2.cut)
      (picked state (usable state)) = choice at observed
    cases choice with
    | none => simp at observed
    | some copy =>
      obtain ⟨source, sample⟩ := copy
      have found := picked_origin state (usable state) source sample (Outcome.bestBy_mem selected)
      simp at observed
      obtain ⟨rfl, rfl⟩ := observed
      exact ⟨sample, found.2.1, rfl⟩

theorem confirmed_sample (state : State) (caller : Option Ballot) (target : Target)
    (keeper : KeeperId) (answer : View) (observed : confirmed state caller target = some (keeper, answer)) :
    observedQuorums state = true ∧ ∃ sample, samples state keeper = some sample ∧
      answer = view state.known caller sample ∧ confirmable state target sample = true ∧
      publicationMajority state target.ballot sample = true ∧ coversObservedFrontier state sample = true := by
  unfold confirmed at observed
  split at observed
  · contradiction
  · rename_i enough
    have quorate : observedQuorums state = true := by cases h : observedQuorums state <;> simp_all
    generalize selected : Outcome.bestBy (fun (previous next : KeeperId × Sample) =>
      previous.2.floor < next.2.floor ||
        (previous.2.floor == next.2.floor && previous.2.cut < next.2.cut))
      (picked state (publishable state target)) = choice at observed
    cases choice with
    | none => simp at observed
    | some copy =>
      obtain ⟨source, sample⟩ := copy
      have found := picked_origin state (publishable state target) source sample (Outcome.bestBy_mem selected)
      simp at observed
      obtain ⟨rfl, rfl⟩ := observed
      have published := found.2.2
      simp only [publishable, Bool.and_eq_true] at published
      exact ⟨quorate, sample, found.2.1, rfl, published.1.1, published.1.2, published.2⟩

theorem confirmation_needs_publication (state : State) (caller : Option Ballot) (target : Target)
    (keeper : KeeperId) (answer : View) (observed : confirmed state caller target = some (keeper, answer)) :
    observedQuorums state = true ∧ ∃ sample, samples state keeper = some sample ∧
      target.cut ≤ sample.cut ∧ target.floor ≤ sample.floor ∧
      publicationMajority state target.ballot sample = true := by
  obtain ⟨quorate, sample, received, _, eligible, published, _⟩ :=
    confirmed_sample state caller target keeper answer observed
  simp only [confirmable, Bool.and_eq_true, decide_eq_true_eq] at eligible
  exact ⟨quorate, sample, received, eligible.1.2, eligible.2, published⟩

theorem confirmed_retains_observed_frontier {state : State} {caller : Option Ballot} {target : Target}
    {keeper : KeeperId} {answer : View} (observed : confirmed state caller target = some (keeper, answer)) :
    state.observedCut ≤ answer.cut ∧ state.observedFloor ≤ answer.floor := by
  obtain ⟨_, sample, _, rfl, _, _, frontier⟩ := confirmed_sample state caller target keeper answer observed
  change state.observedCut ≤ sample.cut ∧ state.observedFloor ≤ sample.floor
  simpa only [coversObservedFrontier, Bool.and_eq_true, decide_eq_true_eq] using frontier

theorem contact_is_read_only (state : State) (keeper target : KeeperId) (rpc : Nat)
    (request : KRequest Payload) (send : Effect.send rpc target request ∈ (contact state keeper).2) :
    ∃ ballot, request = .observe ballot state.known.length := by
  unfold contact at send
  split at send
  · simp at send
  · simp only [List.mem_singleton, Effect.send.injEq] at send
    exact ⟨_, send.2.2⟩

/-- Read uses one checked page. Missing or invalid responses fall through to
other members of the selected ensemble. -/
def selectPage {Page : Type} (ensemble : Ensemble) (replies : KeeperId → Option Page)
    (valid : Page → Bool) : Option (KeeperId × Page) :=
  (Outcome.keepers ensemble).findSome? fun keeper => do
    let page ← replies keeper
    if valid page then some (keeper, page) else none

theorem read_source {Page : Type} (ensemble : Ensemble) (replies : KeeperId → Option Page)
    (valid : Page → Bool) (keeper : KeeperId) (page : Page)
    (selected : selectPage ensemble replies valid = some (keeper, page)) :
    keeper ∈ Outcome.keepers ensemble ∧ replies keeper = some page ∧ valid page = true := by
  obtain ⟨prior, source, later, positions, reported, _⟩ := List.findSome?_eq_some_iff.mp selected
  cases reply : replies source with
  | none => simp [reply] at reported
  | some replyPage =>
    cases accepted : valid replyPage <;> simp [reply, accepted] at reported
    obtain ⟨rfl, rfl⟩ := reported
    exact ⟨by simp [positions], reply, accepted⟩

#print axioms acknowledged_needs_majorities
#print axioms acknowledged_origin
#print axioms read_source
#print axioms confirmation_needs_publication
#print axioms contact_is_read_only

end Logkeeper.Kernel.Observe
