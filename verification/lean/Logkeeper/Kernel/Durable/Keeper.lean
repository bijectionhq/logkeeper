import Logkeeper.Kernel.Keeper
import Logkeeper.Kernel.Durable.Plan

namespace Logkeeper.Kernel.Durable

set_option warningAsError true

structure Invocation (Payload : Type) where
  request : KRequest Payload
  context : Ctx
  deriving DecidableEq, Repr

def invocationStep [DecidableEq Payload] [PayloadSize Payload] (life : Life Payload)
    (invocation : Invocation Payload) : Life Payload × KReply Payload :=
  let result := Keeper.step life invocation.request invocation.context
  (result.1, result.2.1)

def keeperInterpreter [DecidableEq Payload] [PayloadSize Payload] :
    Disk.Interpreter (Life Payload) (Invocation Payload) (KReply Payload) where
  step := invocationStep
  gone := .gone
  isGone := fun life => match life with | .gone => true | _ => false
  gone_iff := by intro life; cases life <;> simp
  goneReply invocation := (invocationStep .gone invocation).2

theorem keeper_interprets [DecidableEq Payload] [PayloadSize Payload] (life : Life Payload)
    (invocation : Invocation Payload) :
    keeperInterpreter.decide life invocation = invocationStep life invocation := by
  cases life <;> try rfl
  obtain ⟨request, context⟩ := invocation
  cases request <;> try rfl
  simp only [keeperInterpreter, Disk.Interpreter.decide, ite_true, invocationStep,
    Keeper.step, Keeper.stepWithGuard, Keeper.join]
  split <;> rfl

/-- A lost identity has no authority reply. The kernel can still return a
    definite authorization failure for a client attempting Join. -/
theorem keeper_lost_reply [DecidableEq Payload] [PayloadSize Payload]
    (invocation : Invocation Payload) :
    let reply := (keeperInterpreter.decide (Life.gone : Life Payload) invocation).2
    reply = .gone ∨ reply = .unauthorized := by
  rw [keeper_interprets]
  obtain ⟨request, context⟩ := invocation
  cases request <;> try exact Or.inl rfl
  simp only [invocationStep, Keeper.step, Keeper.stepWithGuard, Keeper.join]
  split
  · exact Or.inr rfl
  · exact Or.inl rfl

def Invocation.atIdle (invocation : Invocation Payload) (idle : Nat) : Invocation Payload :=
  {invocation with context := {invocation.context with idleMs := idle}}

/-- The volatile table supplies the idle sample to both the live decision and
    the replayable invocation. -/
def guardedInvocation [DecidableEq Payload] [PayloadSize Payload] (life : Life Payload)
    (invocation : Invocation Payload) (idle : Nat) : Keeper.Result Payload :=
  Keeper.step life invocation.request (invocation.atIdle idle).context

theorem invocation_replays_with_sample [DecidableEq Payload] [PayloadSize Payload]
    (life : Life Payload) (invocation : Invocation Payload) (idle : Nat) :
    let planned := guardedInvocation life invocation idle
    keeperInterpreter.decide life (invocation.atIdle idle) = (planned.1, planned.2.1) := by
  rw [keeper_interprets]
  rfl

private def encodeEntry (encode : Payload → Wire) : Entry Payload → Entry Wire
  | .record payload => .record (encode payload)
  | .link link => .link link

private def decodeEntry (decode : Wire → Option Payload) : Entry Wire → Option (Entry Payload)
  | .record wire => (decode wire).map Entry.record
  | .link link => some (.link link)

private theorem decode_entries (codec : Plan.RequestCodec Payload Wire) (entries : List (Entry Payload)) :
    (entries.map (encodeEntry codec.encode)).mapM (decodeEntry codec.decode) = some entries := by
  induction entries with
  | nil => rfl
  | cons entry rest ih =>
    cases entry <;> simp [encodeEntry, decodeEntry, codec.decodeEncode, ih]

def encodeRequest (encode : Payload → Wire) : KRequest Payload → KRequest Wire
  | .join genesis role => .join genesis role
  | .promise ballot guard => .promise ballot guard
  | .accept ballot start entries cut floor => .accept ballot start (entries.map (encodeEntry encode)) cut floor
  | .fetch ballot first count => .fetch ballot first count
  | .trim ballot through => .trim ballot through
  | .observe ballot link => .observe ballot link
  | .discard ballot => .discard ballot

def decodeRequest (decode : Wire → Option Payload) : KRequest Wire → Option (KRequest Payload)
  | .join genesis role => some (.join genesis role)
  | .promise ballot guard => some (.promise ballot guard)
  | .accept ballot start entries cut floor =>
      (entries.mapM (decodeEntry decode)).map fun entries => .accept ballot start entries cut floor
  | .fetch ballot first count => some (.fetch ballot first count)
  | .trim ballot through => some (.trim ballot through)
  | .observe ballot link => some (.observe ballot link)
  | .discard ballot => some (.discard ballot)

/-- DU8 for the keeper request envelope. An Accept remains one logical request
    even when its encoded payload crosses physical fragment boundaries. -/
def keeperRequestCodec (codec : Plan.RequestCodec Payload Wire) :
    Plan.RequestCodec (Invocation Payload) (Invocation Wire) where
  encode invocation := ⟨encodeRequest codec.encode invocation.request, invocation.context⟩
  decode invocation := (decodeRequest codec.decode invocation.request).map fun request =>
    ⟨request, invocation.context⟩
  decodeEncode := by
    rintro ⟨request, context⟩
    cases request <;> simp only [encodeRequest, decodeRequest, decode_entries, Option.map_some]

def floorOf : Life Payload → Nat
  | .live state => state.floor
  | _ => 1

def recordsOf : Life Payload → List Payload
  | .live state => records state.log
  | _ => []

def keeperRecordAt (leaf : Payload → Digest) (life : Life Payload) (lsn : Nat) :
    Option (Plan.Stored Payload Digest) :=
  Plan.recordAt leaf (floorOf life) (recordsOf life) lsn

/-- The round planner checks the resulting floor against the confirmed ledger
    before handing an acceptance to the publication gate. Dropping the candidate
    leaves the caller free to retry. -/
def prepareKeeperReply (life : Life Payload) (ledger : Plan.Ledger Payload Digest leaf)
    (reply : KReply Payload) : Option (KReply Payload) :=
  match reply with
  | .accepted _ => Plan.acknowledge (floorOf life) ledger reply
  | _ => some reply

theorem keeper_accept_reply_has_durable_leaves (life : Life Payload) (ledger : Plan.Ledger Payload Digest leaf)
    (candidate : KReply Payload) {len lsn : Nat}
    (prepared : prepareKeeperReply life ledger candidate = some (.accepted len))
    (positive : 0 < lsn) (below : lsn < floorOf life) :
    ∃ payload, ledger.committed[lsn - 1]? = some payload ∧
      Plan.leafAt ledger.durable lsn = some (leaf payload) := by
  cases candidate <;> simp only [prepareKeeperReply, Option.some.injEq, reduceCtorEq] at prepared
  exact Plan.admission_ack_after_leaves ledger prepared positive below

/-- The on-disk row discriminant reserves a distinct absorbing tombstone.
    An absent stream has no checkpoint row. -/
inductive KeeperRow (Payload : Type) where
  | live (state : Sigma Payload)
  | departed (chain : DepartedChain)
  | lost
  deriving DecidableEq, Repr

def snapshotKeeper : Life Payload → Option (KeeperRow Payload)
  | .absent => none
  | .live state => some (.live state)
  | .departed chain => some (.departed chain)
  | .gone => some .lost

def loadKeeper : Option (KeeperRow Payload) → Life Payload
  | none => .absent
  | some (.live state) => .live state
  | some (.departed chain) => .departed chain
  | some .lost => .gone

/-- DU9 and DU15 for the canonical keeper state. Cached shares and the local
    idle timestamp cannot enter the checkpoint row. -/
@[simp] theorem keeper_snapshot_projects_durable (life : Life Payload) :
    loadKeeper (snapshotKeeper life) = life := by cases life <;> rfl

end Logkeeper.Kernel.Durable
