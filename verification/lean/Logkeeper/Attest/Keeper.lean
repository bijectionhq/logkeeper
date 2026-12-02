import Logkeeper.Attest.Interface
import Logkeeper.Attest.Certificate

namespace Logkeeper.Attest

open Kernel

variable {Payload Digest Signature : Type}

def chainDigest (hash : Hashing Digest) (stream : Stream) (chain : List Link) : Digest :=
  (chain.foldl (fun (count, digest) link =>
    (count + 1, hash.link ⟨stream.id, count + 1, digest, link⟩))
    (0, hash.genesis stream.genesis)).2

theorem chainDigest_append (hash : Hashing Digest) (stream : Stream) (chain : List Link)
    (link : Link) :
    chainDigest hash stream (chain ++ [link]) =
      hash.link ⟨stream.id, chain.length + 1, chainDigest hash stream chain, link⟩ := by
  have count (xs : List Link) (start : Nat × Digest) :
      (xs.foldl (fun (n, digest) l =>
        (n + 1, hash.link ⟨stream.id, n + 1, digest, l⟩)) start).1 = start.1 + xs.length := by
    induction xs generalizing start with
    | nil => simp
    | cons l rest ih => simp [ih, Nat.add_comm, Nat.add_left_comm]
  unfold chainDigest
  rw [List.foldl_append]
  simp only [List.foldl_cons, List.foldl_nil, count, Nat.zero_add]

def statementAt (hash : Hashing Digest) (history : History Payload Digest)
    (front : List (Entry Payload)) : Committed Digest :=
  let chain := links front
  let payloads := records front
  ⟨history.stream.id, payloads.length, Merkle.mth hash.records (payloads.map history.leaf),
    chain.length, chainDigest hash history.stream chain⟩

/-- A statement names an actual entry front of this committed view. -/
def TrueOf (hash : Hashing Digest) (history : History Payload Digest) (view : List (Entry Payload))
    (statement : Committed Digest) : Prop :=
  ∃ front, front <+: view ∧ statement = statementAt hash history front

abbrev Holds (hash : Hashing Digest) (history : History Payload Digest) :=
  TrueOf hash history history.entries

structure Target (Digest : Type) where
  statement : Committed Digest
  governs : Nat
  deriving DecidableEq

private def ledgerStatement (hash : Hashing Digest) (stream : Stream) (log : List (Entry Payload))
    (ledger : List Digest) (cut : Nat) : Committed Digest :=
  let front := log.take cut
  let chain := links front
  let size := (records front).length
  ⟨stream.id, size, Merkle.mth hash.records (ledger.take size), chain.length,
    chainDigest hash stream chain⟩

private theorem ledgerStatement_at (hash : Hashing Digest) (history : History Payload Digest)
    (view : List (Entry Payload)) (cut : Nat) :
    ledgerStatement hash history.stream view ((records view).map history.leaf) cut =
      statementAt hash history (view.take cut) := by
  unfold ledgerStatement statementAt
  have front := records_prefix (List.take_prefix cut view)
  obtain ⟨rest, joined⟩ := front
  rw [← joined, List.map_append]
  simp

/-- Emit the committed head if it moved and the canonical entry cut of each
    newly committed link. The preceding ensemble governs each link cut. -/
def statements (hash : Hashing Digest) (stream : Stream) (view : List (Entry Payload))
    (ledger : List Digest) (priorLink : Nat) (headMoved : Bool) : List (Target Digest) :=
  let head := ledgerStatement hash stream view ledger view.length
  let canonical := (List.range view.length).filterMap fun index =>
    match view[index]? with
    | some (Entry.link _) =>
      let stmt := ledgerStatement hash stream view ledger (index + 1)
      if priorLink < stmt.link then some ⟨stmt, stmt.link - 1⟩ else none
    | _ => none
  (if headMoved then [⟨head, head.link⟩] else []) ++ canonical

private theorem emitted_true (hash : Hashing Digest) (history : History Payload Digest)
    (view : List (Entry Payload)) (priorLink : Nat) (headMoved : Bool) (target : Target Digest)
    (emitted : target ∈ statements hash history.stream view ((records view).map history.leaf)
      priorLink headMoved) :
    TrueOf hash history view target.statement := by
  unfold statements at emitted
  rcases List.mem_append.mp emitted with head | canonical
  · cases moved : headMoved
    · simp [moved] at head
    · simp [moved] at head
      subst target
      exact ⟨view.take view.length, List.take_prefix .., ledgerStatement_at hash history view _⟩
  · obtain ⟨index, _, picked⟩ := List.mem_filterMap.mp canonical
    cases item : view[index]? with
    | none => simp [item] at picked
    | some entry =>
      cases entry with
      | record _ => simp [item] at picked
      | link _ =>
        simp only [item] at picked
        split at picked
        · have eq := Option.some.inj picked
          subst target
          exact ⟨view.take (index + 1), List.take_prefix .., ledgerStatement_at hash history view _⟩
        · contradiction

/-- HK2. G1 transports the keeper's true cut into the stream's committed history. -/
theorem true_of_holds {hash : Hashing Digest} {history : History Payload Digest}
    (views : CommittedViews history) {keeper time : Nat} {statement : Committed Digest}
    (truth : TrueOf hash history (views.committed keeper time) statement) :
    Holds hash history statement := by
  obtain ⟨front, known, eq⟩ := truth
  exact ⟨front, known.trans (views.keeperPrefix keeper time), eq⟩

structure Batch (Digest : Type) where
  keeper : Nat
  key : Nat
  time : Nat
  priorLink : Nat
  headMoved : Bool
  /-- Indexes into the local statement list, interleaved with statements
      from other streams in the same actual signed round. -/
  layout : List (Nat ⊕ Committed Digest)

def signersAt (stream : Stream) (links : List Link) (index : Nat) : List Certificate.Signer :=
  ((links.take index).foldl Kernel.applyLink stream.genesis.members).map
    fun (member, _) => (member.keeper, member.key)

private def localTargets (hash : Hashing Digest) {history : History Payload Digest}
    (views : CommittedViews history) (batch : Batch Digest) : List (Target Digest) :=
  let view := views.committed batch.keeper batch.time
  let items := statements hash history.stream view (views.ledger batch.keeper batch.time)
    batch.priorLink batch.headMoved
  items.filter fun item =>
    (signersAt history.stream (links view) item.governs).contains (batch.keeper, batch.key)

def batchStatements (hash : Hashing Digest) {history : History Payload Digest}
    (views : CommittedViews history) (batch : Batch Digest) : List (Committed Digest) :=
  batch.layout.filterMap fun place => match place with
    | .inl idx => (localTargets hash views batch)[idx]?.map Target.statement
    | .inr stmt => if stmt.stream = history.stream.id then none else some stmt

def Signed (hash : Hashing Digest) {history : History Payload Digest}
    (views : CommittedViews history) (released : List (Batch Digest)) (key : Nat)
    (message : Round Digest) : Prop :=
  ∃ batch ∈ released, key = batch.key ∧
    message = roundMessage hash.rounds batch.keeper (batchStatements hash views batch)

/-- HK1. Every statement for this stream in a released keeper round is true
    of its durable committed view, even when the round batches other streams. -/
theorem attest_truthful (hash : Hashing Digest) {history : History Payload Digest}
    (views : CommittedViews history) (batch : Batch Digest) {stmt : Committed Digest}
    (sameStream : stmt.stream = history.stream.id)
    (present : stmt ∈ batchStatements hash views batch) :
    TrueOf hash history (views.committed batch.keeper batch.time) stmt := by
  obtain ⟨place, _, picked⟩ := List.mem_filterMap.mp present
  cases place with
  | inl index =>
    change Option.map Target.statement (localTargets hash views batch)[index]? = some stmt at picked
    cases item : (localTargets hash views batch)[index]? with
    | none => simp [item] at picked
    | some target =>
      simp only [item, Option.map_some, Option.some.injEq] at picked
      rw [← picked]
      have present := List.mem_of_getElem? item
      unfold localTargets at present
      have emitted := (List.mem_filter.mp present).1
      rw [views.ledgerExact] at emitted
      exact emitted_true hash history _ _ _ target emitted
  | inr foreign =>
    change (if foreign.stream = history.stream.id then none else some foreign) = some stmt at picked
    split at picked
    · contradiction
    · rename_i different
      exact False.elim (different (congrArg Committed.stream (Option.some.inj picked) |>.trans sameStream))

/-- HC2. A certificate verified under an actual governing ensemble certifies
    a prefix of the committed history. -/
theorem certified_holds {hash : Hashing Digest} {history : History Payload Digest}
    (views : CommittedViews history) {released : List (Batch Digest)} {stolen : Nat → Bool}
    {valid : Nat → Round Digest → Signature → Bool} {ensemble : List Certificate.Signer}
    {f : Nat} {cert : Certificate Digest Signature}
    (keys : Certificate.AKeys f stolen ensemble)
    (unforgeable : EUF valid (Signed hash views released) stolen) (hashInj : HInj hash.rounds)
    (sameStream : cert.statement.stream = history.stream.id)
    (verified : Certificate.verifyCertificate hash.rounds valid ensemble f cert = true) :
    Holds hash history cert.statement := by
  obtain ⟨share, _, signer, _, message, recovered, _, _, signed⟩ :=
    Certificate.certified_round keys unforgeable verified
  obtain ⟨batch, _, _, rfl⟩ := signed
  have present := Certificate.round_contains hashInj recovered
  exact true_of_holds views (attest_truthful hash views batch sameStream (List.mem_of_getElem? present))

/-- The salvage cache has no influence on the atomic kernel state. -/
structure KeeperWithCache (State Cache : Type) where
  kernel : State
  certified : Option Cache

def KeeperWithCache.store {State Cache : Type} (state : KeeperWithCache State Cache)
    (cert : Cache) : KeeperWithCache State Cache :=
  {state with certified := some cert}

/-- HK3. Storing a certificate stutters for every kernel observation. -/
theorem store_stutters {State Cache Result : Type} (state : KeeperWithCache State Cache)
    (cert : Cache) (committed : State → Result) :
    committed (state.store cert).kernel = committed state.kernel := rfl

/-! ### Key destruction (U18 / OD-H6, K6)

Logical retirement eligibility matches the Verus `stream_chain` predicate
`may_destroy_key` (`a_keeper_destroys_only_unreferenced_certified_keys`): a
history key may leave a keeper's keyring only when it is not the newest
enrollment key, no local stream chain tail still names it, and every local
stream reports complete durable certificate coverage for every link obligation
that key had to certify.

Logical eligibility is kept separate from:
1. `PhysicalKeyDestruction`: the storage/OS persistence premise that physical
   overwrite, unlink, and directory sync complete at a logical time `erasedAt`
   and stop extraction strictly after `erasedAt`.
2. Pre-erasure theft: a key stolen at or before `erasedAt` stays ever-stolen
   under `Certificate.AKeys`. Retirement and destruction do not revoke past
   theft (HX1).
-/

/-- Scalar retirement guard matching Verus `attest::may_destroy_key` in
    `stream_chain` (`a_keeper_destroys_only_unreferenced_certified_keys`). -/
def mayDestroyKey (newest referenced certified : Bool) : Bool :=
  !newest && !referenced && certified

/-- Published local evidence for one stream's references to, and certificate
    coverage of, a keeper's history keys. Each obligation is a link the key was
    required to certify. -/
structure StreamKeyState (Obligation : Type) where
  tailKeys : List HistoryKey
  obligations : HistoryKey → List Obligation
  certified : Obligation → Bool

/-- A keeper's history keyring: currently held keys, the active newest
    enrollment key, and the keys logically retired by the keeper. -/
structure Keyring where
  held : List HistoryKey
  newest : HistoryKey
  destroyed : List HistoryKey
  deriving DecidableEq, Repr

/-- No known local stream chain tail still names `key`. -/
def UnreferencedInStreams {Obligation : Type}
    (streams : List (Option (StreamKeyState Obligation))) (key : HistoryKey) : Prop :=
  ∀ s ∈ streams, ∀ st, s = some st → key ∉ st.tailKeys

/-- Every local stream's published inventory is present (no `none` unknown copy)
    and holds a complete certificate for every link obligation of `key`. -/
def ObligationsCertified {Obligation : Type}
    (streams : List (Option (StreamKeyState Obligation))) (key : HistoryKey) : Prop :=
  ∀ s ∈ streams, ∃ st, s = some st ∧ ∀ ob ∈ st.obligations key, st.certified ob = true

def tailReferencesKey {Obligation : Type}
    (streams : List (Option (StreamKeyState Obligation))) (key : HistoryKey) : Bool :=
  streams.any fun stream =>
    match stream with
    | some st => decide (key ∈ st.tailKeys)
    | none => false

def requiredLinksCertified {Obligation : Type}
    (streams : List (Option (StreamKeyState Obligation))) (key : HistoryKey) : Bool :=
  streams.all fun stream =>
    match stream with
    | some st => (st.obligations key).all st.certified
    | none => false

def eligibleForDestruction {Obligation : Type} (ring : Keyring)
    (streams : List (Option (StreamKeyState Obligation))) (key : HistoryKey) : Bool :=
  mayDestroyKey (decide (key = ring.newest)) (tailReferencesKey streams key)
    (requiredLinksCertified streams key)

def Keyring.destroy {Obligation : Type} (ring : Keyring)
    (streams : List (Option (StreamKeyState Obligation))) (key : HistoryKey) : Keyring :=
  if decide (key ∈ ring.held) && eligibleForDestruction ring streams key then
    { ring with held := ring.held.erase key, destroyed := key :: ring.destroyed }
  else ring

theorem tailReferencesKey_eq_false_iff {Obligation : Type}
    {streams : List (Option (StreamKeyState Obligation))} {key : HistoryKey} :
    tailReferencesKey streams key = false ↔ UnreferencedInStreams streams key := by
  unfold tailReferencesKey UnreferencedInStreams
  constructor
  · intro h s hs st hst mem
    have htrue : (streams.any fun stream =>
        match stream with | some st => decide (key ∈ st.tailKeys) | none => false) = true :=
      List.any_eq_true.mpr ⟨s, hs, by rw [hst]; exact decide_eq_true mem⟩
    rw [h] at htrue
    cases htrue
  · intro h
    cases hval : streams.any (fun stream =>
        match stream with | some st => decide (key ∈ st.tailKeys) | none => false) with
    | false => rfl
    | true =>
      obtain ⟨s, hs, hmem⟩ := List.any_eq_true.mp hval
      cases s with
      | none => simp at hmem
      | some st =>
        exact False.elim (h (some st) hs st rfl (of_decide_eq_true hmem))

theorem requiredLinksCertified_eq_true_iff {Obligation : Type}
    {streams : List (Option (StreamKeyState Obligation))} {key : HistoryKey} :
    requiredLinksCertified streams key = true ↔ ObligationsCertified streams key := by
  unfold requiredLinksCertified ObligationsCertified
  constructor
  · intro h s hs
    have hitem := List.all_eq_true.mp h s hs
    cases s with
    | none => simp at hitem
    | some st =>
      exact ⟨st, rfl, fun ob hob => List.all_eq_true.mp hitem ob hob⟩
  · intro h
    apply List.all_eq_true.mpr
    intro s hs
    obtain ⟨st, rfl, hcert⟩ := h s hs
    exact List.all_eq_true.mpr hcert

theorem eligibleForDestruction_iff {Obligation : Type} {ring : Keyring}
    {streams : List (Option (StreamKeyState Obligation))} {key : HistoryKey} :
    eligibleForDestruction ring streams key = true ↔
      key ≠ ring.newest ∧ UnreferencedInStreams streams key ∧ ObligationsCertified streams key := by
  unfold eligibleForDestruction mayDestroyKey
  simp only [Bool.and_eq_true, Bool.not_eq_true', decide_eq_false_iff_not,
    tailReferencesKey_eq_false_iff, requiredLinksCertified_eq_true_iff]
  exact ⟨fun ⟨⟨hnew, hunref⟩, hcert⟩ => ⟨hnew, hunref, hcert⟩,
    fun ⟨hnew, hunref, hcert⟩ => ⟨⟨hnew, hunref⟩, hcert⟩⟩

/-- Logical U18 / OD-H6 guard matching Verus `stream_chain`
    `a_keeper_destroys_only_unreferenced_certified_keys`: a key newly retired
    from the keeper's keyring was previously held, is not the newest key, is
    unreferenced by every local stream chain tail, and has complete durable
    certificate coverage for all of its link obligations (preserving G10.5). -/
theorem destroy_only_unreferenced_certified_key {Obligation : Type} {ring : Keyring}
    {streams : List (Option (StreamKeyState Obligation))} {key : HistoryKey}
    (retired : key ∈ (ring.destroy streams key).destroyed)
    (fresh : key ∉ ring.destroyed) :
    key ∈ ring.held ∧ key ≠ ring.newest ∧
      UnreferencedInStreams streams key ∧ ObligationsCertified streams key := by
  unfold Keyring.destroy at retired
  split at retired
  · rename_i cond
    simp only [Bool.and_eq_true, decide_eq_true_eq] at cond
    obtain ⟨hnew, hunref, hcert⟩ := eligibleForDestruction_iff.mp cond.2
    exact ⟨cond.1, hnew, hunref, hcert⟩
  · exact False.elim (fresh retired)

/-- A key that is newest, still named by any local chain tail, or missing any
    required link certificate is never removed by `Keyring.destroy`. -/
theorem destroy_preserves_ineligible {Obligation : Type} {ring : Keyring}
    {streams : List (Option (StreamKeyState Obligation))} {key : HistoryKey}
    (ineligible : key = ring.newest ∨ ¬ UnreferencedInStreams streams key ∨
      ¬ ObligationsCertified streams key) :
    ring.destroy streams key = ring := by
  unfold Keyring.destroy
  have hfalse : eligibleForDestruction ring streams key = false := by
    cases h : eligibleForDestruction ring streams key with
    | false => rfl
    | true =>
      obtain ⟨hnew, hunref, hcert⟩ := eligibleForDestruction_iff.mp h
      rcases ineligible with rfl | hnotref | hnotcert
      · exact False.elim (hnew rfl)
      · exact False.elim (hnotref hunref)
      · exact False.elim (hnotcert hcert)
  simp [hfalse]

/-- Physical erasure premise, explicitly separated from logical retirement
    eligibility: once a key's physical zeroization, unlink, and directory sync
    complete at logical time `erasedAt`, no theft can occur strictly after
    `erasedAt`. This does NOT prevent theft at or before `erasedAt`, and
    logical eligibility (`eligibleForDestruction`) never implies `erasedAt`. -/
structure PhysicalKeyDestruction (Key : Type) where
  erasedAt : Key → Option Nat
  stolenAt : Key → Option Nat
  noPostErasureTheft : ∀ key tErase tSteal,
    erasedAt key = some tErase → stolenAt key = some tSteal → tSteal ≤ tErase

/-- Ever-stolen predicate for `Certificate.AKeys`: a key stolen at any time
    stays stolen forever, even after leaving an ensemble or being physically
    destroyed. -/
def PhysicalKeyDestruction.everStolen {Key : Type}
    (phys : PhysicalKeyDestruction Key) (key : Key) : Bool :=
  (phys.stolenAt key).isSome

/-- Whether `key` was stolen at or before its physical erasure (or at any time,
    if never physically erased). -/
def PhysicalKeyDestruction.stolenBeforeErasure {Key : Type}
    (phys : PhysicalKeyDestruction Key) (key : Key) : Bool :=
  match phys.stolenAt key, phys.erasedAt key with
  | some tSteal, some tErase => decide (tSteal ≤ tErase)
  | some _, none => true
  | none, _ => false

theorem PhysicalKeyDestruction.everStolen_eq_stolenBeforeErasure {Key : Type}
    (phys : PhysicalKeyDestruction Key) (key : Key) :
    phys.everStolen key = phys.stolenBeforeErasure key := by
  unfold everStolen stolenBeforeErasure
  cases hsteal : phys.stolenAt key with
  | none => simp
  | some tSteal =>
    cases herase : phys.erasedAt key with
    | none => simp
    | some tErase =>
      simp [phys.noPostErasureTheft key tErase tSteal herase hsteal]

/-- Physical erasure after a key was already stolen does not revoke the past
    theft: the key remains non-honest under `Certificate.AKeys` (HX1 / OD-H6). -/
theorem pre_erasure_theft_not_revoked {Key : Type} (phys : PhysicalKeyDestruction Key)
    {key : Key} {tSteal : Nat} (stolen : phys.stolenAt key = some tSteal) :
    ¬ Honest phys.everStolen key := by
  unfold Honest PhysicalKeyDestruction.everStolen
  simp [stolen]

/-- If a key's physical zeroization and directory sync completed at `tErase`
    and the key was not stolen at or before `tErase`, it remains `Honest`
    forever under `phys.everStolen`. -/
theorem physical_erasure_prevents_post_erasure_theft {Key : Type}
    (phys : PhysicalKeyDestruction Key) {key : Key} {tErase : Nat}
    (erased : phys.erasedAt key = some tErase)
    (uncompromisedBefore : ∀ tSteal, phys.stolenAt key = some tSteal → tErase < tSteal) :
    Honest phys.everStolen key := by
  unfold Honest PhysicalKeyDestruction.everStolen
  cases hsteal : phys.stolenAt key with
  | none => rfl
  | some tSteal =>
    have hle := phys.noPostErasureTheft key tErase tSteal erased hsteal
    have hlt := uncompromisedBefore tSteal hsteal
    omega

/-- K6 (U18 / OD-H6, stable export for RTDB G12 / `RTDB.System.Agreement` LA-20).
    Combines the keeper's logical retirement law with an explicit, separate
    physical zeroization witness and pre-erasure honesty premise:
    1. A newly retired key is not newest, is unreferenced by every local stream
       chain tail, and has complete durable certificates for all of its link
       obligations (preserving G10.5).
    2. Given separate physical erasure completion at `tErase` and no theft at
       or before `tErase`, the destroyed key stays `Honest` forever under
       `phys.everStolen`.
    Logical retirement alone does not establish physical erasure, and physical
    erasure does not undo theft at or before `tErase` (see
    `pre_erasure_theft_not_revoked`). -/
theorem history_key_destruction {Obligation : Type} {ring : Keyring}
    {streams : List (Option (StreamKeyState Obligation))} {key : HistoryKey}
    (phys : PhysicalKeyDestruction HistoryKey) {tErase : Nat}
    (retired : key ∈ (ring.destroy streams key).destroyed)
    (fresh : key ∉ ring.destroyed)
    (erased : phys.erasedAt key = some tErase)
    (uncompromisedBefore : ∀ tSteal, phys.stolenAt key = some tSteal → tErase < tSteal) :
    key ≠ ring.newest ∧ UnreferencedInStreams streams key ∧
      ObligationsCertified streams key ∧ Honest phys.everStolen key := by
  have ⟨_, hnew, hunref, hcert⟩ := destroy_only_unreferenced_certified_key retired fresh
  exact ⟨hnew, hunref, hcert,
    physical_erasure_prevents_post_erasure_theft phys erased uncompromisedBefore⟩

/-- Ensemble-level U18 corollary for `Certificate.AKeys`: under
    `PhysicalKeyDestruction`, bounding the number of keys stolen before
    physical erasure (or ever, for unerased keys) to at most `f` discharges
    `Certificate.AKeys f phys.everStolen` forever for an ensemble of size
    `2 * f + 1`. -/
theorem history_key_destruction_discharges_akeys {f : Nat}
    (phys : PhysicalKeyDestruction HistoryKey) {ensemble : List Certificate.Signer}
    (size : ensemble.length = 2 * f + 1)
    (bound : ensemble.countP (fun signer => phys.stolenBeforeErasure signer.2) ≤ f) :
    Certificate.AKeys f phys.everStolen ensemble := by
  refine ⟨size, ?_⟩
  have eqCount :
      ensemble.countP (fun signer => phys.everStolen signer.2) =
        ensemble.countP (fun signer => phys.stolenBeforeErasure signer.2) := by
    congr 1
    funext signer
    exact phys.everStolen_eq_stolenBeforeErasure signer.2
  rw [eqCount]
  exact bound

end Logkeeper.Attest
