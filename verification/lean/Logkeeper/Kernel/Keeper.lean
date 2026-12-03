import Logkeeper.Kernel.Entry

namespace Logkeeper.Kernel

set_option warningAsError true

structure Sigma (Payload : Type) where
  genesis : Genesis
  promised : Option Ballot := none
  synced : Option Ballot := none
  log : List (Entry Payload) := []
  cut : Nat := 0
  floor : Lsn := 1
  deriving DecidableEq, Repr

def Sigma.params {Payload : Type} (state : Sigma Payload) : Params := state.genesis.params

/-- The retained chain includes accepted links for locate. Only the committed
prefix can support an Ended reply. -/
structure DepartedChain where
  links : List Link
  committedLinks : Nat
  deriving DecidableEq, Repr

inductive Life (Payload : Type) where
  | absent
  | live (state : Sigma Payload)
  | departed (chain : DepartedChain)
  | gone
  deriving DecidableEq, Repr

inductive Role where
  | client
  | writer
  | repairer
  deriving DecidableEq, Repr

inductive JoinRole where
  | create
  | learn
  deriving DecidableEq, Repr

structure Ctx where
  identity : IdentityId
  «class» : Role
  keeper : KeeperId
  key : HistoryKey
  idleMs : Nat
  deriving DecidableEq, Repr

def Ctx.member (ctx : Ctx) : Member := ⟨ctx.keeper, ctx.key⟩

/-- Byte counts are taken from the payload representation, independently of hashing. -/
class PayloadSize (Payload : Type) where
  byteSize : Payload → Nat

instance : PayloadSize ByteArray := ⟨ByteArray.size⟩

inductive Guard where
  | none
  | quiet (ms : Nat)
  deriving DecidableEq, Repr

inductive KRequest (Payload : Type) where
  | join (genesis : Genesis) (role : JoinRole)
  | promise (b : Ballot) (guard : Guard)
  | accept (b : Ballot) (start : Nat) (entries : List (Entry Payload)) (cut : Nat) (floor : Lsn)
  | fetch (b : Ballot) (fromIdx max : Nat)
  | trim (b : Ballot) (through : Nat)
  | observe (b : Option Ballot) (afterLink : Nat)
  | discard (b : Ballot)
  deriving DecidableEq, Repr

inductive KReply (Payload : Type) where
  | joined
  | promised (synced : Option Ballot) (len cut : Nat) (floor : Lsn)
  | accepted (len : Nat)
  | entries (fromIdx : Nat) (entries : List (Entry Payload))
  | trimmed (floor : Lsn)
  | observed (len cut : Nat) (floor : Lsn) (promised synced : Option Ballot) (ended : Bool)
      (retainedBytes idleMs : Nat) (links : List Link)
  | fenced (promised : Option Ballot)
  | active (quietMs : Nat)
  | unauthorized
  | notMember
  | departed
  | gone
  | conflict (cut : Nat)
  | invalidLink
  | ended (size : Nat)
  | busy
  deriving DecidableEq, Repr

def RoleAllows (role : Role) (tenure : Tenure) : Prop :=
  (role = .writer ∧ tenure = .writer) ∨ (role = .repairer ∧ tenure = .custody)

instance (role : Role) (tenure : Tenure) : Decidable (RoleAllows role tenure) :=
  inferInstanceAs (Decidable (_ ∨ _))

def Authorized (ctx : Ctx) (b : Ballot) : Prop :=
  b.identity = ctx.identity ∧ RoleAllows ctx.class b.tenure

instance (ctx : Ctx) (b : Ballot) : Decidable (Authorized ctx b) :=
  inferInstanceAs (Decidable (_ ∧ _))

def FenceAdmits (promised : Option Ballot) (b : Ballot) : Prop :=
  promised = none ∨ (promised.any fun prev => prev.epoch < b.epoch) = true ∨ promised = some b

instance (promised : Option Ballot) (b : Ballot) : Decidable (FenceAdmits promised b) :=
  inferInstanceAs (Decidable (_ ∨ _ ∨ _))

def GuardAdmits (promised : Option Ballot) (b : Ballot) (guard : Guard)
    (idleMs quietMs : Nat) : Prop :=
  promised = none ∨ promised = some b ∨
    match b.tenure, guard with
    | .writer, .none => True
    | .writer, .quiet ms => ms ≤ idleMs ∨ quietMs ≤ idleMs
    | .custody, _ => quietMs ≤ idleMs

instance (promised : Option Ballot) (b : Ballot) (guard : Guard) (idleMs quietMs : Nat) :
    Decidable (GuardAdmits promised b guard idleMs quietMs) := by
  unfold GuardAdmits
  cases b.tenure <;> cases guard <;> infer_instance

namespace Keeper

abbrev Result (Payload : Type) := Life Payload × KReply Payload × Bool

variable {Payload : Type}

def joinAdmits (role : Role) : Prop := role = .writer ∨ role = .repairer

instance (role : Role) : Decidable (joinAdmits role) :=
  inferInstanceAs (Decidable (_ ∨ _))

def committedLog (s : Sigma Payload) : List (Entry Payload) := s.log.take s.cut

def head (s : Sigma Payload) : Lsn := (records (committedLog s)).length

def committedEnd (s : Sigma Payload) : Option Lsn := endSize (links (committedLog s))

def retainedBytes [PayloadSize Payload] (log : List (Entry Payload)) (floor : Lsn) : Nat :=
  ((records log).drop (floor - 1)).foldl (fun size payload => size + PayloadSize.byteSize payload) 0

def reply (life : Life Payload) (answer : KReply Payload) : Result Payload :=
  (life, answer, false)

def join (life : Life Payload) (genesis : Genesis) (role : JoinRole) (ctx : Ctx) : Result Payload :=
  if ¬joinAdmits ctx.class then reply life .unauthorized else
    match life with
    | .gone => reply life .gone
    | .departed chain =>
        reply life ((endSize (chain.links.take chain.committedLinks)).elim .departed .ended)
    | .live state =>
        reply life (if role = .create then (committedEnd state).elim .joined .ended else .joined)
    | .absent =>
        if role = .learn ∨ ctx.member ∈ members genesis.members then
          reply (.live {genesis}) .joined
        else
          reply life .notMember

def guardRefusal (b : Ballot) (guard : Guard) (quietMs : Nat) : KReply Payload :=
  match b.tenure, guard with
  | .writer, .quiet ms => .active ms
  | .writer, .none => .busy
  | .custody, _ => .active quietMs

def promise (guarded : Bool) (state : Sigma Payload) (b : Ballot) (guard : Guard)
    (ctx : Ctx) : Result Payload :=
  if ¬Authorized ctx b then reply (.live state) .unauthorized
  else if ¬FenceAdmits state.promised b then reply (.live state) (.fenced state.promised)
  else if guarded && !decide (GuardAdmits state.promised b guard ctx.idleMs state.params.quietMs) then
    reply (.live state) (guardRefusal b guard state.params.quietMs)
  else
    (.live {state with promised := some b},
      .promised state.synced state.log.length state.cut state.floor, true)

structure AcceptPlan (Payload : Type) where
  kept : List (Entry Payload)
  added : List (Entry Payload)

def AcceptPlan.log (plan : AcceptPlan Payload) : List (Entry Payload) := plan.kept ++ plan.added

def planAccept [DecidableEq Payload] (state : Sigma Payload) (b : Ballot)
    (start : Nat) (entries : List (Entry Payload)) : Option (AcceptPlan Payload) :=
  if state.synced = some b then
    let old := state.log.drop start
    let overlap := min old.length entries.length
    if start ≤ state.log.length ∧ old.take overlap = entries.take overlap then
      some ⟨state.log, entries.drop overlap⟩
    else
      none
  else
    let kept := state.log.take start
    if start ≤ state.cut ∧ (kept ++ entries).take state.cut = committedLog state then
      some ⟨kept, entries⟩
    else
      none

def validSuffix (g : Genesis) (history : List (Entry Payload)) : List (Entry Payload) → Bool
  | [] => true
  | entry :: rest => validEntry g history entry && validSuffix g (history ++ [entry]) rest

def custodySuffix (b : Ballot) (sealed : Bool) : List (Entry Payload) → Bool
  | [] => true
  | .record _ :: rest => !sealed && custodySuffix b sealed rest
  | .link link :: rest =>
      (!sealed || link.isReconfigure) && custodySuffix b (sealed || link.isSeal b) rest

def TenureAdmits (b : Ballot) (plan : AcceptPlan Payload) : Prop :=
  b.tenure = .writer ∨ custodySuffix b ((links plan.kept).any (Link.isSeal b)) plan.added = true

instance (b : Ballot) (plan : AcceptPlan Payload) : Decidable (TenureAdmits b plan) :=
  inferInstanceAs (Decidable (_ ∨ _))

def recordLimits [PayloadSize Payload] (params : Params) (plan : AcceptPlan Payload) (floor : Lsn) :
    Bool :=
  let keptRecords := (records plan.kept).length
  match (records plan.added).drop ((floor - 1) - keptRecords) with
  | [] => true
  | added =>
      let sizes := added.map PayloadSize.byteSize
      sizes.all (· ≤ params.maxRecordBytes) && retainedBytes plan.log floor ≤ params.quotaBytes

/-- A rank at this ballot certifies that the keeper has the whole elected seed.
A learner may catch up without a vote while it has only an earlier prefix. -/
def installsSeal (plan : AcceptPlan Payload) (b : Ballot) : Bool :=
  (links plan.log).any (Link.isSeal b)

def install (state : Sigma Payload) (b : Ballot) (plan : AcceptPlan Payload) (cut : Nat)
    (floor : Lsn) : Sigma Payload :=
  {state with
    synced := if installsSeal plan b then some b else none
    log := plan.log
    cut := max state.cut (min cut plan.log.length)
    floor := max state.floor floor}

def acceptLinkAdmits (b : Ballot) (link : Link) : Bool :=
  decide (link.epoch ≤ b.epoch) &&
    match link with
    | .seal epoch _ _ _ => decide (epoch ≠ b.epoch) || link.isSeal b
    | _ => true

/-- Every on-wire floor fits within the installed committed cut. An
already installed Custody ballot cannot advance it. -/
def acceptFloorAdmits (s : Sigma Payload) (b : Ballot) (plan : AcceptPlan Payload)
    (cut floor : Nat) : Bool :=
  decide (0 < floor ∧ max s.floor floor ≤ head (install s b plan cut floor) + 1 ∧
    (s.synced = some b → b.tenure = .custody → floor ≤ s.floor))

def acceptInputAdmits (s : Sigma Payload) (b : Ballot) (plan : AcceptPlan Payload)
    (cut floor : Nat) : Bool :=
  (links plan.added).all (acceptLinkAdmits b) && acceptFloorAdmits s b plan cut floor

def accept [DecidableEq Payload] [PayloadSize Payload] (state : Sigma Payload) (b : Ballot)
    (start : Nat) (entries : List (Entry Payload)) (cut : Nat) (floor : Lsn) (ctx : Ctx) :
    Result Payload :=
  if ¬Authorized ctx b then reply (.live state) .unauthorized
  else if state.promised ≠ some b then reply (.live state) (.fenced state.promised)
  else
    match planAccept state b start entries with
    | none => reply (.live state) (.conflict state.cut)
    | some plan =>
        if state.synced.isSome = true ∧ installsSeal plan b = false then
          reply (.live state) (.conflict state.cut)
        else if ¬(validSuffix state.genesis plan.kept plan.added = true ∧ TenureAdmits b plan) then
          let ended := if records (plan.log.drop state.cut) = [] then none else committedEnd state
          reply (.live state) (ended.elim .invalidLink .ended)
        else if acceptInputAdmits state b plan cut floor = false then
          reply (.live state) .invalidLink
        else if recordLimits state.params plan (max state.floor floor) = false then
          reply (.live state) .busy
        else
          (.live (install state b plan cut floor), .accepted plan.log.length, !plan.added.isEmpty)

def fetch (state : Sigma Payload) (b : Ballot) (fromIdx maxEntries : Nat) (ctx : Ctx) :
    Result Payload :=
  if ¬Authorized ctx b then reply (.live state) .unauthorized
  else if state.promised ≠ some b then reply (.live state) (.fenced state.promised)
  else reply (.live state) (.entries fromIdx ((state.log.drop fromIdx).take maxEntries))

def trim (state : Sigma Payload) (b : Ballot) (through : Nat) (ctx : Ctx) : Result Payload :=
  if ¬Authorized ctx b ∨ b.tenure ≠ .writer then reply (.live state) .unauthorized
  else if state.promised ≠ some b then reply (.live state) (.fenced state.promised)
  else if state.synced ≠ some b ∨ head state < through then reply (.live state) (.conflict state.cut)
  else
    let floor := max state.floor (through + 1)
    reply (.live {state with floor}) (.trimmed floor)

def confirms (state : Sigma Payload) (b : Option Ballot) (ctx : Ctx) : Bool :=
  b.any fun ballot =>
    decide (ctx.class ≠ .client ∧ b = state.promised ∧ ballot.identity = ctx.identity)

def observe [PayloadSize Payload] (state : Sigma Payload) (b : Option Ballot) (afterLink : Nat)
    (ctx : Ctx) : Result Payload :=
  (.live state, .observed state.log.length state.cut state.floor state.promised state.synced
    (committedEnd state).isSome
    (retainedBytes (committedLog state) state.floor) ctx.idleMs ((links state.log).drop afterLink),
    confirms state b ctx)

def discard (state : Sigma Payload) (b : Ballot) (ctx : Ctx) : Result Payload :=
  if ¬Authorized ctx b then reply (.live state) .unauthorized
  else if ¬FenceAdmits state.promised b then reply (.live state) (.fenced state.promised)
  else if ctx.keeper ∈ keeperIds (gov state.genesis state.log state.log.length) then
    reply (.live state) .invalidLink
  else
    reply (.departed ⟨links state.log, (links (committedLog state)).length⟩) .departed

def stepWithGuard [DecidableEq Payload] [PayloadSize Payload] (guarded : Bool) (life : Life Payload)
    (request : KRequest Payload) (ctx : Ctx) : Result Payload :=
  match request, life with
  | .join genesis role, _ => join life genesis role ctx
  | _, .absent | _, .gone => reply life .gone
  | _, .departed _ => reply life .departed
  | .promise b guard, .live state => promise guarded state b guard ctx
  | .accept b start entries cut floor, .live state => accept state b start entries cut floor ctx
  | .fetch b fromIdx maxEntries, .live state => fetch state b fromIdx maxEntries ctx
  | .trim b through, .live state => trim state b through ctx
  | .observe b afterLink, .live state => observe state b afterLink ctx
  | .discard b, .live state => discard state b ctx

def step [DecidableEq Payload] [PayloadSize Payload] (life : Life Payload)
    (request : KRequest Payload) (ctx : Ctx) : Result Payload :=
  stepWithGuard true life request ctx

end Keeper
end Logkeeper.Kernel
