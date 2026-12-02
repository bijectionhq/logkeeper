import Logkeeper.Attest.Keeper

/-! Verification extends a chain one certified link at a time. Every step
    checks its certificate under the ensemble established by the previous steps. -/

namespace Logkeeper.Attest

open Kernel

structure RosterEntry where
  member : Member
  zone : Zone
  attestationKey : Option Nat
  deriving DecidableEq, Repr

inductive RosterRecord where
  | enroll (entry : RosterEntry)
  | retire (keeper : KeeperId)
  | rotate (entry : RosterEntry)
  deriving DecidableEq, Repr

abbrev Roster := List (RosterEntry × Bool)

def rosterLookup (roster : Roster) (keeper : KeeperId) : Option RosterEntry :=
  (roster.find? (fun (entry, active) => active && entry.member.keeper == keeper)).map Prod.fst

private def rosterHasKey (roster : Roster) (key : HistoryKey) : Bool :=
  roster.any (fun item => item.1.member.key == key)

private def deactivate (roster : Roster) (keeper : KeeperId) : Roster :=
  roster.map fun (entry, active) => (entry, active && entry.member.keeper != keeper)

def rosterStepGuard (enrolling seen active : Bool) : Bool :=
  if enrolling then !seen else active

def rosterStep (roster : Roster) (record : RosterRecord) : Option Roster :=
  match record with
  | .enroll entry =>
    if entry.member.keeper != 0 && !rosterHasKey roster entry.member.key &&
        rosterStepGuard true (roster.any fun item => item.1.member.keeper == entry.member.keeper) false then
      some ((entry, true) :: roster)
    else none
  | .retire keeper =>
    if rosterStepGuard false true (rosterLookup roster keeper).isSome then some (deactivate roster keeper) else none
  | .rotate entry =>
    let active := rosterLookup roster entry.member.keeper
    if rosterStepGuard false true active.isSome then do
      let previous ← active
      if entry != previous && entry.zone == previous.zone &&
          (entry.member.key == previous.member.key || !rosterHasKey roster entry.member.key) then
        some ((entry, true) :: deactivate roster entry.member.keeper)
      else none
    else none

def rosterAt (initial : Roster) (records : List RosterRecord) (size : Nat) : Option Roster :=
  if size ≤ records.length then (records.take size).foldlM rosterStep initial else none

def rosterMember (roster : Roster) (member : Member) (zone : Zone) : Bool :=
  ((rosterLookup roster member.keeper).map fun entry => (entry.member, entry.zone)) ==
    some (member, zone)

structure CertifiedLink (Digest Signature : Type) where
  link : LinkEnvelope Digest
  certificate : Certificate Digest Signature
  deriving DecidableEq, Repr

structure Authority (Digest Signature : Type) where
  genesis : Genesis
  links : List (CertifiedLink Digest Signature)
  deriving DecidableEq, Repr

structure VerifiedChain (Digest : Type) where
  private mk ::
  stream : Stream
  links : List Link
  canonical : List (Committed Digest)
  deriving DecidableEq, Repr

namespace VerifiedChain

def ensemble (chain : VerifiedChain Digest) (index : Nat) : Ensemble :=
  (chain.links.take index).foldl applyLink chain.stream.genesis.members

def epoch (chain : VerifiedChain Digest) (index : Nat) : Option Nat :=
  chainEpoch (chain.links.take index)

def endAt (chain : VerifiedChain Digest) (index : Nat) : Option Nat :=
  endSize (chain.links.take index)

def epochOf (chain : VerifiedChain Digest) (at_ : Nat) : Option Nat :=
  epochAt (chain.links.map Link.at) (chain.links.map Link.epoch) at_

def trustBase (chain : VerifiedChain Digest) : List HistoryKey :=
  ((List.range (chain.links.length + 1)).flatMap fun index =>
    (members (chain.ensemble index)).map Member.key).eraseDups

end VerifiedChain

def genesisOk (idMatches journalMatches membersEnrolled paramsValid ensembleValid : Bool) : Bool :=
  idMatches && journalMatches && membersEnrolled && paramsValid && ensembleValid

def stepRule (sameStream nextIndex previousMatches validNext certified rosterMatches : Bool) : Bool :=
  sameStream && nextIndex && previousMatches && validNext && certified && rosterMatches

private def lastAt (links : List Link) : Nat := (links.getLast?.map Link.at).getD 0

def linkRules (genesis : Genesis) (chain : List Link) (link : Link) : Bool :=
  decide (lastAt chain ≤ link.at) &&
    (match endSize chain with
      | none => true
      | some size => decide (link.at = size)) &&
    decide (ValidLink genesis chain link.at link)

variable {Digest Signature Payload : Type}

def genesisWellFormed (g : Genesis) : Bool :=
  decide (3 ≤ g.params.n ∧ g.params.n % 2 = 1 ∧ g.members.length = g.params.n ∧
    Distinct g.members ∧ DomainOK g.members g.params.f)

def verifyGenesis (hash : Hashing Digest) (journal stream : Nat) (lookup : Nat → Option Roster)
    (genesis : Genesis) : Bool :=
  genesisOk (hash.truncate (hash.genesis genesis) == stream) (genesis.journal == journal)
    ((lookup genesis.rosterAt).any fun roster =>
      genesis.members.all fun (member, zone) => rosterMember roster member zone)
    (decide (10000 ≤ genesis.params.quietMs)) (genesisWellFormed genesis)

/-- HV14. A stream ID and the truncation premise identify the whole genesis, including Params. -/
theorem genesis_unique {hash : Hashing Digest} {journal stream : Nat} {lookup : Nat → Option Roster}
    {a b : Genesis} {built : Genesis → Prop}
    (truncInj : TruncInj built (fun g => hash.truncate (hash.genesis g)))
    (builtA : built a) (builtB : built b)
    (first : verifyGenesis hash journal stream lookup a = true)
    (second : verifyGenesis hash journal stream lookup b = true) : a = b := by
  simp only [verifyGenesis, genesisOk, Bool.and_eq_true, beq_iff_eq] at first second
  exact truncInj builtA builtB (first.1.1.1.1.trans second.1.1.1.1.symm)

def rosterBound (lookup : Nat → Option Roster) : Link → Bool
  | .reconfigure _ _ _ member zone at_ => (lookup at_).any fun roster => rosterMember roster member zone
  | _ => true

def verifyLink [DecidableEq Digest] (hash : Hashing Digest)
    (valid : Nat → Round Digest → Signature → Bool) (stream : Stream)
    (rosterMatches : Link → Bool) (chain : List Link) (candidate : CertifiedLink Digest Signature) :
    Bool :=
  let link := candidate.link
  let cert := candidate.certificate
  let stmt := cert.statement
  let canonical := stmt.stream = stream.id ∧ stmt.size = link.body.at ∧
    stmt.link = link.index ∧ stmt.digest = hash.link link
  let nonempty := (stmt.size == 0) == (stmt.root == hash.records .empty)
  let signed := Certificate.verifyCertificate hash.rounds valid
    (signersAt stream chain chain.length) stream.genesis.params.f cert
  stepRule (link.stream == stream.id) (link.index == chain.length + 1)
    (link.previous == chainDigest hash stream chain) (linkRules stream.genesis chain link.body)
    (decide canonical && nonempty && signed) (rosterMatches link.body)

def verifiedLinks [DecidableEq Digest] (hash : Hashing Digest)
    (valid : Nat → Round Digest → Signature → Bool) (stream : Stream)
    (rosterMatches : Link → Bool) (chain : List Link) :
    List (CertifiedLink Digest Signature) → Bool
  | [] => true
  | candidate :: remaining =>
    verifyLink hash valid stream rosterMatches chain candidate &&
      verifiedLinks hash valid stream rosterMatches (chain ++ [candidate.link.body]) remaining

def certifiedBodies (proof : List (CertifiedLink Digest Signature)) : List Link :=
  proof.map fun candidate => candidate.link.body

/-- Journal verification starts from the configured anchor. Once its archive
    has authenticated the roster, the caller checks each journal roster binding. -/
def verifyAnchoredChain [DecidableEq Digest] (hash : Hashing Digest)
    (valid : Nat → Round Digest → Signature → Bool) (stream : Stream)
    (rosterMatches : Link → Bool) (proof : List (CertifiedLink Digest Signature)) :
    Option (VerifiedChain Digest) :=
  if verifiedLinks hash valid stream rosterMatches [] proof then
    some ⟨stream, certifiedBodies proof, proof.map fun link => link.certificate.statement⟩
  else none

def verifyAuthority [DecidableEq Digest] (hash : Hashing Digest)
    (valid : Nat → Round Digest → Signature → Bool) (journal stream : Nat)
    (lookup : Nat → Option Roster) (authority : Authority Digest Signature) :
    Option (VerifiedChain Digest) :=
  if verifyGenesis hash journal stream lookup authority.genesis then
    verifyAnchoredChain hash valid ⟨stream, authority.genesis⟩ (rosterBound lookup) authority.links
  else none

/-- The assumptions about signatures and theft are indexed by the actual
    committed history. They supply no theft budget for an unverified ensemble. -/
structure HistoryCrypto (hash : Hashing Digest) (history : History Payload Digest)
    (valid : Nat → Round Digest → Signature → Bool) where
  views : CommittedViews history
  released : List (Batch Digest)
  stolen : Nat → Bool
  unforgeable : EUF valid (Signed hash views released) stolen
  roundsInjective : HInj hash.rounds
  linksInjective : HInj hash.link
  keys : ∀ index ≤ history.chain.length,
    Certificate.AKeys history.stream.genesis.params.f stolen
      (signersAt history.stream history.chain index)

theorem verifiedLinks_sound [DecidableEq Digest] {hash : Hashing Digest}
    {history : History Payload Digest} {valid : Nat → Round Digest → Signature → Bool}
    (crypto : HistoryCrypto hash history valid) (rosterMatches : Link → Bool)
    {chain : List Link} (known : chain <+: history.chain)
    {proof : List (CertifiedLink Digest Signature)}
    (verified : verifiedLinks hash valid history.stream rosterMatches chain proof = true) :
    chain ++ certifiedBodies proof <+: history.chain := by
  induction proof generalizing chain with
  | nil => simpa [certifiedBodies] using known
  | cons candidate rest ih =>
    simp only [verifiedLinks, Bool.and_eq_true] at verified
    have facts := verified.1
    simp only [verifyLink, stepRule, Bool.and_eq_true, beq_iff_eq, decide_eq_true_eq] at facts
    obtain ⟨⟨⟨⟨⟨sameStream, nextIndex⟩, previous⟩, _⟩, ⟨canonical, _⟩, signed⟩, _⟩ := facts
    have keys := crypto.keys chain.length known.length_le
    unfold signersAt at keys
    rw [← List.prefix_iff_eq_take.mp known] at keys
    have holds := certified_holds crypto.views keys crypto.unforgeable crypto.roundsInjective canonical.1 (by simpa [signersAt] using signed)
    obtain ⟨front, frontPrefix, statementEq⟩ := holds
    have frontChain : links front <+: history.chain := links_prefix frontPrefix
    have lengthEq : (links front).length = chain.length + 1 := by
      exact (congrArg Committed.link statementEq).symm.trans (canonical.2.2.1.trans nextIndex)
    have digestEq : chainDigest hash history.stream (links front) = hash.link candidate.link :=
      (congrArg Committed.digest statementEq).symm.trans canonical.2.2.2
    have nextPrefix : chain ++ [candidate.link.body] <+: history.chain := by
      have takeFront : (links front).take chain.length = chain := by
        rw [List.prefix_iff_eq_take.mp frontChain, List.take_take, Nat.min_eq_left (by omega),
          ← List.prefix_iff_eq_take.mp known]
      obtain ⟨last, split⟩ : ∃ last, links front = chain ++ [last] := by
        have atLast : chain.length < (links front).length := by omega
        refine ⟨(links front)[chain.length], ?_⟩
        calc
          links front = (links front).take (chain.length + 1) := by rw [← lengthEq, List.take_length]
          _ = chain ++ [(links front)[chain.length]] := by
            rw [List.take_succ_eq_append_getElem atLast, takeFront]
      rw [split, chainDigest_append] at digestEq
      have bodyEq := congrArg LinkEnvelope.body (crypto.linksInjective digestEq)
      rwa [← bodyEq, ← split]
    simpa [certifiedBodies, List.append_assoc] using ih nextPrefix verified.2

/-- HV1, anchor base. A successfully checked chain is a prefix of the actual
    chain. The journal and data-stream cases use the same induction. -/
theorem anchored_chain_sound [DecidableEq Digest] {hash : Hashing Digest}
    {history : History Payload Digest} {valid : Nat → Round Digest → Signature → Bool}
    (crypto : HistoryCrypto hash history valid) {rosterMatches : Link → Bool}
    {proof : List (CertifiedLink Digest Signature)} {chain : VerifiedChain Digest}
    (verified : verifyAnchoredChain hash valid history.stream rosterMatches proof = some chain) :
    chain.stream = history.stream ∧ chain.links <+: history.chain := by
  unfold verifyAnchoredChain at verified
  split at verified
  · rename_i checked
    cases verified
    exact ⟨rfl, by simpa using
      verifiedLinks_sound crypto rosterMatches List.nil_prefix checked⟩
  · contradiction

def ChainAgrees (history : History Payload Digest) (chain : VerifiedChain Digest) : Prop :=
  chain.stream = history.stream ∧ chain.links <+: history.chain

theorem ChainAgrees.take_eq {history : History Payload Digest} {chain : VerifiedChain Digest}
    (agrees : ChainAgrees history chain) {i : Nat} (bound : i ≤ chain.links.length) :
    chain.links.take i = history.chain.take i := by
  rw [List.prefix_iff_eq_take.mp agrees.2, List.take_take]
  congr 1
  have lengthEq : (history.chain.take chain.links.length).length = chain.links.length := by
    simp [Nat.min_eq_left agrees.2.length_le]
  simpa [lengthEq] using Nat.min_eq_left bound

/-- HV1. Verification from an authenticated roster identifies the committed
    genesis and link prefix. -/
theorem authority_sound [DecidableEq Digest] {hash : Hashing Digest}
    {history : History Payload Digest} {valid : Nat → Round Digest → Signature → Bool}
    (crypto : HistoryCrypto hash history valid) {lookup : Nat → Option Roster}
    {authority : Authority Digest Signature} {chain : VerifiedChain Digest}
    {built : Genesis → Prop}
    (truncInj : TruncInj built (fun g => hash.truncate (hash.genesis g)))
    (committedBuilt : built history.stream.genesis) (providedBuilt : built authority.genesis)
    (committedId : hash.truncate (hash.genesis history.stream.genesis) = history.stream.id)
    (verified : verifyAuthority hash valid history.stream.genesis.journal history.stream.id
      lookup authority = some chain) : ChainAgrees history chain := by
  unfold verifyAuthority at verified
  split at verified
  · rename_i genesisChecked
    have facts := genesisChecked
    simp only [verifyGenesis, genesisOk, Bool.and_eq_true, beq_iff_eq] at facts
    have genesisEq := truncInj providedBuilt committedBuilt (facts.1.1.1.1.trans committedId.symm)
    have streamEq : ({id := history.stream.id, genesis := authority.genesis} : Stream) =
        history.stream := by rw [genesisEq]
    rw [streamEq] at verified
    exact anchored_chain_sound crypto verified
  · contradiction

/-- At every verified index, the ensemble, epoch, and End are the ones
    assigned by the committed chain from the same genesis. -/
theorem authority_state_agrees {history : History Payload Digest} {chain : VerifiedChain Digest}
    (agrees : ChainAgrees history chain) {index : Nat} (bound : index ≤ chain.links.length) :
    chain.ensemble index = (history.chain.take index).foldl applyLink history.stream.genesis.members ∧
    chain.epoch index = chainEpoch (history.chain.take index) ∧
    chain.endAt index = endSize (history.chain.take index) := by
  simp [VerifiedChain.ensemble, VerifiedChain.epoch, VerifiedChain.endAt, agrees.1,
    agrees.take_eq bound]

theorem verifiedLinks_append [DecidableEq Digest] (hash : Hashing Digest)
    (valid : Nat → Round Digest → Signature → Bool) (stream : Stream) (rosterMatches : Link → Bool)
    (chain : List Link) (a b : List (CertifiedLink Digest Signature)) :
    verifiedLinks hash valid stream rosterMatches chain (a ++ b) =
      (verifiedLinks hash valid stream rosterMatches chain a &&
        verifiedLinks hash valid stream rosterMatches (chain ++ certifiedBodies a) b) := by
  induction a generalizing chain with
  | nil => simp [verifiedLinks, certifiedBodies]
  | cons link rest ih =>
    simp [verifiedLinks, ih, certifiedBodies, List.append_assoc, Bool.and_assoc]

private theorem next_domain (genesis : Genesis) (chain : List Link) (link : Link)
    (prior : DomainOK (chain.foldl applyLink genesis.members) genesis.params.f)
    (next : linkRules genesis chain link = true) :
    DomainOK ((chain ++ [link]).foldl applyLink genesis.members) genesis.params.f := by
  simp only [List.foldl_append, List.foldl_cons, List.foldl_nil]
  cases link with
  | «seal» _ _ _ _ => exact prior
  | end_ _ _ => exact prior
  | reconfigure _ _ _ _ _ _ =>
    simp only [linkRules, Bool.and_eq_true, decide_eq_true_eq, ValidLink] at next
    exact next.2.2.2.2.2.2

private theorem verified_tip_domains [DecidableEq Digest] {hash : Hashing Digest}
    {valid : Nat → Round Digest → Signature → Bool} {stream : Stream} {rosterMatches : Link → Bool}
    {chain : List Link} {proof : List (CertifiedLink Digest Signature)}
    (prior : DomainOK (chain.foldl applyLink stream.genesis.members) stream.genesis.params.f)
    (checked : verifiedLinks hash valid stream rosterMatches chain proof = true) :
    DomainOK ((chain ++ certifiedBodies proof).foldl applyLink stream.genesis.members)
      stream.genesis.params.f := by
  induction proof generalizing chain with
  | nil => simpa [certifiedBodies] using prior
  | cons candidate rest ih =>
    simp only [verifiedLinks, Bool.and_eq_true] at checked
    have facts := checked.1
    simp only [verifyLink, stepRule, Bool.and_eq_true] at facts
    simpa [certifiedBodies, List.append_assoc] using
      ih (next_domain stream.genesis chain candidate.link.body prior facts.1.1.2) checked.2

/-- HV13. Every verified ensemble satisfies the per-zone bound. -/
theorem domains_verified [DecidableEq Digest] {hash : Hashing Digest}
    {valid : Nat → Round Digest → Signature → Bool} {stream : Stream} {rosterMatches : Link → Bool}
    {proof : List (CertifiedLink Digest Signature)} {chain : VerifiedChain Digest}
    (genesisDomains : DomainOK stream.genesis.members stream.genesis.params.f)
    (verified : verifyAnchoredChain hash valid stream rosterMatches proof = some chain)
    (index : Nat) :
    DomainOK (chain.ensemble index) chain.stream.genesis.params.f := by
  unfold verifyAnchoredChain at verified
  split at verified
  · rename_i checked
    cases verified
    have selected : verifiedLinks hash valid stream rosterMatches [] (proof.take index) = true := by
      rw [← List.take_append_drop index proof, verifiedLinks_append, Bool.and_eq_true] at checked
      exact checked.1
    have domains := verified_tip_domains (chain := []) genesisDomains selected
    simpa [VerifiedChain.ensemble, certifiedBodies, List.map_take] using domains
  · contradiction

/-- Shared-prefix interpretation supplies a witness for each link's roster binding. -/
theorem anchored_roster_bindings [DecidableEq Digest] {hash : Hashing Digest}
    {valid : Nat → Round Digest → Signature → Bool} {stream : Stream} {bindRoster : Link → Bool}
    {proof : List (CertifiedLink Digest Signature)} {chain : VerifiedChain Digest}
    (checked : verifyAnchoredChain hash valid stream bindRoster proof = some chain) :
    ∀ link ∈ chain.links, bindRoster link = true := by
  have every {known : List Link} {proof : List (CertifiedLink Digest Signature)}
      (checked : verifiedLinks hash valid stream bindRoster known proof = true) :
      ∀ link ∈ certifiedBodies proof, bindRoster link = true := by
    induction proof generalizing known with
    | nil => simp [certifiedBodies]
    | cons candidate rest ih =>
      simp only [verifiedLinks, Bool.and_eq_true] at checked
      intro link present
      rcases List.mem_cons.mp present with this | later
      · have result := checked.1
        simp only [verifyLink, stepRule, Bool.and_eq_true] at result
        exact this ▸ result.2
      · exact ih checked.2 _ later
  unfold verifyAnchoredChain at checked
  split at checked
  · rename_i verified
    cases checked
    exact every verified
  · contradiction

def isEnd : Link → Bool
  | .end_ .. => true
  | _ => false

private theorem terminalLink {g : Genesis} {chain : List Link} {link : Link} {size : Nat}
    (ended : endSize chain = some size) (valid : linkRules g chain link = true) :
    link.at = size ∧ isEnd link = false := by
  simp only [linkRules, Bool.and_eq_true, ended, decide_eq_true_eq] at valid
  refine ⟨valid.1.2, ?_⟩
  cases link with
  | «seal» _ _ _ _ => rfl
  | reconfigure _ _ _ _ _ _ => rfl
  | end_ _ _ =>
    have impossible := valid.2
    simp [ValidLink, ended] at impossible

theorem endSize_append {chain tail : List Link} {size : Nat} (ended : endSize chain = some size) :
    endSize (chain ++ tail) = some size := by
  unfold endSize at ended ⊢
  simp [ended]

private theorem verified_trailing_links [DecidableEq Digest] {hash : Hashing Digest}
    {valid : Nat → Round Digest → Signature → Bool} {stream : Stream} {bindRoster : Link → Bool}
    {chain : List Link} {proof : List (CertifiedLink Digest Signature)} {size : Nat}
    (ended : endSize chain = some size)
    (checked : verifiedLinks hash valid stream bindRoster chain proof = true) :
    ∀ link ∈ certifiedBodies proof, link.at = size ∧
      isEnd link = false := by
  induction proof generalizing chain with
  | nil => simp [certifiedBodies]
  | cons candidate rest ih =>
    simp only [verifiedLinks, Bool.and_eq_true] at checked
    intro link present
    rcases List.mem_cons.mp present with this | later
    · have facts := checked.1
      simp only [verifyLink, stepRule, Bool.and_eq_true] at facts
      exact this ▸ terminalLink ended facts.1.1.2
    · exact ih (endSize_append ended) checked.2 _ later

/-- HV12, links. After End, every verified link stays at the terminal size
    and is a Seal or a Reconfigure. -/
theorem end_terminal [DecidableEq Digest] {hash : Hashing Digest}
    {valid : Nat → Round Digest → Signature → Bool} {stream : Stream} {bindRoster : Link → Bool}
    {proof : List (CertifiedLink Digest Signature)} {chain : VerifiedChain Digest}
    (checked : verifyAnchoredChain hash valid stream bindRoster proof = some chain)
    {i size : Nat} (ended : chain.endAt i = some size) :
    ∀ link ∈ chain.links.drop i, link.at = size ∧
      isEnd link = false := by
  unfold verifyAnchoredChain at checked
  split at checked
  · rename_i verified
    cases checked
    rw [← List.take_append_drop i proof, verifiedLinks_append, Bool.and_eq_true] at verified
    have initial : endSize ([] ++ certifiedBodies (proof.take i)) = some size := by
      simpa [VerifiedChain.endAt, certifiedBodies, List.map_take] using ended
    simpa [certifiedBodies, List.map_drop] using verified_trailing_links initial verified.2
  · contradiction

/-- The kernel's link validation never decreases the epoch. -/
theorem validLink_epoch_monotone {genesis : Genesis} {chain : List Link} {size : Nat} {link : Link}
    (valid : ValidLink genesis chain size link) :
    (chainEpoch chain).getD 0 ≤ link.epoch := by
  cases link with
  | «seal» epoch _ _ _ =>
    have ordered := valid.2
    cases before : chainEpoch chain with
    | none => simp [Link.epoch]
    | some previous =>
      simp only [before, Option.all_some, decide_eq_true_eq] at ordered
      exact Nat.le_of_lt ordered
  | reconfigure _ _ _ _ _ _ =>
    simp [valid.2.1, Link.epoch]
  | end_ _ _ =>
    simp [valid.2.1, Link.epoch]

private theorem epoch_prefix_monotone (genesis : Genesis) (chain : List Link)
    (legal : ∀ i link, chain[i]? = some link → ValidLink genesis (chain.take i) link.at link)
    {i j : Nat} (order : i ≤ j) (within : j ≤ chain.length) :
    (chainEpoch (chain.take i)).getD 0 ≤ (chainEpoch (chain.take j)).getD 0 := by
  induction j with
  | zero => have eq : i = 0 := by omega
            exact eq ▸ Nat.le_refl _
  | succ previous ih =>
    by_cases earlier : i ≤ previous
    · have exists_ : previous < chain.length := by omega
      have valid := legal previous chain[previous] (List.getElem?_eq_getElem exists_)
      apply Nat.le_trans (ih earlier (by omega))
      rw [List.take_succ_eq_append_getElem exists_]
      simp only [chainEpoch, List.getLast?_append, List.getLast?_singleton,
        Option.some_or, Option.map_some, Option.getD_some]
      exact validLink_epoch_monotone valid
    · have eq : i = previous + 1 := by omega
      exact eq ▸ Nat.le_refl _

/-- HV9. The chain tip is an epoch lower bound. The committed kernel's
    ValidLink law supplies the only epoch-order hypothesis. -/
theorem lower_bound {history : History Payload Digest} {chain : VerifiedChain Digest}
    (agrees : ChainAgrees history chain)
    (kernelLinks : ∀ i link, history.chain[i]? = some link →
      ValidLink history.stream.genesis (history.chain.take i) link.at link) :
    (chain.epoch chain.links.length).getD 0 ≤ (chainEpoch history.chain).getD 0 := by
  have within := agrees.2.length_le
  have mono := epoch_prefix_monotone history.stream.genesis history.chain kernelLinks within
    (Nat.le_refl history.chain.length)
  simpa [VerifiedChain.epoch, agrees.take_eq (Nat.le_refl chain.links.length)] using mono

end Logkeeper.Attest
