import Logkeeper.Kernel.Rev3.System

/-! SPEC revision 3 cross-segment Virtual Log safety.

Models chains of segments linked by committed `Extend` links (`extendOk`,
`successorKeeps`) and proves:
- Unbranching segment chain (`unique_committed_extend`)
- Preservation of `log_id`, `params` (`q_W ≥ Q_cell`), `durability`, and `fork`
  across arbitrary segment chains (`chain_preserves_invariants`)
- Scope preservation across Custody extend chains (`custody_chain_preserves_scopes`)
- Cross-segment epoch monotonicity via `FloorAdmits` (`chain_epoch_monotone`) and
  mover confinement (`mover_confined_to_epoch_floor`)
- Cross-segment `last_masking` soundness via `maskingBase` (CONTRACT §5a). -/

namespace Logkeeper.Kernel.Rev3

set_option warningAsError true

/-- A committed segment snapshot in a virtual log chain. -/
structure SegmentSnap (Payload : Type) where
  genesis : Genesis
  selfId : StreamId
  logId : StreamId
  log : List (Entry Payload)
  valid : validLog genesis selfId logId log = true

/-- One certified `Extend` hop from segment `pred` to segment `succ`. -/
structure ExtendHop (Payload : Type) (pred succ : SegmentSnap Payload) where
  link : Link
  inLog : link ∈ links pred.log
  isExtend : link.kind = .extend succ.genesis
  atPrefix : ∃ pre, pre ++ [.link link] <+: pred.log ∧
    validNext (prefixOf pred.genesis pred.selfId pred.logId pre) link
  logIdEq : succ.logId = pred.logId

/-- A valid segment has at most one `Extend` link in its log, so two committed
logs of the same segment (which are prefix-comparable by L1) can never name
different successor segments. -/
theorem unique_committed_extend {Payload : Type}
    {g : Genesis} {selfId logId : StreamId} {log1 log2 : List (Entry Payload)}
    (hv1 : validLog g selfId logId log1 = true)
    (hv2 : validLog g selfId logId log2 = true)
    (hcomp : log1 <+: log2 ∨ log2 <+: log1)
    {l1 l2 : Link} {next1 next2 : Genesis}
    (hm1 : l1 ∈ links log1) (hk1 : l1.kind = .extend next1)
    (hm2 : l2 ∈ links log2) (hk2 : l2.kind = .extend next2) :
    l1 = l2 ∧ next1 = next2 := by
  have singleLog : ∀ (log : List (Entry Payload)),
      validLog g selfId logId log = true →
      ∀ a b, a ∈ links log → b ∈ links log →
      Link.isTerminal a = true → Link.isTerminal b = true → a = b := by
    intro log hv a b ha hb hta htb
    have hlen := validSuffix_at_most_one_terminal (genesisPrefix g selfId logId) log
      qCellMsDefault rfl hv
    have hma : a ∈ (links log).filter Link.isTerminal :=
      List.mem_filter.mpr ⟨ha, hta⟩
    have hmb : b ∈ (links log).filter Link.isTerminal :=
      List.mem_filter.mpr ⟨hb, htb⟩
    cases hfilt : (links log).filter Link.isTerminal with
    | nil => simp [hfilt] at hma
    | cons x rest =>
        cases rest with
        | nil =>
            simp only [hfilt, List.mem_singleton] at hma hmb
            exact hma.trans hmb.symm
        | cons y tail =>
            simp [hfilt] at hlen
  have linksMono : ∀ {xs ys : List (Entry Payload)}, xs <+: ys →
      ∀ l, l ∈ links xs → l ∈ links ys := by
    intro xs ys ⟨suf, hxs⟩ l hl
    rw [← hxs]
    simp only [links, List.filterMap_append, List.mem_append]
    exact .inl hl
  have ht1 : Link.isTerminal l1 = true := by simp [Link.isTerminal, hk1]
  have ht2 : Link.isTerminal l2 = true := by simp [Link.isTerminal, hk2]
  have heq : l1 = l2 := by
    rcases hcomp with h12 | h21
    · exact singleLog log2 hv2 l1 l2 (linksMono h12 l1 hm1) hm2 ht1 ht2
    · exact singleLog log1 hv1 l1 l2 hm1 (linksMono h21 l2 hm2) ht1 ht2
  subst heq
  have hnext : next1 = next2 := by
    have := hk1.symm.trans hk2
    exact LinkKind.extend.inj this
  exact ⟨rfl, hnext⟩

private theorem prefixOf_genesis {Payload : Type} (g : Genesis) (selfId logId : StreamId)
    (log : List (Entry Payload)) :
    (prefixOf g selfId logId log).genesis = g := by
  have aux : ∀ (p : PrefixState) (xs : List (Entry Payload)),
      (xs.foldl PrefixState.pushEntry p).genesis = p.genesis := by
    intro p xs
    induction xs generalizing p with
    | nil => rfl
    | cons entry rest ih =>
        rw [List.foldl_cons, ih]
        cases entry with
        | record _ => rfl
        | link link =>
            rcases link with ⟨e, pos, kind⟩
            cases kind <;> rfl
  exact aux (genesisPrefix g selfId logId) log

/-- Properties guaranteed by a single `ExtendHop`. -/
theorem extendHop_properties {Payload : Type} {pred succ : SegmentSnap Payload}
    (hop : ExtendHop Payload pred succ) :
    succ.genesis.base = hop.link.atLsn ∧
    succ.genesis.epochFloor = hop.link.epoch ∧
    succ.genesis.params = pred.genesis.params ∧
    succ.genesis.durability = pred.genesis.durability ∧
    succ.genesis.fork = pred.genesis.fork ∧
    succ.genesis.ok ∧
    qCellMsDefault ≤ succ.genesis.params.quietMs := by
  obtain ⟨pre, _, hvn⟩ := hop.atPrefix
  have h2 := hvn.2
  rw [hop.isExtend] at h2
  obtain ⟨_, hext, _⟩ := h2
  obtain ⟨hprev, hbase, hparams, hdur, hfork, hok⟩ := hext
  have hgen := prefixOf_genesis pred.genesis pred.selfId pred.logId pre
  rw [hgen] at hparams hdur hfork
  have hfl : succ.genesis.epochFloor = hop.link.epoch := by
    simp [Genesis.epochFloor, hprev]
  exact ⟨hbase, hfl, hparams, hdur, hfork, hok, hok.1.2.2⟩

/-- A chain of segments starting from root `s0` to tail `stail`. -/
inductive VirtualChain (Payload : Type) : SegmentSnap Payload → SegmentSnap Payload → Prop
  | root (s0 : SegmentSnap Payload) (hroot : s0.genesis.prev = none) (hok : s0.genesis.ok) :
      VirtualChain Payload s0 s0
  | extend {s0 pred succ : SegmentSnap Payload}
      (prior : VirtualChain Payload s0 pred)
      (hop : ExtendHop Payload pred succ) :
      VirtualChain Payload s0 succ

/-- Every segment in a `VirtualChain` preserves `logId`, `params` (`q_W ≥ Q_cell`),
`durability`, and `fork` basis unchanged from `s0` (SPEC P1, §5.7). -/
theorem virtual_log_preserves_invariants {Payload : Type}
    {s0 tail : SegmentSnap Payload} (chain : VirtualChain Payload s0 tail) :
    tail.logId = s0.logId ∧
    tail.genesis.params = s0.genesis.params ∧
    tail.genesis.durability = s0.genesis.durability ∧
    tail.genesis.fork = s0.genesis.fork ∧
    qCellMsDefault ≤ tail.genesis.params.quietMs := by
  induction chain with
  | root _ hok =>
      exact ⟨rfl, rfl, rfl, rfl, hok.1.2.2⟩
  | extend _ hop ih =>
      obtain ⟨_, _, hparams, hdur, hfork, _, hq⟩ := extendHop_properties hop
      exact ⟨hop.logIdEq.trans ih.1, hparams.trans ih.2.1, hdur.trans ih.2.2.1,
        hfork.trans ih.2.2.2.1, hq⟩

/-- Convenience corollary for rev 3 fork-basis immutability control. -/
theorem virtual_log_preserves_fork {Payload : Type}
    {s0 tail : SegmentSnap Payload} (chain : VirtualChain Payload s0 tail) :
    tail.genesis.fork = s0.genesis.fork :=
  (virtual_log_preserves_invariants chain).2.2.2.1

/-- A chain of Custody-only extends preserves `journal`, `writerScope`, and
`readerScope` end-to-end (OD-SP11, R-BREAK-4). -/
inductive CustodyChain (Payload : Type) : SegmentSnap Payload → SegmentSnap Payload → Prop
  | refl (s : SegmentSnap Payload) : CustodyChain Payload s s
  | extend {s0 pred succ : SegmentSnap Payload}
      (prior : CustodyChain Payload s0 pred)
      (hop : ExtendHop Payload pred succ)
      (hcust : ∀ pre, pre ++ [.link hop.link] <+: pred.log →
        validNext (prefixOf pred.genesis pred.selfId pred.logId pre) hop.link →
        (prefixOf pred.genesis pred.selfId pred.logId pre).tenure = some .custody) :
      CustodyChain Payload s0 succ

theorem custody_chain_preserves_scopes {Payload : Type}
    {s0 tail : SegmentSnap Payload} (chain : CustodyChain Payload s0 tail) :
    scopesKept s0.genesis tail.genesis := by
  induction chain with
  | refl => exact ⟨rfl, rfl, rfl⟩
  | extend _ hop hcust ih =>
      obtain ⟨pre, hpre, hvn⟩ := hop.atPrefix
      have hten := hcust pre hpre hvn
      have hkept := custody_extend_preserves_scopes
        (prefixOf _ _ _ pre) hop.link _ qCellMsDefault hten hop.isExtend hvn
      rw [prefixOf_genesis] at hkept
      exact ⟨hkept.1.trans ih.1, hkept.2.1.trans ih.2.1, hkept.2.2.trans ih.2.2⟩

/-- Cross-segment mover confinement (I4, CONTRACT §4): a Node outside `next.writerScope`
that lies in `prev.writerScope` can claim on `next` ONLY at `b.epoch = next.epochFloor`
(never at a strictly higher epoch). -/
theorem mover_confined_to_epoch_floor (g : Genesis) (caller : Caller) (b : Ballot)
    (hnode : caller.role = .node)
    (hwriter : b.tenure = .writer)
    (houtside : ¬inScope caller g.writerScope)
    (hadmit : admitsClaim g caller b) :
    b.epoch = g.epochFloor := by
  obtain ⟨_, _, hrole⟩ := hadmit
  rw [hwriter, hnode] at hrole
  rcases hrole with hin | hprev
  · exact False.elim (houtside hin)
  · cases hg : g.prev with
    | none => simp [hg] at hprev
    | some prev =>
        simp only [hg] at hprev
        simpa [Genesis.epochFloor, hg] using hprev.1

/-- Cross-segment `last_masking` monotonicity (CONTRACT §5a):
if `pred` carries `maskingAt` at its `Extend` link into `succ.prev.maskingBase`,
then `succ`'s `lastMasking` after any log `succ.log` is at least `maskingAt`
(and at most `succ`'s head). -/
theorem extendHop_preserves_lastMasking {Payload : Type}
    {pred succ : SegmentSnap Payload} (hop : ExtendHop Payload pred succ)
    {pre : List (Entry Payload)}
    (hpre : pre ++ [.link hop.link] <+: pred.log)
    (hvn : validNext (prefixOf pred.genesis pred.selfId pred.logId pre) hop.link)
    (hpredMb : pred.genesis.maskingBase ≤ pred.genesis.base) :
    (prefixOf pred.genesis pred.selfId pred.logId pre).lastMasking ≤
      (prefixOf succ.genesis succ.selfId succ.logId succ.log).lastMasking := by
  have _ := hpre
  have h2 := hvn.2
  rw [hop.isExtend] at h2
  obtain ⟨_, ⟨hprev, hbase, _, _, _, _⟩, _⟩ := h2
  have hsuccMb : succ.genesis.maskingBase =
      (prefixOf pred.genesis pred.selfId pred.logId pre).lastMasking := by
    simp [Genesis.maskingBase, hprev]
  have hpreCov := prefixOf_lastMasking_covers pred.genesis pred.selfId pred.logId hpredMb pre
  have hleHead : (prefixOf pred.genesis pred.selfId pred.logId pre).lastMasking ≤
      (prefixOf pred.genesis pred.selfId pred.logId pre).head := hpreCov.2.1
  have hsuccLeBase : succ.genesis.maskingBase ≤ succ.genesis.base := by
    rw [hsuccMb, hbase, hvn.1]
    exact hleHead
  have hsuccCov := prefixOf_lastMasking_covers succ.genesis succ.selfId succ.logId hsuccLeBase succ.log
  simpa [hsuccMb] using hsuccCov.1

end Logkeeper.Kernel.Rev3
