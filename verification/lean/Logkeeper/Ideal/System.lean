import Logkeeper.Ideal.Quorum
import Logkeeper.Ideal.Chain

/-!
# The abstract §0 system for one database

An abstraction of `IDEAL.md` §0 with the authority rules of `docs/endgame/SPEC-r4-authority.md`
(§2 keeper step, §3 seal, §4.1 fresh read). It is aligned with the TLA+ modules in
`endgame-ideal/model` (`HeadAuthority`, `Cert`, `Trim`, `Adopt`): the same per-keeper state,
the same fence certificate check, the same reader rule.

**State.**
* Segments are numbered. A segment's `Genesis` fixes its writer key, its `base` and its member
  list (any length `n`; a quorum is more than `n / 2` of it).
* The writer's log `log S` holds the record at every position. Positions below `base` are the
  history the genesis claims to continue (only its chain digest at `base - 1` is checked);
  positions `base .. wlen S` are the writer's own records. With one writer per segment, the
  keeper's chain is the writer's chain cut at the keeper's `accepted`, as in `Cert.tla`.
* Per keeper and segment: `accepted` (`acc`), `fenced`, `commit_seen` (`cseen`). The keeper's
  chain digest is `chainTo (log S) (acc k S)`. `aacc` is the part of `accepted` the keeper
  admitted by `append` (before its fence); `repair` raises `acc` only, so a repaired record
  never counts toward a commit (T1(c), SPEC r4 §2.4 step 4). `gone` marks a keeper that
  restarted empty for a segment: it answers nothing for it again (`NotFound`).
* The head register: `Hot S`, `Cold{through, root}`, `End` (terminal, possibly a declared
  loss) or `End{successor}` (`moved`, a pool move awaiting adopt), with a version that every
  CAS increments. The CAS is one atomic step (premise `A-obj-cas`).
* The key home (§0.1): per segment, its `K_S` is `absent`, `live k` (wrapping the data key `k`,
  of the abstract type `X`) or `deleted` (`keys`). `K_S` is create-only: it is created only from
  `absent`, with a data key never drawn before (`drawn`, the fresh draw of each genesis
  attempt). The client's orphan candidates (`orphan`, with the base of their genesis) and two
  ghosts: the data key and time each `K_S` was created with (`kmade`, never reset) and whether
  Drop deleted it (`erased`).
* Ghost state: install and seal times, the recorded `E` and fence certificate `F` of each
  sealed segment, the hot terminal request (`hotTerminal`), the cold terminal request and
  carried root (`coldTerminal`),
  the sealed history `hist` up to `frontier`, the quorum facts (`facts`:
  writer acknowledgements and reader confirmations) and a global step clock `now`.

**Modelled steps.** Genesis, write, accept, beacon, commit, fence, repair, seal (to `Hot`,
`Cold`, `End` or a pool move), a terminal seal or move from `Cold`,
wake, adopt, declared loss, drop, keeper restart (durable) and
empty restart, and the fresh-read steps. For `K_S` (`Log::prepare`, `Log::seal`,
`Log::drop_orphans`, `Log::drop_segment`): `createKey` (a genesis attempt's create-only
`K_S`, in any order with the keepers' `genesis`; the head CAS of `wake` or a seal to `Hot`
requires it live), `casFail` (a lost or ambiguous head CAS, or a retried attempt: the segment
becomes an orphan candidate and no key is deleted), `dropOrphan` (after a winning CAS, an
orphan at or below the installed head's base and never installed) and Drop in two steps,
`dropKey` (`K_S` first) then `drop` (the bytes).

**Not modelled as steps.** Trim; cold restore, fork and re-root are stated at the level of
their root bases (`Logkeeper.Ideal.Roots`); time-outs and liveness. Encryption is abstract: a
record sealed under a data key opens only under that key (`Opens`, `Logkeeper.Ideal.Keys`).
The distinctness of data keys is proved, not assumed: `ks_keys_distinct`,
`ks_orphan_decrypts_nothing`, `ks_drop_erases`, `ks_created_before_head` and
`ks_installed_kept_until_drop` in `Logkeeper.Ideal.Keys` (written, unverified until the final
pass). The code checks are `a_genesis_retry_leaves_an_orphan_k_s_that_decrypts_nothing` and
chaos invariant 9 (`docs/endgame/TRACE.md`, §0.1). Signatures are facts only their signer's
step can create, so they are unforgeable by construction.
-/

namespace Logkeeper.Ideal

/-- Point update of a function. -/
def upd {α β : Type} [DecidableEq α] (f : α → β) (a : α) (v : β) : α → β :=
  fun x => if x = a then v else f x

@[simp] theorem upd_same {α β : Type} [DecidableEq α] (f : α → β) (a : α) (v : β) :
    upd f a v a = v := by simp [upd]

theorem upd_apply {α β : Type} [DecidableEq α] (f : α → β) (a : α) (v : β) (x : α) :
    upd f a v x = if x = a then v else f x := rfl

/-- What a segment's genesis fixes for its life. -/
structure Genesis (K W : Type) where
  writer : W
  base : Nat
  members : List K

/-- The seal that replaced `Hot S`: the recovered end `E`, the fence certificate's signers `F`
and the time of the CAS. -/
structure SealRec (K : Type) where
  E : Nat
  F : K → Bool
  time : Nat

/-- Who observed a quorum fact. -/
inductive Source where
  | writer  -- the writer's commit, after which it acknowledges the client
  | reader  -- a fresh read that saw every member of its quorum at `accepted ≥ target`
  deriving DecidableEq

/-- "The quorum `A` of segment `seg` has `accepted ≥ pos`", observed at `time`. -/
structure Fact (K : Type) where
  seg : Nat
  pos : Nat
  A : K → Bool
  time : Nat
  src : Source

/-- A declared loss of `S`: the durable checkpoint's `through` and root, the time of the CAS,
and the append-accepted positions of the members at the declaration. -/
structure LostRec (K R : Type) where
  through : Nat
  root : Nat → R
  time : Nat
  snap : K → Nat

/-- One keeper's `query` response. -/
structure Snap where
  seg : Nat
  acc : Nat
  cseen : Nat
  fenced : Bool

/-- A segment's `K_S` in the key home, wrapping a data key of the abstract type `X`. -/
inductive KeyState (X : Type) where
  | absent
  | live (k : X)
  | deleted

/-- The head register's value. -/
inductive Head (R : Type) where
  | hot (S : Nat)
  | cold (through : Nat) (root : Nat → R)
  /-- `End` of cause `Terminal` (a terminal seal, TERM-v1) or `Lost` (a declared loss): see
  `EndedBy`. -/
  | done
  /-- `End{end, successor: {pool, root}}` of a pool move. A hot move records the
  fenced segment. A cold move carries the parked root. -/
  | moved (last : Option Nat) (E : Nat) (root : Nat → R)

/-- The value a seal installs. -/
inductive Next (R : Type) where
  | hot (S' : Nat)
  | cold (root : Nat → R)
  /-- `Ending::Terminal { expected_end }` (TERM-v1): the terminal seal. -/
  | done (expectedEnd : Nat)
  | moved (root : Nat → R)

def Next.toHead {R : Type} (last : Option Nat) (E : Nat) : Next R → Head R
  | .hot S' => .hot S'
  | .cold root => .cold E root
  | .done _ => .done
  | .moved root => .moved last E root

def Next.terminalRequest {R : Type} : Next R → Option Nat
  | .done expectedEnd => some expectedEnd
  | _ => none

structure Sys (K W R X : Type) where
  gen : Nat → Option (Genesis K W)
  log : Nat → Nat → R
  wlen : Nat → Nat
  wcommit : Nat → Nat
  acc : K → Nat → Nat
  aacc : K → Nat → Nat
  gone : K → Nat → Bool
  fenced : K → Nat → Bool
  cseen : K → Nat → Nat
  head : Head R
  ver : Nat
  installed : Nat → Option Nat
  /-- Index of winning Hot CASes by the version they replaced. Other CASes leave gaps. -/
  hotAt : Nat → Option Nat
  sealed : Nat → Option (SealRec K)
  lost : Nat → Option (LostRec K R)
  hotTerminal : Option Nat
  coldTerminal : Option (Nat × (Nat → R))
  hist : Nat → R
  frontier : Nat
  facts : List (Fact K)
  inv : Nat → Option Nat
  resp : Nat → K → Option Snap
  ans : Nat → Option (Nat × Nat)
  dropped : Nat → Bool
  now : Nat
  keys : Nat → KeyState X
  kmade : Nat → Option (X × Nat)
  /-- The expected head version in each key envelope. Absent for legacy envelopes. -/
  keyExpected : Nat → Option Nat
  drawn : List X
  orphan : Nat → Option Nat
  erased : Nat → Bool

variable {K W R D X : Type} [DecidableEq K]

/-- A database born `Cold{empty}`: through 0, nothing else. -/
def Sys.init (root : Nat → R) (log0 : Nat → Nat → R) : Sys K W R X where
  gen := fun _ => none
  log := log0
  wlen := fun _ => 0
  wcommit := fun _ => 0
  acc := fun _ _ => 0
  aacc := fun _ _ => 0
  gone := fun _ _ => false
  fenced := fun _ _ => false
  cseen := fun _ _ => 0
  head := .cold 0 root
  ver := 0
  installed := fun _ => none
  hotAt := fun _ => none
  sealed := fun _ => none
  lost := fun _ => none
  hotTerminal := none
  coldTerminal := none
  hist := root
  frontier := 0
  facts := []
  inv := fun _ => none
  resp := fun _ _ => none
  ans := fun _ => none
  dropped := fun _ => false
  now := 0
  keys := fun _ => .absent
  kmade := fun _ => none
  keyExpected := fun _ => none
  drawn := []
  orphan := fun _ => none
  erased := fun _ => false

/-- Segment `S` holds `p` committed: a quorum of its members admitted `p` by `append`. -/
def Committed (s : Sys K W R X) (S p : Nat) : Prop :=
  ∃ g, s.gen S = some g ∧ ∃ A, Quorum g.members A ∧ ∀ k ∈ g.members, A k = true → p ≤ s.aacc k S

/-- A fence certificate of `S` with recovered end `E` (SPEC r4 §2.4, §7.2 step 6): a quorum
`F` of members, each fenced, and `E` the max `accepted` over `F`. A fenced keeper's
`accepted` is frozen, so its current value is its signed reply. -/
def Cert (s : Sys K W R X) (S : Nat) (F : K → Bool) (E : Nat) : Prop :=
  ∃ g, s.gen S = some g ∧ Quorum g.members F ∧
    (∀ k ∈ g.members, F k = true → s.fenced k S = true ∧ s.acc k S ≤ E) ∧
    ∃ k ∈ g.members, F k = true ∧ s.acc k S = E

/-- What a seal may install once `S` is fenced and `E` recovered (S5, S6, S7). For `Hot S'`
the keepers' predecessor check compares the genesis's chain at `base - 1` with the
certificate's chain at `E`; for `Cold` the root's chain at `through = E` must match. -/
def NextOk (H : D → R → D) (d0 : D) (s : Sys K W R X) (S E : Nat) : Next R → Prop
  | .hot S' => ∃ g', s.gen S' = some g' ∧ g'.base = E + 1 ∧ s.installed S' = none ∧
      chainTo H d0 (s.log S') E = chainTo H d0 (s.log S) E
  | .cold root => chainTo H d0 root E = chainTo H d0 (s.log S) E
  -- TERM-v1: refused `EndMismatch` unless the recovered end is the caller's `expected_end`.
  | .done expectedEnd => expectedEnd = E
  -- The S3 CAS cannot check the successor root; the adopter does (`Step.adopt`).
  | .moved _ => True

/-- A cold terminal seal uses the parked cut. A cold move carries the parked root. -/
def EndColdOk (through : Nat) (root : Nat → R) : Next R → Prop
  | .done expectedEnd => expectedEnd = through
  | .moved nextRoot => nextRoot = root
  | _ => False

/-- The cold ending's CAS. Keep the requested end in the terminal record so
the proof relates the cut to the actual request. -/
def Sys.endCold (s : Sys K W R X) (through : Nat) (root : Nat → R) (nx : Next R) :
    Sys K W R X :=
  { s with
    head := nx.toHead none through, ver := s.ver + 1,
    coldTerminal := (match nx with
      | .done expectedEnd => some (expectedEnd, root)
      | _ => none),
    frontier := through, now := s.now + 1 }

/-- A hot move needs the fence chain at adoption. A cold move already carries
the verified parked root. -/
def AdoptOk (H : D → R → D) (d0 : D) (s : Sys K W R X) (last : Option Nat)
    (E : Nat) (root : Nat → R) : Prop :=
  match last with
  | some S => chainTo H d0 root E = chainTo H d0 (s.log S) E
  | none => True

/-- A recorded CAS expectation matches only the version that the CAS would replace. -/
def Sys.CasExpected (s : Sys K W R X) (S : Nat) : Prop :=
  ∀ e, s.keyExpected S = some e → e = s.ver

/-- The head CAS installs a segment only once its `K_S` is live (`Log::prepare` returns `Ready`
only after the create-only `K_S` write succeeded) and the head matches the recorded expectation. -/
def KeyReady (s : Sys K W R X) : Next R → Prop
  | .hot S' => (∃ k, s.keys S' = .live k) ∧ s.CasExpected S'
  | _ => True

def Next.install {R : Type} (now : Nat) (i : Nat → Option Nat) : Next R → Nat → Option Nat
  | .hot S' => upd i S' (some now)
  | _ => i

def Next.recordHotCAS {R : Type} (ver : Nat) (i : Nat → Option Nat) : Next R → Nat → Option Nat
  | .hot S' => upd i ver (some S')
  | _ => i

/-- A predecessor walk from the Hot CAS that replaced `wonAt`. Each edge to a segment
predecessor goes to the preceding installation, so the walked chain is an interval of
installation versions. It includes the last predecessor named even if reading it fails.
A complete walk starts at the first installation. An incomplete walk may get its floor
from a later visited segment if an older envelope has no recorded expectation. Root and
checkpoint evidence supplies additional names without extending the walked chain. -/
structure ListedWalk (s : Sys K W R X) (wonAt : Nat) where
  head : Nat
  won : s.hotAt wonAt = some head
  first : Nat
  floor : Option Nat
  covers : first ≤ floor.getD 0
  recordedFloor : ∀ f, floor = some f → f ≤ wonAt ∧
    ∃ W, s.hotAt f = some W ∧ (s.keyExpected W = some f ∨ f = wonAt)
  carriedNames : Nat → Prop

def ListedWalk.Names {s : Sys K W R X} {wonAt : Nat} (walk : ListedWalk s wonAt)
    (T : Nat) : Prop :=
  (∃ v, walk.first ≤ v ∧ v ≤ wonAt ∧ s.hotAt v = some T) ∨ walk.carriedNames T

/-- The compared head version is the one installed by the winning CAS. -/
def listedExpectedBefore (expected wonAt : Nat) : Prop :=
  expected < wonAt + 1

def ListedWalk.Deletable {s : Sys K W R X} {wonAt : Nat} (walk : ListedWalk s wonAt)
    (T expected : Nat) : Prop :=
  s.keyExpected T = some expected ∧ ¬ walk.Names T ∧
    listedExpectedBefore expected wonAt ∧ walk.floor.getD 0 ≤ expected

def Sys.discardOrphan (s : Sys K W R X) (T : Nat) : Sys K W R X :=
  { s with keys := upd s.keys T .deleted, orphan := upd s.orphan T none, now := s.now + 1 }

/-- The writer's six signed fields. The segment belongs to the message, while
the 184-byte seal stored in a checkpoint or predecessor includes the signature. -/
structure BatchSeal (D : Type) where
  last : Nat
  previousLast : Nat
  previous : D
  chain : D
  plainRoot : D
  commit : Nat

def BatchSeal.context : String := "logkeeper/batch/v3".push (Char.ofNat 0)

/-- The abstract signature token records the signing key and the ordered, domain-separated
payload. Records and signatures are symbolic in this model. -/
def BatchSeal.signedPayload (seal : BatchSeal D) (key : W) (segment : Nat) :
    W × (String × (Nat × BatchSeal D)) :=
  (key, BatchSeal.context, segment, seal)

/-- A Batch token under the same key binds the segment and every field of the seal. -/
theorem batch_signature_binds_fields {key : W} {S T : Nat} {a b : BatchSeal D}
    (h : a.signedPayload key S = b.signedPayload key T) : S = T ∧ a = b := by
  have hp : (S, a) = (T, b) :=
    congrArg (fun token : W × (String × (Nat × BatchSeal D)) => token.2.2) h
  exact ⟨congrArg Prod.fst hp, congrArg Prod.snd hp⟩

def BatchSeal.SpanValid (seal : BatchSeal D) (base : Nat) : Prop :=
  base ≤ seal.previousLast + 1 ∧ (seal.previousLast < seal.last ∨
    (seal.previousLast = seal.last ∧ seal.last + 1 = base))

def BatchSeal.Accepted (seal : BatchSeal D) (H : D → R → D) (d0 : D)
    (base : Nat) (log : Nat → R) : Prop :=
  seal.SpanValid base ∧ seal.previous = chainTo H d0 log seal.previousLast ∧
    seal.chain = chainTo H d0 log seal.last

/-- HEADS-v1 H7, on two verified seals of one segment. Commit can vary when a seal is re-signed. -/
def BatchSeal.Equivocates (a b : BatchSeal D) : Prop :=
  if a.last = b.last then
    a.previousLast ≠ b.previousLast ∨ a.previous ≠ b.previous ∨ a.chain ≠ b.chain ∨ a.plainRoot ≠ b.plainRoot
  else if b.previousLast = a.last then
    b.previous ≠ a.chain
  else if a.previousLast = b.last then
    a.previous ≠ b.chain
  else
    max a.previousLast b.previousLast < min a.last b.last

/-- Writer facts attest the commit carried by a checkpoint's batch seal. Checkpoint verification
binds its end digest to the segment log and authenticates the signed payload. Checking the prior
digest against a keeper's records is a separate admission step. -/
def BatchSeal.WriterAttested (seal : BatchSeal D) (H : D → R → D) (d0 : D)
    (s : Sys K W R X) (S : Nat) : Prop :=
  (∃ g, s.gen S = some g ∧ g.base ≤ seal.last) ∧
  seal.chain = chainTo H d0 (s.log S) seal.last ∧
  ∃ f ∈ s.facts, f.seg = S ∧ f.src = .writer ∧ seal.commit ≤ f.pos

/-- Checkpoint evidence (IDEAL §0.2). -/
inductive Evidence (D : Type) where
  /-- The writer's batch seal at exactly `through`, with `commit ≥ through`. -/
  | committed (S : Nat) (seal : BatchSeal D)
  /-- The quorum certificate whose `E = through`, as recorded by the head chain. -/
  | sealed (S : Nat)

/-- `Checkpoint { through, chain, root, evidence }`; `root` is the root object's records. -/
structure Checkpoint (D R : Type) where
  through : Nat
  chain : D
  root : Nat → R
  evidence : Evidence D

/-- `Checkpoint::verify`: the root's digest matches `chain` at `through`, and the evidence
binds `chain` at `through`. A signature is a fact its signer created: the writer signs its own
chain at a position it has committed; a certificate is the one the winning CAS recorded. -/
def Checkpoint.Verified (H : D → R → D) (d0 : D) (s : Sys K W R X) (c : Checkpoint D R) : Prop :=
  chainTo H d0 c.root c.through = c.chain ∧
  match c.evidence with
  | .committed S seal => seal.last = c.through ∧ c.through ≤ seal.commit ∧ seal.chain = c.chain ∧
      seal.WriterAttested H d0 s S ∧
      -- Reachable from the head: past a declared loss, only up to its durable point.
      (∀ L, s.lost S = some L → c.through ≤ L.through)
  | .sealed S => ∃ sr, s.sealed S = some sr ∧ sr.E = c.through ∧
      chainTo H d0 (s.log S) c.through = c.chain

/-- The history: the sealed prefix, continued by the current segment while `Hot`. -/
def history (s : Sys K W R X) : Nat → R :=
  match s.head with
  | .hot S => s.log S
  | _ => s.hist

/-- One step. Every step advances the clock by one; each event's time is the clock before it. -/
inductive Step (H : D → R → D) (d0 : D) : Sys K W R X → Sys K W R X → Prop
  /-- Genesis of a fresh segment, at the keepers, before any head names it (§2.1). -/
  | genesis (s : Sys K W R X) (S : Nat) (g : Genesis K W) (pre : Nat → R)
      (hfresh : s.gen S = none) (hbase : 1 ≤ g.base) :
      Step H d0 s { s with
        gen := upd s.gen S (some g), log := upd s.log S pre,
        wlen := upd s.wlen S (g.base - 1), wcommit := upd s.wcommit S 0,
        acc := fun k T => if T = S then g.base - 1 else s.acc k T,
        aacc := fun k T => if T = S then g.base - 1 else s.aacc k T,
        fenced := fun k T => if T = S then false else s.fenced k T,
        cseen := fun k T => if T = S then 0 else s.cseen k T,
        now := s.now + 1 }
  /-- The writer appends a record to its log. **Writer rule:** only once its segment was
  installed by a CAS. -/
  | write (s : Sys K W R X) (S : Nat) (r : R) (g : Genesis K W) (t : Nat)
      (hg : s.gen S = some g) (hinst : s.installed S = some t) :
      Step H d0 s { s with
        log := fun T p => if T = S ∧ p = s.wlen S + 1 then r else s.log T p,
        wlen := upd s.wlen S (s.wlen S + 1), now := s.now + 1 }
  /-- A keeper admits an append (K1, K2): the caller holds the writer key, the keeper is not
  fenced, `pos = accepted + 1`, and the record chains on (is the writer's record there). The
  piggybacked commit index raises `commit_seen` (K7). -/
  | accept (s : Sys K W R X) (k : K) (S : Nat) (caller : W) (pos : Nat) (r : R) (g : Genesis K W)
      (hg : s.gen S = some g) (hk : k ∈ g.members) (hw : caller = g.writer)
      (hgone : s.gone k S = false) (hf : s.fenced k S = false) (hpos : pos = s.acc k S + 1) (hlen : pos ≤ s.wlen S)
      (hr : r = s.log S pos) :
      Step H d0 s { s with
        acc := fun k' T => if k' = k ∧ T = S then pos else s.acc k' T,
        aacc := fun k' T => if k' = k ∧ T = S then pos else s.aacc k' T,
        cseen := fun k' T => if k' = k ∧ T = S then max (s.cseen k S) (s.wcommit S)
          else s.cseen k' T,
        now := s.now + 1 }
  /-- A commit beacon (§2.3). -/
  | beacon (s : Sys K W R X) (k : K) (S : Nat) (g : Genesis K W)
      (hg : s.gen S = some g) (hk : k ∈ g.members) (hgone : s.gone k S = false) :
      Step H d0 s { s with
        cseen := fun k' T => if k' = k ∧ T = S then max (s.cseen k S) (s.wcommit S)
          else s.cseen k' T,
        now := s.now + 1 }
  /-- The writer counts `c` committed once a quorum `A` has accepted it, and acknowledges. -/
  | commit (s : Sys K W R X) (S c : Nat) (A : K → Bool) (g : Genesis K W) (t : Nat)
      (hg : s.gen S = some g) (hinst : s.installed S = some t) (hq : Quorum g.members A)
      (hacc : ∀ k ∈ g.members, A k = true → c ≤ s.aacc k S) (hbase : g.base ≤ c)
      (hmono : s.wcommit S ≤ c) :
      Step H d0 s { s with
        wcommit := upd s.wcommit S c,
        facts := ⟨S, c, A, s.now, .writer⟩ :: s.facts, now := s.now + 1 }
  /-- A keeper sets `fenced` (permanent). Who may fence is liveness only (§2.6). -/
  | fence (s : Sys K W R X) (k : K) (S : Nat) (g : Genesis K W)
      (hg : s.gen S = some g) (hk : k ∈ g.members) (hgone : s.gone k S = false) :
      Step H d0 s { s with
        fenced := fun k' T => if k' = k ∧ T = S then true else s.fenced k' T,
        now := s.now + 1 }
  /-- Re-replication (§2.4 step 4, K5): a fencer copies records `(accepted .. n]` from member
  `src` to a fenced member `k`. Only a continuation of the writer's own chain is accepted
  (`n ≤ accepted` at the source, and every keeper holds a prefix of the writer's log). -/
  | repair (s : Sys K W R X) (k src : K) (S n : Nat) (g : Genesis K W)
      (hg : s.gen S = some g) (hk : k ∈ g.members) (hgone : s.gone k S = false)
      (hf : s.fenced k S = true) (hle : s.acc k S ≤ n) (hsrc : n ≤ s.acc src S) :
      Step H d0 s { s with
        acc := fun k' T => if k' = k ∧ T = S then n else s.acc k' T,
        now := s.now + 1 }
  /-- A keeper restarts with its durable state: the beacon-fed `commit_seen` may drop (K7). -/
  | restart (s : Sys K W R X) (k : K) (S c : Nat) (hc : c ≤ s.cseen k S) :
      Step H d0 s { s with
        cseen := fun k' T => if k' = k ∧ T = S then c else s.cseen k' T,
        now := s.now + 1 }
  /-- A keeper restarts empty (its disk is gone). It cannot vouch for anything it held for
  `S`, so it answers nothing for `S` again (`NotFound`): every keeper step for `S` requires
  `gone = false`. -/
  | wipe (s : Sys K W R X) (k : K) (S : Nat) (g : Genesis K W) (hg : s.gen S = some g) :
      Step H d0 s { s with
        gone := fun k' T => if k' = k ∧ T = S then true else s.gone k' T,
        now := s.now + 1 }
  /-- `seal(next)` from `Hot S`: a fence certificate `F` with `E` its max `accepted`, the next
  value prepared at `E`, then the CAS (S0 to S8). -/
  | sealTo (s : Sys K W R X) (S : Nat) (F : K → Bool) (E : Nat) (nx : Next R)
      (hh : s.head = .hot S) (hcert : Cert s S F E)
      (hrep : ∃ g A, s.gen S = some g ∧ Quorum g.members A ∧
        ∀ k ∈ g.members, A k = true → s.gone k S = false ∧ E ≤ s.acc k S)
      (hnext : NextOk H d0 s S E nx) (hkey : KeyReady s nx) :
      Step H d0 s { s with
        head := nx.toHead (some S) E, ver := s.ver + 1,
        sealed := upd s.sealed S (some ⟨E, F, s.now⟩),
        installed := nx.install s.now s.installed,
        hotAt := nx.recordHotCAS s.ver s.hotAt,
        hotTerminal := nx.terminalRequest,
        hist := s.log S, frontier := E, now := s.now + 1 }
  /-- End a parked head at its existing cut without a keeper or key step. -/
  | endCold (s : Sys K W R X) (through : Nat) (root : Nat → R) (nx : Next R)
      (hh : s.head = .cold through root) (hnext : EndColdOk through root nx) :
      Step H d0 s (s.endCold through root nx)
  /-- Wake: `Cold{R}` → `Hot{S'}` with `base = R.through + 1` and the root's chain (S3, S5),
  once `S'`'s `K_S` is live. -/
  | wake (s : Sys K W R X) (S' th : Nat) (root : Nat → R) (g' : Genesis K W)
      (hh : s.head = .cold th root) (hg : s.gen S' = some g') (hb : g'.base = th + 1)
      (hi : s.installed S' = none)
      (hc : chainTo H d0 (s.log S') th = chainTo H d0 root th)
      (hkey : KeyReady s (.hot S')) :
      Step H d0 s { s with
        head := .hot S', ver := s.ver + 1,
        installed := upd s.installed S' (some s.now),
        hotAt := upd s.hotAt s.ver (some S'), now := s.now + 1 }
  /-- Adopt a pool move: `End{successor: root}` becomes `Cold{root}` in the successor pool,
  with version `+1`. From Hot, the adopter checks the root chain against the fence
  certificate at `E`. From Cold, the carried root already covers `E`. -/
  | adopt (s : Sys K W R X) (last : Option Nat) (E : Nat) (root : Nat → R)
      (hh : s.head = .moved last E root) (hc : AdoptOk H d0 s last E root) :
      Step H d0 s { s with head := .cold E root, ver := s.ver + 1, now := s.now + 1 }
  /-- **Declared loss** (`End{lost}`, SPEC r4 §3.3, operator only), the one CAS without a fence
  quorum. `LossEvidence`: every member is gone for good (an empty restart, never undone) or
  fenced (the surviving minority's certificate), and the survivors are not a quorum. The
  durable checkpoint `c` (verified, at or above every sealed segment) becomes the history. -/
  | declareLoss (s : Sys K W R X) (S : Nat) (g : Genesis K W) (c : Checkpoint D R)
      (hh : s.head = .hot S) (hg : s.gen S = some g)
      (hev : ∀ k ∈ g.members, s.gone k S = true ∨ s.fenced k S = true)
      (hminority : ¬ Quorum g.members (fun k => !s.gone k S))
      (hv : c.Verified H d0 s) (hcov : s.frontier ≤ c.through) :
      Step H d0 s { s with
        head := .done, ver := s.ver + 1,
        lost := upd s.lost S (some ⟨c.through, c.root, s.now, fun k => s.aacc k S⟩),
        hist := s.log S, frontier := c.through, now := s.now + 1 }
  /-- Drop a sealed segment's bytes: only with a verified checkpoint whose `through ≥ E(S)`,
  and only after Drop deleted its `K_S` (`dropKey`, fail closed). -/
  | drop (s : Sys K W R X) (S : Nat) (c : Checkpoint D R) (sr : SealRec K)
      (hs : s.sealed S = some sr) (hv : c.Verified H d0 s) (hcov : sr.E ≤ c.through)
      (hkey : s.keys S = .deleted) :
      Step H d0 s { s with dropped := upd s.dropped S true, now := s.now + 1 }
  /-- Drop, first half: cryptographic erasure. Under the same guard as `drop`, `K_S` is
  deleted in the key home (`Log::drop_segment`). -/
  | dropKey (s : Sys K W R X) (S : Nat) (c : Checkpoint D R) (sr : SealRec K)
      (hs : s.sealed S = some sr) (hv : c.Verified H d0 s) (hcov : sr.E ≤ c.through) :
      Step H d0 s { s with keys := upd s.keys S .deleted, erased := upd s.erased S true,
        now := s.now + 1 }
  /-- A genesis attempt writes its `K_S` create-only, wrapping a freshly drawn data key (one per
  attempt, `Log::prepare`). It runs in parallel with the keepers' `genesis` (either may come
  first, or fail); only the head CAS waits for both. -/
  | createKey (s : Sys K W R X) (S : Nat) (k : X) (expected : Option Nat)
      (hab : s.keys S = .absent) (hfresh : k ∉ s.drawn) :
      Step H d0 s { s with keys := upd s.keys S (.live k),
        kmade := upd s.kmade S (some (k, s.now)), keyExpected := upd s.keyExpected S expected,
        drawn := k :: s.drawn, now := s.now + 1 }
  /-- A lost or ambiguous head CAS for the prepared segment `S` (or a retried genesis attempt):
  `S` becomes an orphan candidate with its genesis base `b`, and **no key is deleted**
  (`law::after_cas`). An ambiguous CAS may have landed: the CAS is then a `wake` or `sealTo`
  step of its own, and `S` is both installed and an orphan candidate. -/
  | casFail (s : Sys K W R X) (S b : Nat)
      (hkey : ∃ k, s.keys S = .live k) (hb : ∀ g, s.gen S = some g → b = g.base) :
      Step H d0 s { s with orphan := upd s.orphan S (some b), now := s.now + 1 }
  /-- Orphan cleanup after a winning CAS installed `S` (`Log::drop_orphans`,
  `law::orphan_deletable`): delete the `K_S` of an orphan candidate `T` whose base is at or
  below the installed head's base and that is outside the head chain (never installed). -/
  | dropOrphan (s : Sys K W R X) (S T : Nat) (g : Genesis K W) (b : Nat)
      (hh : s.head = .hot S) (hg : s.gen S = some g) (ho : s.orphan T = some b)
      (hb : b ≤ g.base) (hout : s.installed T = none) :
      Step H d0 s (s.discardOrphan T)
  /-- KS-ORPHAN-v1: list a database's own keys after a winning Hot CAS.
  The walk can belong to a prior head if another CAS advanced it during the listing.
  The key need not have an in-process orphan record. -/
  | dropListed (s : Sys K W R X) (T wonAt expected : Nat) (walk : ListedWalk s wonAt)
      (hdel : walk.Deletable T expected) :
      Step H d0 s (s.discardOrphan T)
  /-- A fresh read is invoked. -/
  | invoke (s : Sys K W R X) (r : Nat) (hr : s.inv r = none) :
      Step H d0 s { s with inv := upd s.inv r (some s.now), now := s.now + 1 }
  /-- A keeper answers read `r`'s `query(S)`. The reader sends queries only after it was
  invoked, so every response it holds was produced after invocation. -/
  | respond (s : Sys K W R X) (r : Nat) (k : K) (S : Nat) (g : Genesis K W) (t0 : Nat)
      (hr : s.inv r = some t0) (hg : s.gen S = some g) (hk : k ∈ g.members)
      (hgone : s.gone k S = false) :
      Step H d0 s { s with
        resp := fun r' k' => if r' = r ∧ k' = k
          then some ⟨S, s.acc k S, s.cseen k S, s.fenced k S⟩ else s.resp r' k',
        now := s.now + 1 }
  /-- **The one reader rule**, first form: a quorum `Q` of all-unfenced responses to this read
  with `target = x` (the max `accepted`), and `min accepted ≥ target`. -/
  | answerQuorum (s : Sys K W R X) (r t0 S t : Nat) (g : Genesis K W) (Q : K → Bool) (x : Nat)
      (hr : s.inv r = some t0) (ha : s.ans r = none) (hinst : s.installed S = some t)
      (hg : s.gen S = some g) (hq : Quorum g.members Q)
      (hresp : ∀ k ∈ g.members, Q k = true → ∃ sn, s.resp r k = some sn ∧ sn.seg = S ∧
        sn.fenced = false ∧ sn.acc = x) :
      Step H d0 s { s with
        ans := upd s.ans r (some (x, s.now)),
        facts := ⟨S, x, Q, s.now, .reader⟩ :: s.facts, now := s.now + 1 }
  /-- **The one reader rule**, second form: as above, but the commit is shown by a
  piggybacked `commit_seen ≥ target`. With the first form this is `commit ≥ target` for
  `commit = max(min accepted, max commit_seen)` (§2.5). -/
  | answerBeacon (s : Sys K W R X) (r t0 S t : Nat) (g : Genesis K W) (Q : K → Bool) (x : Nat)
      (hr : s.inv r = some t0) (ha : s.ans r = none) (hinst : s.installed S = some t)
      (hg : s.gen S = some g) (hq : Quorum g.members Q)
      (hresp : ∀ k ∈ g.members, Q k = true → ∃ sn, s.resp r k = some sn ∧ sn.seg = S ∧
        sn.fenced = false ∧ sn.acc ≤ x)
      (htarget : ∃ k ∈ g.members, Q k = true ∧ ∃ sn, s.resp r k = some sn ∧ sn.acc = x)
      (hcommit : ∃ k ∈ g.members, Q k = true ∧ ∃ sn, s.resp r k = some sn ∧ x ≤ sn.cseen) :
      Step H d0 s { s with ans := upd s.ans r (some (x, s.now)), now := s.now + 1 }
  /-- A fresh read of `Cold{R}` answers at `R.through`, from a strongly consistent GET at the
  answer (a cached `Cold` is never used). -/
  | answerCold (s : Sys K W R X) (r t0 th : Nat) (root : Nat → R)
      (hr : s.inv r = some t0) (ha : s.ans r = none) (hh : s.head = .cold th root) :
      Step H d0 s { s with ans := upd s.ans r (some (th, s.now)), now := s.now + 1 }

/-- States reachable from a database born `Cold{empty}`. -/
inductive Reachable (H : D → R → D) (d0 : D) : Sys K W R X → Prop
  | init (root : Nat → R) (log0 : Nat → Nat → R) : Reachable H d0 (Sys.init root log0)
  | step {s s' : Sys K W R X} : Reachable H d0 s → Step H d0 s s' → Reachable H d0 s'

end Logkeeper.Ideal
