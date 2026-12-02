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

end Logkeeper.Attest
