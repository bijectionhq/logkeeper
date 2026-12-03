import Logkeeper.Kernel.Keeper
import Logkeeper.Kernel.Rev3.Entry

/-! SPEC revision 3 keeper transition and local laws.

Mirrors `src/stream/keeper/kernel.rs` under SPEC revision 3:
- One atomic claim (`KRequest.promise b`), no `Guard`, no `JoinRole`, no `Discard`.
- Claim admission: `admitsClaim` ∧ `floorAdmits` ∧ `fenceAdmits` ∧ `quietAdmits`
  (no promise, same ballot, `releasedFor` this caller, or `idleMs ≥ q_W`).
- `Q_cell` enforcement on `Join` (`quietFloor`).
- Keeper-local `Maintenance` (`forgetLeaves`, `forgetSegment`, `raiseCreateFloor`)
  with `ForgetFacts` (T5 / KK23 / EA3'). -/

namespace Logkeeper.Kernel.Rev3

set_option warningAsError true

structure Sigma (Payload : Type) where
  genesis : Genesis
  promised : Option Ballot := none
  synced : Option Ballot := none
  log : List (Entry Payload) := []
  cut : Nat := 0
  floor : Lsn := 1
  deriving DecidableEq, Repr

def Sigma.params {Payload : Type} (s : Sigma Payload) : Params := s.genesis.params

/-- Rev 3 life state: `Departed` is deleted. -/
inductive Life (Payload : Type) where
  | absent
  | live (state : Sigma Payload)
  | gone
  deriving DecidableEq, Repr

structure Ctx where
  caller : Caller
  stream : StreamId
  log : StreamId
  keeper : KeeperId
  key : HistoryKey
  idleMs : Nat
  belowReserve : Bool := false
  createFloor : Lsn := 0
  qCellMs : Nat := qCellMsDefault
  overloaded : Bool := false
  deriving DecidableEq, Repr

def Ctx.member (ctx : Ctx) : Member := ⟨ctx.keeper, ctx.key⟩

/-- Rev 3 keeper request: no `Guard`, no `JoinRole`, no `Discard`. -/
inductive KRequest (Payload : Type) where
  | join (genesis : Genesis)
  | promise (b : Ballot)
  | accept (b : Ballot) (start : Nat) (entries : List (Entry Payload)) (cut : Nat) (floor : Lsn)
  | fetch (b : Ballot) (fromIdx max : Nat)
  | trim (b : Ballot) (through : Lsn)
  | observe (b : Option Ballot) (afterLink : Nat)
  deriving DecidableEq, Repr

inductive KReply (Payload : Type) where
  | joined
  | promised (synced : Option Ballot) (len cut : Nat) (floor : Lsn)
  | accepted (len : Nat)
  | entries (fromIdx : Nat) (entries : List (Entry Payload))
  | trimmed (floor : Lsn)
  | observed (len cut : Nat) (floor : Lsn) (promised synced : Option Ballot) (ended : Bool)
      (retainedBytes idleMs : Nat) (holderNode : Option NodeId) (released : Bool)
      (releasedTo : Option NodeId) (overloaded : Bool) (lastMasking : Lsn)
      (links : List Link) (committedLinks : Nat)
  | fenced (promised : Option Ballot)
  | active (quietMs : Nat) (holderNode : Option NodeId)
  | unauthorized
  | notMember
  | expired
  | gone
  | conflict (cut : Nat)
  | invalidLink
  | ended (size : Lsn)
  | busy
  | quietFloor (qCellMs : Nat)
  deriving DecidableEq, Repr

def holds (ctx : Ctx) (b : Ballot) : Prop :=
  b.identity = ctx.caller.key

instance (ctx : Ctx) (b : Ballot) : Decidable (holds ctx b) :=
  inferInstanceAs (Decidable (_ = _))

def holderNode (promised : Option Ballot) : Option NodeId :=
  promised.map Ballot.node

def floorAdmits (g : Genesis) (b : Ballot) : Prop :=
  g.epochFloor ≤ b.epoch

instance (g : Genesis) (b : Ballot) : Decidable (floorAdmits g b) :=
  inferInstanceAs (Decidable (_ ≤ _))

def fenceAdmits (promised : Option Ballot) (b : Ballot) : Prop :=
  match promised with
  | none => True
  | some prev => prev.epoch < b.epoch ∨ prev = b

instance (promised : Option Ballot) (b : Ballot) : Decidable (fenceAdmits promised b) := by
  unfold fenceAdmits
  cases promised <;> infer_instance

/-- OD-SP5: release of the current tenure admits `node` (addressed to `node` or anyone). -/
def releasedFor (release : Option (Option NodeId)) (node : NodeId) : Prop :=
  match release with
  | some none => True
  | some (some to) => to = node
  | none => False

instance (release : Option (Option NodeId)) (node : NodeId) : Decidable (releasedFor release node) := by
  unfold releasedFor
  cases release with
  | none => infer_instance
  | some to => cases to <;> infer_instance

/-- OD-SP5: atomic release-or-quiet half of the one claim rule. -/
def quietAdmits (promised : Option Ballot) (b : Ballot) (release : Option (Option NodeId))
    (node : NodeId) (idleMs quietMs : Nat) : Prop :=
  promised = none ∨ promised = some b ∨ releasedFor release node ∨ quietMs ≤ idleMs

instance (promised : Option Ballot) (b : Ballot) (release : Option (Option NodeId))
    (node : NodeId) (idleMs quietMs : Nat) :
    Decidable (quietAdmits promised b release node idleMs quietMs) :=
  inferInstanceAs (Decidable (_ ∨ _ ∨ _ ∨ _))

def promiseAdmits (g : Genesis) (promised : Option Ballot) (b : Ballot)
    (release : Option (Option NodeId)) (ctx : Ctx) : Prop :=
  admitsClaim g ctx.caller b ∧
    floorAdmits g b ∧
    fenceAdmits promised b ∧
    quietAdmits promised b release ctx.caller.node ctx.idleMs g.params.quietMs

instance (g : Genesis) (promised : Option Ballot) (b : Ballot)
    (release : Option (Option NodeId)) (ctx : Ctx) :
    Decidable (promiseAdmits g promised b release ctx) :=
  inferInstanceAs (Decidable (_ ∧ _ ∧ _ ∧ _))

/-- Evidence for keeper-local `Maintenance` actions (`history/src/kernel/types.rs`). -/
structure ForgetFacts where
  archived : Lsn
  archivedTerminal : Bool
  successorOnChain : Bool
  hintAbove : Bool
  orphaned : Bool
  disposed : Bool
  deriving DecidableEq, Repr

inductive Maintenance where
  | forgetLeaves (through : Lsn)
  | forgetSegment
  | raiseCreateFloor (to : Lsn)
  deriving DecidableEq, Repr

namespace Keeper

abbrev Result (Payload : Type) := Life Payload × KReply Payload × Bool

variable {Payload : Type}

def committedLog (s : Sigma Payload) : List (Entry Payload) :=
  s.log.take s.cut

def head (s : Sigma Payload) : Lsn :=
  s.genesis.base + (records (committedLog s)).length

def committedEnd (s : Sigma Payload) : Option Lsn :=
  endSize (links (committedLog s))

def committedTerminal (s : Sigma Payload) : Option Lsn :=
  terminalAt (links (committedLog s))

def promisedRelease (s : Sigma Payload) : Option (Option NodeId) :=
  match s.promised with
  | some p => releaseOf s.log p.epoch
  | none => none

def retainedBytes [PayloadSize Payload] (g : Genesis) (log : List (Entry Payload)) (floor : Lsn) :
    Nat :=
  let dropCount := floor - 1 - g.base
  ((payloads log).drop dropCount).foldl (fun acc payload => acc + PayloadSize.byteSize payload) 0

def reply (life : Life Payload) (answer : KReply Payload) : Result Payload :=
  (life, answer, false)

/-- Join admission matching `src/stream/keeper/kernel.rs::spec_join`. -/
def join (life : Life Payload) (g : Genesis) (ctx : Ctx) : Result Payload :=
  if ¬admitsCreate g ctx.caller then reply life .unauthorized
  else
    match life with
    | .gone => reply life .gone
    | .live s => reply life ((committedEnd s).elim .joined .ended)
    | .absent =>
        if g.rosterAt < ctx.createFloor then reply life .expired
        else if ctx.member ∉ members g.members then reply life .notMember
        else if ¬g.ok 0 then reply life .invalidLink
        else if g.params.quietMs < ctx.qCellMs then reply life (.quietFloor ctx.qCellMs)
        else reply (.live { genesis := g, floor := g.base + 1 }) .joined

/-- Atomic rev 3 Promise (`src/stream/keeper/kernel.rs::spec_promise`). -/
def promise (s : Sigma Payload) (b : Ballot) (ctx : Ctx) : Result Payload :=
  let rel := promisedRelease s
  if ¬admitsClaim s.genesis ctx.caller b then
    reply (.live s) .unauthorized
  else if ¬floorAdmits s.genesis b ∨ ¬fenceAdmits s.promised b then
    reply (.live s) (.fenced s.promised)
  else if ¬quietAdmits s.promised b rel ctx.caller.node ctx.idleMs s.params.quietMs then
    reply (.live s) (.active s.params.quietMs (holderNode s.promised))
  else
    (.live { s with promised := some b },
      .promised s.synced s.log.length s.cut s.floor, true)

structure AcceptPlan (Payload : Type) where
  kept : List (Entry Payload)
  added : List (Entry Payload)

def AcceptPlan.log (plan : AcceptPlan Payload) : List (Entry Payload) :=
  plan.kept ++ plan.added

def planAccept [DecidableEq Payload] (s : Sigma Payload) (b : Ballot)
    (start : Nat) (entries : List (Entry Payload)) : Option (AcceptPlan Payload) :=
  if s.synced = some b then
    let old := s.log.drop start
    let overlap := min old.length entries.length
    if start ≤ s.log.length ∧ old.take overlap = entries.take overlap then
      some ⟨s.log, entries.drop overlap⟩
    else
      none
  else
    let kept := s.log.take start
    if start ≤ s.cut ∧ (kept ++ entries).take s.cut = committedLog s then
      some ⟨kept, entries⟩
    else
      none

def installsSeal (plan : AcceptPlan Payload) (b : Ballot) : Bool :=
  (links plan.log).any (Link.isSeal b)

/-- KK8 restated (OD-SP11): under Custody, once the ballot's own Seal is on the
log, only Extend or Release links may follow; never records, Config, or End. -/
def custodySuffix (b : Ballot) (sealed : Bool) : List (Entry Payload) → Bool
  | [] => true
  | .record _ :: rest => !sealed && custodySuffix b sealed rest
  | .link link :: rest =>
      (!sealed || link.isExtend || link.isRelease) &&
        custodySuffix b (sealed || link.isSeal b) rest

def tenureAdmits (b : Ballot) (plan : AcceptPlan Payload) : Prop :=
  b.tenure = .writer ∨ custodySuffix b ((links plan.kept).any (Link.isSeal b)) plan.added = true

instance (b : Ballot) (plan : AcceptPlan Payload) : Decidable (tenureAdmits b plan) :=
  inferInstanceAs (Decidable (_ ∨ _))

def acceptLinkAdmits (b : Ballot) (link : Link) : Bool :=
  decide (link.epoch ≤ b.epoch) &&
    match link.kind with
    | .seal_ _ _ => decide (link.epoch ≠ b.epoch) || link.isSeal b
    | _ => true

def install (s : Sigma Payload) (b : Ballot) (plan : AcceptPlan Payload) (cut : Nat)
    (floor : Lsn) : Sigma Payload :=
  { s with
    synced := if installsSeal plan b then some b else none
    log := plan.log
    cut := max s.cut (min cut plan.log.length)
    floor := max s.floor floor }

def acceptFloorAdmits (s : Sigma Payload) (b : Ballot) (plan : AcceptPlan Payload)
    (cut floor : Lsn) : Bool :=
  decide (0 < floor ∧
    max s.floor floor ≤ head (install s b plan cut floor) + 1 ∧
    (s.synced = some b → b.tenure = .custody → floor ≤ s.floor))

def recordLimits [PayloadSize Payload] (g : Genesis) (plan : AcceptPlan Payload) (floor : Lsn)
    (belowReserve : Bool) : Bool :=
  let addedRecords := records plan.added
  if addedRecords.isEmpty then true
  else
    let keptCount := g.base + (records plan.kept).length
    let dropCount := floor - 1 - keptCount
    let checked := (addedRecords.map RecordItem.payload).drop dropCount
    !belowReserve &&
      checked.all (fun p => decide (PayloadSize.byteSize p ≤ g.params.maxRecordBytes)) &&
      decide (retainedBytes g plan.log floor ≤ g.params.quotaBytes)

def accept [DecidableEq Payload] [PayloadSize Payload] (s : Sigma Payload) (b : Ballot)
    (start : Nat) (entries : List (Entry Payload)) (cut : Nat) (floor : Lsn) (ctx : Ctx) :
    Result Payload :=
  if ¬holds ctx b then reply (.live s) .unauthorized
  else if s.promised ≠ some b then reply (.live s) (.fenced s.promised)
  else
    match planAccept s b start entries with
    | none => reply (.live s) (.conflict s.cut)
    | some plan =>
        if s.synced.isSome = true ∧ installsSeal plan b = false then
          reply (.live s) (.conflict s.cut)
        else
          let pref := prefixOf s.genesis ctx.stream ctx.log plan.kept
          if ¬(validSuffix pref plan.added ctx.qCellMs = true ∧ tenureAdmits b plan) then
            let ended := if records (plan.log.drop s.cut) = [] then none else committedEnd s
            reply (.live s) (ended.elim .invalidLink .ended)
          else if !((links plan.added).all (acceptLinkAdmits b) &&
              acceptFloorAdmits s b plan cut floor) then
            reply (.live s) .invalidLink
          else if recordLimits s.genesis plan (max s.floor floor) ctx.belowReserve = false then
            reply (.live s) .busy
          else
            (.live (install s b plan cut floor), .accepted plan.log.length, !plan.added.isEmpty)

def fetch (s : Sigma Payload) (b : Ballot) (fromIdx maxEntries : Nat) (ctx : Ctx) :
    Result Payload :=
  if ¬holds ctx b then reply (.live s) .unauthorized
  else if s.promised ≠ some b then reply (.live s) (.fenced s.promised)
  else reply (.live s) (.entries fromIdx ((s.log.drop fromIdx).take maxEntries))

def trim (s : Sigma Payload) (b : Ballot) (through : Lsn) (ctx : Ctx) : Result Payload :=
  if b.tenure ≠ .writer ∨ ¬holds ctx b then reply (.live s) .unauthorized
  else if s.promised ≠ some b then reply (.live s) (.fenced s.promised)
  else if s.synced ≠ some b ∨ head s < through then reply (.live s) (.conflict s.cut)
  else
    let floor := max s.floor (through + 1)
    reply (.live { s with floor }) (.trimmed floor)

def observeConfirms (s : Sigma Payload) (b : Option Ballot) (ctx : Ctx) : Bool :=
  match b with
  | some ballot => decide (s.promised = some ballot ∧ holds ctx ballot)
  | none => false

def observe [PayloadSize Payload] (s : Sigma Payload) (b : Option Ballot) (afterLink : Nat)
    (ctx : Ctx) : Result Payload :=
  if ¬(admitsRead s.genesis ctx.caller ∨ observeConfirms s b ctx = true) then
    reply (.live s) .unauthorized
  else
    let rel := promisedRelease s
    let pref := prefixOf s.genesis ctx.stream ctx.log (committedLog s)
    let allLinks := (links s.log).drop afterLink
    let commLinks := (links (committedLog s)).length - afterLink
    (.live s,
      .observed s.log.length s.cut s.floor s.promised s.synced
        (committedEnd s).isSome
        (retainedBytes s.genesis (committedLog s) s.floor)
        ctx.idleMs
        (holderNode s.promised)
        rel.isSome
        (rel.getD none)
        ctx.overloaded
        pref.lastMasking
        allLinks
        commLinks,
      observeConfirms s b ctx)

def step [DecidableEq Payload] [PayloadSize Payload] (life : Life Payload)
    (req : KRequest Payload) (ctx : Ctx) : Result Payload :=
  match req, life with
  | .join g, _ => join life g ctx
  | _, .absent | _, .gone => reply life .gone
  | .promise b, .live s => promise s b ctx
  | .accept b start entries cut floor, .live s => accept s b start entries cut floor ctx
  | .fetch b fromIdx maxEntries, .live s => fetch s b fromIdx maxEntries ctx
  | .trim b through, .live s => trim s b through ctx
  | .observe b afterLink, .live s => observe s b afterLink ctx

/-! ### Keeper-local maintenance rules (T5 / KK23 / EA3') -/

def forgetLeavesAdmits (s : Sigma Payload) (facts : ForgetFacts) (through : Lsn) : Prop :=
  s.genesis.base ≤ through ∧ through < s.floor ∧ through ≤ facts.archived

instance (s : Sigma Payload) (facts : ForgetFacts) (through : Lsn) :
    Decidable (forgetLeavesAdmits s facts through) :=
  inferInstanceAs (Decidable (_ ∧ _ ∧ _))

/-- `forget_segment_admits` (`IMPLEMENTATION.md §4.2, §8.1`). -/
def forgetSegmentAdmits (s : Sigma Payload) (createFloor : Lsn) (facts : ForgetFacts) : Prop :=
  s.genesis.rosterAt < createFloor ∧
    (facts.orphaned = true ∨
      (∃ term, committedTerminal s = some term ∧
        term < s.floor ∧
        ((committedEnd s).isSome = true ∧ facts.disposed = true ∨
          (facts.archivedTerminal = true ∧ term ≤ facts.archived ∧
            ((committedEnd s).isSome = true ∨ facts.successorOnChain = true) ∧
            facts.hintAbove = true))))

/-! ### Rev 3 Keeper Local Laws -/

/-- P1/L1 atomic claim admission: Promise succeeds iff scope, epoch floor, fence,
and release-or-quiet all hold. -/
theorem promise_admits_iff [DecidableEq Payload] [PayloadSize Payload]
    (s : Sigma Payload) (b : Ballot) (ctx : Ctx) :
    (step (.live s) (.promise b) ctx).2.2 = true ↔
      promiseAdmits s.genesis s.promised b (promisedRelease s) ctx := by
  unfold step promise promiseAdmits
  by_cases hclaim : admitsClaim s.genesis ctx.caller b
  · by_cases hfloor : floorAdmits s.genesis b
    · by_cases hfence : fenceAdmits s.promised b
      · by_cases hquiet : quietAdmits s.promised b (promisedRelease s) ctx.caller.node ctx.idleMs s.genesis.params.quietMs
        · simp [Sigma.params, hclaim, hfloor, hfence, hquiet]
        · simp [Sigma.params, hclaim, hfloor, hfence, hquiet, reply]
      · simp [hclaim, hfloor, hfence, reply]
    · simp [hclaim, hfloor, reply]
  · simp [hclaim, reply]

/-- Refusal precedence: Unauthorized > Fenced (epoch floor / fence) > Active. -/
theorem promise_refusal_order [DecidableEq Payload] [PayloadSize Payload]
    (s : Sigma Payload) (b : Ballot) (ctx : Ctx) :
    (¬admitsClaim s.genesis ctx.caller b →
      step (.live s) (.promise b) ctx = reply (.live s) .unauthorized) ∧
    (admitsClaim s.genesis ctx.caller b →
      (¬floorAdmits s.genesis b ∨ ¬fenceAdmits s.promised b) →
      step (.live s) (.promise b) ctx = reply (.live s) (.fenced s.promised)) ∧
    (admitsClaim s.genesis ctx.caller b → floorAdmits s.genesis b → fenceAdmits s.promised b →
      ¬quietAdmits s.promised b (promisedRelease s) ctx.caller.node ctx.idleMs s.params.quietMs →
      step (.live s) (.promise b) ctx =
        reply (.live s) (.active s.params.quietMs (holderNode s.promised))) := by
  refine ⟨?_, ?_, ?_⟩
  · intro h; simp [step, promise, h]
  · intro hc hf; simp [step, promise, hc, hf]
  · intro hc hfl hfe hq; simp [step, promise, hc, hfl, hfe, hq]

/-- `FloorAdmits`: every granted Promise on a segment satisfies `b.epoch ≥ g.epochFloor`. -/
theorem promise_enforces_epoch_floor [DecidableEq Payload] [PayloadSize Payload]
    (s : Sigma Payload) (b : Ballot) (ctx : Ctx)
    (hgrant : (step (.live s) (.promise b) ctx).2.2 = true) :
    s.genesis.epochFloor ≤ b.epoch :=
  ((promise_admits_iff s b ctx).mp hgrant).2.1

/-- An addressed release to `target` does not allow a different node `other ≠ target`
to bypass the `q_W` quiet wait. -/
theorem released_for_other_refused (target other : NodeId) (hne : target ≠ other) :
    ¬releasedFor (some (some target)) other := by
  simpa [releasedFor] using hne

/-- `Q_cell` enforcement on Join (SPEC P1, R-BREAK-4): a genesis with
`q_W < qCellMs` is refused with `QuietFloor` and leaves the keeper absent. -/
theorem join_enforces_q_cell [DecidableEq Payload] [PayloadSize Payload]
    (g : Genesis) (ctx : Ctx)
    (hauth : admitsCreate g ctx.caller)
    (hfresh : ctx.createFloor ≤ g.rosterAt)
    (hmem : ctx.member ∈ members g.members)
    (hok : g.ok 0)
    (hlow : g.params.quietMs < ctx.qCellMs) :
    step (Payload := Payload) .absent (.join g) ctx = reply .absent (.quietFloor ctx.qCellMs) := by
  have hnotexp : ¬g.rosterAt < ctx.createFloor := Nat.not_lt.mpr hfresh
  simp [step, join, hauth, hnotexp, hmem, hok, hlow]

/-- Any Join that creates a live segment guarantees `qCellMs ≤ g.params.quietMs`,
`createFloor ≤ g.rosterAt`, and `g.ok ctx.qCellMs`. -/
theorem join_created_ok [DecidableEq Payload] [PayloadSize Payload]
    (g : Genesis) (ctx : Ctx) (s : Sigma Payload)
    (hcreate : (step (Payload := Payload) .absent (.join g) ctx).1 = .live s) :
    ctx.qCellMs ≤ g.params.quietMs ∧ ctx.createFloor ≤ g.rosterAt ∧ g.ok ctx.qCellMs := by
  unfold step join at hcreate
  by_cases hauth : admitsCreate g ctx.caller
  · simp only [hauth, not_true_eq_false, ite_false] at hcreate
    by_cases hexp : g.rosterAt < ctx.createFloor
    · simp [hexp, reply] at hcreate
    · simp only [hexp, ite_false] at hcreate
      by_cases hmem : ctx.member ∈ members g.members
      · simp only [hmem, not_true_eq_false, ite_false] at hcreate
        by_cases hok0 : g.ok 0
        · simp only [hok0, not_true_eq_false, ite_false] at hcreate
          by_cases hlow : g.params.quietMs < ctx.qCellMs
          · simp [hlow, reply] at hcreate
          · have hq : ctx.qCellMs ≤ g.params.quietMs := Nat.le_of_not_lt hlow
            have hcf : ctx.createFloor ≤ g.rosterAt := Nat.le_of_not_lt hexp
            rcases hok0 with ⟨⟨hn, hodd, _⟩, hlen, hdist, hdom, hbase, hcfg, hfork⟩
            exact ⟨hq, hcf, ⟨⟨hn, hodd, hq⟩, hlen, hdist, hdom, hbase, hcfg, hfork⟩⟩
        · simp [hok0, reply] at hcreate
      · simp [hmem, reply] at hcreate
  · simp [hauth, reply] at hcreate

/-- Custody tenures cannot execute Trim (`Unauthorized`). -/
theorem custody_cannot_trim [DecidableEq Payload] [PayloadSize Payload]
    (s : Sigma Payload) (b : Ballot) (through : Lsn) (ctx : Ctx)
    (hcust : b.tenure = .custody) :
    step (.live s) (.trim b through) ctx = reply (.live s) .unauthorized := by
  simp [step, trim, hcust]

/-- `ForgetLeaves` requires the forgotten range to be both trimmed and confirmed
in the archive (T5 / KK23 / EA3'). -/
theorem forget_leaves_requires_archive_t5 (s : Sigma Payload) (facts : ForgetFacts) (through : Lsn)
    (hadmit : forgetLeavesAdmits s facts through) :
    through < s.floor ∧ through ≤ facts.archived :=
  ⟨hadmit.2.1, hadmit.2.2⟩

/-- `ForgetSegment` requires `rosterAt < createFloor`, preventing re-creation
after forgetting (because any later Join sees `rosterAt < createFloor` -> `Expired`). -/
theorem forget_segment_blocks_recreate [DecidableEq Payload] [PayloadSize Payload]
    (s : Sigma Payload) (createFloor : Lsn) (facts : ForgetFacts) (ctx : Ctx)
    (hadmit : forgetSegmentAdmits s createFloor facts)
    (hmono : createFloor ≤ ctx.createFloor)
    (hauth : admitsCreate s.genesis ctx.caller) :
    step (Payload := Payload) .absent (.join s.genesis) ctx = reply .absent .expired := by
  have hexp : s.genesis.rosterAt < ctx.createFloor := Nat.lt_of_lt_of_le hadmit.1 hmono
  simp [step, join, hauth, hexp]

/-- Every live step preserves `genesis` and `cut ≤ log.length`, monotonically
advances `cut` and `floor`, and never mutates the committed prefix `log.take cut`. -/
theorem step_preserves_committed_prefix [DecidableEq Payload] [PayloadSize Payload]
    (s s' : Sigma Payload) (req : KRequest Payload) (ctx : Ctx)
    (hcut : s.cut ≤ s.log.length)
    (hstep : (step (.live s) req ctx).1 = .live s') :
    s'.genesis = s.genesis ∧
    s'.cut ≤ s'.log.length ∧
    s.cut ≤ s'.cut ∧
    s.floor ≤ s'.floor ∧
    committedLog s <+: committedLog s' := by
  cases req with
  | join g =>
      change (join (.live s) g ctx).1 = .live s' at hstep
      unfold join at hstep
      by_cases hauth : admitsCreate g ctx.caller <;>
        simp [hauth, reply] at hstep <;> subst hstep
      all_goals exact ⟨rfl, hcut, Nat.le_refl _, Nat.le_refl _, List.prefix_rfl⟩
  | promise b =>
      change (promise s b ctx).1 = .live s' at hstep
      unfold promise at hstep
      by_cases h1 : admitsClaim s.genesis ctx.caller b <;>
        by_cases h2 : ¬floorAdmits s.genesis b ∨ ¬fenceAdmits s.promised b <;>
        by_cases h3 : quietAdmits s.promised b (promisedRelease s) ctx.caller.node ctx.idleMs s.params.quietMs <;>
        simp [h1, h2, h3, reply] at hstep <;> subst hstep
      all_goals exact ⟨rfl, hcut, Nat.le_refl _, Nat.le_refl _, List.prefix_rfl⟩
  | fetch b fromIdx maxEntries =>
      change (fetch s b fromIdx maxEntries ctx).1 = .live s' at hstep
      unfold fetch at hstep
      by_cases h1 : holds ctx b <;> by_cases h2 : s.promised = some b <;>
        simp [h1, h2, reply] at hstep <;> subst hstep
      all_goals exact ⟨rfl, hcut, Nat.le_refl _, Nat.le_refl _, List.prefix_rfl⟩
  | trim b through =>
      change (trim s b through ctx).1 = .live s' at hstep
      unfold trim at hstep
      by_cases h1 : b.tenure ≠ .writer ∨ ¬holds ctx b
      · simp [h1, reply] at hstep; subst hstep
        exact ⟨rfl, hcut, Nat.le_refl _, Nat.le_refl _, List.prefix_rfl⟩
      · by_cases h2 : s.promised ≠ some b
        · simp [h1, h2, reply] at hstep; subst hstep
          exact ⟨rfl, hcut, Nat.le_refl _, Nat.le_refl _, List.prefix_rfl⟩
        · by_cases h3 : s.synced ≠ some b ∨ head s < through
          · simp [h1, h2, h3, reply] at hstep; subst hstep
            exact ⟨rfl, hcut, Nat.le_refl _, Nat.le_refl _, List.prefix_rfl⟩
          · simp [h1, h2, h3, reply] at hstep; subst hstep
            exact ⟨rfl, hcut, Nat.le_refl _, Nat.le_max_left _ _, List.prefix_rfl⟩
  | observe b afterLink =>
      change (observe s b afterLink ctx).1 = .live s' at hstep
      unfold observe at hstep
      by_cases h1 : admitsRead s.genesis ctx.caller ∨ observeConfirms s b ctx = true <;>
        simp [h1, reply] at hstep <;> subst hstep
      all_goals exact ⟨rfl, hcut, Nat.le_refl _, Nat.le_refl _, List.prefix_rfl⟩
  | accept b start entries cut floor =>
      change (accept s b start entries cut floor ctx).1 = .live s' at hstep
      unfold accept at hstep
      by_cases h1 : holds ctx b
      · simp only [h1, not_true_eq_false, ite_false] at hstep
        by_cases h2 : s.promised = some b
        · simp only [h2, ne_eq, not_true_eq_false, ite_false] at hstep
          cases hplan : planAccept s b start entries with
          | none =>
              simp [hplan, reply] at hstep; subst hstep
              exact ⟨rfl, hcut, Nat.le_refl _, Nat.le_refl _, List.prefix_rfl⟩
          | some plan =>
              simp only [hplan] at hstep
              by_cases h3 : s.synced.isSome = true ∧ installsSeal plan b = false
              · simp [h3, reply] at hstep; subst hstep
                exact ⟨rfl, hcut, Nat.le_refl _, Nat.le_refl _, List.prefix_rfl⟩
              · simp only [h3, ite_false] at hstep
                by_cases h4 : validSuffix (prefixOf s.genesis ctx.stream ctx.log plan.kept) plan.added ctx.qCellMs = true ∧
                    tenureAdmits b plan
                · simp only [h4, and_self, not_true_eq_false, ↓reduceIte] at hstep
                  cases h5 : ((links plan.added).all (acceptLinkAdmits b) && acceptFloorAdmits s b plan cut floor)
                  · simp [h5, reply] at hstep; subst hstep
                    exact ⟨rfl, hcut, Nat.le_refl _, Nat.le_refl _, List.prefix_rfl⟩
                  · simp only [h5, Bool.not_true, Bool.false_eq_true, ↓reduceIte] at hstep
                    cases h6 : recordLimits s.genesis plan (max s.floor floor) ctx.belowReserve
                    · simp [h6, reply] at hstep; subst hstep
                      exact ⟨rfl, hcut, Nat.le_refl _, Nat.le_refl _, List.prefix_rfl⟩
                    · simp only [h6, reduceCtorEq, ↓reduceIte, Life.live.injEq] at hstep
                      subst hstep
                      have htake : plan.log.take s.cut = committedLog s := by
                        unfold planAccept at hplan
                        split at hplan
                        · dsimp only at hplan
                          split at hplan
                          · simp only [Option.some.injEq] at hplan
                            subst hplan
                            simp [AcceptPlan.log, committedLog, List.take_append_of_le_length hcut]
                          · cases hplan
                        · dsimp only at hplan
                          split at hplan
                          · rename_i hcond
                            simp only [Option.some.injEq] at hplan
                            subst hplan
                            exact hcond.2
                          · cases hplan
                      have hlen : s.cut ≤ plan.log.length := by
                        have := congrArg List.length htake
                        simp only [List.length_take, committedLog, Nat.min_eq_left hcut] at this
                        omega
                      have hcut' : max s.cut (min cut plan.log.length) ≤ plan.log.length :=
                        Nat.max_le.mpr ⟨hlen, Nat.min_le_right _ _⟩
                      refine ⟨rfl, hcut', Nat.le_max_left _ _, Nat.le_max_left _ _, ?_⟩
                      have hsub : plan.log.take s.cut <+:
                          plan.log.take (max s.cut (min cut plan.log.length)) := by
                        have hle : s.cut ≤ max s.cut (min cut plan.log.length) := Nat.le_max_left _ _
                        have heq : (plan.log.take (max s.cut (min cut plan.log.length))).take s.cut =
                            plan.log.take s.cut := by
                          rw [List.take_take, Nat.min_eq_left hle]
                        rw [← heq]
                        exact List.take_prefix _ _
                      simpa [committedLog, install, htake] using hsub
                · simp [h4, reply] at hstep; subst hstep
                  exact ⟨rfl, hcut, Nat.le_refl _, Nat.le_refl _, List.prefix_rfl⟩
        · simp [h2, reply] at hstep; subst hstep
          exact ⟨rfl, hcut, Nat.le_refl _, Nat.le_refl _, List.prefix_rfl⟩
      · simp [h1, reply] at hstep; subst hstep
        exact ⟨rfl, hcut, Nat.le_refl _, Nat.le_refl _, List.prefix_rfl⟩

end Keeper
end Logkeeper.Kernel.Rev3
