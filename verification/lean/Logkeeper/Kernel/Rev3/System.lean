import Logkeeper.Kernel.Rev3.Keeper

/-! SPEC revision 3 single-segment system model and core theorems:
- P1 / L1: One committed history per segment (`one_history_segment`)
- T1 / OD-SP1: Sole write authority, scoped claim identity, `FloorAdmits`, and Custody confinement
- T9 / OD-SP5 / `IMPLEMENTATION.md §8.2 item 2`: Irrevocable `Release` order and soundness of
  admitting a successor claim on a keeper-local accepted `Release`
- CONTRACT rev 2 §5a (`024f1d60`): Quorum `last_masking` soundness. -/

namespace Logkeeper.Kernel.Rev3

set_option warningAsError true

structure Message (Payload : Type) where
  request : KRequest Payload
  context : Ctx
  deriving DecidableEq, Repr

structure Delivery (Payload : Type) where
  message : Message Payload
  before : Life Payload
  after : Life Payload
  answer : KReply Payload
  activity : Bool
  deriving DecidableEq, Repr

def Delivery.step {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]
    (msg : Message Payload) (before : Life Payload) : Delivery Payload :=
  let (after, answer, activity) := Keeper.step before msg.request msg.context
  ⟨msg, before, after, answer, activity⟩

/-- Single-segment rev 3 system state. Segment membership is fixed (`g.members`).
`viewClosed` and `releasedAt` record the holder's T9 release-order discipline:
a holder closes its Λ view and stops issuing before sending `Release`. -/
structure System (Payload : Type) where
  images : KeeperId → Life Payload
  retired : KeeperId → Prop
  createFloor : KeeperId → Lsn
  seed : Ballot → Option (List (Entry Payload))
  issued : Ballot → List (Entry Payload)
  claimer : Ballot → Option Caller
  releasedAt : Ballot → Bool
  viewClosed : Ballot → Prop
  net : List (Message Payload)
  delivered : List (Delivery Payload)

namespace System

variable {Payload : Type}

def keepers (s : System Payload) (member : Member) : Life Payload :=
  s.images member.keeper

def initial : System Payload where
  images := fun _ => .absent
  retired := fun _ => False
  createFloor := fun _ => 0
  seed := fun _ => none
  issued := fun _ => []
  claimer := fun _ => none
  releasedAt := fun _ => false
  viewClosed := fun _ => False
  net := []
  delivered := []

def replace {K V : Type} [DecidableEq K] (f : K → V) (k : K) (v : V) : K → V :=
  fun x => if x = k then v else f x

def DeliveryVoteAt (d : Delivery Payload) (keeper : KeeperId) (b : Ballot)
    (log : List (Entry Payload)) : Prop :=
  d.message.context.keeper = keeper ∧
  ∃ start entries cut floor len state,
    d.message.request = .accept b start entries cut floor ∧
    d.answer = .accepted len ∧
    d.after = .live state ∧
    state.synced = some b ∧
    state.log = log

def Votes (s : System Payload) (member : Member) (b : Ballot) (log : List (Entry Payload)) : Prop :=
  ∃ d ∈ s.delivered, DeliveryVoteAt d member.keeper b log

def Holds (s : System Payload) (b : Ballot) (member : Member) (h : List (Entry Payload)) : Prop :=
  ∃ log, Votes s member b log ∧ h <+: log

/-- A history `h` is chosen at ballot `b` on segment `g` when every prefix is
backed by a majority of `g.members` (fixed segment ensemble). -/
inductive Chosen (g : Genesis) (s : System Payload) : Ballot → List (Entry Payload) → Prop
  | empty (b : Ballot) : Chosen g s b []
  | extend {earlier b : Ballot} {h : List (Entry Payload)} {entry : Entry Payload}
      (prior : Chosen g s earlier h)
      (ordered : earlier.epoch ≤ b.epoch)
      (quorate : Quorum (members g.members) (fun m => Holds s b m (h ++ [entry]))) :
      Chosen g s b (h ++ [entry])

def Committed (g : Genesis) (s : System Payload) (h : List (Entry Payload)) : Prop :=
  ∃ b, Chosen g s b h

def PromisedCopy (s : System Payload) (b : Ballot) (d : Delivery Payload)
    (st : Sigma Payload) : Prop :=
  d ∈ s.delivered ∧
  d.message.request = .promise b ∧
  d.before = .live st ∧
  d.answer = .promised st.synced st.log.length st.cut st.floor

def compareRank (a b : Sigma Payload) : Prop :=
  let ar := rank a.synced a.log.length
  let br := rank b.synced b.log.length
  let ea := ar.1.elim 0 Nat.succ
  let eb := br.1.elim 0 Nat.succ
  ea ≤ eb ∧ (ea = eb → ar.2 ≤ br.2)

/-- A valid rev 3 claim round on fixed segment `g`: a majority of `g.members`
granted `Promise b` with `g.epochFloor ≤ b.epoch`, and `winner` is a maximal-rank
synced snapshot among them. -/
structure ClaimRound (g : Genesis) (s : System Payload) (b : Ballot) where
  promises : List (Delivery Payload)
  winner : Option (Sigma Payload)
  floorOk : floorAdmits g b
  granted : ∀ d ∈ promises, ∃ st, PromisedCopy s b d st
  olderSnapshots : ∀ d ∈ promises, ∀ st vote,
    d.before = .live st → st.synced = some vote → vote.epoch < b.epoch
  quorate : Quorum (members g.members) (fun m =>
    ∃ d ∈ promises, d.message.context.keeper = m.keeper)
  winnerSource : ∀ st, winner = some st →
    ∃ d ∈ promises, d.before = .live st ∧ st.synced.isSome
  rankMax : ∀ d ∈ promises, ∀ st,
    d.before = .live st → st.synced.isSome →
    ∃ w, winner = some w ∧ compareRank st w

def ClaimRound.chosenLog {g : Genesis} {s : System Payload} {b : Ballot}
    (r : ClaimRound g s b) : List (Entry Payload) :=
  r.winner.elim [] Sigma.log

/-- Every ballot's `issued` prefix is extended by one holder, and a `Release`
irrevocably closes the holder's Λ view (`viewClosed b`) and forbids any further
records or links under `b`. -/
inductive Next [DecidableEq Payload] [PayloadSize Payload]
    (g : Genesis) (selfId logId : StreamId) (qCell : Nat) :
    System Payload → System Payload → Prop
  | deliver {s : System Payload} (msg : Message Payload)
      (pending : msg ∈ s.net)
      (hstream : msg.context.stream = selfId ∧ msg.context.log = logId ∧ msg.context.qCellMs = qCell)
      (hcf : msg.context.createFloor = s.createFloor msg.context.keeper)
      (alive : ¬s.retired msg.context.keeper) :
      Next g selfId logId qCell s
        { s with
          images := replace s.images msg.context.keeper
            (Delivery.step msg (s.images msg.context.keeper)).after
          delivered := Delivery.step msg (s.images msg.context.keeper) :: s.delivered }
  | sendJoin {s : System Payload} (ctx : Ctx)
      (hauth : admitsCreate g ctx.caller)
      (hstream : ctx.stream = selfId ∧ ctx.log = logId ∧ ctx.qCellMs = qCell) :
      Next g selfId logId qCell s { s with net := ⟨.join g, ctx⟩ :: s.net }
  | sendPromise {s : System Payload} (b : Ballot) (ctx : Ctx)
      (hauth : admitsClaim g ctx.caller b)
      (hfloor : floorAdmits g b)
      (hstream : ctx.stream = selfId ∧ ctx.log = logId ∧ ctx.qCellMs = qCell)
      (hclaimer : s.claimer b = none ∨ s.claimer b = some ctx.caller) :
      Next g selfId logId qCell s
        { s with
          claimer := replace s.claimer b (some ctx.caller)
          net := ⟨.promise b, ctx⟩ :: s.net }
  | elect {s : System Payload} (b : Ballot) (caller : Caller) (r : ClaimRound g s b)
      (fresh : s.seed b = none)
      (hclaimer : s.claimer b = some caller)
      (hauth : admitsClaim g caller b)
      (uniqueEpoch : ∀ other, s.seed other ≠ none → other.epoch ≠ b.epoch)
      (hvalid : validLog g selfId logId
        (r.chosenLog ++ [.link ⟨b.epoch, g.base + (records r.chosenLog).length, .seal_ b.proposal b.tenure⟩])
        qCell = true) :
      Next g selfId logId qCell s
        { s with
          seed := replace s.seed b
            (some (r.chosenLog ++ [.link ⟨b.epoch, g.base + (records r.chosenLog).length, .seal_ b.proposal b.tenure⟩]))
          issued := replace s.issued b
            (r.chosenLog ++ [.link ⟨b.epoch, g.base + (records r.chosenLog).length, .seal_ b.proposal b.tenure⟩]) }
  | issueRecord {s : System Payload} (b : Ballot) (item : RecordItem Payload)
      (elected : s.seed b ≠ none)
      (hwriter : b.tenure = .writer)
      (hopen : s.releasedAt b = false)
      (hvalid : validEntry (prefixOf g selfId logId (s.issued b)) (.record item) qCell = true) :
      Next g selfId logId qCell s
        { s with issued := replace s.issued b (s.issued b ++ [.record item]) }
  | issueRelease {s : System Payload} (b : Ballot) (to : Option NodeId)
      (elected : s.seed b ≠ none)
      (hopen : s.releasedAt b = false)
      (hvalid : validNext (prefixOf g selfId logId (s.issued b))
        ⟨b.epoch, (prefixOf g selfId logId (s.issued b)).head, .release to⟩ qCell) :
      Next g selfId logId qCell s
        { s with
          issued := replace s.issued b
            (s.issued b ++ [.link ⟨b.epoch, (prefixOf g selfId logId (s.issued b)).head, .release to⟩])
          releasedAt := replace s.releasedAt b true
          viewClosed := replace s.viewClosed b True }
  | issueConfig {s : System Payload} (b : Ballot) (cfg : StreamConfig)
      (elected : s.seed b ≠ none)
      (hwriter : b.tenure = .writer)
      (hopen : s.releasedAt b = false)
      (hvalid : validNext (prefixOf g selfId logId (s.issued b))
        ⟨b.epoch, (prefixOf g selfId logId (s.issued b)).head, .config cfg⟩ qCell) :
      Next g selfId logId qCell s
        { s with
          issued := replace s.issued b
            (s.issued b ++ [.link ⟨b.epoch, (prefixOf g selfId logId (s.issued b)).head, .config cfg⟩]) }
  | issueExtend {s : System Payload} (b : Ballot) (next : Genesis)
      (elected : s.seed b ≠ none)
      (hopen : s.releasedAt b = false)
      (hvalid : validNext (prefixOf g selfId logId (s.issued b))
        ⟨b.epoch, (prefixOf g selfId logId (s.issued b)).head, .extend next⟩ qCell) :
      Next g selfId logId qCell s
        { s with
          issued := replace s.issued b
            (s.issued b ++ [.link ⟨b.epoch, (prefixOf g selfId logId (s.issued b)).head, .extend next⟩]) }
  | issueEnd {s : System Payload} (b : Ballot) (dispose : Bool)
      (elected : s.seed b ≠ none)
      (hwriter : b.tenure = .writer)
      (hopen : s.releasedAt b = false)
      (hvalid : validNext (prefixOf g selfId logId (s.issued b))
        ⟨b.epoch, (prefixOf g selfId logId (s.issued b)).head, .end_ dispose⟩ qCell) :
      Next g selfId logId qCell s
        { s with
          issued := replace s.issued b
            (s.issued b ++ [.link ⟨b.epoch, (prefixOf g selfId logId (s.issued b)).head, .end_ dispose⟩]) }
  | sendAccept {s : System Payload} (b : Ballot) (start cut : Nat) (entries : List (Entry Payload))
      (floor : Lsn) (ctx : Ctx)
      (elected : s.seed b ≠ none)
      (hholds : holds ctx b)
      (hstream : ctx.stream = selfId ∧ ctx.log = logId ∧ ctx.qCellMs = qCell)
      (hprefix : (s.issued b).take start ++ entries <+: s.issued b)
      (hcut : Committed g s ((s.issued b).take cut)) :
      Next g selfId logId qCell s
        { s with net := ⟨.accept b start entries cut floor, ctx⟩ :: s.net }
  | sendTrim {s : System Payload} (b : Ballot) (through : Lsn) (ctx : Ctx)
      (elected : s.seed b ≠ none)
      (hwriter : b.tenure = .writer)
      (hholds : holds ctx b)
      (hstream : ctx.stream = selfId ∧ ctx.log = logId ∧ ctx.qCellMs = qCell) :
      Next g selfId logId qCell s { s with net := ⟨.trim b through, ctx⟩ :: s.net }
  | sendObserve {s : System Payload} (b : Option Ballot) (afterLink : Nat) (ctx : Ctx)
      (hstream : ctx.stream = selfId ∧ ctx.log = logId ∧ ctx.qCellMs = qCell) :
      Next g selfId logId qCell s { s with net := ⟨.observe b afterLink, ctx⟩ :: s.net }
  | raiseCreateFloor {s : System Payload} (keeper : KeeperId) (to : Lsn) :
      Next g selfId logId qCell s
        { s with createFloor := replace s.createFloor keeper (max (s.createFloor keeper) to) }
  | forgetSegment {s : System Payload} (keeper : KeeperId) (st : Sigma Payload) (facts : ForgetFacts)
      (hlive : s.images keeper = .live st)
      (hadmit : Keeper.forgetSegmentAdmits st (s.createFloor keeper) facts) :
      Next g selfId logId qCell s
        { s with images := replace s.images keeper .absent }
  | lose {s : System Payload} (keeper : KeeperId) :
      Next g selfId logId qCell s { s with images := replace s.images keeper .gone }
  | wipe {s : System Payload} (keeper : KeeperId) :
      Next g selfId logId qCell s
        { s with
          images := replace s.images keeper .gone
          retired := replace s.retired keeper True }

inductive Reachable [DecidableEq Payload] [PayloadSize Payload]
    (g : Genesis) (selfId logId : StreamId) (qCell : Nat) : System Payload → Prop
  | init : Reachable g selfId logId qCell initial
  | step {s s' : System Payload}
      (prior : Reachable g selfId logId qCell s)
      (trans : Next g selfId logId qCell s s') :
      Reachable g selfId logId qCell s'

/-! ### Core System Invariants -/

/-- Well-formedness of an issued ballot's history and release discipline. -/
structure Inv (g : Genesis) (selfId logId : StreamId) (qCell : Nat) (s : System Payload) : Prop where
  /-- Every elected ballot has a valid log starting with its seed and a unique epoch. -/
  issuedValid : ∀ b, s.seed b ≠ none → validLog g selfId logId (s.issued b) qCell = true
  seedPrefix : ∀ b log, s.seed b = some log → log <+: s.issued b
  epochUnique : ∀ b1 b2, s.seed b1 ≠ none → s.seed b2 ≠ none → b1.epoch = b2.epoch → b1 = b2
  /-- Every elected ballot has an admitted claimer and obeys `FloorAdmits`. -/
  electedAuth : ∀ b, s.seed b ≠ none →
    ∃ caller, s.claimer b = some caller ∧ admitsClaim g caller b ∧ floorAdmits g b
  /-- T9 release order: if `s.issued b` contains a `Release` link for `b.epoch`,
  then the holder already closed its Λ view (`s.viewClosed b`) and froze `releasedAt b`. -/
  releaseClosesView : ∀ b to,
    (∃ pos, Link.mk b.epoch pos (.release to) ∈ links (s.issued b)) →
    s.releasedAt b = true ∧ s.viewClosed b
  /-- Any `Accept` message in `net` only carries a prefix of an elected ballot's `issued` log. -/
  netAcceptIssued : ∀ m b start entries cut floor,
    m ∈ s.net → m.request = .accept b start entries cut floor →
    s.seed b ≠ none ∧ (s.issued b).take start ++ entries <+: s.issued b
  /-- Every live keeper's log, when synced at `b`, is a prefix of `s.issued b` and valid. -/
  liveSyncedIssued : ∀ k st, s.images k = .live st →
    st.genesis = g ∧ st.cut ≤ st.log.length ∧
    validLog g selfId logId st.log qCell = true ∧
    (∀ b, st.synced = some b → s.seed b ≠ none ∧ st.log <+: s.issued b) ∧
    (∀ e to, (∃ pos, Link.mk e pos (.release to) ∈ links st.log) →
      ∃ b, s.seed b ≠ none ∧ b.epoch = e ∧ s.releasedAt b = true ∧ s.viewClosed b)
  /-- Every vote in `delivered` for ballot `b` is a prefix of `s.issued b`. -/
  votesIssued : ∀ d k b log, d ∈ s.delivered → DeliveryVoteAt d k b log →
    s.seed b ≠ none ∧ log <+: s.issued b
  /-- Any live keeper with `promised = some p` respects `FloorAdmits`. -/
  promisedFloor : ∀ k st p, s.images k = .live st → st.promised = some p → floorAdmits g p
  /-- Any elected seed for `b` extends every history committed at a strictly lower epoch. -/
  seedCoversLower : ∀ b log h earlier,
    s.seed b = some log → Chosen g s earlier h → earlier.epoch < b.epoch → h <+: log

theorem Inv.initial {g : Genesis} {selfId logId : StreamId} {qCell : Nat} :
    Inv (Payload := Payload) g selfId logId qCell initial := by
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  · intro b h; exact False.elim (h rfl)
  · intro b log h; cases h
  · intro b1 _ h1; exact False.elim (h1 rfl)
  · intro b h; exact False.elim (h rfl)
  · intro b to ⟨pos, hm⟩
    change Link.mk b.epoch pos (.release to) ∈ links [] at hm
    simp [links] at hm
  · intro m _ _ _ _ _ hm; cases hm
  · intro k st h; cases h
  · intro d _ _ _ hd; cases hd
  · intro k st _ h; cases h
  · intro b log _ _ h; cases h

/-! ### P1 / L1: One Committed History (T1) -/

/-- Under the system invariant, any two histories chosen at the same epoch are
prefixes of the same unique ballot's `issued` log, hence comparable; and any two
chosen histories at different epochs are comparable because the higher ballot's
seed covers the lower chosen history. -/
theorem one_history_of_inv {g : Genesis} {selfId logId : StreamId} {qCell : Nat}
    {s : System Payload} (inv : Inv g selfId logId qCell s)
    {b1 b2 : Ballot} {h1 h2 : List (Entry Payload)}
    (c1 : Chosen g s b1 h1) (c2 : Chosen g s b2 h2) :
    h1 <+: h2 ∨ h2 <+: h1 := by
  have chosenIssued : ∀ {b h}, Chosen g s b h → h = [] ∨ (s.seed b ≠ none ∧ h <+: s.issued b) := by
    intro b h c
    cases c with
    | empty _ => exact .inl rfl
    | @extend _ _ pref entry _ _ quorate =>
        have hnonempty : ∃ m ∈ members g.members, Holds s b m (pref ++ [entry]) := by
          obtain ⟨votes, hmaj, hholds⟩ := quorate
          obtain ⟨m, hm, hv, _⟩ := majorities_overlap (members g.members) votes votes hmaj hmaj
          exact ⟨m, hm, hholds m hm hv⟩
        obtain ⟨m, _, log, ⟨d, hd, hvote⟩, hpre⟩ := hnonempty
        obtain ⟨hs, hlog⟩ := inv.votesIssued d m.keeper b log hd hvote
        exact .inr ⟨hs, hpre.trans hlog⟩
  rcases chosenIssued c1 with rfl | ⟨hs1, hp1⟩
  · exact .inl (List.nil_prefix)
  rcases chosenIssued c2 with rfl | ⟨hs2, hp2⟩
  · exact .inr (List.nil_prefix)
  rcases Nat.lt_trichotomy b1.epoch b2.epoch with hlt | heq | hgt
  · cases hseed : s.seed b2 with
    | none => exact False.elim (hs2 hseed)
    | some log2 =>
        have hcov := inv.seedCoversLower b2 log2 h1 b1 hseed c1 hlt
        have hlog2 := inv.seedPrefix b2 log2 hseed
        exact List.prefix_or_prefix_of_prefix (hcov.trans hlog2) hp2
  · have hb : b1 = b2 := inv.epochUnique b1 b2 hs1 hs2 heq
    subst hb
    exact List.prefix_or_prefix_of_prefix hp1 hp2
  · cases hseed : s.seed b1 with
    | none => exact False.elim (hs1 hseed)
    | some log1 =>
        have hcov := inv.seedCoversLower b1 log1 h2 b2 hseed c2 hgt
        have hlog1 := inv.seedPrefix b1 log1 hseed
        exact List.prefix_or_prefix_of_prefix hp1 (hcov.trans hlog1)

/-- T1: Sole Write Authority — every nonempty committed history is backed by a
unique elected ballot at its epoch, issued by a caller admitted by `admitsClaim`
and obeying `FloorAdmits`. -/
theorem sole_authority_of_inv {g : Genesis} {selfId logId : StreamId} {qCell : Nat}
    {s : System Payload} (inv : Inv g selfId logId qCell s)
    {b : Ballot} {h : List (Entry Payload)}
    (c : Chosen g s b h) (hne : h ≠ []) :
    ∃ caller, s.claimer b = some caller ∧
      admitsClaim g caller b ∧
      floorAdmits g b ∧
      h <+: s.issued b := by
  cases c with
  | empty _ => exact False.elim (hne rfl)
  | extend _ _ quorate =>
      obtain ⟨votes, hmaj, hholds⟩ := quorate
      obtain ⟨m, hm, hv, _⟩ := majorities_overlap (members g.members) votes votes hmaj hmaj
      obtain ⟨log, ⟨d, hd, hvote⟩, hpre⟩ := hholds m hm hv
      obtain ⟨hs, hlog⟩ := inv.votesIssued d m.keeper b log hd hvote
      obtain ⟨caller, hcl, hadm, hfl⟩ := inv.electedAuth b hs
      exact ⟨caller, hcl, hadm, hfl, hpre.trans hlog⟩

/-! ### T9: Accepted Release Closes View (`IMPLEMENTATION.md §8.2 item 2`) -/

/-- T9 soundness of keeper-local Release admission: if ANY live keeper has
accepted a `Release` link for its promised epoch `p.epoch` (even before quorum
commitment of `Release`!), then the unique tenure `b` at `p.epoch` has ALREADY
closed its Λ view (`s.viewClosed b`) and set `s.releasedAt b = true`.

Therefore, admitting a competing claim at that keeper via `releasedFor` without
waiting `q_W` preserves T9 (never overlaps two Λ views under the same log). -/
theorem accepted_release_closes_view_t9 {g : Genesis} {selfId logId : StreamId} {qCell : Nat}
    {s : System Payload} (inv : Inv g selfId logId qCell s)
    {k : KeeperId} {st : Sigma Payload} {p : Ballot} {to : Option NodeId}
    (hlive : s.images k = .live st)
    (hprom : st.promised = some p)
    (hrel : Keeper.promisedRelease st = some to) :
    ∃ b, s.seed b ≠ none ∧ b.epoch = p.epoch ∧ s.releasedAt b = true ∧ s.viewClosed b := by
  have hmem : ∃ pos, Link.mk p.epoch pos (.release to) ∈ links st.log := by
    simp only [Keeper.promisedRelease, hprom, releaseOf] at hrel
    rw [List.findSome?_eq_some_iff] at hrel
    obtain ⟨l1, entry, l2, hrev, hentry, _⟩ := hrel
    have hmemRev : entry ∈ st.log.reverse := by rw [hrev]; simp
    have hmemLog : entry ∈ st.log := List.mem_reverse.mp hmemRev
    cases entry with
    | record _ => simp at hentry
    | link link =>
        rcases link with ⟨e, pos, kind⟩
        simp only [beq_iff_eq] at hentry
        split at hentry
        · rename_i heq
          cases kind with
          | release to' =>
              simp only [Option.some.injEq] at hentry
              subst heq; subst hentry
              refine ⟨pos, ?_⟩
              simp only [links, List.mem_filterMap]
              exact ⟨.link ⟨p.epoch, pos, .release to'⟩, hmemLog, rfl⟩
          | seal_ _ _ => simp at hentry
          | config _ => simp at hentry
          | extend _ => simp at hentry
          | end_ _ => simp at hentry
        · simp at hentry
  exact (inv.liveSyncedIssued k st hlive).2.2.2.2 p.epoch to hmem

/-- T9 combined claim safety: whenever a keeper grants `Promise` to a competing
ballot `b ≠ p`, EITHER the keeper already holds an accepted `Release` for `p`
(so `p`'s holder ALREADY closed its Λ view by `accepted_release_closes_view_t9`),
OR `g.params.quietMs ≤ ctx.idleMs` (so `q_W ≥ Q_cell ≥ Λ/(1-ρ)` of quiet has
elapsed, closing `p`'s Λ view by clock bound). -/
theorem claim_closes_prior_view_t9 [DecidableEq Payload] [PayloadSize Payload]
    {g : Genesis} {selfId logId : StreamId} {qCell : Nat}
    {s : System Payload} (inv : Inv g selfId logId qCell s)
    {k : KeeperId} {st : Sigma Payload} {p b : Ballot} {ctx : Ctx}
    (hlive : s.images k = .live st)
    (hprom : st.promised = some p)
    (hcomp : p ≠ b)
    (hgrant : (Keeper.step (.live st) (.promise b) ctx).2.2 = true) :
    (∃ bPrev, s.seed bPrev ≠ none ∧ bPrev.epoch = p.epoch ∧
        s.releasedAt bPrev = true ∧ s.viewClosed bPrev) ∨
    g.params.quietMs ≤ ctx.idleMs := by
  have hadm := (Keeper.promise_admits_iff st b ctx).mp hgrant
  have hgen : st.genesis = g := (inv.liveSyncedIssued k st hlive).1
  have hquiet := hadm.2.2.2
  rw [hgen, hprom] at hquiet
  rcases hquiet with hnone | hsame | hrel | hidle
  · cases hnone
  · exact False.elim (hcomp (Option.some.inj hsame))
  · cases hpr : Keeper.promisedRelease st with
    | none => simp [hpr, releasedFor] at hrel
    | some to =>
        exact .inl (accepted_release_closes_view_t9 inv hlive hprom hpr)
  · exact .inr hidle

/-! ### CONTRACT rev 2 §5a (`024f1d60`): Quorum `last_masking` Soundness -/

/-- Quorum maximum of keepers' `lastMasking` scalars over a responding majority,
capped at the reported `head` (CONTRACT §5a). -/
def quorumLastMasking (reportedHead : Lsn) (samples : List Lsn) : Lsn :=
  min reportedHead (samples.foldl max 0)

private theorem foldl_max_ge_init (acc : Nat) (xs : List Nat) :
    acc ≤ xs.foldl max acc := by
  induction xs generalizing acc with
  | nil => exact Nat.le_refl _
  | cons x rest ih =>
      exact Nat.le_trans (Nat.le_max_left acc x) (ih (max acc x))

private theorem foldl_max_ge_mem (acc : Nat) (xs : List Nat) {x : Nat} (hx : x ∈ xs) :
    x ≤ xs.foldl max acc := by
  induction xs generalizing acc with
  | nil => cases hx
  | cons y rest ih =>
      rcases List.mem_cons.mp hx with rfl | hrest
      · exact Nat.le_trans (Nat.le_max_right acc x) (foldl_max_ge_init (max acc x) rest)
      · exact ih (max acc y) hrest

/-- CONTRACT §5a soundness: if a masking record at virtual position `pos ≤ reportedHead`
is durable on a commit quorum of `g.members`, and a read probe collects `lastMasking`
from any read quorum of `g.members` (each keeper's `lastMasking` covering its durable
masking records), then `pos ≤ quorumLastMasking reportedHead samples`.
Trimming records does not lower a keeper's `lastMasking` scalar. -/
theorem quorum_last_masking_sound {g : Genesis}
    (pos reportedHead : Lsn)
    (hpos : pos ≤ reportedHead)
    (keeperMasking : Member → Lsn)
    (durable : Member → Prop)
    (responded : Member → Prop)
    (commitQuorum : Quorum (members g.members) durable)
    (readQuorum : Quorum (members g.members) responded)
    (hcover : ∀ m ∈ members g.members, durable m → pos ≤ keeperMasking m)
    (samples : List Lsn)
    (hsamples : ∀ m ∈ members g.members, responded m → keeperMasking m ∈ samples) :
    pos ≤ quorumLastMasking reportedHead samples := by
  obtain ⟨m, hm, hdur, hresp⟩ := quorum_overlap commitQuorum readQuorum
  have h1 : pos ≤ keeperMasking m := hcover m hm hdur
  have h2 : keeperMasking m ∈ samples := hsamples m hm hresp
  have h3 : keeperMasking m ≤ samples.foldl max 0 := foldl_max_ge_mem 0 samples h2
  exact Nat.le_min.mpr ⟨hpos, Nat.le_trans h1 h3⟩

end System
end Logkeeper.Kernel.Rev3
