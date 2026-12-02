import Logkeeper.Attest.Statement

namespace Logkeeper.Attest

structure Share (Digest Signature : Type) where
  keeper : Nat
  roundSize : Nat
  index : Nat
  path : List Digest
  signature : Signature
  deriving DecidableEq, Repr

structure Certificate (Digest Signature : Type) where
  statement : Committed Digest
  shares : List (Share Digest Signature)
  deriving DecidableEq, Repr

namespace Certificate

abbrev Signer := Nat × Nat

def quorum (count f : Nat) (allMembers distinct signaturesOk : Bool) : Bool :=
  decide (f < count) && allMembers && distinct && signaturesOk

/-- A-keys applies to each ensemble on the actual committed chain, including
    past ones, with a fixed set of ever-stolen keys. -/
def AKeys (f : Nat) (stolen : Nat → Bool) (ensemble : List Signer) : Prop :=
  ensemble.length = 2 * f + 1 ∧ ensemble.countP (fun signer => stolen signer.2) ≤ f

/-- HC1. A distinct eligible quorum contains a never-stolen key. -/
theorem quorum_has_honest {f : Nat} {ensemble signers : List Signer} {stolen : Nat → Bool}
    (keys : AKeys f stolen ensemble) (configured : signers ⊆ ensemble)
    (distinct : (signers.map Prod.fst).Nodup) (majority : f < signers.length) :
    ∃ signer ∈ signers, Honest stolen signer.2 := by
  apply Classical.byContradiction
  intro noHonest
  have nodup : signers.Nodup := List.Pairwise.of_map Prod.fst (fun a b different same => different (congrArg Prod.fst same)) distinct
  have subset : signers ⊆ ensemble.filter (fun signer => stolen signer.2) := by
    intro signer present
    refine List.mem_filter.mpr ⟨configured present, ?_⟩
    cases compromised : stolen signer.2
    · exact False.elim (noHonest ⟨signer, present, compromised⟩)
    · rfl
  have count := nodup.length_le_of_subset subset
  rw [← List.countP_eq_length_filter] at count
  have bound := keys.2
  omega

variable {Digest Signature : Type}

def recoverRound (hash : Merkle.Hash (Committed Digest) Digest)
    (statement : Committed Digest) (share : Share Digest Signature) : Option (Round Digest) := do
  let root ← Merkle.rootFromPath hash (share.index + 1) statement share.roundSize share.path
  return ⟨share.keeper, share.roundSize, root⟩

def eligible (ensemble : List Signer) (keeper : Nat) : Option Signer :=
  ensemble.find? (fun signer => signer.1 == keeper)

def verifyCertificate (hash : Merkle.Hash (Committed Digest) Digest)
    (valid : Nat → Round Digest → Signature → Bool) (ensemble : List Signer) (f : Nat)
    (cert : Certificate Digest Signature) : Bool :=
  let signers := cert.shares.filterMap (fun share => eligible ensemble share.keeper)
  quorum cert.shares.length f (signers.length == cert.shares.length)
    (decide (signers.map Prod.fst).Nodup)
    (cert.shares.all fun share =>
      ((eligible ensemble share.keeper).bind fun signer =>
        (recoverRound hash cert.statement share).map fun message =>
          valid signer.2 message share.signature).getD false)

/-- Cryptographic part of HC2. A verified certificate has an honestly issued
    round and its claimed statement occurs at the share's position in that round. -/
theorem certified_round {hash : Merkle.Hash (Committed Digest) Digest}
    {valid : Nat → Round Digest → Signature → Bool}
    {signed : Nat → Round Digest → Prop} {ensemble : List Signer} {stolen : Nat → Bool}
    {f : Nat} {cert : Certificate Digest Signature}
    (keys : AKeys f stolen ensemble) (unforgeable : EUF valid signed stolen)
    (verified : verifyCertificate hash valid ensemble f cert = true) :
    ∃ share ∈ cert.shares, ∃ signer ∈ ensemble, ∃ message,
      recoverRound hash cert.statement share = some message ∧
        message.keeper = signer.1 ∧ Honest stolen signer.2 ∧ signed signer.2 message := by
  unfold verifyCertificate quorum at verified
  simp only [Bool.and_eq_true, decide_eq_true_eq, beq_iff_eq] at verified
  let signers := cert.shares.filterMap (fun share => eligible ensemble share.keeper)
  have configured : signers ⊆ ensemble := by
    intro signer present
    obtain ⟨share, _, found⟩ := List.mem_filterMap.mp present
    exact List.mem_of_find?_eq_some found
  obtain ⟨signer, present, honest⟩ :=
    quorum_has_honest keys configured verified.1.2 (by rw [verified.1.1.2]; exact verified.1.1.1)
  obtain ⟨share, member, found⟩ := List.mem_filterMap.mp present
  have allValid := List.all_eq_true.mp verified.2 share member
  rw [found] at allValid
  have sameKeeper : signer.1 = share.keeper := by
    exact beq_iff_eq.mp (List.find?_some (p := fun s : Signer => s.1 == share.keeper) found)
  cases recover : recoverRound hash cert.statement share with
  | none => simp [recover] at allValid
  | some message =>
    have keeper : message.keeper = share.keeper := by
      unfold recoverRound at recover
      cases tree : Merkle.rootFromPath hash (share.index + 1) cert.statement share.roundSize share.path with
      | none => simp [tree] at recover
      | some root =>
        simp [tree, Option.bind] at recover
        rw [← recover]
    exact ⟨share, member, signer, configured present, message, recover, keeper.trans sameKeeper.symm,
      honest, unforgeable (by simpa [recover] using allValid) honest⟩

theorem round_contains {hash : Merkle.Hash (Committed Digest) Digest}
    {statement : Committed Digest} {share : Share Digest Signature}
    {keeper : Nat} {statements : List (Committed Digest)}
    (injective : HInj hash)
    (checked : recoverRound hash statement share = some (roundMessage hash keeper statements)) :
    statements[share.index]? = some statement := by
  unfold recoverRound at checked
  cases built : Merkle.rootFromPath hash (share.index + 1) statement share.roundSize share.path with
  | none => simp [built] at checked
  | some root =>
    simp [built, Option.bind, roundMessage] at checked
    rw [checked.2.1, checked.2.2] at built
    simpa using Merkle.inclusion_sound injective built

/-- HV11's certificate construction. The same constructor works for heads
    and canonical link cuts once the caller supplies the governing ensemble. -/
def makeShare (hash : Merkle.Hash (Committed Digest) Digest) (keeper : Nat)
    (statements : List (Committed Digest)) (index : Nat) (signature : Signature) :
    Share Digest Signature :=
  ⟨keeper, statements.length, index, Merkle.path hash statements index, signature⟩

theorem makeShare_round (hash : Merkle.Hash (Committed Digest) Digest)
    (keeper : Nat) (statements : List (Committed Digest)) (index : Nat) (signature : Signature)
    {statement : Committed Digest} (present : statements[index]? = some statement) :
    recoverRound hash statement (makeShare hash keeper statements index signature) =
      some (roundMessage hash keeper statements) := by
  simp [recoverRound, makeShare, Merkle.complete hash present, roundMessage, Option.bind]

private theorem eligible_preserves_ids (ensemble : List Signer)
    (shares : List (Share Digest Signature))
    (all : ∀ share ∈ shares, (eligible ensemble share.keeper).isSome) :
    (shares.filterMap fun share => eligible ensemble share.keeper).map Prod.fst =
      shares.map Share.keeper := by
  induction shares with
  | nil => rfl
  | cons share rest ih =>
    cases found : eligible ensemble share.keeper with
    | none => simpa [found] using all share List.mem_cons_self
    | some signer =>
      have sameKeeper : signer.1 = share.keeper :=
        beq_iff_eq.mp (List.find?_some (p := fun s : Signer => s.1 == share.keeper) found)
      simp [found, sameKeeper, ih (fun s present => all s (List.mem_cons_of_mem _ present))]

/-- HV11. The verifier accepts a quorum of exact produced shares. A proof
    producer only needs the signed rounds and their inclusion paths. -/
theorem certifiable (hash : Merkle.Hash (Committed Digest) Digest)
    (valid : Nat → Round Digest → Signature → Bool) (ensemble : List Signer) (f : Nat)
    (cert : Certificate Digest Signature) (majority : f < cert.shares.length)
    (distinct : (cert.shares.map Share.keeper).Nodup)
    (produced : ∀ share ∈ cert.shares, ∃ signer statements,
      eligible ensemble share.keeper = some signer ∧
      share = makeShare hash share.keeper statements share.index share.signature ∧
      statements[share.index]? = some cert.statement ∧
      valid signer.2 (roundMessage hash share.keeper statements) share.signature = true) :
    verifyCertificate hash valid ensemble f cert = true := by
  have ids := eligible_preserves_ids ensemble cert.shares (fun share member => by
    obtain ⟨_, _, found, _⟩ := produced share member
    simp [found])
  have count := congrArg List.length ids
  simp only [List.length_map] at count
  unfold verifyCertificate quorum
  simp only [Bool.and_eq_true, decide_eq_true_eq, beq_iff_eq, count, ids, distinct,
    majority, true_and]
  apply List.all_eq_true.mpr
  intro share present
  obtain ⟨signer, statements, found, made, indexed, signed⟩ := produced share present
  have recovered : recoverRound hash cert.statement share =
      some (roundMessage hash share.keeper statements) :=
    made.symm ▸ makeShare_round hash share.keeper statements share.index share.signature indexed
  simpa [found, recovered] using signed

end Certificate

end Logkeeper.Attest
