import Logkeeper.Kernel.Outcome

namespace Logkeeper.Kernel.Holder

set_option autoImplicit false
set_option warningAsError true

variable {Payload : Type}

abbrev Ticket := Nat

structure Span where
  first : Nat
  stop : Nat
  last : Lsn
  deriving DecidableEq, Repr

inductive Refusal where
  | tooLarge (limit : Nat)
  | conflict (head : Lsn)
  | trimmed (floor : Lsn)
  | full (floor : Lsn)
  | ended (size : Lsn)
  | unauthorized
  deriving DecidableEq, Repr

inductive Result where
  | ok (last : Lsn)
  | refused (reason : Refusal)
  | fenced (promise : Ballot)
  | unavailable
  deriving DecidableEq, Repr

structure AcceptFlight where
  first : Nat
  stop : Nat
  cut : Nat
  floor : Lsn
  deriving DecidableEq, Repr

structure Lane where
  acked : Nat := 0
  published : Nat := 0
  floor : Lsn := 0
  publication : Option (Ticket × Nat) := none
  needsPromise : Bool := false
  promiseFlight : Option Ticket := none
  flight : Option (Ticket × AcceptFlight) := none
  uncertain : List AcceptFlight := []
  vote : Option Outcome.Vote := none
  deriving DecidableEq, Repr

structure Destination where
  slot : Nat
  member : Member
  zone : Zone
  rosterAt : Nat
  deriving DecidableEq, Repr

def Destination.link (d : Destination) (epoch size : Nat) : Link :=
  .reconfigure epoch size d.slot d.member d.zone d.rosterAt

inductive Move where
  | idle
  | joining (destination : Destination) (rpc : Ticket)
  | promising (destination : Destination) (rpc : Ticket)
  | catchingUp (destination : Destination)
  | holding (destination : Destination)
  | linked (index : Nat)
  deriving DecidableEq, Repr

inductive Operation where
  | submit (span : Span)
  | end_ (index : Nat) (size : Lsn)
  | reseal (cut : Nat) (firstRpc : Ticket)
  deriving DecidableEq, Repr

structure State (Payload : Type) where
  genesis : Genesis
  ballot : Ballot
  guard : Guard := .none
  issued : List (Entry Payload)
  firstOwnLsn : Lsn
  inheritedCut : Nat
  sealCut : Nat
  floor : Lsn
  lanes : KeeperId → Lane := fun _ => {}
  learners : List KeeperId := []
  moving : Move := .idle
  waiting : List (Ticket × Operation) := []
  nextRpc : Ticket := 0
  closed : Bool := false
  dispatchedTrimFloor : Lsn := 1

inductive Effect (Payload : Type) where
  | send (rpc : Ticket) (keeper : KeeperId) (request : KRequest Payload)
  | resolve (ticket : Ticket) (result : Result)
  | moveDone (result : Result)
  deriving DecidableEq, Repr

inductive Event (Payload : Type) where
  | submit (ticket : Ticket) (first : Lsn) (batch : List Payload)
  | end_ (ticket : Ticket) (size : Lsn)
  | reseal (ticket : Ticket)
  | startMove (destination : Destination)
  | drive (keeper : KeeperId) (maxEntries : Nat)
  | renew (keeper : KeeperId)
  | hold (maxEntries : Nat)
  | issueMove
  | reply (rpc : Ticket) (keeper : KeeperId) (reply : KReply Payload)
  | expired (rpc : Ticket) (keeper : KeeperId)
  | finish (ticket : Ticket)
  | finishMove
  | trimmed (through : Lsn) (replies : List (KeeperId × Lsn))
  | superseded (successor : State Payload)
  | close

abbrev Transition (Payload : Type) := State Payload × List (Effect Payload)

def ofSeed (genesis : Genesis) (ballot : Ballot) (seed : List (Entry Payload))
    (inheritedCut : Nat) (floor : Lsn) (guard : Guard := .none) : State Payload :=
  { genesis, ballot, guard, issued := seed, firstOwnLsn := (records seed).length + 1,
    inheritedCut := min inheritedCut seed.length, sealCut := seed.length, floor,
    dispatchedTrimFloor := floor }

def head (state : State Payload) : Lsn := (records state.issued).length

def retainedBytes [PayloadSize Payload] (state : State Payload) : Nat :=
  (((records state.issued).drop (state.floor - 1)).map PayloadSize.byteSize).sum

/-- The scan stops on the first uncovered entry. `voters` includes both the
outgoing and the incoming ensemble on the reconfiguration entry itself. -/
def covered (state : State Payload) (frontier : KeeperId → Nat) (index : Nat) : Bool :=
  Outcome.quorate (voters state.genesis state.issued index) (fun keeper => index < frontier keeper)

/-- An inherited committed prefix remains committed after its original voters
have been replaced. Only the suffix needs acknowledgements at this ballot. -/
def voteLength (state : State Payload) (keeper : KeeperId) : Nat :=
  let acked := (state.lanes keeper).acked
  if state.sealCut ≤ acked then acked else 0

def chosen (state : State Payload) : Nat :=
  state.inheritedCut + (((List.range state.issued.length).drop state.inheritedCut).takeWhile
    (covered state (voteLength state))).length

def published (state : State Payload) : Nat :=
  state.inheritedCut + (((List.range (chosen state)).drop state.inheritedCut).takeWhile
    (covered state fun keeper => (state.lanes keeper).published)).length

def spanReady (state : State Payload) (span : Span) : Bool :=
  span.stop ≤ published state

def fenceEnsemble (state : State Payload) (span : Span) : Ensemble :=
  gov state.genesis state.issued span.first

def touches (span : Span) (flight : AcceptFlight) : Bool :=
  flight.first < flight.stop && span.first < flight.stop && flight.first < span.stop

def laneMayHold (span : Span) (lane : Lane) : Bool :=
  span.first < lane.acked || lane.flight.any (fun (_, flight) => touches span flight) ||
    lane.uncertain.any (touches span)

/-- Include lanes named while issuing the span, including outgoing lanes that
are no longer in the tip ensemble. -/
def allVoters (state : State Payload) : List KeeperId :=
  ((List.range (state.issued.length + 1)).flatMap fun index =>
    (voters state.genesis state.issued index).flatMap Outcome.keepers).eraseDups

def appendOutcome (state : State Payload) (span : Span) : Option Result :=
  if spanReady state span then some (.ok span.last)
  else if (allVoters state ++ state.learners).any (fun keeper => laneMayHold span (state.lanes keeper)) then none
  else
    match Outcome.classify state.ballot [fenceEnsemble state span]
        (fun keeper => (state.lanes keeper).vote) false with
    | .fenced promise => some (.fenced promise)
    | _ => none

/-- The retained prefix is charged once. Identical retries add only the suffix
beyond the issued head. Epoch equality is checked on the overlap via `firstOwnLsn`. -/
def refusal [DecidableEq Payload] [PayloadSize Payload] (state : State Payload) (first : Lsn)
    (batch : List Payload) : Option Refusal :=
  let params := state.genesis.params
  let head := head state
  let overlap := min batch.length (head + 1 - first)
  let added := batch.drop overlap
  if state.ballot.tenure ≠ .writer then some .unauthorized
  else if batch.isEmpty || first = 0 || first + batch.length - 1 ≥ 2 ^ 64 - 1 then
    some (.conflict head)
  else if batch.length > 4096 then some (.tooLarge 4096)
  else if batch.any (fun payload => params.maxRecordBytes < PayloadSize.byteSize payload) then
    some (.tooLarge params.maxRecordBytes)
  else if 1 < batch.length && params.maxBatchBytes < (batch.map PayloadSize.byteSize).sum then
    some (.tooLarge params.maxBatchBytes)
  else if first < state.floor then some (.trimmed state.floor)
  else if head + 1 < first ||
      (0 < overlap && (first < state.firstOwnLsn ||
        ((records state.issued).drop (first - 1)).take overlap ≠ batch.take overlap)) then
    some (.conflict head)
  else if let some size := if added.isEmpty then none else endSize (links state.issued) then
    some (.ended size)
  else if !added.isEmpty &&
      params.quotaBytes < retainedBytes state + (added.map PayloadSize.byteSize).sum then
    some (.full state.floor)
  else none

/-- Map a record position to its entry index, skipping intervening links. -/
def recordIndex (issued : List (Entry Payload)) (lsn : Lsn) : Nat :=
  ((List.range issued.length).filter fun index => (issued[index]?.bind Entry.record?).isSome)[lsn - 1]?.getD
    issued.length

def sendFloor (state : State Payload) : Lsn :=
  if state.moving = .idle then state.floor else max state.floor state.dispatchedTrimFloor

theorem floor_le_sendFloor (state : State Payload) : state.floor ≤ sendFloor state := by
  unfold sendFloor
  split
  · exact Nat.le_refl _
  · exact Nat.le_max_left _ _

/-- The first cut retaining enough leaves for the floor sent by this round. -/
def floorCut (state : State Payload) : Nat :=
  if sendFloor state ≤ 1 then 0 else recordIndex state.issued (sendFloor state - 1) + 1

private def admitSubmit (state : State Payload) (ticket : Ticket) (first : Lsn)
    (batch : List Payload) : State Payload :=
  let last := first + batch.length - 1
  let append := batch.drop (head state + 1 - first)
  let issued := state.issued ++ append.map Entry.record
  let span := ⟨recordIndex issued first, recordIndex issued last + 1, last⟩
  { state with issued, waiting := state.waiting ++ [(ticket, .submit span)] }

def holding : Move → Bool
  | .holding _ => true
  | _ => false

def refusalReady (state : State Payload) : Refusal → Bool
  | .conflict _ | .full _ | .ended _ => state.issued.length ≤ published state
  | _ => true

def submit [DecidableEq Payload] [PayloadSize Payload] (state : State Payload) (ticket : Ticket)
    (first : Lsn) (batch : List Payload) : Transition Payload :=
  if state.closed then (state, [.resolve ticket .unavailable])
  else if let some reason := refusal state first batch then
    if refusalReady state reason then (state, [.resolve ticket (.refused reason)])
    else (state, [])
  else if holding state.moving then (state, [])
  else (admitSubmit state ticket first batch, [])

private def pendingRecords (state : State Payload) : Bool :=
  state.waiting.any fun (_, operation) => match operation with
    | .submit _ => true
    | _ => false

def proposeEnd (state : State Payload) (ticket : Ticket) (size : Lsn) : Transition Payload :=
  if state.ballot.tenure ≠ .writer then (state, [.resolve ticket (.refused .unauthorized)])
  else if state.closed then (state, [.resolve ticket .unavailable])
  else if holding state.moving then (state, [])
  else if let some (index, link) := (state.issued.zipIdx).findSome? (fun (item, index) =>
      match item with
      | .link (.end_ epoch size) => some (index, Link.end_ epoch size)
      | _ => none) then
    if size = link.at then ({ state with waiting := state.waiting ++ [(ticket, .end_ index size)] }, [])
    else if index < published state then (state, [.resolve ticket (.refused (.ended link.at))])
    else (state, [])
  else if pendingRecords state || state.issued.length > published state then (state, [])
  else if size ≠ head state then
    (state, [.resolve ticket (.refused (.conflict (head state)))])
  else
    let index := state.issued.length
    let issued := state.issued ++ [.link (.end_ state.ballot.epoch size)]
    ({ state with issued, waiting := state.waiting ++ [(ticket, .end_ index size)] }, [])

def barrierReady (state : State Payload) (destination : Destination) : Bool :=
  let lane := state.lanes destination.member.keeper
  state.issued.length ≤ lane.acked && lane.vote == some .ok && sendFloor state ≤ lane.floor

def governing (state : State Payload) : Ensemble :=
  gov state.genesis state.issued state.issued.length

def State.canDispatchTrim (state : State Payload) (keeper : KeeperId) (through : Lsn) : Bool :=
  !state.closed && state.moving == .idle && state.ballot.tenure == .writer &&
    through ≤ (cutOf state.issued (published state)).1 &&
    (Outcome.keepers (governing state)).contains keeper

/-- A dispatch can publish a floor even if its caller cancels or loses the reply. -/
def State.noteTrimDispatch (state : State Payload) (through : Lsn) : State Payload :=
  { state with dispatchedTrimFloor := max state.dispatchedTrimFloor (through + 1) }

def rotatesSlot (state : State Payload) (destination : Destination) : Bool :=
  ((governing state)[destination.slot]?).any (fun (member, _) => member.keeper == destination.member.keeper)

def moveAdmissible (state : State Payload) (destination : Destination) : Bool :=
  (rotatesSlot state destination || !((Outcome.keepers (governing state)).contains destination.member.keeper)) &&
    decide (ValidNext state.genesis state.issued (destination.link state.ballot.epoch (head state)))

private def startMove (state : State Payload) (destination : Destination) : Transition Payload :=
  let keeper := destination.member.keeper
  let lane := state.lanes keeper
  if state.closed || state.moving ≠ .idle || lane.flight.isSome || lane.promiseFlight.isSome ||
      !moveAdmissible state destination then
    (state, [])
  else
    let lanes := Outcome.put state.lanes keeper { lane with vote := none }
    if rotatesSlot state destination then
      -- The same physical copy keeps its promise and log when its history key rotates.
      ({ state with moving := .catchingUp destination, lanes }, [])
    else
      let rpc := state.nextRpc
      ({ state with
         moving := .joining destination rpc
         nextRpc := rpc + 1
         lanes := lanes
         learners := keeper :: state.learners },
       [.send rpc keeper (.join state.genesis .learn)])

private def hold (state : State Payload) (maxEntries : Nat) : Transition Payload :=
  match state.moving with
  | .catchingUp destination =>
    if state.issued.length - (state.lanes destination.member.keeper).acked ≤ maxEntries then
      ({ state with moving := .holding destination }, [])
    else (state, [])
  | _ => (state, [])

def issueMove (state : State Payload) : Transition Payload :=
  match state.moving with
  | .holding destination =>
    if barrierReady state destination && moveAdmissible state destination && !state.closed then
      let link := destination.link state.ballot.epoch (head state)
      ({ state with issued := state.issued ++ [.link link], moving := .linked state.issued.length }, [])
    else (state, [])
  | _ => (state, [])

private def catchingUp (move : Move) (keeper : KeeperId) : Bool :=
  match move with
  | .catchingUp destination | .holding destination => keeper == destination.member.keeper
  | _ => false

private def participating (state : State Payload) (keeper : KeeperId) : Bool :=
  let latest := governing state
  let pending := (List.range state.issued.length).drop (published state)
  (Outcome.keepers latest).contains keeper ||
    pending.any (fun index => (voters state.genesis state.issued index).any
      (fun ensemble => (Outcome.keepers ensemble).contains keeper)) ||
    catchingUp state.moving keeper

/-- A re-seal accepts only publication acknowledgements to requests issued
within its own operation. -/
def publicationAfter (lane : Lane) (firstRpc : Ticket) (cut : Nat) : Bool :=
  lane.publication.any fun (rpc, published) => firstRpc ≤ rpc && cut ≤ published

def resealReady (state : State Payload) (cut : Nat) (firstRpc : Ticket) : Bool :=
  cut ≤ published state &&
    Outcome.majority (gov state.genesis state.issued (published state)) (fun keeper =>
      publicationAfter (state.lanes keeper) firstRpc cut)

private def needsResealAck (state : State Payload) (lane : Lane) : Bool :=
  state.waiting.any fun (_, operation) => match operation with
    | .reseal cut firstRpc => !publicationAfter lane firstRpc cut
    | _ => false

/-- Until the new member durably accepts its own reconfiguration, other lanes
may publish the earlier prefix. This also covers rotation on the same keeper. -/
def moveSendLimit (state : State Payload) (keeper : KeeperId) : Nat :=
  match state.moving with
  | .linked index =>
    match state.issued[index]? with
    | some (.link (.reconfigure _ _ _ member _ _)) =>
      if keeper ≠ member.keeper ∧ (state.lanes member.keeper).acked ≤ index then index
      else state.issued.length
    | _ => state.issued.length
  | _ => state.issued.length

/-- One driver ticket carries one exact slice and publication cut. A short
copy may advance entries and publication together, up to the copied prefix. -/
def drive (state : State Payload) (keeper : KeeperId) (maxEntries : Nat) : Transition Payload :=
  let lane := state.lanes keeper
  if state.closed || lane.flight.isSome || lane.promiseFlight.isSome || lane.needsPromise ||
      !participating state keeper then (state, [])
  else
    -- One logical install reaches both the Seal and the trimmed prefix. Wire
    -- and WAL framing can split the transfer below this interface.
    let needed := max state.sealCut (floorCut state)
    let run := min (moveSendLimit state keeper - lane.acked) (max maxEntries (needed - lane.acked))
    let entries := (state.issued.drop lane.acked).take run
    let stop := lane.acked + entries.length
    let cut := min stop (chosen state)
    let needsBarrierAck := catchingUp state.moving keeper && lane.vote != some .ok
    if cut < floorCut state || (entries.isEmpty && cut ≤ lane.published && sendFloor state ≤ lane.floor &&
        !needsBarrierAck && !needsResealAck state lane) then
      (state, [])
    else
      let rpc := state.nextRpc
      let flight := ⟨lane.acked, stop, cut, sendFloor state⟩
      ({ state with
         nextRpc := rpc + 1
         lanes := Outcome.put state.lanes keeper { lane with flight := some (rpc, flight), vote := none } },
       [.send rpc keeper (.accept state.ballot lane.acked entries cut (sendFloor state))])

/-- Repair a missed promise only in an ordinary holder round with work pending.
Renewal keeps the original ballot and guard and never runs as part of a move. -/
def renew (state : State Payload) (keeper : KeeperId) : Transition Payload :=
  let lane := state.lanes keeper
  let working := !state.waiting.isEmpty || published state < state.issued.length
  if state.closed || state.moving ≠ .idle || lane.flight.isSome || lane.promiseFlight.isSome ||
      !lane.needsPromise || !working || !(Outcome.keepers (governing state)).contains keeper then
    (state, [])
  else
    let rpc := state.nextRpc
    let renewLane := { lane with promiseFlight := some rpc, vote := none }
    ({ state with nextRpc := rpc + 1, lanes := Outcome.put state.lanes keeper renewLane },
     [.send rpc keeper (.promise state.ballot state.guard)])

private def abortMove (state : State Payload) : Transition Payload :=
  ({ state with moving := .idle }, [.moveDone .unavailable])

def receiveAccept (state : State Payload) (rpc : Ticket) (keeper : KeeperId)
    (reply : Option (KReply Payload)) : Transition Payload :=
  let lane := state.lanes keeper
  match lane.flight with
  | some (pending, flight) =>
    if pending ≠ rpc then (state, [])
    else
      let confirmed : Bool := match reply with
        | some (.accepted len) => flight.stop ≤ len
        | _ => false
      let vote := if confirmed then .ok else (reply.map Outcome.refusal).getD .unavailable
      let uncertain := if reply.isNone then flight :: lane.uncertain else lane.uncertain
      let needsPromise : Bool := match reply with
        | some (.fenced promised) => promised.all (fun current => current.epoch < state.ballot.epoch)
        | _ => false
      let lane := { lane with
        flight := none
        vote := some vote
        uncertain := uncertain
        needsPromise := needsPromise
        publication := if confirmed then some (rpc, flight.cut) else lane.publication
        acked := if confirmed then max lane.acked flight.stop else lane.acked
        published := if confirmed then max lane.published flight.cut else lane.published
        floor := if confirmed then max lane.floor flight.floor else lane.floor }
      ({ state with lanes := Outcome.put state.lanes keeper lane }, [])
  | none => (state, [])

theorem matched_accept_projection (state : State Payload) (rpc : Ticket) (keeper : KeeperId)
    (flight : AcceptFlight) (len : Nat)
    (matched : (state.lanes keeper).flight = some (rpc, flight)) (covers : flight.stop ≤ len) :
    receiveAccept state rpc keeper (some (.accepted len)) =
      ({ state with lanes := Outcome.put state.lanes keeper { state.lanes keeper with
          acked := max (state.lanes keeper).acked flight.stop
          published := max (state.lanes keeper).published flight.cut
          floor := max (state.lanes keeper).floor flight.floor
          publication := some (rpc, flight.cut)
          needsPromise := false
          flight := none
          vote := some .ok } }, []) := by
  simp [receiveAccept, matched, covers]

private def receiveLane (state : State Payload) (rpc : Ticket) (keeper : KeeperId)
    (reply : Option (KReply Payload)) : Transition Payload :=
  let lane := state.lanes keeper
  if lane.promiseFlight = some rpc then
    let granted : Bool := match reply with
      | some (.promised ..) => true
      | _ => false
    let needsPromise : Bool := match reply with
      | some (.promised ..) | some (.fenced _) | some .gone | some .departed | some .unauthorized => false
      | _ => true
    let next := { lane with
      promiseFlight := none
      needsPromise := needsPromise
      vote := if granted then none else some ((reply.map Outcome.refusal).getD .unavailable) }
    ({ state with lanes := Outcome.put state.lanes keeper next }, [])
  else receiveAccept state rpc keeper reply

def receive (state : State Payload) (rpc : Ticket) (keeper : KeeperId)
    (reply : Option (KReply Payload)) : Transition Payload :=
  match state.moving with
  | .joining destination pending =>
    if rpc = pending && keeper = destination.member.keeper then
      match reply with
      | some .joined =>
        if (Outcome.keepers (governing state)).contains keeper then abortMove state
        else
          let next := state.nextRpc
          ({ state with moving := .promising destination next, nextRpc := next + 1 },
           [.send next keeper (.promise state.ballot .none)])
      | _ => abortMove state
    else receiveLane state rpc keeper reply
  | .promising destination pending =>
    if rpc = pending && keeper = destination.member.keeper then
      match reply with
      | some (.promised _ _ _ _) =>
        let lane := { state.lanes keeper with needsPromise := false }
        ({ state with moving := .catchingUp destination, lanes := Outcome.put state.lanes keeper lane }, [])
      | _ => abortMove state
    else receiveLane state rpc keeper reply
  | .catchingUp destination | .holding destination =>
    let (next, effects) := receiveLane state rpc keeper reply
    if keeper = destination.member.keeper && (state.lanes keeper).flight.any (fun p => p.1 == rpc) &&
        ((next.lanes keeper).vote != some .ok) then abortMove next
    else (next, effects)
  | _ => receiveLane state rpc keeper reply

private def operationOutcome (state : State Payload) : Operation → Option Result
  | .submit span => appendOutcome state span
  | .end_ index size => if index < published state then some (.ok size) else none
  | .reseal cut firstRpc =>
      if resealReady state cut firstRpc then some (.ok (cutOf state.issued cut).1) else none

private def finish (state : State Payload) (ticket : Ticket) : Transition Payload :=
  match state.waiting.lookup ticket |>.bind (operationOutcome state) with
  | none => (state, [])
  | some result =>
    let closed := state.closed || match result with | .fenced _ => true | _ => false
    ({ state with waiting := state.waiting.filter (fun pair => pair.1 != ticket), closed },
     [.resolve ticket result])

private def finishMove (state : State Payload) : Transition Payload :=
  match state.moving with
  | .linked index =>
    if index < published state then
      ({ state with moving := .idle }, [.moveDone (.ok (cutOf state.issued (index + 1)).1)])
    else (state, [])
  | _ => (state, [])

private def close (state : State Payload) (decide : Operation → Result) : Transition Payload :=
  let results := state.waiting.map fun (ticket, operation) => Effect.resolve ticket (decide operation)
  let moveResult := match state.moving with
    | .idle => []
    | _ => [Effect.moveDone .unavailable]
  ({ state with closed := true, waiting := [], moving := .idle }, results ++ moveResult)

/-- The caller supplies matching Trim replies from the governing ensemble.
This update is what makes the new floor visible to preflight and learner sends. -/
def applyTrim (state : State Payload) (through : Lsn) (replies : List (KeeperId × Lsn)) : State Payload :=
  let floor := max state.floor (through + 1)
  if !state.closed && state.ballot.tenure == .writer &&
      through ≤ (cutOf state.issued (published state)).1 &&
      Outcome.majority (gov state.genesis state.issued (published state)) (fun keeper =>
        (List.lookup keeper replies).any fun acknowledged => floor ≤ acknowledged) then
    { state with floor }
  else state

private def exactPrefix [DecidableEq Payload] (state : State Payload) (adopted : List (Entry Payload))
    (cut : Nat) : Bool :=
  cut ≤ adopted.length && state.issued.take cut == adopted.take cut

/-- The successor is the Holder returned by Seal after publishing its own link.
An exact adopted span succeeds. A partly adopted span stays ambiguous. -/
def superseded [DecidableEq Payload] (state successor : State Payload) : Transition Payload :=
  if state.genesis ≠ successor.genesis ||
      successor.ballot.epoch ≤ state.ballot.epoch || successor.sealCut > published successor then
    (state, [])
  else
    let adopted := successor.issued.take (successor.sealCut - 1)
    close state fun operation =>
      if let some (.ok last) := operationOutcome state operation then .ok last else
        match operation with
        | .submit span =>
          if exactPrefix state adopted span.stop then .ok span.last
          else if adopted.length ≤ span.first then .fenced successor.ballot
          else .unavailable
        | .end_ index size => if exactPrefix state adopted (index + 1) then .ok size else .unavailable
        | .reseal .. => .unavailable

/-- Own re-seal pins the chosen cut and the next request ticket. The existing
ballot and history stay in place while fresh publication replies confirm them. -/
def reseal (state : State Payload) (ticket : Ticket) : Transition Payload :=
  if state.closed then (state, [.resolve ticket .unavailable])
  else ({ state with waiting := state.waiting ++ [(ticket, .reseal (chosen state) state.nextRpc)] }, [])

def advance [DecidableEq Payload] [PayloadSize Payload] (state : State Payload) :
    Event Payload → Transition Payload
  | .submit ticket first batch => submit state ticket first batch
  | .end_ ticket size => proposeEnd state ticket size
  | .reseal ticket => reseal state ticket
  | .startMove destination => startMove state destination
  | .drive keeper maxEntries => drive state keeper maxEntries
  | .renew keeper => renew state keeper
  | .hold maxEntries => if state.closed then (state, []) else hold state maxEntries
  | .issueMove => issueMove state
  | .reply rpc keeper reply => if state.closed then (state, []) else receive state rpc keeper (some reply)
  | .expired rpc keeper => if state.closed then (state, []) else receive state rpc keeper none
  | .finish ticket => finish state ticket
  | .finishMove => finishMove state
  | .trimmed through replies => (applyTrim state through replies, [])
  | .superseded successor => superseded state successor
  | .close => close state (fun operation => (operationOutcome state operation).getD .unavailable)

def Step [DecidableEq Payload] [PayloadSize Payload] (before : State Payload) (event : Event Payload)
    (after : State Payload) (effects : List (Effect Payload)) : Prop :=
  advance before event = (after, effects)

theorem holder_refusal_nothing_sent [DecidableEq Payload] [PayloadSize Payload]
    (state : State Payload) (ticket : Ticket) (first : Lsn) (batch : List Payload)
    (reason : Refusal) (refused : refusal state first batch = some reason) :
    (advance state (.submit ticket first batch)).1 = state ∧
      ∀ rpc keeper request, Effect.send rpc keeper request ∉
        (advance state (.submit ticket first batch)).2 := by
  simp only [advance, submit, refused]
  split <;> simp_all <;> split <;> simp

theorem custody_submit [DecidableEq Payload] [PayloadSize Payload] (state : State Payload)
    (ticket : Ticket) (first : Lsn) (batch : List Payload) (custody : state.ballot.tenure = .custody)
    (openHolder : state.closed = false) :
    advance state (.submit ticket first batch) = (state, [.resolve ticket (.refused .unauthorized)]) := by
  simp [advance, submit, refusal, refusalReady, custody, openHolder]

theorem custody_end [DecidableEq Payload] [PayloadSize Payload] (state : State Payload)
    (ticket : Ticket) (size : Lsn) (custody : state.ballot.tenure = .custody) :
    advance state (.end_ ticket size) = (state, [.resolve ticket (.refused .unauthorized)]) := by
  simp [advance, proposeEnd, custody]

theorem barrier_waits (state : State Payload) (destination : Destination)
    (holding : state.moving = .holding destination) (behind : barrierReady state destination = false) :
    issueMove state = (state, []) := by
  simp [issueMove, holding, behind]

theorem rotation_starts_without_promise (state : State Payload) (destination : Destination)
    (rotation : rotatesSlot state destination = true) : (startMove state destination).2 = [] := by
  dsimp only [startMove]
  split <;> simp_all

theorem barrier_has_accepted_prefix (state : State Payload) (destination : Destination)
    (ready : barrierReady state destination = true) :
    state.issued.length ≤ (state.lanes destination.member.keeper).acked ∧
      (state.lanes destination.member.keeper).vote = some .ok := by
  simp only [barrierReady, Bool.and_eq_true, decide_eq_true_eq, beq_iff_eq] at ready
  exact ready.1

theorem move_waits_for_link_receipt (state : State Payload) (keeper : KeeperId)
    (index epoch size slot rosterAt : Nat) (member : Member) (zone : Zone)
    (linked : state.moving = .linked index)
    (link : state.issued[index]? = some (.link (.reconfigure epoch size slot member zone rosterAt)))
    (other : keeper ≠ member.keeper) (behind : (state.lanes member.keeper).acked ≤ index) :
    moveSendLimit state keeper = index := by
  simp [moveSendLimit, linked, link, other, behind]

theorem drive_carries_floor (state : State Payload) (keeper : KeeperId) (limit rpc : Nat)
    (target : KeeperId) (request : KRequest Payload)
    (sent : Effect.send rpc target request ∈ (drive state keeper limit).2) :
    target = keeper ∧ ∃ first entries cut,
      request = .accept state.ballot first entries cut (sendFloor state) := by
  dsimp only [drive] at sent
  split at sent
  · simp at sent
  · split at sent
    · simp at sent
    · simp only [List.mem_singleton, Effect.send.injEq] at sent
      exact ⟨sent.2.1, _, _, _, sent.2.2⟩

theorem drive_respects_transfer_bounds (state : State Payload) (keeper : KeeperId)
    (limit rpc first cut floor : Nat) (entries : List (Entry Payload))
    (sent : Effect.send rpc keeper (.accept state.ballot first entries cut floor) ∈ (drive state keeper limit).2) :
    floorCut state ≤ cut ∧ (entries ≠ [] → first + entries.length ≤ moveSendLimit state keeper) := by
  dsimp only [drive] at sent
  split at sent
  · simp at sent
  · split at sent
    · simp at sent
    · rename_i permitted
      simp only [List.mem_singleton, Effect.send.injEq, KRequest.accept.injEq] at sent
      obtain ⟨_, _, _, firstEq, entriesEq, cutEq, _⟩ := sent
      subst first
      subst entries
      subst cut
      constructor
      · apply Nat.le_of_not_gt
        intro tooShort
        apply permitted
        simp only [Bool.or_eq_true]
        exact Or.inl (decide_eq_true tooShort)
      · intro nonempty
        have positive := List.length_pos_iff.mpr nonempty
        simp only [List.length_take] at positive ⊢
        omega

theorem floor_lag_sends_empty_accept (state : State Payload) (keeper : KeeperId) (limit : Nat)
    (openHolder : state.closed = false) (idle : (state.lanes keeper).flight = none)
    (noPromiseInFlight : (state.lanes keeper).promiseFlight = none)
    (alreadyPromised : (state.lanes keeper).needsPromise = false)
    (member : (Outcome.keepers (governing state)).contains keeper = true)
    (caughtUp : (state.lanes keeper).acked = state.issued.length)
    (floorCovered : floorCut state ≤ min state.issued.length (chosen state))
    (lagging : (state.lanes keeper).floor < sendFloor state) :
    (drive state keeper limit).2 = [.send state.nextRpc keeper
      (.accept state.ballot state.issued.length [] (min state.issued.length (chosen state)) (sendFloor state))] := by
  have canSend : participating state keeper = true := by
    simp only [participating, member, Bool.true_or]
  simp [drive, openHolder, idle, noPromiseInFlight, alreadyPromised, canSend, caughtUp,
    Nat.not_lt.mpr floorCovered, Nat.not_le.mpr lagging]

theorem old_publication_cannot_confirm (lane : Lane) (rpc firstRpc : Ticket) (published cut : Nat)
    (old : rpc < firstRpc) (previous : lane.publication = some (rpc, published)) :
    publicationAfter lane firstRpc cut = false := by
  simp [publicationAfter, previous, Nat.not_le.mpr old]

theorem renewal_does_not_run_during_move (state : State Payload) (keeper : KeeperId)
    (moving : state.moving ≠ .idle) : renew state keeper = (state, []) := by
  simp [renew, moving]

theorem own_reseal_preserves_ballot_and_issued (state : State Payload) (ticket : Ticket) :
    (reseal state ticket).1.ballot = state.ballot ∧
      (reseal state ticket).1.issued = state.issued ∧ (state.closed = false → (reseal state ticket).2 = []) := by
  unfold reseal
  split <;> simp_all

theorem trim_floor_monotone (state : State Payload) (through : Lsn) (replies : List (KeeperId × Lsn)) :
    state.floor ≤ (applyTrim state through replies).floor := by
  dsimp only [applyTrim]
  split
  · exact Nat.le_max_left ..
  · exact Nat.le_refl _

theorem custody_floor_unchanged (state : State Payload) (through : Lsn) (replies : List (KeeperId × Lsn))
    (custody : state.ballot.tenure = .custody) : applyTrim state through replies = state := by
  simp [applyTrim, custody]

theorem partial_seed_is_not_a_vote (state : State Payload) (keeper : KeeperId)
    (partialAck : (state.lanes keeper).acked < state.sealCut) : voteLength state keeper = 0 := by
  simp [voteLength, Nat.not_le.mpr partialAck]

theorem published_le_chosen (state : State Payload) : published state ≤ chosen state := by
  have within := (List.takeWhile_prefix (l := (List.range (chosen state)).drop state.inheritedCut)
    (covered state fun keeper => (state.lanes keeper).published)).length_le
  simp only [List.length_drop, List.length_range] at within
  have inherited : state.inheritedCut ≤ chosen state := Nat.le_add_right ..
  unfold published
  omega

private theorem scanned_entry_covered (first stop entry : Nat) (eligible : Nat → Bool)
    (afterFirst : first ≤ entry)
    (within : entry < first + (((List.range stop).drop first).takeWhile eligible).length) :
    eligible entry = true := by
  let pending := (List.range stop).drop first
  let scanned := pending.takeWhile eligible
  have offsetIn : entry - first < scanned.length := by dsimp [scanned, pending]; omega
  have scanPrefix : scanned <+: pending := List.takeWhile_prefix eligible
  have entryAt : scanned[entry - first] = entry := by
    rw [scanPrefix.getElem offsetIn]
    simp [pending, List.getElem_drop, Nat.add_sub_of_le afterFirst]
  have eligibleAll : scanned.all eligible = true := List.all_takeWhile
  apply List.all_eq_true.mp eligibleAll entry
  rw [← entryAt]
  exact List.getElem_mem offsetIn

theorem chosen_covers_entry (state : State Payload) (entry : Nat)
    (afterInherited : state.inheritedCut ≤ entry) (within : entry < chosen state) :
    covered state (voteLength state) entry = true :=
  scanned_entry_covered _ _ _ _ afterInherited within

theorem published_covers_entry (state : State Payload) (entry : Nat)
    (afterInherited : state.inheritedCut ≤ entry) (within : entry < published state) :
    covered state (fun keeper => (state.lanes keeper).published) entry = true :=
  scanned_entry_covered _ _ _ _ afterInherited within

theorem append_ok_covers_span (state : State Payload) (span : Span) (last : Lsn)
    (reported : appendOutcome state span = some (.ok last)) :
    span.stop ≤ published state ∧ last = span.last := by
  unfold appendOutcome at reported
  split at reported
  · rename_i ready
    exact ⟨by simpa [spanReady] using ready, (Result.ok.inj (Option.some.inj reported)).symm⟩
  · split at reported
    · contradiction
    · split at reported <;> simp at reported

#print axioms holder_refusal_nothing_sent
#print axioms custody_submit
#print axioms custody_end
#print axioms barrier_waits
#print axioms barrier_has_accepted_prefix
#print axioms move_waits_for_link_receipt
#print axioms matched_accept_projection
#print axioms rotation_starts_without_promise
#print axioms drive_carries_floor
#print axioms drive_respects_transfer_bounds
#print axioms floor_lag_sends_empty_accept
#print axioms trim_floor_monotone
#print axioms custody_floor_unchanged
#print axioms old_publication_cannot_confirm
#print axioms renewal_does_not_run_during_move
#print axioms own_reseal_preserves_ballot_and_issued
#print axioms partial_seed_is_not_a_vote
#print axioms published_le_chosen
#print axioms chosen_covers_entry
#print axioms published_covers_entry
#print axioms append_ok_covers_span

end Logkeeper.Kernel.Holder
