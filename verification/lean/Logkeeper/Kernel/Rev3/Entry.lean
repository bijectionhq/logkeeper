import Logkeeper.Kernel.Entry
import Logkeeper.Kernel.Quorum

/-! SPEC revision 3 shared kernel values, authority prefix, and link rules.

Mirrors `history/src/kernel/types.rs` and `history/src/kernel/authority.rs`
under SPEC revision 3 (P1/L1, OD-SP1, OD-SP5, OD-SP11, §5.7 fork basis,
and CONTRACT rev 2 §5a `masking` / `last_masking`). -/

namespace Logkeeper.Kernel.Rev3

set_option warningAsError true

abbrev CellId := Nat
abbrev PoolId := Nat
abbrev NodeId := Nat
abbrev StreamId := Nat
abbrev JournalId := Nat
abbrev ShareKey := Nat
abbrev Digest := Nat

/-- `Q_cell`: deploy-checked floor on every genesis's `q_W` (10 s default). -/
def qCellMsDefault : Nat := 10000

structure Scope where
  cell : CellId
  pool : PoolId
  deriving DecidableEq, Repr

inductive Durability where
  | quorum
  | archived
  deriving DecidableEq, Repr

structure StreamConfig where
  share : ShareKey
  readFanout : Nat
  deriving DecidableEq, Repr

def StreamConfig.ok (cfg : StreamConfig) : Prop :=
  1 ≤ cfg.readFanout

instance (cfg : StreamConfig) : Decidable cfg.ok :=
  inferInstanceAs (Decidable (1 ≤ cfg.readFanout))

structure ForkBasis where
  parent : StreamId
  atLsn : Lsn
  image : Digest
  deriving DecidableEq, Repr

def ForkBasis.ok (basis : ForkBasis) : Prop :=
  basis.parent ≠ 0 ∧ 1 ≤ basis.atLsn

instance (basis : ForkBasis) : Decidable basis.ok :=
  inferInstanceAs (Decidable (_ ∧ _))

def forkOk : Option ForkBasis → Prop
  | none => True
  | some basis => basis.ok

instance (fork : Option ForkBasis) : Decidable (forkOk fork) := by
  cases fork with
  | none => exact inferInstanceAs (Decidable True)
  | some basis => exact inferInstanceAs (Decidable basis.ok)

/-- A rev 3 tenure ballot: `identity` is the SPKI digest and `node` is the
certificate's node id (`holder_node` redirect hint). -/
structure Ballot where
  epoch : Nat
  identity : IdentityId
  node : NodeId
  proposal : Nat
  tenure : Tenure
  deriving DecidableEq, Repr

inductive Role where
  | node
  | steward
  | repairer
  | keeper
  deriving DecidableEq, Repr

structure Caller where
  key : IdentityId
  node : NodeId
  role : Role
  scope : Scope
  journal : Option JournalId
  deriving DecidableEq, Repr

/-- Successor segment binding to its predecessor (`history/src/kernel/types.rs`). -/
structure Prev where
  log : StreamId
  stream : StreamId
  base : Lsn
  epochFloor : Nat
  ensemble : Ensemble
  writerScope : Scope
  maskingBase : Lsn := 0
  deriving DecidableEq, Repr

structure Genesis where
  journal : JournalId
  nonce : Nat
  rosterAt : Lsn
  params : Params
  members : Ensemble
  base : Lsn
  prev : Option Prev
  writerScope : Scope
  readerScope : Scope
  durability : Durability
  config : StreamConfig
  fork : Option ForkBasis
  deriving DecidableEq, Repr

def Genesis.epochFloor (g : Genesis) : Nat :=
  match g.prev with
  | some prev => prev.epochFloor
  | none => 0

def Genesis.expectedBase (g : Genesis) : Lsn :=
  match g.prev with
  | some prev => prev.base
  | none => 0

def Genesis.maskingBase (g : Genesis) : Lsn :=
  match g.prev with
  | some prev => prev.maskingBase
  | none => 0

def paramsOk (p : Params) (qCell : Nat := qCellMsDefault) : Prop :=
  3 ≤ p.n ∧ p.n % 2 = 1 ∧ qCell ≤ p.quietMs

instance (p : Params) (qCell : Nat) : Decidable (paramsOk p qCell) :=
  inferInstanceAs (Decidable (_ ∧ _ ∧ _))

def Genesis.ok (g : Genesis) (qCell : Nat := qCellMsDefault) : Prop :=
  paramsOk g.params qCell ∧
    g.members.length = g.params.n ∧
    Distinct g.members ∧
    DomainOK g.members g.params.f ∧
    g.base = g.expectedBase ∧
    g.config.ok ∧
    forkOk g.fork

instance (g : Genesis) (qCell : Nat) : Decidable (g.ok qCell) :=
  inferInstanceAs (Decidable (_ ∧ _ ∧ _ ∧ _ ∧ _ ∧ _ ∧ _))

/-- Scope and role admission predicates (`history/src/kernel/types.rs`, `src/stream/keeper/kernel.rs`). -/
def inScope (caller : Caller) (scope : Scope) : Prop :=
  caller.scope = scope

instance (caller : Caller) (scope : Scope) : Decidable (inScope caller scope) :=
  inferInstanceAs (Decidable (_ = _))

def inCell (caller : Caller) (scope : Scope) : Prop :=
  caller.role = .steward ∧ caller.scope.cell = scope.cell

instance (caller : Caller) (scope : Scope) : Decidable (inCell caller scope) :=
  inferInstanceAs (Decidable (_ ∧ _))

def journalSteward (g : Genesis) (caller : Caller) : Prop :=
  caller.role = .steward ∧ caller.journal = some g.journal ∧ inScope caller g.writerScope

instance (g : Genesis) (caller : Caller) : Decidable (journalSteward g caller) :=
  inferInstanceAs (Decidable (_ ∧ _ ∧ _))

/-- OD-SP1, I4, OD-SP11: who may claim `b` on segment `g`. -/
def admitsClaim (g : Genesis) (caller : Caller) (b : Ballot) : Prop :=
  b.identity = caller.key ∧ b.node = caller.node ∧
    match b.tenure, caller.role with
    | .writer, .node =>
        inScope caller g.writerScope ∨
          match g.prev with
          | some prev => b.epoch = prev.epochFloor ∧ inScope caller prev.writerScope
          | none => False
    | .writer, .steward => journalSteward g caller
    | .custody, .steward => inCell caller g.writerScope
    | _, _ => False

instance (g : Genesis) (caller : Caller) (b : Ballot) : Decidable (admitsClaim g caller b) := by
  unfold admitsClaim
  cases b.tenure <;> cases caller.role
  · cases g.prev <;> infer_instance
  all_goals infer_instance

/-- Join admission: whoever may claim the first ballot on this segment. -/
def admitsCreate (g : Genesis) (caller : Caller) : Prop :=
  match caller.role with
  | .node =>
      inScope caller g.writerScope ∨
        match g.prev with
        | some prev => inScope caller prev.writerScope
        | none => False
  | .steward => inCell caller g.writerScope ∨ journalSteward g caller
  | .repairer | .keeper => False

instance (g : Genesis) (caller : Caller) : Decidable (admitsCreate g caller) := by
  unfold admitsCreate
  cases caller.role
  · cases g.prev <;> infer_instance
  all_goals infer_instance

/-- Read admission (`CONTRACT §5`). -/
def admitsRead (g : Genesis) (caller : Caller) : Prop :=
  match caller.role with
  | .node => inScope caller g.writerScope ∨ inScope caller g.readerScope
  | .steward => inCell caller g.writerScope ∨ caller.journal = some g.journal
  | .repairer | .keeper => True

instance (g : Genesis) (caller : Caller) : Decidable (admitsRead g caller) := by
  unfold admitsRead
  cases caller.role <;> infer_instance

inductive LinkKind where
  | seal_ (proposal : Nat) (tenure : Tenure)
  | release (to : Option NodeId)
  | config (cfg : StreamConfig)
  | extend (next : Genesis)
  | end_ (dispose : Bool)
  deriving DecidableEq, Repr

structure Link where
  epoch : Nat
  atLsn : Lsn
  kind : LinkKind
  deriving DecidableEq, Repr

def Link.isSeal (b : Ballot) (link : Link) : Bool :=
  match link.kind with
  | .seal_ proposal tenure =>
      decide (link.epoch = b.epoch ∧ proposal = b.proposal ∧ tenure = b.tenure)
  | _ => false

def Link.isExtend (link : Link) : Bool :=
  match link.kind with
  | .extend _ => true
  | _ => false

def Link.isRelease (link : Link) : Bool :=
  match link.kind with
  | .release _ => true
  | _ => false

def Link.isTerminal (link : Link) : Bool :=
  match link.kind with
  | .extend _ | .end_ _ => true
  | _ => false

/-- One record entry, carrying CONTRACT §5a's opaque `masking` bit. -/
structure RecordItem (Payload : Type) where
  payload : Payload
  masking : Bool := false
  deriving DecidableEq, Repr

inductive Entry (Payload : Type) where
  | record (item : RecordItem Payload)
  | link (body : Link)
  deriving DecidableEq, Repr

variable {Payload : Type}

def Entry.record? : Entry Payload → Option (RecordItem Payload)
  | .record item => some item
  | .link _ => none

def Entry.link? : Entry Payload → Option Link
  | .link body => some body
  | .record _ => none

def records (log : List (Entry Payload)) : List (RecordItem Payload) :=
  log.filterMap Entry.record?

def payloads (log : List (Entry Payload)) : List Payload :=
  (records log).map RecordItem.payload

def links (log : List (Entry Payload)) : List Link :=
  log.filterMap Entry.link?

def endSize (chain : List Link) : Option Lsn :=
  chain.findSome? fun link =>
    match link.kind with
    | .end_ _ => some link.atLsn
    | _ => none

def extendNext (chain : List Link) : Option (Link × Genesis) :=
  chain.findSome? fun link =>
    match link.kind with
    | .extend next => some (link, next)
    | _ => none

def terminalAt (chain : List Link) : Option Lsn :=
  chain.findSome? fun link =>
    match link.kind with
    | .extend _ | .end_ _ => some link.atLsn
    | _ => none

/-- The `Release` accepted for `epoch`, if any, matching `kernel.rs::release_of`. -/
def releaseOf (log : List (Entry Payload)) (epoch : Nat) : Option (Option NodeId) :=
  log.reverse.findSome? fun entry =>
    match entry with
    | .link link =>
        if link.epoch == epoch then
          match link.kind with
          | .release to => some to
          | _ => none
        else
          none
    | .record _ => none

/-- A Custody extend preserves journal and both scopes (OD-SP5, R-BREAK-4). -/
def scopesKept (g next : Genesis) : Prop :=
  next.journal = g.journal ∧ next.writerScope = g.writerScope ∧ next.readerScope = g.readerScope

instance (g next : Genesis) : Decidable (scopesKept g next) :=
  inferInstanceAs (Decidable (_ ∧ _ ∧ _))

/-- Successor binding (`history/src/kernel/authority.rs::spec_extend_ok`),
including `maskingBase` for CONTRACT §5a. -/
def extendOk (g : Genesis) (logId selfId : StreamId) (maskingAt : Lsn) (link : Link)
    (next : Genesis) (qCell : Nat := qCellMsDefault) : Prop :=
  next.prev = some {
      log := logId
      stream := selfId
      base := link.atLsn
      epochFloor := link.epoch
      ensemble := g.members
      writerScope := g.writerScope
      maskingBase := maskingAt
    } ∧
    next.base = link.atLsn ∧
    next.params = g.params ∧
    next.durability = g.durability ∧
    next.fork = g.fork ∧
    next.ok qCell

instance (g : Genesis) (logId selfId : StreamId) (maskingAt : Lsn) (link : Link)
    (next : Genesis) (qCell : Nat) : Decidable (extendOk g logId selfId maskingAt link next qCell) :=
  inferInstanceAs (Decidable (_ ∧ _ ∧ _ ∧ _ ∧ _ ∧ _))

/-- Authority prefix state (`history/src/kernel/authority.rs::PrefixState`),
augmented with `lastMasking` (CONTRACT §5a). -/
structure PrefixState where
  head : Lsn
  epoch : Option Nat
  terminal : Option Lsn
  tenure : Option Tenure
  released : Bool
  releasedTo : Option NodeId
  config : StreamConfig
  lastMasking : Lsn
  genesis : Genesis
  log : StreamId
  stream : StreamId
  deriving DecidableEq, Repr

def genesisPrefix (g : Genesis) (selfId logId : StreamId) : PrefixState where
  head := g.base
  epoch := none
  terminal := none
  tenure := none
  released := false
  releasedTo := none
  config := g.config
  lastMasking := g.maskingBase
  genesis := g
  log := logId
  stream := selfId

def PrefixState.recordOpen (p : PrefixState) : Prop :=
  p.terminal = none ∧ p.released = false ∧ p.tenure ≠ some .custody

instance (p : PrefixState) : Decidable p.recordOpen :=
  inferInstanceAs (Decidable (_ ∧ _ ∧ _))

def PrefixState.held (p : PrefixState) (epoch : Nat) : Prop :=
  p.epoch = some epoch ∧ p.terminal = none ∧ p.released = false

instance (p : PrefixState) (epoch : Nat) : Decidable (p.held epoch) :=
  inferInstanceAs (Decidable (_ ∧ _ ∧ _))

def PrefixState.successorKeeps (p : PrefixState) (next : Genesis) : Prop :=
  next.config = p.config ∧ (p.tenure = some .custody → scopesKept p.genesis next)

instance (p : PrefixState) (next : Genesis) : Decidable (p.successorKeeps next) :=
  inferInstanceAs (Decidable (_ ∧ _))

def PrefixState.pushRecord (p : PrefixState) (masking : Bool) : PrefixState :=
  { p with
    head := p.head + 1
    lastMasking := if masking then p.head + 1 else p.lastMasking }

def PrefixState.pushLink (p : PrefixState) (link : Link) : PrefixState :=
  let base := { p with epoch := some link.epoch }
  match link.kind with
  | .seal_ _ tenure =>
      { base with tenure := some tenure, released := false, releasedTo := none }
  | .release to =>
      { base with released := true, releasedTo := to }
  | .config cfg =>
      { base with config := cfg }
  | .extend _ | .end_ _ =>
      { base with terminal := some link.atLsn }

def PrefixState.pushEntry (p : PrefixState) : Entry Payload → PrefixState
  | .record item => p.pushRecord item.masking
  | .link link => p.pushLink link

def prefixOf (g : Genesis) (selfId logId : StreamId) (log : List (Entry Payload)) : PrefixState :=
  log.foldl PrefixState.pushEntry (genesisPrefix g selfId logId)

def validNext (p : PrefixState) (link : Link) (qCell : Nat := qCellMsDefault) : Prop :=
  link.atLsn = p.head ∧
    match link.kind with
    | .seal_ _ _ =>
        match p.epoch with
        | some prev => prev < link.epoch
        | none => True
    | .release _ => p.held link.epoch
    | .config cfg => p.held link.epoch ∧ p.tenure = some .writer ∧ cfg.ok
    | .extend next =>
        p.held link.epoch ∧
          extendOk p.genesis p.log p.stream p.lastMasking link next qCell ∧
          p.successorKeeps next
    | .end_ _ => p.held link.epoch ∧ p.tenure = some .writer

instance (p : PrefixState) (link : Link) (qCell : Nat) : Decidable (validNext p link qCell) := by
  unfold validNext
  cases link.kind with
  | seal_ _ _ => cases p.epoch <;> infer_instance
  | release _ => infer_instance
  | config _ => infer_instance
  | extend _ => infer_instance
  | end_ _ => infer_instance

/-- Validity of a single entry at prefix `p`. Notice `record` requires an open
non-Custody, non-released, non-terminal prefix (SPEC P1 L1, OD-SP5, OD-SP11). -/
def validEntry (p : PrefixState) (entry : Entry Payload) (qCell : Nat := qCellMsDefault) : Bool :=
  match entry with
  | .record _ => decide p.recordOpen
  | .link link => decide (validNext p link qCell)

def validSuffix (p : PrefixState) (entries : List (Entry Payload))
    (qCell : Nat := qCellMsDefault) : Bool :=
  match entries with
  | [] => true
  | entry :: rest => validEntry p entry qCell && validSuffix (p.pushEntry entry) rest qCell

def validLog (g : Genesis) (selfId logId : StreamId) (log : List (Entry Payload))
    (qCell : Nat := qCellMsDefault) : Bool :=
  validSuffix (genesisPrefix g selfId logId) log qCell

def rank (synced : Option Ballot) (len : Nat) : Option Nat × Nat :=
  (synced.map Ballot.epoch, len)

/-! ### Prefix and authority invariants -/

theorem prefixOf_append (g : Genesis) (selfId logId : StreamId)
    (a b : List (Entry Payload)) :
    prefixOf g selfId logId (a ++ b) = b.foldl PrefixState.pushEntry (prefixOf g selfId logId a) := by
  simp [prefixOf, List.foldl_append]

theorem prefixOf_snoc (g : Genesis) (selfId logId : StreamId)
    (a : List (Entry Payload)) (entry : Entry Payload) :
    prefixOf g selfId logId (a ++ [entry]) = (prefixOf g selfId logId a).pushEntry entry := by
  simp [prefixOf_append]

theorem pushEntry_head_le (p : PrefixState) (entry : Entry Payload) :
    p.head ≤ (p.pushEntry entry).head := by
  cases entry with
  | record item => simp [PrefixState.pushEntry, PrefixState.pushRecord]
  | link link =>
      rcases link with ⟨e, pos, kind⟩
      cases kind <;> simp [PrefixState.pushEntry, PrefixState.pushLink]

theorem records_cons_record (item : RecordItem Payload) (rest : List (Entry Payload)) :
    records (.record item :: rest) = item :: records rest := rfl

theorem records_cons_link (link : Link) (rest : List (Entry Payload)) :
    records (.link link :: rest) = records rest := rfl

theorem links_cons_record (item : RecordItem Payload) (rest : List (Entry Payload)) :
    links (.record item :: rest) = links rest := rfl

theorem links_cons_link (link : Link) (rest : List (Entry Payload)) :
    links (.link link :: rest) = link :: links rest := rfl

theorem pushEntry_lastMasking_le_head (p : PrefixState) (entry : Entry Payload)
    (h : p.lastMasking ≤ p.head) :
    (p.pushEntry entry).lastMasking ≤ (p.pushEntry entry).head := by
  cases entry with
  | record item =>
      rcases item with ⟨_, mask⟩
      cases mask
      · simpa [PrefixState.pushEntry, PrefixState.pushRecord] using Nat.le_succ_of_le h
      · simp [PrefixState.pushEntry, PrefixState.pushRecord]
  | link link =>
      rcases link with ⟨e, pos, kind⟩
      cases kind <;> simpa [PrefixState.pushEntry, PrefixState.pushLink] using h

theorem pushEntry_lastMasking_mono (p : PrefixState) (entry : Entry Payload)
    (h : p.lastMasking ≤ p.head) :
    p.lastMasking ≤ (p.pushEntry entry).lastMasking := by
  cases entry with
  | record item =>
      rcases item with ⟨_, mask⟩
      cases mask
      · simp [PrefixState.pushEntry, PrefixState.pushRecord]
      · simpa [PrefixState.pushEntry, PrefixState.pushRecord] using Nat.le_succ_of_le h
  | link link =>
      rcases link with ⟨e, pos, kind⟩
      cases kind <;> simp [PrefixState.pushEntry, PrefixState.pushLink]

theorem pushEntry_preserves_terminal (p : PrefixState) (entry : Entry Payload)
    {t : Lsn} (ht : p.terminal = some t) (hvalid : validEntry p entry qCell = true) :
    (p.pushEntry entry).terminal = some t := by
  cases entry with
  | record item =>
      simp [validEntry, PrefixState.recordOpen, ht] at hvalid
  | link link =>
      simp only [validEntry, decide_eq_true_eq, validNext] at hvalid
      rcases link with ⟨e, pos, kind⟩
      cases kind with
      | seal_ _ _ => simp [PrefixState.pushEntry, PrefixState.pushLink, ht]
      | release _ => simp [PrefixState.held, ht] at hvalid
      | config _ => simp [PrefixState.held, ht] at hvalid
      | extend _ => simp [PrefixState.held, ht] at hvalid
      | end_ _ => simp [PrefixState.held, ht] at hvalid

/-- Irrevocable Release (OD-SP5, R-BREAK-7): after a Release, no record and no
non-Seal link can follow; only a strictly higher-epoch Seal can reopen. -/
theorem no_entry_after_release (p : PrefixState) (entry : Entry Payload)
    (qCell : Nat) (hrel : p.released = true)
    (hvalid : validEntry p entry qCell = true) :
    ∃ (e pos prop : Nat) (ten : Tenure),
      entry = .link ⟨e, pos, .seal_ prop ten⟩ ∧
      (∀ prev, p.epoch = some prev → prev < e) := by
  cases entry with
  | record _ =>
      simp [validEntry, PrefixState.recordOpen, hrel] at hvalid
  | link link =>
      simp only [validEntry, decide_eq_true_eq, validNext] at hvalid
      rcases link with ⟨e, pos, kind⟩
      cases kind with
      | seal_ prop ten =>
          refine ⟨e, pos, prop, ten, rfl, ?_⟩
          intro prev heq
          simpa [heq] using hvalid.2
      | release _ => simp [PrefixState.held, hrel] at hvalid
      | config _ => simp [PrefixState.held, hrel] at hvalid
      | extend _ => simp [PrefixState.held, hrel] at hvalid
      | end_ _ => simp [PrefixState.held, hrel] at hvalid

/-- Custody confinement (OD-SP11, R-BREAK-4): under a Custody tenure, no record,
Config, or End is valid, and every Extend keeps journal and both scopes. -/
theorem custody_no_record (p : PrefixState) (item : RecordItem Payload) (qCell : Nat)
    (hcust : p.tenure = some .custody) :
    validEntry p (.record item) qCell = false := by
  simp [validEntry, PrefixState.recordOpen, hcust]

theorem custody_extend_preserves_scopes (p : PrefixState) (link : Link) (next : Genesis)
    (qCell : Nat) (hcust : p.tenure = some .custody)
    (hkind : link.kind = .extend next) (hvalid : validNext p link qCell) :
    scopesKept p.genesis next := by
  have h2 := hvalid.2
  rw [hkind] at h2
  exact h2.2.2.2 hcust

theorem custody_no_config_or_end (p : PrefixState) (link : Link) (qCell : Nat)
    (hcust : p.tenure = some .custody) (hvalid : validNext p link qCell) :
    (∀ cfg, link.kind ≠ .config cfg) ∧ (∀ d, link.kind ≠ .end_ d) := by
  constructor
  · intro cfg hkind
    have h2 := hvalid.2
    rw [hkind] at h2
    simp [hcust] at h2
  · intro d hkind
    have h2 := hvalid.2
    rw [hkind] at h2
    simp [hcust] at h2

theorem validSuffix_append (p : PrefixState) (a b : List (Entry Payload)) (qCell : Nat) :
    validSuffix p (a ++ b) qCell =
      (validSuffix p a qCell && validSuffix (a.foldl PrefixState.pushEntry p) b qCell) := by
  induction a generalizing p with
  | nil => simp [validSuffix]
  | cons entry rest ih =>
      simp only [List.cons_append, validSuffix, List.foldl_cons, ih, Bool.and_assoc]

/-- After a terminal link (`Extend` or `End`), no record or second terminal link
can ever appear in a valid suffix. -/
theorem validSuffix_after_terminal (p : PrefixState) (entries : List (Entry Payload))
    (qCell : Nat) {t : Lsn} (ht : p.terminal = some t)
    (hvalid : validSuffix p entries qCell = true) :
    (records entries = []) ∧
    (∀ link ∈ links entries, ∃ prop ten, link.kind = .seal_ prop ten) ∧
    (entries.foldl PrefixState.pushEntry p).terminal = some t := by
  induction entries generalizing p with
  | nil => simp [records, links, ht]
  | cons entry rest ih =>
      simp only [validSuffix, Bool.and_eq_true] at hvalid
      have hterm' := pushEntry_preserves_terminal p entry ht hvalid.1
      obtain ⟨hrecs, hlinks, hfold⟩ := ih (p.pushEntry entry) hterm' hvalid.2
      cases entry with
      | record _ =>
          simp [validEntry, PrefixState.recordOpen, ht] at hvalid
      | link link =>
          have hseal : ∃ prop ten, link.kind = .seal_ prop ten := by
            simp only [validEntry, decide_eq_true_eq, validNext] at hvalid
            rcases link with ⟨e, pos, kind⟩
            cases kind with
            | seal_ prop ten => exact ⟨prop, ten, rfl⟩
            | release _ => simp [PrefixState.held, ht] at hvalid
            | config _ => simp [PrefixState.held, ht] at hvalid
            | extend _ => simp [PrefixState.held, ht] at hvalid
            | end_ _ => simp [PrefixState.held, ht] at hvalid
          refine ⟨by simpa [records, List.filterMap_cons, Entry.record?] using hrecs, ?_, hfold⟩
          intro l hl
          simp only [links, List.filterMap_cons, Entry.link?, List.mem_cons] at hl
          rcases hl with rfl | hl'
          · exact hseal
          · exact hlinks l hl'

/-- Every valid log has at most one terminal link (`Extend` or `End`). -/
theorem validSuffix_at_most_one_terminal (p : PrefixState) (entries : List (Entry Payload))
    (qCell : Nat) (hopen : p.terminal = none)
    (hvalid : validSuffix p entries qCell = true) :
    ((links entries).filter Link.isTerminal).length ≤ 1 := by
  induction entries generalizing p with
  | nil => simp [links]
  | cons entry rest ih =>
      simp only [validSuffix, Bool.and_eq_true] at hvalid
      cases entry with
      | record item =>
          have hopen' : (p.pushEntry (.record item)).terminal = none := by
            simpa [PrefixState.pushEntry, PrefixState.pushRecord] using hopen
          rw [links_cons_record]
          exact ih _ hopen' hvalid.2
      | link link =>
          rw [links_cons_link, List.filter_cons]
          rcases link with ⟨e, pos, kind⟩
          cases kind with
          | extend next =>
              have ht : (p.pushEntry (Entry.link (Payload := Payload) ⟨e, pos, .extend next⟩)).terminal =
                  some pos := rfl
              obtain ⟨_, hrest, _⟩ := validSuffix_after_terminal _ rest qCell ht hvalid.2
              have hempty : (links rest).filter Link.isTerminal = [] := by
                apply List.filter_eq_nil_iff.mpr
                intro l hl
                obtain ⟨prop, ten, hk⟩ := hrest l hl
                simp [Link.isTerminal, hk]
              simp [Link.isTerminal, hempty]
          | end_ dispose =>
              have ht : (p.pushEntry (Entry.link (Payload := Payload) ⟨e, pos, .end_ dispose⟩)).terminal =
                  some pos := rfl
              obtain ⟨_, hrest, _⟩ := validSuffix_after_terminal _ rest qCell ht hvalid.2
              have hempty : (links rest).filter Link.isTerminal = [] := by
                apply List.filter_eq_nil_iff.mpr
                intro l hl
                obtain ⟨prop, ten, hk⟩ := hrest l hl
                simp [Link.isTerminal, hk]
              simp [Link.isTerminal, hempty]
          | seal_ prop ten =>
              have hopen' : (p.pushEntry (Entry.link (Payload := Payload) ⟨e, pos, .seal_ prop ten⟩)).terminal =
                  none := by
                simpa [PrefixState.pushEntry, PrefixState.pushLink] using hopen
              simpa [Link.isTerminal] using ih _ hopen' hvalid.2
          | release to =>
              have hopen' : (p.pushEntry (Entry.link (Payload := Payload) ⟨e, pos, .release to⟩)).terminal =
                  none := by
                simpa [PrefixState.pushEntry, PrefixState.pushLink] using hopen
              simpa [Link.isTerminal] using ih _ hopen' hvalid.2
          | config cfg =>
              have hopen' : (p.pushEntry (Entry.link (Payload := Payload) ⟨e, pos, .config cfg⟩)).terminal =
                  none := by
                simpa [PrefixState.pushEntry, PrefixState.pushLink] using hopen
              simpa [Link.isTerminal] using ih _ hopen' hvalid.2

/-- Head of `prefixOf` equals `g.base + (records log).length`. -/
theorem prefixOf_head (g : Genesis) (selfId logId : StreamId) (log : List (Entry Payload)) :
    (prefixOf g selfId logId log).head = g.base + (records log).length := by
  have aux : ∀ (p : PrefixState) (xs : List (Entry Payload)),
      (xs.foldl PrefixState.pushEntry p).head = p.head + (records xs).length := by
    intro p xs
    induction xs generalizing p with
    | nil => simp [records]
    | cons entry rest ih =>
        cases entry with
        | record item =>
            rw [List.foldl_cons, ih, records_cons_record, List.length_cons]
            have hhead : (p.pushEntry (.record item)).head = p.head + 1 := rfl
            rw [hhead]
            exact Nat.add_right_comm _ _ _
        | link link =>
            have hhead : (p.pushEntry (Entry.link (Payload := Payload) link)).head = p.head := by
              rcases link with ⟨e, pos, kind⟩
              cases kind <;> rfl
            rw [List.foldl_cons, ih, hhead, records_cons_link]
  exact aux (genesisPrefix g selfId logId) log

/-- `lastMasking` in `prefixOf` is bounded by `head`, and covers every masking
record in `log`. -/
theorem prefixOf_lastMasking_covers (g : Genesis) (selfId logId : StreamId)
    (hmb : g.maskingBase ≤ g.base) (log : List (Entry Payload)) :
    g.maskingBase ≤ (prefixOf g selfId logId log).lastMasking ∧
    (prefixOf g selfId logId log).lastMasking ≤ (prefixOf g selfId logId log).head ∧
    ∀ k item, (records log)[k]? = some item → item.masking = true →
      g.base + k + 1 ≤ (prefixOf g selfId logId log).lastMasking := by
  have aux : ∀ (p : PrefixState) (xs : List (Entry Payload)),
      p.lastMasking ≤ p.head →
      p.lastMasking ≤ (xs.foldl PrefixState.pushEntry p).lastMasking ∧
      (xs.foldl PrefixState.pushEntry p).lastMasking ≤ (xs.foldl PrefixState.pushEntry p).head ∧
      ∀ k item, (records xs)[k]? = some item → item.masking = true →
        p.head + k + 1 ≤ (xs.foldl PrefixState.pushEntry p).lastMasking := by
    intro p xs hle
    induction xs generalizing p with
    | nil =>
        refine ⟨Nat.le_refl _, hle, ?_⟩
        intro k item hk
        simp [records] at hk
    | cons entry rest ih =>
        have hstepMono := pushEntry_lastMasking_mono p entry hle
        have hstepLe := pushEntry_lastMasking_le_head p entry hle
        obtain ⟨hmono, hbound, hcov⟩ := ih (p.pushEntry entry) hstepLe
        refine ⟨Nat.le_trans hstepMono hmono, hbound, ?_⟩
        cases entry with
        | record item =>
            intro k found hk hmask
            rw [records_cons_record] at hk
            cases k with
            | zero =>
                simp only [List.getElem?_cons_zero, Option.some.injEq] at hk
                have hmask' : item.masking = true := by rw [hk]; exact hmask
                have hset : (p.pushEntry (.record item)).lastMasking = p.head + 1 := by
                  simp [PrefixState.pushEntry, PrefixState.pushRecord, hmask']
                simpa [hset] using hmono
            | succ k' =>
                simp only [List.getElem?_cons_succ] at hk
                have hrec := hcov k' found hk hmask
                have hhead : (p.pushEntry (.record item)).head = p.head + 1 := rfl
                rw [hhead] at hrec
                simpa [Nat.add_assoc, Nat.add_comm, Nat.add_left_comm] using hrec
        | link link =>
            intro k found hk hmask
            rw [records_cons_link] at hk
            have hhead : (p.pushEntry (Entry.link (Payload := Payload) link)).head = p.head := by
              rcases link with ⟨e, pos, kind⟩
              cases kind <;> rfl
            simpa [hhead] using hcov k found hk hmask
  simpa [prefixOf, genesisPrefix] using aux (genesisPrefix g selfId logId) log hmb

end Logkeeper.Kernel.Rev3
