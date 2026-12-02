import Logkeeper.Legacy.PrefixAgreement

/-! Writer-driven reconfiguration over entries (`writer-driven-endgame.md`, sections 3
to 5 and 4.8).

Records and links are entries of one keeper log. Links take no LSN. A `Reconfigure`
link moves one slot of the ensemble, and the ensemble it names governs every later
entry. The execution of each configuration refines `PrefixAgreement` over entries. This
module composes the outgoing and incoming executions across the link and proves that the
committed entry sequence stays one chain, so there is one record per LSN and one link per
chain index. It also proves the publication-cut bound, that a certificate contains a
genuine share, the admission's two-copy guarantee, and uniqueness of content-addressed
stream IDs under an explicit collision-resistance hypothesis. -/

namespace Logkeeper.Legacy.StreamReconfiguration

open PrefixAgreement JournalRefinement

set_option warningAsError true
set_option autoImplicit false

/-! ## Entries -/

inductive Entry (Record Link : Type) where
  | record (record : Record)
  | link (link : Link)
  deriving DecidableEq

section Entries

variable {Record Link : Type}

def Entry.record? : Entry Record Link → Option Record
  | .record r => some r
  | .link _ => none

def Entry.link? : Entry Record Link → Option Link
  | .record _ => none
  | .link l => some l

/-- The consumer's records. The record at index `n` has LSN `n + 1`. -/
def records (h : List (Entry Record Link)) : List Record := h.filterMap Entry.record?

/-- The links after the genesis. Link `j` sits at index `j - 1`. -/
def links (h : List (Entry Record Link)) : List Link := h.filterMap Entry.link?

def tail (h : List (Entry Record Link)) : Nat := (records h).length

def chainTail (h : List (Entry Record Link)) : Nat := (links h).length

/-- A1: inserting a link shifts no LSN. -/
theorem link_takes_no_lsn (before after : List (Entry Record Link)) (l : Link) :
    records (before ++ .link l :: after) = records (before ++ after) := by
  simp only [records, List.filterMap_append, List.filterMap_cons, Entry.record?]

theorem length_eq_tail_add_chainTail (h : List (Entry Record Link)) :
    h.length = tail h + chainTail h := by
  induction h with
  | nil => rfl
  | cons e rest ih =>
      cases e <;>
        simp only [tail, chainTail, records, links, List.filterMap_cons, Entry.record?,
          Entry.link?, List.length_cons] at ih ⊢ <;> omega

/-! ## The ranking key `(synced, tail, chain_tail)`

Within one epoch every keeper holds a prefix of one proposer's entry order. Ranking by
`(tail, chain_tail)` is then exactly prefix order, so the seal winner holds every link
that any keeper of its synced epoch holds. -/

def RankBelow (a b : List (Entry Record Link)) : Prop :=
  tail a < tail b ∨ (tail a = tail b ∧ chainTail a < chainTail b)

/-- The seal winner's key `(synced, tail, chain_tail)`: the synced epoch first, with an
    unsynced keeper lowest, then `RankBelow`. -/
def SealRankBelow (left : Option Nat) (a : List (Entry Record Link))
    (right : Option Nat) (b : List (Entry Record Link)) : Prop :=
  (left.map (· + 1)).getD 0 < (right.map (· + 1)).getD 0 ∨
    ((left.map (· + 1)).getD 0 = (right.map (· + 1)).getD 0 ∧ RankBelow a b)

theorem prefix_counts_le {a b : List (Entry Record Link)} (p : a <+: b) :
    tail a ≤ tail b ∧ chainTail a ≤ chainTail b :=
  ⟨(p.filterMap _).length_le, (p.filterMap _).length_le⟩

theorem rank_is_prefix_order {a b : List (Entry Record Link)} (p : a <+: b) :
    a = b ∨ RankBelow a b := by
  by_cases same : a.length = b.length
  · exact Or.inl (p.eq_of_length same)
  · right
    have counts := prefix_counts_le p
    have left := length_eq_tail_add_chainTail a
    have right := length_eq_tail_add_chainTail b
    have shorter : a.length < b.length := Nat.lt_of_le_of_ne p.length_le same
    unfold RankBelow
    omega -- the rank key counts links

/-- Ranking by the tail alone cannot see a link at the tail. This is the seal that ignores
    `chain_tail`. -/
theorem tail_alone_misses_a_link :
    ∃ a b : List (Entry Unit Unit), a <+: b ∧ a ≠ b ∧ tail a = tail b :=
  ⟨[], [.link ()], List.nil_prefix, by decide, rfl⟩

end Entries

/-! ## One committed entry sequence per configuration (Lemma 1) -/

theorem agree_at {α : Type} {xs ys : List α} (order : xs <+: ys ∨ ys <+: xs) {i : Nat}
    {x y : α} (xAt : xs[i]? = some x) (yAt : ys[i]? = some y) : x = y := by
  have shared {us vs : List α} {u v : α} (p : us <+: vs) (uAt : us[i]? = some u)
      (vAt : vs[i]? = some v) : u = v := by
    obtain ⟨more, rfl⟩ := p
    rw [List.getElem?_append_left (List.getElem?_eq_some_iff.mp uAt).1, uAt] at vAt
    exact Option.some.inj vAt
  rcases order with p | p
  · exact shared p xAt yAt
  · exact (shared p yAt xAt).symm

section FixedEnsemble

variable {Voter Record Link : Type} {L : Ledger Voter (Entry Record Link)}

theorem committed_records_agree (rules : Rules L) {b₁ b₂ : Nat}
    {h₁ h₂ : List (Entry Record Link)} (first : Chosen L b₁ h₁) (second : Chosen L b₂ h₂)
    {index : Nat} {x y : Record} (xAt : (records h₁)[index]? = some x)
    (yAt : (records h₂)[index]? = some y) : x = y := by
  rcases every_chosen_prefix_agrees rules first second with p | p
  · exact agree_at (Or.inl (p.filterMap _)) xAt yAt
  · exact agree_at (Or.inr (p.filterMap _)) xAt yAt

theorem committed_links_agree (rules : Rules L) {b₁ b₂ : Nat}
    {h₁ h₂ : List (Entry Record Link)} (first : Chosen L b₁ h₁) (second : Chosen L b₂ h₂)
    {index : Nat} {x y : Link} (xAt : (links h₁)[index]? = some x)
    (yAt : (links h₂)[index]? = some y) : x = y := by
  rcases every_chosen_prefix_agrees rules first second with p | p
  · exact agree_at (Or.inl (p.filterMap _)) xAt yAt
  · exact agree_at (Or.inr (p.filterMap _)) xAt yAt

end FixedEnsemble

/-! ## The publication cut (section 3.1) and the hand-off bound (Lemma 5)

`ats` lists each link's `at`. A keeper accepts a publication `(head, chain_head)` only if
it is one cut of the entry sequence, and it signs only that committed cut. -/

def atOf (ats : List Nat) (j : Nat) : Nat := if j = 0 then 0 else ats.getD (j - 1) 0

def CutOK (ats : List Nat) (head chainHead : Nat) : Prop :=
  chainHead ≤ ats.length ∧ atOf ats chainHead ≤ head ∧
    ∀ j, chainHead < j → j ≤ ats.length → head ≤ atOf ats j

theorem cut_bounds_later_links {ats : List Nat} {head k : Nat} (cut : CutOK ats head k) :
    ∀ j, k < j → j ≤ ats.length → head ≤ atOf ats j :=
  cut.2.2 -- the cut covers no uncommitted link

/-- A head signed under link `k` never passes the next link's `at`. -/
theorem head_under_link_is_bounded {ats : List Nat} {head k : Nat} (cut : CutOK ats head k)
    (next : k < ats.length) : head ≤ atOf ats (k + 1) :=
  cut_bounds_later_links cut (k + 1) (Nat.lt_succ_self k) next

/-- A committed head past a link's `at` commits that link too. -/
theorem head_past_link_commits_it {ats : List Nat} {head k j : Nat} (cut : CutOK ats head k)
    (exists_ : j ≤ ats.length) (past : atOf ats j < head) : j ≤ k := by
  apply Classical.byContradiction
  intro later
  have := cut_bounds_later_links cut j (by omega) exists_
  omega

/-! ## Certificates (Lemma 2)

A certificate is a majority of an ensemble's shares over one statement. An attacker holds
the keys of fewer than a majority of that ensemble. -/

theorem certificate_has_genuine_signer {K : Type} (ensemble : List K) (stolen signers : K → Bool)
    (minority : ¬ Majority ensemble stolen) (certificate : Majority ensemble signers) :
    ∃ k ∈ ensemble, signers k = true ∧ stolen k = false := by
  apply Classical.byContradiction
  intro none
  apply minority
  have covered : ensemble.countP signers ≤ ensemble.countP stolen := by
    apply List.countP_mono_left
    intro k member signed
    cases taken : stolen k
    · exact absurd ⟨k, member, signed, taken⟩ none
    · rfl
  unfold Majority at certificate ⊢
  omega

/-- A keeper signs only its committed cut (rule 4.5.2), so every certified statement is
    committed. -/
theorem certified_statement_is_committed {K : Type} (ensemble : List K) (stolen signers : K → Bool)
    (minority : ¬ Majority ensemble stolen) (certificate : Majority ensemble signers)
    (Committed : Prop) (signsCommitted : ∀ k ∈ ensemble, signers k = true → stolen k = false → Committed) :
    Committed := by
  obtain ⟨k, member, signed, genuine⟩ :=
    certificate_has_genuine_signer ensemble stolen signers minority certificate
  exact signsCommitted k member signed genuine

/-! ## Composing two configurations across a `Reconfigure` link -/

section Handoff

variable {Voter Command : Type}

/-- The outgoing configuration's execution through the link's epoch. -/
def through (L : Ledger Voter Command) (epoch : Nat) : Ledger Voter Command :=
  { L with active := fun ballot => L.active ballot ∧ ballot ≤ epoch,
           voted := fun voter vote => L.voted voter vote ∧ vote.ballot ≤ epoch }

/-- The same durable votes, counted by another ensemble. -/
def governedBy (L : Ledger Voter Command) (members : List Voter) : Ledger Voter Command :=
  { L with members := members }

/-- `PrefixAgreement`'s rules for the ballots after `epoch`: the incoming configuration
    holds its elections on its own members. -/
structure RulesAfter (L : Ledger Voter Command) (epoch : Nat) : Prop where
  prepares : ∀ ballot, epoch < ballot → L.active ballot → Majority L.members (L.prepared ballot)
  winner : ∀ ballot voter observed, epoch < ballot → L.active ballot → voter ∈ L.members →
    L.prepared ballot voter = true → L.report ballot voter = some observed →
    ∃ source best, source ∈ L.members ∧ L.prepared ballot source = true ∧
      L.report ballot source = some best ∧ L.selected ballot = some best ∧
      L.voted source best ∧ best.ballot < ballot ∧ WinnerDominates observed best
  chain : ∀ voter vote, L.voted voter vote → epoch ≤ vote.ballot →
    L.active vote.ballot ∧ seed L vote.ballot <+: vote.history ∧
      vote.history <+: L.issued vote.ballot
  replyCoverage : ∀ ballot voter, epoch < ballot → voter ∈ L.members →
    L.prepared ballot voter = true → ∀ vote, L.voted voter vote → epoch ≤ vote.ballot →
      vote.ballot < ballot → ∃ observed, L.report ballot voter = some observed ∧ RankLE vote observed

/-- A fixed-ensemble execution that refines `PrefixAgreement` satisfies the later rules. -/
theorem rules_after_of_rules {L : Ledger Voter Command} (rules : Rules L) (epoch : Nat) :
    RulesAfter L epoch :=
  ⟨fun ballot _ active => rules.prepares ballot active,
   fun ballot voter observed _ active member promised reply =>
     rules.winner ballot voter observed active member promised reply,
   fun voter vote voted _ => rules.chain voter vote voted,
   fun ballot voter _ member promised vote voted _ earlier =>
     rules.replyCoverage ballot voter member promised vote voted earlier⟩

theorem rules_after_mono {L : Ledger Voter Command} {epoch later : Nat} (rules : RulesAfter L epoch)
    (le : epoch ≤ later) : RulesAfter L later :=
  ⟨fun ballot gt active => rules.prepares ballot (by omega) active,
   fun ballot voter observed gt active member promised reply =>
     rules.winner ballot voter observed (by omega) active member promised reply,
   fun voter vote voted ge => rules.chain voter vote voted (by omega),
   fun ballot voter gt member promised vote voted ge earlier =>
     rules.replyCoverage ballot voter (by omega) member promised vote voted (by omega) earlier⟩

/-- A choice at `epoch` is inherited by every later seal of the incoming configuration. -/
theorem later_seals_inherit {L : Ledger Voter Command} {epoch : Nat} (rules : RulesAfter L epoch)
    {history : List Command} (chosen : Chosen L epoch history) :
    ∀ ballot, epoch < ballot → L.active ballot → history <+: seed L ballot := by
  intro ballot
  induction ballot using Nat.strongRecOn with
  | ind ballot prior =>
      intro later active
      obtain ⟨writeQuorum, writeMajority, supported⟩ := chosen
      obtain ⟨voter, member, voted, promised⟩ :=
        majorities_overlap L.members writeQuorum (L.prepared ballot) writeMajority
          (rules.prepares ballot later active)
      obtain ⟨vote, accepted, atEpoch, prefixProof⟩ := supported voter member voted
      obtain ⟨observed, reply, covers⟩ :=
        rules.replyCoverage ballot voter later member promised vote accepted (by omega) (by omega)
      obtain ⟨source, best, _, _, _, selected, held, bestEarlier, dominates⟩ :=
        rules.winner ballot voter observed later active member promised reply
      have originalRank := rank_trans covers dominates
      have lowerOrSame : epoch ≤ best.ballot := atEpoch ▸ originalRank.1
      have hasVote := rules.chain source best held lowerOrSame
      have seedIsBest : seed L ballot = best.history := by simp [seed, selected]
      rw [seedIsBest]
      by_cases equal : epoch = best.ballot
      · have same : vote.ballot = best.ballot := atEpoch.trans equal
        have sameChain : vote.history <+: L.issued best.ballot :=
          same ▸ (rules.chain voter vote accepted (by omega)).2.2
        exact prefixProof.trans (List.prefix_of_prefix_length_le sameChain hasVote.2.2
          (originalRank.2 same))
      · have strictlyLater : epoch < best.ballot := by omega
        exact (prior best.ballot bestEarlier strictlyLater hasVote.1).trans hasVote.2.1

private theorem chosen_vote {L : Ledger Voter Command} {ballot : Nat} {history : List Command}
    (chosen : Chosen L ballot history) :
    ∃ voter vote, L.voted voter vote ∧ vote.ballot = ballot ∧ history <+: vote.history := by
  obtain ⟨votes, majority, evidence⟩ := chosen
  obtain ⟨voter, member, voted, _⟩ := majorities_overlap L.members votes votes majority majority
  obtain ⟨vote, held, same, contains⟩ := evidence voter member voted
  exact ⟨voter, vote, held, same, contains⟩

/-- Two choices of the incoming configuration at or after `epoch` agree. -/
theorem later_choices_agree {L : Ledger Voter Command} {epoch : Nat} (rules : RulesAfter L epoch)
    {b₁ b₂ : Nat} {h₁ h₂ : List Command} (first : Chosen L b₁ h₁) (second : Chosen L b₂ h₂)
    (after₁ : epoch ≤ b₁) (after₂ : epoch ≤ b₂) : h₁ <+: h₂ ∨ h₂ <+: h₁ := by
  have issued {b : Nat} {h : List Command} (chosen : Chosen L b h) (after : epoch ≤ b) :
      h <+: L.issued b := by
    obtain ⟨voter, vote, held, same, contains⟩ := chosen_vote chosen
    exact contains.trans (same ▸ (rules.chain voter vote held (by omega)).2.2)
  have ordered {b₁ b₂ : Nat} {h₁ h₂ : List Command} (first : Chosen L b₁ h₁)
      (second : Chosen L b₂ h₂) (after : epoch ≤ b₁) (lt : b₁ < b₂) : h₁ <+: h₂ ∨ h₂ <+: h₁ := by
    obtain ⟨voter, vote, held, same, contains⟩ := chosen_vote second
    have link := rules.chain voter vote held (by omega)
    have inherited := later_seals_inherit (rules_after_mono rules after) first b₂ lt (same ▸ link.1)
    exact List.prefix_or_prefix_of_prefix (inherited.trans (same ▸ link.2.1)) contains
  rcases Nat.lt_trichotomy b₁ b₂ with lt | eq | gt
  · exact ordered first second after₁ lt
  · subst eq
    exact List.prefix_or_prefix_of_prefix (issued first after₁) (issued second after₂)
  · exact (ordered second first after₂ gt).symm

/-- A commit is a choice by the ensemble that governs its last entry: the outgoing
    ensemble for positions through the link, the incoming one after the link's epoch.
    `linked` is the committed entry sequence through the link. -/
def Committed (L : Ledger Voter Command) (incoming : List Voter) (epoch : Nat)
    (linked history : List Command) : Prop :=
  (∃ ballot, Chosen L ballot history ∧ history.length ≤ linked.length) ∨
    (∃ ballot, epoch ≤ ballot ∧ Chosen (governedBy L incoming) ballot history)

private theorem through_chosen {L : Ledger Voter Command} {epoch ballot : Nat}
    {history : List Command} (chosen : Chosen L ballot history) (before : ballot ≤ epoch) :
    Chosen (through L epoch) ballot history := by
  obtain ⟨votes, majority, evidence⟩ := chosen
  refine ⟨votes, majority, fun voter member voted => ?_⟩
  obtain ⟨vote, held, same, contains⟩ := evidence voter member voted
  exact ⟨vote, ⟨held, same ▸ before⟩, same, contains⟩

/-- **Hand-off.** The `Reconfigure` link at `epoch` commits on a majority of the outgoing
    ensemble and on a majority of the incoming one. Each configuration refines
    `PrefixAgreement` over entries. Then every two commits are prefixes of one another,
    across the link. -/
theorem committed_entries_agree_across_reconfiguration {L : Ledger Voter Command}
    {incoming : List Voter} {epoch : Nat} {linked : List Command}
    (outgoingRules : Rules (through L epoch))
    (incomingRules : RulesAfter (governedBy L incoming) epoch)
    (linkOutgoing : Chosen (through L epoch) epoch linked)
    (linkIncoming : Chosen (governedBy L incoming) epoch linked)
    {left right : List Command}
    (committedLeft : Committed L incoming epoch linked left)
    (committedRight : Committed L incoming epoch linked right) :
    left <+: right ∨ right <+: left := by
  have handoff : Chosen (governedBy L incoming) epoch linked := linkIncoming -- both majorities
  have withinLink {history : List Command} {ballot : Nat} (chosen : Chosen L ballot history)
      (short : history.length ≤ linked.length) : history <+: linked := by
    have order : history <+: linked ∨ linked <+: history := by
      by_cases before : ballot ≤ epoch
      · exact every_chosen_prefix_agrees outgoingRules (through_chosen chosen before) linkOutgoing
      · obtain ⟨voter, vote, held, same, contains⟩ := chosen_vote chosen
        have link := incomingRules.chain voter vote held (by omega)
        have inherited := later_seals_inherit incomingRules handoff ballot (by omega)
          (same ▸ link.1)
        exact List.prefix_or_prefix_of_prefix contains (inherited.trans (same ▸ link.2.1))
    rcases order with p | p
    · exact p
    · exact (p.eq_of_length (Nat.le_antisymm p.length_le short)) ▸ List.prefix_rfl
  have pastLink {history : List Command} {ballot : Nat} (after : epoch ≤ ballot)
      (chosen : Chosen (governedBy L incoming) ballot history) :
      history <+: linked ∨ linked <+: history :=
    later_choices_agree incomingRules chosen handoff after (Nat.le_refl _)
  rcases committedLeft with ⟨b₁, c₁, s₁⟩ | ⟨b₁, a₁, c₁⟩ <;>
    rcases committedRight with ⟨b₂, c₂, s₂⟩ | ⟨b₂, a₂, c₂⟩
  · exact List.prefix_or_prefix_of_prefix (withinLink c₁ s₁) (withinLink c₂ s₂)
  · rcases pastLink a₂ c₂ with p | p
    · exact List.prefix_or_prefix_of_prefix (withinLink c₁ s₁) p
    · exact Or.inl ((withinLink c₁ s₁).trans p)
  · rcases pastLink a₁ c₁ with p | p
    · exact List.prefix_or_prefix_of_prefix p (withinLink c₂ s₂)
    · exact Or.inr ((withinLink c₂ s₂).trans p)
  · exact later_choices_agree incomingRules c₁ c₂ a₁ a₂

end Handoff

/-! ## The admission (section 5.3)

The outgoing ensemble is `[a, b, c]` and the incoming one `[a, b, d]`. The joiner admits
itself only while it holds the whole assigned tail. -/

theorem majority_of_three {Voter : Type} {x y z : Voter} (v : Voter → Bool) :
    Majority [x, y, z] v ↔ (v x && v y || v x && v z || v y && v z) = true := by
  cases hx : v x <;> cases hy : v y <;> cases hz : v z <;> simp [Majority, hx, hy, hz]

section Admission

variable {Voter Command : Type} [DecidableEq Voter]

omit [DecidableEq Voter] in
/-- Every committed entry before the link lies on two distinct incoming members. -/
theorem two_copies_after_change {a b c d : Voter} (holds : Voter → Bool)
    (fresh : d ≠ a ∧ d ≠ b) (committed : Majority [a, b, c] holds) (admitted : holds d = true) :
    ∃ x y, x ≠ y ∧ x ∈ [a, b, d] ∧ y ∈ [a, b, d] ∧ holds x = true ∧ holds y = true := by
  have survivor : holds a = true ∨ holds b = true := by
    have := (majority_of_three holds).mp committed
    cases ha : holds a <;> cases hb : holds b <;> simp_all
  have ⟨x, distinct, member, held⟩ : ∃ x, x ≠ d ∧ x ∈ [a, b, d] ∧ holds x = true := by
    rcases survivor with held | held
    · exact ⟨a, fresh.1.symm, by simp, held⟩
    · exact ⟨b, fresh.2.symm, by simp, held⟩
  exact ⟨x, d, distinct, member, by simp, held, admitted⟩ -- the joiner's copy

/-- The admission makes the committed prefix before the link a choice of the incoming
    ensemble at the same epoch. -/
theorem admission_transfers_prefix {L : Ledger Voter Command} {a b c d : Voter} {epoch : Nat}
    {prefix_ : List Command} (outgoing : L.members = [a, b, c])
    (committed : Chosen L epoch prefix_)
    (admission : ∃ vote, L.voted d vote ∧ vote.ballot = epoch ∧ prefix_ <+: vote.history) :
    Chosen (governedBy L [a, b, d]) epoch prefix_ := by
  obtain ⟨votes, majority, evidence⟩ := committed
  rw [outgoing] at majority evidence
  let counted : Voter → Bool := fun k => decide (k = d) || (votes k && (decide (k = a) || decide (k = b)))
  have survivor : votes a = true ∨ votes b = true := by
    have := (majority_of_three votes).mp majority
    cases ha : votes a <;> cases hb : votes b <;> simp_all
  refine ⟨counted, ?_, fun voter member voted => ?_⟩
  · apply (majority_of_three counted).mpr
    rcases survivor with held | held <;> simp [counted, held]
  · by_cases joiner : voter = d
    · subst joiner
      exact admission
    · have : votes voter = true ∧ (voter = a ∨ voter = b) := by
        simpa [counted, joiner] using voted
      exact evidence voter (by rcases this.2 with rfl | rfl <;> simp) this.1

end Admission

/-! ## Content-addressed stream IDs (section 4.2)

`StreamId = SHA-256(genesis)[0..16]`. Uniqueness rests on collision resistance. That is
a cryptographic assumption, so it is stated as the hypothesis `CollisionResistant digest`
of each theorem below and never as an axiom. -/

section Identity

structure Genesis where
  journal : Nat
  creator : List Nat
  nonce : Nat
  rosterLink : Nat
  ensemble : List Nat
  deriving DecidableEq

/-- The explicit assumption: no two geneses that are ever built share a digest. -/
def CollisionResistant {G I : Type} (digest : G → I) : Prop :=
  ∀ a b, digest a = digest b → a = b

variable {I : Type} {digest : Genesis → I}

/-- Two proofs that name one stream start from one genesis (Lemma 3). -/
theorem one_genesis_per_stream (resistant : CollisionResistant digest) {a b : Genesis}
    (same : digest a = digest b) : a = b :=
  resistant a b same

/-- A fresh nonce yields a fresh ID, so `create` never reuses one. -/
theorem fresh_nonce_gives_fresh_id (resistant : CollisionResistant digest) (g : Genesis)
    {nonce : Nat} (fresh : nonce ≠ g.nonce) : digest { g with nonce := nonce } ≠ digest g :=
  fun same => fresh (congrArg Genesis.nonce (resistant _ _ same))

/-- Keepers refuse `Create` for a tombstoned stream. -/
def mayCreate (tombstoned : Bool) : Bool := !tombstoned

/-- Re-creating a deleted ID needs the deleted stream's own genesis, which its members
    refuse. -/
theorem deleted_id_is_never_recreated (resistant : CollisionResistant digest)
    (tombstoned : I → Bool) {deleted g : Genesis} (gone : tombstoned (digest deleted) = true)
    (same : digest g = digest deleted) :
    g = deleted ∧ mayCreate (tombstoned (digest g)) = false := by
  refine ⟨resistant _ _ same, ?_⟩
  simp [mayCreate, same, gone]

end Identity

#print axioms link_takes_no_lsn
#print axioms length_eq_tail_add_chainTail
#print axioms rank_is_prefix_order
#print axioms tail_alone_misses_a_link
#print axioms agree_at
#print axioms committed_records_agree
#print axioms committed_links_agree
#print axioms cut_bounds_later_links
#print axioms head_under_link_is_bounded
#print axioms head_past_link_commits_it
#print axioms certificate_has_genuine_signer
#print axioms certified_statement_is_committed
#print axioms rules_after_of_rules
#print axioms rules_after_mono
#print axioms later_seals_inherit
#print axioms later_choices_agree
#print axioms committed_entries_agree_across_reconfiguration
#print axioms majority_of_three
#print axioms two_copies_after_change
#print axioms admission_transfers_prefix
#print axioms one_genesis_per_stream
#print axioms fresh_nonce_gives_fresh_id
#print axioms deleted_id_is_never_recreated

end Logkeeper.Legacy.StreamReconfiguration
