import Logkeeper.Attest.Chain

namespace Logkeeper.Attest

open Kernel

structure CertifiedCut (Digest Signature : Type) where
  head : Certificate Digest Signature
  end_ : Nat
  root : Digest
  path : List Digest
  deriving DecidableEq, Repr

structure VerifiedCut (Digest : Type) where
  private mk ::
  chain : VerifiedChain Digest
  end_ : Nat
  root : Digest

structure VerifiedLeaf (Digest : Type) where
  private mk ::
  stream : Nat
  at_ : Nat
  writerEpoch : Nat
  payloadDigest : Digest

structure VerifiedArchive (Digest : Type) where
  private mk ::
  cut : VerifiedCut Digest
  leaves : List Digest

variable {Digest Signature Payload : Type} [DecidableEq Digest]

def headFits (cutOk : Bool) (size : Nat) (empty ended : Bool) (end_ : Nat) : Bool :=
  cutOk && ((size == 0) == empty) && (!ended || size == end_)

def verifyHead (hash : Hashing Digest) (valid : Nat → Round Digest → Signature → Bool)
    (chain : VerifiedChain Digest) (cert : Certificate Digest Signature) : Bool :=
  let stmt := cert.statement
  let i := stmt.link
  let current := chain.endAt i
  let hasQuorum := fun index =>
    Certificate.verifyCertificate hash.rounds valid (signersAt chain.stream chain.links index)
      chain.stream.genesis.params.f cert
  (stmt.stream == chain.stream.id) &&
    (stmt.digest == chainDigest hash chain.stream (chain.links.take i)) &&
    headFits (decide (CutOK (chain.links.map Link.at) stmt.size i)) stmt.size
      (stmt.root == hash.records .empty) current.isSome (current.getD 0) &&
    (hasQuorum i || (decide (0 < i) && (chain.canonical[i - 1]? == some stmt) && hasQuorum (i - 1)))

def checkCut (hash : Hashing Digest) (valid : Nat → Round Digest → Signature → Bool)
    (chain : VerifiedChain Digest) (proof : CertifiedCut Digest Signature) :
    Option (VerifiedCut Digest) :=
  if verifyHead hash valid chain proof.head &&
      Merkle.verifyConsistency hash.records proof.end_ proof.head.statement.size
        proof.root proof.head.statement.root proof.path then
    some ⟨chain, proof.end_, proof.root⟩
  else none

def checkInclusion (hash : Hashing Digest) (cut : VerifiedCut Digest) (at_ : Nat)
    (leaf : Digest) (path : List Digest) : Option (VerifiedLeaf Digest) := do
  if Merkle.rootFromPath hash.records at_ leaf cut.end_ path == some cut.root then
    let epoch ← cut.chain.epochOf at_
    return ⟨cut.chain.stream.id, at_, epoch, leaf⟩
  else none

def checkArchive (hash : Hashing Digest) (cut : VerifiedCut Digest) (leaves : List Digest) :
    Option (VerifiedArchive Digest) :=
  if leaves.length == cut.end_ && Merkle.mth hash.records leaves == cut.root then
    some ⟨cut, leaves⟩
  else none

omit [DecidableEq Digest] in
private theorem agrees_signers {history : History Payload Digest} {chain : VerifiedChain Digest}
    (agrees : ChainAgrees history chain) {i : Nat} (bound : i ≤ chain.links.length) :
    signersAt chain.stream chain.links i = signersAt history.stream history.chain i := by
  simp [signersAt, agrees.1, agrees.take_eq bound]

theorem verifyHead_cut {hash : Hashing Digest} {valid : Nat → Round Digest → Signature → Bool}
    {chain : VerifiedChain Digest} {cert : Certificate Digest Signature}
    (verified : verifyHead hash valid chain cert = true) :
    CutOK (chain.links.map Link.at) cert.statement.size cert.statement.link := by
  simp only [verifyHead, headFits, Bool.and_eq_true, decide_eq_true_eq] at verified
  exact verified.1.2.1.1

theorem verifyHead_holds {hash : Hashing Digest} {history : History Payload Digest}
    {valid : Nat → Round Digest → Signature → Bool}
    (crypto : HistoryCrypto hash history valid) {chain : VerifiedChain Digest}
    (agrees : ChainAgrees history chain) {cert : Certificate Digest Signature}
    (verified : verifyHead hash valid chain cert = true) :
    Holds hash history cert.statement := by
  have bound : cert.statement.link ≤ chain.links.length := by
    simpa using (verifyHead_cut verified).1
  simp only [verifyHead, Bool.and_eq_true, Bool.or_eq_true, decide_eq_true_eq] at verified
  have sameStream : cert.statement.stream = history.stream.id := by
    rw [← agrees.1]
    exact beq_iff_eq.mp verified.1.1.1
  have check {index : Nat} (within : index ≤ chain.links.length)
      (quorum : Certificate.verifyCertificate hash.rounds valid
        (signersAt chain.stream chain.links index) chain.stream.genesis.params.f cert = true) :
      Holds hash history cert.statement := by
    rw [agrees_signers agrees within, agrees.1] at quorum
    exact certified_holds crypto.views (crypto.keys index (Nat.le_trans within agrees.2.length_le))
      crypto.unforgeable crypto.roundsInjective sameStream quorum
  rcases verified.2 with current | canonical
  · exact check bound current
  · exact check (by omega) canonical.2

omit [DecidableEq Digest] in
private theorem Holds.size_root {hash : Hashing Digest} {history : History Payload Digest}
    {statement : Committed Digest} (holds : Holds hash history statement) :
    statement.size ≤ history.leaves.length ∧
    statement.root = Merkle.mth hash.records (history.leaves.take statement.size) := by
  obtain ⟨front, frontPrefix, rfl⟩ := holds
  have leaves := (records_prefix frontPrefix).map history.leaf
  have count := leaves.length_le
  have eq := List.prefix_iff_eq_take.mp leaves
  exact ⟨by simpa [statementAt, History.leaves] using count, by
    simpa [statementAt, History.leaves] using congrArg (Merkle.mth hash.records) eq⟩

/-- CutOK for a real entry prefix is supplied by the kernel's publication law. -/
def Publication (history : History Payload Digest) : Prop :=
  ∀ front : List (Entry Payload), front <+: history.entries →
    CutOK (history.chain.map Link.at) (records front).length (links front).length

omit [DecidableEq Digest] in
theorem publication_of_valid_links {history : History Payload Digest}
    (valid : ∀ before (link : Link) after,
      history.entries = before ++ .link link :: after →
      ValidNext history.stream.genesis before link) :
    Publication history := by
  intro front covered
  obtain ⟨tail, joined⟩ := covered
  have placement {log : List (Entry Payload)} {link : Link} (present : link ∈ links log) :
      ∃ before after, log = before ++ .link link :: after := by
    obtain ⟨entry, present, output⟩ := List.mem_filterMap.mp present
    cases entry with
    | record _ => contradiction
    | link actual =>
      have same : actual = link := Option.some.inj output
      subst actual
      exact List.append_of_mem present
  have earlier {link : Link} (present : link ∈ links front) :
      link.at ≤ (records front).length := by
    obtain ⟨before, after, split⟩ := placement present
    have correct : link.at = (records before).length := (valid before link (after ++ tail)
      (by rw [← joined, split, List.append_assoc, List.cons_append])).1
    rw [correct]
    exact (records_prefix (show before <+: front from ⟨_, split.symm⟩)).length_le
  have later {link : Link} (present : link ∈ links tail) :
      (records front).length ≤ link.at := by
    obtain ⟨before, after, split⟩ := placement present
    have correct : link.at = (records (front ++ before)).length := (valid (front ++ before) link after
      (by rw [← joined, split, List.append_assoc])).1
    rw [correct]
    exact (records_prefix (show front <+: front ++ before from ⟨before, rfl⟩)).length_le
  have chain : history.chain = links front ++ links tail := by
    simp [History.chain, ← joined, links]
  rw [chain, List.map_append]
  refine ⟨by simp, ?_, ?_⟩
  · have frontTaken : ((links front).map Link.at ++ (links tail).map Link.at).take
        (links front).length = (links front).map Link.at := by simp
    rw [frontTaken, List.getLast?_map]
    cases last : (links front).getLast? with
    | none => rfl
    | some link =>
      simpa only [Option.map_some, Option.all_some, decide_eq_true_eq] using
        earlier (List.mem_of_getLast? last)
  · rw [List.getElem?_append_right (by simp), List.length_map, Nat.sub_self, List.getElem?_map]
    cases next : (links tail)[0]? with
    | none => rfl
    | some link =>
      simpa only [Option.map_some, Option.all_some, decide_eq_true_eq] using
        later (List.mem_of_getElem? next)

/-- HV3. A verified head names an actual publication cut and authenticates
    its record root. -/
theorem head_sound {hash : Hashing Digest} {history : History Payload Digest}
    {valid : Nat → Round Digest → Signature → Bool} (crypto : HistoryCrypto hash history valid)
    (publication : Publication history) {chain : VerifiedChain Digest}
    (agrees : ChainAgrees history chain) {cert : Certificate Digest Signature}
    (verified : verifyHead hash valid chain cert = true) :
    cert.statement.size ≤ history.leaves.length ∧
    cert.statement.root = Merkle.mth hash.records (history.leaves.take cert.statement.size) ∧
    CutOK (history.chain.map Link.at) cert.statement.size cert.statement.link := by
  have holds := verifyHead_holds crypto agrees verified
  have ⟨size, root⟩ := holds.size_root
  obtain ⟨front, present, eq⟩ := holds
  exact ⟨size, root, by rw [eq]; exact publication front present⟩

def CutAgrees (hash : Hashing Digest) (history : History Payload Digest)
    (cut : VerifiedCut Digest) : Prop :=
  ChainAgrees history cut.chain ∧ cut.end_ ≤ history.leaves.length ∧
    cut.root = Merkle.mth hash.records (history.leaves.take cut.end_)

private theorem consistency_bound {hash : Merkle.Hash Digest Digest} {earlier later : Nat}
    {first last : Digest} {path : List Digest}
    (verified : Merkle.verifyConsistency hash earlier later first last path = true) :
    earlier ≤ later := by
  by_cases zero : earlier = 0
  · omega
  · simp only [Merkle.verifyConsistency, ite_eq_right zero, decide_eq_true_eq] at verified
    unfold Merkle.consRoots at verified
    split at verified
    · contradiction
    · omega

/-- HV4. The consistency path narrows a verified head to the requested prefix. -/
theorem cut_sound {hash : Hashing Digest} {history : History Payload Digest}
    {valid : Nat → Round Digest → Signature → Bool} (crypto : HistoryCrypto hash history valid)
    (recordsInj : HInj hash.records) {chain : VerifiedChain Digest}
    (agrees : ChainAgrees history chain) {proof : CertifiedCut Digest Signature}
    {cut : VerifiedCut Digest} (verified : checkCut hash valid chain proof = some cut) :
    CutAgrees hash history cut := by
  unfold checkCut at verified
  split at verified
  · rename_i checks
    cases verified
    simp only [Bool.and_eq_true] at checks
    have ⟨headBound, headRoot⟩ := (verifyHead_holds crypto agrees checks.1).size_root
    have headLen : (history.leaves.take proof.head.statement.size).length = proof.head.statement.size := by
      simp [Nat.min_eq_left headBound]
    have endBound := consistency_bound checks.2
    have consistency := checks.2
    rw [headRoot] at consistency
    have root := Merkle.consistency_sound recordsInj
      (xs := history.leaves.take proof.head.statement.size) (by simpa only [headLen] using consistency)
    exact ⟨agrees, Nat.le_trans endBound headBound,
      by simpa [List.take_take, Nat.min_eq_left endBound] using root⟩
  · contradiction

/-- HV6. The archive's leaf sequence is the actual committed prefix. -/
theorem archive_sound {hash : Hashing Digest} {history : History Payload Digest}
    (recordsInj : HInj hash.records) {cut : VerifiedCut Digest} (agrees : CutAgrees hash history cut)
    {leaves : List Digest} {archive : VerifiedArchive Digest}
    (verified : checkArchive hash cut leaves = some archive) :
    archive.cut = cut ∧ archive.leaves = history.leaves.take cut.end_ := by
  unfold checkArchive at verified
  split at verified
  · rename_i checks
    cases verified
    simp only [Bool.and_eq_true, beq_iff_eq] at checks
    exact ⟨rfl, Merkle.mth_injective recordsInj (checks.2.trans agrees.2.2)⟩
  · contradiction

/-- A verified inclusion identifies the payload digest of the committed record. -/
theorem inclusion_leaf_sound {hash : Hashing Digest} {history : History Payload Digest}
    (recordsInj : HInj hash.records) {cut : VerifiedCut Digest} (agrees : CutAgrees hash history cut)
    {at_ : Nat} {leaf : Digest} {path : List Digest} {verified : VerifiedLeaf Digest}
    (checked : checkInclusion hash cut at_ leaf path = some verified) :
    ∃ payload, (records history.entries)[verified.at_ - 1]? = some payload ∧
      history.leaf payload = verified.payloadDigest ∧
      cut.chain.epochOf verified.at_ = some verified.writerEpoch := by
  unfold checkInclusion at checked
  split at checked
  · rename_i proof
    cases epoch : cut.chain.epochOf at_ with
    | none => simp [epoch] at checked
    | some e =>
      simp [epoch, Option.bind] at checked
      cases checked
      have len : (history.leaves.take cut.end_).length = cut.end_ := by
        simp [Nat.min_eq_left agrees.2.1]
      have proofEq := beq_iff_eq.mp proof
      rw [agrees.2.2] at proofEq
      have member := Merkle.inclusion_sound recordsInj
        (xs := history.leaves.take cut.end_) (by simpa only [len] using proofEq)
      have bound := (List.getElem?_eq_some_iff.mp member).1
      rw [len] at bound
      rw [List.getElem?_take_of_lt bound] at member
      simp only [History.leaves, List.getElem?_map] at member
      cases record : (records history.entries)[at_ - 1]? with
      | none => simp [record] at member
      | some payload => exact ⟨payload, rfl, by simpa [record] using member, epoch⟩
  · contradiction

omit [DecidableEq Digest] in
/-- HV7. Verified roots have one committed record history, and the authority
    chains are prefix-comparable and agree on every common link. -/
theorem no_fork {hash : Hashing Digest} {history : History Payload Digest}
    {first second : VerifiedCut Digest}
    (one : CutAgrees hash history first) (two : CutAgrees hash history second) :
    (first.chain.links <+: second.chain.links ∨ second.chain.links <+: first.chain.links) ∧
    (first.end_ ≤ second.end_ →
      first.root = Merkle.mth hash.records ((history.leaves.take second.end_).take first.end_)) ∧
    (second.end_ ≤ first.end_ →
      second.root = Merkle.mth hash.records ((history.leaves.take first.end_).take second.end_)) := by
  refine ⟨List.prefix_or_prefix_of_prefix one.1.2 two.1.2, ?_, ?_⟩
  · intro order
    simpa [List.take_take, Nat.min_eq_left order] using one.2.2
  · intro order
    simpa [List.take_take, Nat.min_eq_left order] using two.2.2

structure Anchor where
  journal : Nat
  params : Params
  initial : List RosterEntry
  deriving DecidableEq, Repr

def Anchor.genesis (anchor : Anchor) : Genesis :=
  ⟨anchor.journal, 0, 0, 0, anchor.params,
    anchor.initial.map fun entry => (entry.member, entry.zone)⟩

def Anchor.stream (anchor : Anchor) (hash : Hashing Digest) : Stream :=
  ⟨hash.truncate (hash.genesis anchor.genesis), anchor.genesis⟩

def Anchor.roster (anchor : Anchor) : Roster := anchor.initial.map fun entry => (entry, true)

structure JournalProof (Digest Signature : Type) where
  links : List (CertifiedLink Digest Signature)
  cut : Option (CertifiedCut Digest Signature)
  records : List RosterRecord
  deriving DecidableEq, Repr

structure FullAuthority (Digest Signature : Type) where
  journal : JournalProof Digest Signature
  stream : Authority Digest Signature
  deriving DecidableEq, Repr

structure VerifiedJournal (Digest : Type) where
  private mk ::
  chain : VerifiedChain Digest
  initial : Roster
  records : List RosterRecord

def VerifiedJournal.lookup (journal : VerifiedJournal Digest) : Nat → Option Roster :=
  rosterAt journal.initial journal.records

structure VerifiedAuthority (Digest : Type) where
  private mk ::
  journal : VerifiedJournal Digest
  stream : VerifiedChain Digest

def VerifiedAuthority.trustBase (authority : VerifiedAuthority Digest) : List HistoryKey :=
  (authority.journal.chain.trustBase ++ authority.stream.trustBase).eraseDups

def journalBinding (lookup : Nat → Option Roster) (link : Link) : Bool :=
  match link with
  | .reconfigure _ at_ _ _ _ rosterAt_ =>
    decide (rosterAt_ ≤ at_) && rosterBound lookup link
  | _ => true

private def checkRosterArchive (hash : Hashing Digest) (rosterLeaf : RosterRecord → Digest)
    (valid : Nat → Round Digest → Signature → Bool) (chain : VerifiedChain Digest)
    (proof : JournalProof Digest Signature) : Bool :=
  match proof.cut with
  | none => proof.records.isEmpty
  | some cert =>
    ((checkCut hash valid chain cert).bind fun cut =>
      checkArchive hash cut (proof.records.map rosterLeaf)).isSome

/-- The locally configured journal anchor authenticates the roster that is
    later used to check data-stream genesis and membership changes. -/
def verifyJournal (hash : Hashing Digest) (rosterLeaf : RosterRecord → Digest)
    (valid : Nat → Round Digest → Signature → Bool) (anchor : Anchor)
    (proof : JournalProof Digest Signature) : Option (VerifiedJournal Digest) := do
  let pin := anchor.stream hash
  let lookup := rosterAt anchor.roster proof.records
  if !(lookup proof.records.length).isSome then none
  else
    let chain ← verifyAnchoredChain hash valid pin (journalBinding lookup) proof.links
    if checkRosterArchive hash rosterLeaf valid chain proof then
      some ⟨chain, anchor.roster, proof.records⟩
    else none

def verifyFullAuthority [DecidableEq Signature] (hash : Hashing Digest)
    (rosterLeaf : RosterRecord → Digest) (valid : Nat → Round Digest → Signature → Bool)
    (anchor : Anchor) (stream : Nat) (auth : FullAuthority Digest Signature) :
    Option (VerifiedAuthority Digest) := do
  let journal ← verifyJournal hash rosterLeaf valid anchor auth.journal
  let chain ←
    if stream == journal.chain.stream.id then
      if auth.stream.genesis == anchor.genesis && auth.stream.links == auth.journal.links then
        some journal.chain
      else none
    else
      verifyAuthority hash valid anchor.journal stream journal.lookup auth.stream
  return ⟨journal, chain⟩

def verifyCut [DecidableEq Signature] (hash : Hashing Digest) (rosterLeaf : RosterRecord → Digest)
    (valid : Nat → Round Digest → Signature → Bool) (anchor : Anchor)
    (authority : FullAuthority Digest Signature) (proof : CertifiedCut Digest Signature) :
    Option (VerifiedCut Digest) := do
  let auth ← verifyFullAuthority hash rosterLeaf valid anchor proof.head.statement.stream authority
  checkCut hash valid auth.stream proof

def verifyInclusion [DecidableEq Signature] (hash : Hashing Digest)
    (rosterLeaf : RosterRecord → Digest) (valid : Nat → Round Digest → Signature → Bool)
    (anchor : Anchor) (authority : FullAuthority Digest Signature)
    (proof : CertifiedCut Digest Signature) (at_ : Nat) (leaf : Digest) (path : List Digest) :
    Option (VerifiedLeaf Digest) := do
  let cut ← verifyCut hash rosterLeaf valid anchor authority proof
  checkInclusion hash cut at_ leaf path

def verifyArchive [DecidableEq Signature] (hash : Hashing Digest)
    (rosterLeaf : RosterRecord → Digest) (valid : Nat → Round Digest → Signature → Bool)
    (anchor : Anchor) (authority : FullAuthority Digest Signature)
    (proof : CertifiedCut Digest Signature) (leaves : List Digest) :
    Option (VerifiedArchive Digest) := do
  let cut ← verifyCut hash rosterLeaf valid anchor authority proof
  checkArchive hash cut leaves

/-- HV2. The exact roster records in a verified journal proof are the
    corresponding committed records. In particular every historical roster
    lookup is the same fold restricted to its authenticated prefix. -/
theorem roster_sound {hash : Hashing Digest} {history : History RosterRecord Digest}
    {valid : Nat → Round Digest → Signature → Bool} (crypto : HistoryCrypto hash history valid)
    (recordsInj : HInj hash.records) (leafInj : HInj history.leaf)
    {anchor : Anchor} (trusted : anchor.stream hash = history.stream)
    {proof : JournalProof Digest Signature} {journal : VerifiedJournal Digest}
    (verified : verifyJournal hash history.leaf valid anchor proof = some journal) :
    ChainAgrees history journal.chain ∧
    journal.records <+: records history.entries ∧
    ∀ pos ≤ journal.records.length,
      journal.lookup pos = rosterAt anchor.roster (records history.entries) pos := by
  unfold verifyJournal at verified
  dsimp only at verified
  split at verified
  · contradiction
  · generalize lookupEq : rosterAt anchor.roster proof.records = lookup at verified
    rw [trusted] at verified
    cases checked : verifyAnchoredChain hash valid history.stream (journalBinding lookup) proof.links with
    | none => simp [checked] at verified
    | some chain =>
      have agrees := anchored_chain_sound crypto checked
      simp only [checked, bind, Option.bind] at verified
      split at verified
      · rename_i archiveChecked
        cases verified
        have recordsPrefix : proof.records <+: records history.entries := by
          unfold checkRosterArchive at archiveChecked
          cases cert : proof.cut with
          | none =>
            simp [cert] at archiveChecked
            simp [archiveChecked]
          | some head =>
            cases checkedCut : checkCut hash valid chain head with
            | none => simp [cert, checkedCut] at archiveChecked
            | some cut =>
              cases checkedArchive : checkArchive hash cut (proof.records.map history.leaf) with
              | none => simp [cert, checkedCut, checkedArchive] at archiveChecked
              | some archive =>
                have agreesCut := cut_sound crypto recordsInj agrees checkedCut
                have eq := (archive_sound recordsInj agreesCut checkedArchive).2
                have leavesEq : archive.leaves = proof.records.map history.leaf := by
                  unfold checkArchive at checkedArchive
                  split at checkedArchive
                  · cases checkedArchive; rfl
                  · contradiction
                rw [leavesEq, History.leaves, ← List.map_take] at eq
                have payloads : proof.records = (records history.entries).take cut.end_ := by
                  exact (List.map_inj_right (fun _ _ same => leafInj same)).mp eq
                rw [payloads]
                exact List.take_prefix ..
        refine ⟨agrees, recordsPrefix, ?_⟩
        intro pos bound
        have same := List.prefix_iff_eq_take.mp recordsPrefix
        change rosterAt anchor.roster proof.records pos = _
        unfold rosterAt
        rw [ite_eq_left bound, ite_eq_left (Nat.le_trans bound recordsPrefix.length_le)]
        have sameAt : proof.records.take pos = (records history.entries).take pos := by
          conv => lhs; arg 2; rw [same]
          rw [List.take_take, Nat.min_eq_left bound]
        rw [sameAt]
      · contradiction

omit [DecidableEq Digest] in
private theorem takeWhile_before_stop {A : Type} (p : A → Bool) (xs : List A) (i : Nat)
    (stop : (xs[i]?.all fun x => !p x) = true) :
    (xs.take i).takeWhile p = xs.takeWhile p := by
  by_cases bound : i < xs.length
  · have rejected : p xs[i] = false := by simpa [List.getElem?_eq_getElem bound] using stop
    have suffix : (xs.drop i).takeWhile p = [] := by
      calc
        (xs.drop i).takeWhile p = (xs[i] :: xs.drop (i + 1)).takeWhile p :=
          congrArg (List.takeWhile p) (List.drop_eq_getElem_cons bound)
        _ = [] := by simp only [List.takeWhile_cons, rejected, Bool.false_eq_true, ite_false]
    conv => rhs; arg 2; rw [← List.take_append_drop i xs]
    rw [List.takeWhile_append, suffix]
    split
    · rename_i all
      have allTaken := (List.takeWhile_prefix (l := xs.take i) p).eq_of_length all
      simp [allTaken]
    · rfl
  · rw [List.take_of_length_le (by omega)]

omit [DecidableEq Digest] in
private theorem link_epoch (links : List Link) (at_ : Nat) :
    epochAt (links.map Link.at) (links.map Link.epoch) at_ =
      ((links.takeWhile (fun l => l.at < at_)).getLast?.map Link.epoch) := by
  simp [epochAt, List.zip_map', List.takeWhile_map, List.getLast?_map, Function.comp_def]

omit [DecidableEq Digest] in
private theorem epoch_at_cut {links : List Link} {size index at_ : Nat}
    (cut : CutOK (links.map Link.at) size index) (covered : at_ ≤ size) :
    epochAt (links.map Link.at) (links.map Link.epoch) at_ =
      epochAt ((links.take index).map Link.at) ((links.take index).map Link.epoch) at_ := by
  rw [link_epoch, link_epoch]
  have stop := cut.2.2
  rw [List.getElem?_map] at stop
  have stop' : (links[index]?.all fun link => !(decide (link.at < at_))) = true := by
    cases item : links[index]? with
    | none => rfl
    | some link =>
      simp only [item, Option.map_some, Option.all_some, decide_eq_true_eq] at stop
      simp only [Option.all_some, Bool.not_eq_true', decide_eq_false_iff_not]
      omega
  rw [takeWhile_before_stop _ _ _ stop']

omit [DecidableEq Digest] in
private theorem epoch_agrees {history : History Payload Digest} {chain : VerifiedChain Digest}
    (agrees : ChainAgrees history chain) {size index at_ : Nat}
    (actualCut : CutOK (history.chain.map Link.at) size index)
    (proofCut : CutOK (chain.links.map Link.at) size index) (covered : at_ ≤ size) :
    chain.epochOf at_ = epochAt (history.chain.map Link.at) (history.chain.map Link.epoch) at_ := by
  have bound : index ≤ chain.links.length := by simpa using proofCut.1
  unfold VerifiedChain.epochOf
  rw [epoch_at_cut proofCut covered, epoch_at_cut actualCut covered, agrees.take_eq bound]

/-- HV8. Two verified chains derive the same record epoch when verified heads
    on both sides cover that LSN. -/
theorem epoch_stable {hash : Hashing Digest} {history : History Payload Digest}
    {valid : Nat → Round Digest → Signature → Bool} (crypto : HistoryCrypto hash history valid)
    (publication : Publication history) {left right : VerifiedChain Digest}
    {first second : Certificate Digest Signature}
    (one : ChainAgrees history left) (two : ChainAgrees history right)
    (firstVerified : verifyHead hash valid left first = true)
    (secondVerified : verifyHead hash valid right second = true)
    {at_ : Nat} (firstCovered : at_ ≤ first.statement.size) (secondCovered : at_ ≤ second.statement.size) :
    left.epochOf at_ = right.epochOf at_ := by
  rw [epoch_agrees one (head_sound crypto publication one firstVerified).2.2
        (verifyHead_cut firstVerified) firstCovered,
      epoch_agrees two (head_sound crypto publication two secondVerified).2.2
        (verifyHead_cut secondVerified) secondCovered]

omit [DecidableEq Digest] in
private theorem inclusion_position {hash : Merkle.Hash Digest Digest} {at_ size : Nat}
    {leaf root : Digest} {path : List Digest}
    (checked : Merkle.rootFromPath hash at_ leaf size path = some root) :
    0 < at_ ∧ at_ ≤ size := by
  unfold Merkle.rootFromPath at checked
  split at checked
  · contradiction
  · omega

/-- HV5. A verified inclusion derives the original writer epoch from the
    authenticated chain and reads the digest at the actual committed position. -/
theorem inclusion_sound {hash : Hashing Digest} {history : History Payload Digest}
    {valid : Nat → Round Digest → Signature → Bool} (crypto : HistoryCrypto hash history valid)
    (recordsInj : HInj hash.records) (publication : Publication history)
    (writerEpoch : Nat → Option Nat)
    (kernelEpoch : ∀ i payload, (records history.entries)[i - 1]? = some payload → 0 < i →
      writerEpoch i = epochAt (history.chain.map Link.at) (history.chain.map Link.epoch) i)
    {chain : VerifiedChain Digest} (agrees : ChainAgrees history chain)
    {proof : CertifiedCut Digest Signature} {cut : VerifiedCut Digest}
    (verifiedCut : checkCut hash valid chain proof = some cut)
    {at_ : Nat} {leaf : Digest} {path : List Digest} {verified : VerifiedLeaf Digest}
    (checked : checkInclusion hash cut at_ leaf path = some verified) :
    ∃ payload, (records history.entries)[verified.at_ - 1]? = some payload ∧
      history.leaf payload = verified.payloadDigest ∧
      writerEpoch verified.at_ = some verified.writerEpoch := by
  have cutAgrees := cut_sound crypto recordsInj agrees verifiedCut
  obtain ⟨payload, record, leafEq, epoch⟩ := inclusion_leaf_sound recordsInj cutAgrees checked
  refine ⟨payload, record, leafEq, ?_⟩
  have inclusionBound : 0 < verified.at_ ∧ verified.at_ ≤ cut.end_ := by
    unfold checkInclusion at checked
    split at checked
    · rename_i pathOk
      cases which : cut.chain.epochOf at_ with
      | none => simp [which] at checked
      | some found =>
        simp [which, Option.bind] at checked
        cases checked
        exact inclusion_position (beq_iff_eq.mp pathOk)
    · contradiction
  have verifiedAgain := verifiedCut
  unfold checkCut at verifiedAgain
  split at verifiedAgain
  · rename_i checks
    cases verifiedAgain
    simp only [Bool.and_eq_true] at checks
    have bound := consistency_bound checks.2
    rw [kernelEpoch _ _ record inclusionBound.1,
      ← epoch_agrees agrees (head_sound crypto publication agrees checks.1).2.2
        (verifyHead_cut checks.1) (Nat.le_trans inclusionBound.2 bound)]
    exact epoch
  · contradiction

omit [DecidableEq Digest] in
private theorem prefix_take_eq {A : Type} {xs ys : List A} (included : xs <+: ys)
    {i : Nat} (bound : i ≤ xs.length) : xs.take i = ys.take i := by
  conv => lhs; arg 2; rw [List.prefix_iff_eq_take.mp included]
  rw [List.take_take, Nat.min_eq_left bound]

omit [DecidableEq Digest] in
private theorem prefix_get_eq {A : Type} {xs ys : List A} (included : xs <+: ys)
    {i : Nat} (bound : i < xs.length) : xs[i]? = ys[i]? := by
  rw [List.getElem?_eq_getElem bound,
    List.getElem?_eq_getElem (Nat.lt_of_lt_of_le bound included.length_le), included.getElem bound]

omit [DecidableEq Digest] in
private theorem restrict_cut {actual known : List Nat} (included : known <+: actual)
    {size index : Nat} (within : index ≤ known.length) (cut : CutOK actual size index) :
    CutOK known size index := by
  refine ⟨within, ?_, ?_⟩
  · rw [prefix_take_eq included within]
    exact cut.2.1
  · by_cases present : index < known.length
    · rw [prefix_get_eq included present]
      exact cut.2.2
    · rw [List.getElem?_eq_none (by omega)]
      rfl

omit [DecidableEq Digest] in
def VerifiedChain.Extends (old new : VerifiedChain Digest) : Prop :=
  old.stream = new.stream ∧ old.links <+: new.links ∧ old.canonical <+: new.canonical

theorem verifyHead_stable {hash : Hashing Digest} {history : History Payload Digest}
    {valid : Nat → Round Digest → Signature → Bool} (crypto : HistoryCrypto hash history valid)
    (publication : Publication history) {old new : VerifiedChain Digest}
    (oldAgrees : ChainAgrees history old) (newAgrees : ChainAgrees history new)
    (extended : old.Extends new) {cert : Certificate Digest Signature}
    (verified : verifyHead hash valid old cert = true) :
    verifyHead hash valid new cert = true := by
  have cut := verifyHead_cut verified
  have bound : cert.statement.link ≤ old.links.length := by simpa using cut.1
  have actualCut := (head_sound crypto publication oldAgrees verified).2.2
  have newCut : CutOK (new.links.map Link.at) cert.statement.size cert.statement.link :=
    restrict_cut (newAgrees.2.map Link.at) (by
      simpa using Nat.le_trans bound extended.2.1.length_le) actualCut
  have samePrefix := prefix_take_eq extended.2.1 bound
  have sameEnd : old.endAt cert.statement.link = new.endAt cert.statement.link :=
    congrArg endSize samePrefix
  have sameSigners {i : Nat} (within : i ≤ old.links.length) :
      signersAt old.stream old.links i = signersAt new.stream new.links i := by
    simp [signersAt, extended.1, prefix_take_eq extended.2.1 within]
  simp only [verifyHead, headFits, Bool.and_eq_true, Bool.or_eq_true, decide_eq_true_eq] at verified ⊢
  refine ⟨⟨⟨?_, ?_⟩, ⟨⟨newCut, verified.1.2.1.2⟩, ?_⟩⟩, ?_⟩
  · simpa only [extended.1] using verified.1.1.1
  · simpa only [extended.1, samePrefix] using verified.1.1.2
  · simpa only [sameEnd] using verified.1.2.2
  · rcases verified.2 with current | canonical
    · rw [sameSigners bound] at current
      exact Or.inl (by simpa only [extended.1] using current)
    · have signed := canonical.2
      have canonEq := beq_iff_eq.mp canonical.1.2
      have canonBound := (List.getElem?_eq_some_iff.mp canonEq).1
      refine Or.inr ⟨⟨canonical.1.1, ?_⟩, ?_⟩
      · rw [← prefix_get_eq extended.2.2 canonBound]
        exact canonical.1.2
      · rw [sameSigners (show cert.statement.link - 1 ≤ old.links.length by omega)] at signed
        simpa only [extended.1] using signed

/-- HV10. Extending an already verified authority preserves a genuine
    historical cut, including its root and end. -/
theorem stable_under_extension {hash : Hashing Digest} {history : History Payload Digest}
    {valid : Nat → Round Digest → Signature → Bool} (crypto : HistoryCrypto hash history valid)
    (publication : Publication history) {old new : VerifiedChain Digest}
    (oldAgrees : ChainAgrees history old) (newAgrees : ChainAgrees history new)
    (extended : old.Extends new) {proof : CertifiedCut Digest Signature}
    {cut : VerifiedCut Digest} (verified : checkCut hash valid old proof = some cut) :
    ∃ updated, checkCut hash valid new proof = some updated ∧
      updated.end_ = cut.end_ ∧ updated.root = cut.root := by
  unfold checkCut at verified
  split at verified
  · rename_i checks
    cases verified
    simp only [Bool.and_eq_true] at checks
    have head := verifyHead_stable crypto publication oldAgrees newAgrees extended checks.1
    exact ⟨⟨new, proof.end_, proof.root⟩, by simp [checkCut, head, checks.2], rfl, rfl⟩
  · contradiction

/-- HV12, heads. A head signed at or after End covers exactly the terminal size. -/
theorem ended_head_size {hash : Hashing Digest} {valid : Nat → Round Digest → Signature → Bool}
    {chain : VerifiedChain Digest} {cert : Certificate Digest Signature}
    (verified : verifyHead hash valid chain cert = true)
    {i size : Nat} (ended : chain.endAt i = some size) (prior : i ≤ cert.statement.link) :
    cert.statement.size = size := by
  have persists : chain.endAt cert.statement.link = some size := by
    unfold VerifiedChain.endAt at ended ⊢
    obtain ⟨tail, joined⟩ := List.take_prefix_take_left (l := chain.links) prior
    rw [← joined]
    exact endSize_append ended
  simp only [verifyHead, headFits, Bool.and_eq_true, persists] at verified
  simpa using verified.1.2.2

/-- HV12, inclusion. No inclusion under a head at or after End can cover
    a position past the terminal size. -/
theorem ended_inclusion {hash : Hashing Digest} {valid : Nat → Round Digest → Signature → Bool}
    {chain : VerifiedChain Digest} {proof : CertifiedCut Digest Signature}
    {cut : VerifiedCut Digest} (verifiedCut : checkCut hash valid chain proof = some cut)
    {i size : Nat} (ended : chain.endAt i = some size) (prior : i ≤ proof.head.statement.link)
    {at_ : Nat} {leaf : Digest} {path : List Digest} {result : VerifiedLeaf Digest}
    (verified : checkInclusion hash cut at_ leaf path = some result) :
    result.at_ ≤ size := by
  unfold checkCut at verifiedCut
  split at verifiedCut
  · rename_i checks
    cases verifiedCut
    simp only [Bool.and_eq_true] at checks
    have final := ended_head_size checks.1 ended prior
    have within := consistency_bound checks.2
    unfold checkInclusion at verified
    split at verified
    · rename_i pathOk
      cases epoch : chain.epochOf at_ with
      | none => simp [epoch] at verified
      | some found =>
        simp [epoch, Option.bind] at verified
        cases verified
        have position := inclusion_position (beq_iff_eq.mp pathOk)
        exact Nat.le_trans position.2 (final ▸ within)
    · contradiction
  · contradiction

/-- A verified authority identifies the anchored journal and the requested
    stream, and its roster returns the committed journal's historical fold. -/
theorem full_authority_sound [DecidableEq Signature] {hash : Hashing Digest}
    {journalHistory : History RosterRecord Digest} {history : History Payload Digest}
    {valid : Nat → Round Digest → Signature → Bool}
    (journalCrypto : HistoryCrypto hash journalHistory valid)
    (crypto : HistoryCrypto hash history valid)
    (recordsInj : HInj hash.records) (rosterLeafInj : HInj journalHistory.leaf)
    {anchor : Anchor} (trusted : anchor.stream hash = journalHistory.stream)
    (journalBinding : anchor.journal = history.stream.genesis.journal)
    (sameId : history.stream.id = journalHistory.stream.id →
      history.stream = journalHistory.stream ∧ history.chain = journalHistory.chain)
    {auth : FullAuthority Digest Signature} {authority : VerifiedAuthority Digest}
    {built : Genesis → Prop}
    (truncInj : TruncInj built (fun g => hash.truncate (hash.genesis g)))
    (committedBuilt : built history.stream.genesis) (providedBuilt : built auth.stream.genesis)
    (committedId : hash.truncate (hash.genesis history.stream.genesis) = history.stream.id)
    (checked : verifyFullAuthority hash journalHistory.leaf valid anchor history.stream.id auth =
      some authority) :
    ChainAgrees journalHistory authority.journal.chain ∧ ChainAgrees history authority.stream ∧
    ∀ pos ≤ authority.journal.records.length,
      authority.journal.lookup pos = rosterAt anchor.roster (records journalHistory.entries) pos := by
  cases checkedJournal : verifyJournal hash journalHistory.leaf valid anchor auth.journal with
  | none => simp [verifyFullAuthority, checkedJournal] at checked
  | some journal =>
    have ⟨host, _, roster⟩ :=
      roster_sound journalCrypto recordsInj rosterLeafInj trusted checkedJournal
    simp only [verifyFullAuthority, checkedJournal, bind, Option.bind, pure] at checked
    split at checked
    · rename_i journalId
      have streams := sameId ((beq_iff_eq.mp journalId).trans (congrArg Stream.id host.1))
      split at checked
      · cases checked
        exact ⟨host, ⟨host.1.trans streams.1.symm, by rw [streams.2]; exact host.2⟩, roster⟩
      · contradiction
    · cases verified : verifyAuthority hash valid anchor.journal history.stream.id
          journal.lookup auth.stream with
      | none => simp [verified] at checked
      | some chain =>
        simp only [verified, Option.some.injEq] at checked
        subst authority
        rw [journalBinding] at verified
        exact ⟨host, authority_sound crypto truncInj committedBuilt providedBuilt committedId verified,
          roster⟩

/-- Compose the full authority check with authenticated-cut verification. -/
theorem verified_cut_sound [DecidableEq Signature] {hash : Hashing Digest}
    {history : History Payload Digest} {valid : Nat → Round Digest → Signature → Bool}
    (crypto : HistoryCrypto hash history valid) (recordsInj : HInj hash.records)
    {rosterLeaf : RosterRecord → Digest} {anchor : Anchor}
    {auth : FullAuthority Digest Signature} {proof : CertifiedCut Digest Signature}
    (authorityAgrees : ∀ authority,
      verifyFullAuthority hash rosterLeaf valid anchor proof.head.statement.stream auth =
        some authority → ChainAgrees history authority.stream)
    {cut : VerifiedCut Digest}
    (checked : verifyCut hash rosterLeaf valid anchor auth proof = some cut) :
    CutAgrees hash history cut := by
  cases established : verifyFullAuthority hash rosterLeaf valid anchor proof.head.statement.stream auth with
  | none => simp [verifyCut, established] at checked
  | some authority =>
    have cutChecked : checkCut hash valid authority.stream proof = some cut := by
      simpa [verifyCut, established, Option.bind] using checked
    exact cut_sound crypto recordsInj (authorityAgrees authority established) cutChecked

omit [DecidableEq Digest] in
theorem shared_links_agree {hash : Hashing Digest} {history : History Payload Digest}
    {first second : VerifiedCut Digest}
    (one : CutAgrees hash history first) (two : CutAgrees hash history second)
    {i : Nat} (inFirst : i < first.chain.links.length) (inSecond : i < second.chain.links.length) :
    first.chain.links[i]? = second.chain.links[i]? :=
  (prefix_get_eq one.1.2 inFirst).trans (prefix_get_eq two.1.2 inSecond).symm

/-- HV10, archives. A checked archive verifies under an extending authority
    with the same records, end, and root. -/
theorem archive_stable {hash : Hashing Digest} {history : History Payload Digest}
    {valid : Nat → Round Digest → Signature → Bool} (crypto : HistoryCrypto hash history valid)
    (publication : Publication history) {old new : VerifiedChain Digest}
    (oldAgrees : ChainAgrees history old) (newAgrees : ChainAgrees history new)
    (extended : old.Extends new) {proof : CertifiedCut Digest Signature}
    {cut : VerifiedCut Digest} (verified : checkCut hash valid old proof = some cut)
    {leaves : List Digest} {archive : VerifiedArchive Digest}
    (checked : checkArchive hash cut leaves = some archive) :
    ∃ updated refreshed, checkCut hash valid new proof = some updated ∧
      checkArchive hash updated leaves = some refreshed ∧ refreshed.leaves = archive.leaves := by
  obtain ⟨updated, verifiedNew, endEq, rootEq⟩ :=
    stable_under_extension crypto publication oldAgrees newAgrees extended verified
  unfold checkArchive at checked
  split at checked
  · rename_i checks
    cases checked
    exact ⟨updated, ⟨updated, leaves⟩, verifiedNew,
      by simpa [checkArchive, endEq, rootEq] using checks, rfl⟩
  · contradiction

/-- HV10, inclusions. Extending the authority also preserves the derived
    writer epoch of an already verified record. -/
theorem inclusion_stable {hash : Hashing Digest} {history : History Payload Digest}
    {valid : Nat → Round Digest → Signature → Bool} (crypto : HistoryCrypto hash history valid)
    (publication : Publication history) {old new : VerifiedChain Digest}
    (oldAgrees : ChainAgrees history old) (newAgrees : ChainAgrees history new)
    (extended : old.Extends new) {proof : CertifiedCut Digest Signature}
    {cut : VerifiedCut Digest} (verified : checkCut hash valid old proof = some cut)
    {at_ : Nat} {leaf : Digest} {path : List Digest} {inclusion : VerifiedLeaf Digest}
    (checked : checkInclusion hash cut at_ leaf path = some inclusion) :
    ∃ updated, checkCut hash valid new proof = some updated ∧
      checkInclusion hash updated at_ leaf path = some inclusion := by
  obtain ⟨updated, verifiedNew, endEq, rootEq⟩ :=
    stable_under_extension crypto publication oldAgrees newAgrees extended verified
  have original := verified
  unfold checkCut at original
  split at original
  · rename_i checks
    cases original
    simp only [Bool.and_eq_true] at checks
    have result := verifiedNew
    unfold checkCut at result
    split at result
    · rename_i checksNew
      cases result
      simp only [Bool.and_eq_true] at checksNew
      unfold checkInclusion at checked
      split at checked
      · rename_i pathOk
        cases epoch : old.epochOf at_ with
        | none => simp [epoch] at checked
        | some found =>
          simp [epoch, Option.bind] at checked
          cases checked
          have position := inclusion_position (beq_iff_eq.mp pathOk)
          have covered := Nat.le_trans position.2 (consistency_bound checks.2)
          have sameEpoch := epoch_stable crypto publication oldAgrees newAgrees
            checks.1 checksNew.1 covered covered
          have sameStream : old.stream.id = new.stream.id := congrArg Stream.id extended.1
          refine ⟨⟨new, proof.end_, proof.root⟩, verifiedNew, ?_⟩
          simp [checkInclusion, beq_iff_eq.mp pathOk, ← sameEpoch, epoch, ← sameStream]
      · contradiction
    · contradiction
  · contradiction

end Logkeeper.Attest
