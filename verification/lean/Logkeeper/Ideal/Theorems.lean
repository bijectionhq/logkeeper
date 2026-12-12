import Logkeeper.Ideal.Invariant

/-!
# Logkeeper's top-level guarantees over the abstract §0 system

Every theorem quantifies over the states reachable from a database born `Cold{empty}`
(`Reachable`) and takes `H-inj` (`ChainInjective H`) as an explicit hypothesis. No axiom is
declared and nothing is admitted.

| Spec | Theorem |
| --- | --- |
| Quorum intersection | `quorum_intersect` (`Logkeeper.Ideal.Quorum`) |
| T1(a) | `t1a_acked_le_end`, `t1a_acked_in_history` |
| T1(b) | `t1b_acked_positions_unique` |
| T1(c) | `t1c_committed_le_end` |
| T2(i) | `t2i_fresh_read_covers_acks` |
| T2(iii) | `t2iii_fresh_reads_monotone` |
| Drop safety | `drop_safe`, `drop_requires_cover` |
| P1 | `p1_proof_walk_sound` |
-/

namespace Logkeeper.Ideal

variable {K W R D X : Type} [DecidableEq K] {H : D → R → D} {d0 : D}
set_option linter.unusedSectionVars false

/-- The writer acknowledged position `p` of segment `S` at time `t`: it counted `p` committed
on a quorum of `S` (`Step.commit`). -/
def AckedAt (s : Sys K W R X) (S p t : Nat) : Prop :=
  ∃ f ∈ s.facts, f.src = .writer ∧ f.seg = S ∧ f.pos = p ∧ f.time = t

def Acked (s : Sys K W R X) (S p : Nat) : Prop := ∃ t, AckedAt s S p t

/-! ## T1: one writer at a time -/

/-- **T1(c).** Every record committed on a sealed segment `S` (held by a quorum of its members,
at any time, including after the CAS) is at or below the `E` the seal recorded. -/
theorem t1c_committed_le_end (hinj : ChainInjective H) {s : Sys K W R X}
    (hs : Reachable H d0 s) {S p : Nat} {sr : SealRec K}
    (hsr : s.sealed S = some sr) (hc : Committed s S p) : p ≤ sr.E :=
  (reachable_inv hinj hs).committed_le_E hsr hc

/-- **T1(a).** An acknowledged append on a segment later replaced by a seal is at or below the
`E` that seal recorded. This bound requires a completed seal with quorum fence evidence. -/
theorem t1a_acked_le_end (hinj : ChainInjective H) {s : Sys K W R X}
    (hs : Reachable H d0 s) {S p : Nat} {sr : SealRec K}
    (hack : Acked s S p) (hsr : s.sealed S = some sr) : p ≤ sr.E := by
  have h := reachable_inv hinj hs
  obtain ⟨_, f, hf, _, rfl, rfl, _⟩ := hack
  exact h.committed_le_E hsr (h.fact_committed hf)

/-- **T1(a), in history form.** An acknowledged record of a segment that was not declared lost
is the history's record at its position, and that position is sealed history or on the current
segment. -/
theorem t1a_acked_in_history (hinj : ChainInjective H) {s : Sys K W R X}
    (hs : Reachable H d0 s) {S p : Nat} (hack : Acked s S p) (hnl : s.lost S = none)
    (hp : 0 < p) :
    history s p = s.log S p ∧ (p ≤ s.frontier ∨ s.head = .hot S) := by
  have h := reachable_inv hinj hs
  obtain ⟨_, f, hf, _, rfl, rfl, _⟩ := hack
  obtain ⟨_, t, _, ht, _⟩ := h.facts_ok f hf
  rcases h.current_or_sealed ht with hh | ⟨sr, hsr⟩ | ⟨L, hL⟩
  · refine ⟨?_, Or.inr hh⟩
    unfold history; rw [hh]
  · have hle := h.committed_le_E hsr (h.fact_committed hf)
    obtain ⟨hag, hfr⟩ := h.history_agree hsr
    exact ⟨hag f.pos hp hle, Or.inl (Nat.le_trans hle hfr)⟩
  · rw [hnl] at hL; cases hL

/-- **T1(b).** Acknowledged appends of different segments of one database never share a
position. -/
theorem t1b_acked_positions_unique (hinj : ChainInjective H) {s : Sys K W R X}
    (hs : Reachable H d0 s) {S1 S2 p : Nat}
    (h1 : Acked s S1 p) (h2 : Acked s S2 p) : S1 = S2 := by
  have h := reachable_inv hinj hs
  -- Order the two segments by install time; the earlier one is sealed below the later base.
  have key : ∀ {A B : Nat}, Acked s A p → Acked s B p → ∀ {tA tB},
      s.installed A = some tA → s.installed B = some tB → tA < tB → False := by
    intro A B hA hB tA tB htA htB hlt
    obtain ⟨sr, g2, hsr, _, hg2, hE⟩ := h.order A B tA tB htA htB hlt
    have hle := t1a_acked_le_end hinj hs hA hsr
    obtain ⟨_, f, hf, hw, hseg, hpos, _⟩ := hB
    obtain ⟨g, _, hg, _, _, _, _, _, hb⟩ := h.facts_ok f hf
    rw [hseg, hg2] at hg; cases hg
    have := hb hw
    omega
  obtain ⟨_, f1, hf1, _, rfl, _, _⟩ := id h1
  obtain ⟨_, f2, hf2, _, rfl, _, _⟩ := id h2
  obtain ⟨_, t1, _, ht1, _⟩ := h.facts_ok f1 hf1
  obtain ⟨_, t2, _, ht2, _⟩ := h.facts_ok f2 hf2
  rcases Nat.lt_trichotomy t1 t2 with hlt | heq | hgt
  · exact (key h1 h2 ht1 ht2 hlt).elim
  · subst heq; exact h.inst_inj _ _ _ ht1 ht2
  · exact (key h2 h1 ht2 ht1 hgt).elim

/-! ## T2: fresh reads -/

/-- **T2(i).** A fresh read answers at a cut at least every append acknowledged before it was
invoked. The answer obeys the one reader rule (`Step.answerQuorum`, `Step.answerBeacon`): a
quorum of responses received after invocation, all unfenced, showing `commit ≥ target`; or
it is a `Cold` read from a strongly consistent GET (`Step.answerCold`). The reader may hold a
stale cached `Hot`. -/
theorem t2i_fresh_read_covers_acks (hinj : ChainInjective H) {s : Sys K W R X}
    (hs : Reachable H d0 s) {r x t1 t0 S p t : Nat}
    (hans : s.ans r = some (x, t1)) (hinv : s.inv r = some t0)
    (hack : AckedAt s S p t) (hbefore : t < t0) : p ≤ x := by
  have h := reachable_inv hinj hs
  obtain ⟨t0', hinv', _, _, hfacts, _⟩ := h.ans_ok r x t1 hans
  rw [hinv] at hinv'; cases hinv'
  obtain ⟨f, hf, _, _, rfl, rfl⟩ := hack
  exact hfacts f hf hbefore

/-- **T2(iii).** Fresh reads are monotone in real time: a read invoked after another returned
answers at a cut at least as large. -/
theorem t2iii_fresh_reads_monotone (hinj : ChainInjective H) {s : Sys K W R X}
    (hs : Reachable H d0 s) {r r' x x' t1 t1' t0' : Nat}
    (hans : s.ans r = some (x, t1)) (hans' : s.ans r' = some (x', t1'))
    (hinv' : s.inv r' = some t0') (hafter : t1 < t0') : x ≤ x' := by
  have h := reachable_inv hinj hs
  obtain ⟨_, _, _, _, _, _, hest⟩ := h.ans_ok r x t1 hans
  obtain ⟨t0'', hinv'', _, _, hfacts, hseals, _⟩ := h.ans_ok r' x' t1' hans'
  rw [hinv'] at hinv''; cases hinv''
  rcases hest with h0 | ⟨f, hf, hft, hx⟩ | ⟨S, sr, hsr, hst, hx⟩
  · omega
  · exact Nat.le_trans hx (hfacts f hf (by omega))
  · exact Nat.le_trans hx (hseals S sr hsr (by omega))

/-! ## Checkpoints: drop safety and P1 -/

/-- **Drop safety.** If `S` is dropped with a verified checkpoint whose `through ≥ E(S)` (the
`Step.drop` guard), every record committed on `S` is covered by the checkpoint's root. -/
theorem drop_safe (hinj : ChainInjective H) {s : Sys K W R X} (hs : Reachable H d0 s)
    {S p : Nat} {sr : SealRec K} {c : Checkpoint D R}
    (hsr : s.sealed S = some sr) (hv : c.Verified H d0 s) (hcov : sr.E ≤ c.through)
    (hc : Committed s S p) (hp : 0 < p) :
    p ≤ c.through ∧ c.root p = s.log S p := by
  have h := reachable_inv hinj hs
  have hle := h.committed_le_E hsr hc
  obtain ⟨hch, _⟩ := h.verified_history hv
  have hroot : Agree c.root (history s) c.through :=
    agree_of_chainTo hinj d0 (hv.1.trans hch.symm)
  obtain ⟨hag, _⟩ := h.history_agree hsr
  exact ⟨by omega, (hroot p hp (by omega)).trans (hag p hp hle)⟩

/-- The only step that drops a segment is `Step.drop`, and it requires a covering, verified
checkpoint. -/
theorem drop_requires_cover {s s' : Sys K W R X} (hstep : Step H d0 s s') {S : Nat}
    (hbefore : s.dropped S = false) (hafter : s'.dropped S = true) :
    ∃ (c : Checkpoint D R) (sr : SealRec K), s.sealed S = some sr ∧ c.Verified H d0 s ∧
      sr.E ≤ c.through := by
  cases hstep with
  | drop S' c sr hs hv hcov _ =>
    by_cases e : S = S'
    · subst e; exact ⟨c, sr, hs, hv, hcov⟩
    · simp [upd_apply, e, hbefore] at hafter
  | _ => exact False.elim (Bool.false_ne_true (hbefore.symm.trans hafter))

/-- A verified committed checkpoint is bound to the exact seal end, the writer's
attested commit and the end digest of the signed batch. -/
theorem checkpoint_committed_fields {s : Sys K W R X} {c : Checkpoint D R}
    {S : Nat} {batch : BatchSeal D} (he : c.evidence = .committed S batch)
    (hv : c.Verified H d0 s) :
    batch.last = c.through ∧ c.through ≤ batch.commit ∧ batch.chain = c.chain ∧
      batch.chain = chainTo H d0 (s.log S) c.through := by
  have h := hv.2
  rw [he] at h
  obtain ⟨hlast, hcommit, hchain, ⟨_, hbatch, _⟩, _⟩ := h
  refine ⟨hlast, hcommit, hchain, ?_⟩
  rw [← hlast]
  exact hbatch

/-- Equal end digests bind the earlier digest at the same batch boundary. If the two
signatures name different boundaries for that end, the seals equivocate by H7. -/
theorem seal_chain_injective (hinj : ChainInjective H) {a b : BatchSeal D}
    {base : Nat} {f g : Nat → R} (ha : a.Accepted H d0 base f) (hb : b.Accepted H d0 base g)
    (hlast : a.last = b.last) (hchain : a.chain = b.chain) :
    a.previous = b.previous ∨ a.Equivocates b := by
  by_cases hboundary : a.previousLast = b.previousLast
  · apply Or.inl
    have hbchain := hb.2.2
    rw [← hlast] at hbchain
    have hprefix : chainTo H d0 f a.last = chainTo H d0 g a.last :=
      ha.2.2.symm.trans (hchain.trans hbchain)
    have hle : a.previousLast ≤ a.last := by
      rcases ha.1.2 with hlt | ⟨he, _⟩
      · exact Nat.le_of_lt hlt
      · exact Nat.le_of_eq he
    have hag := (agree_of_chainTo hinj d0 hprefix).mono hle
    calc
      a.previous = chainTo H d0 f a.previousLast := ha.2.1
      _ = chainTo H d0 g a.previousLast := chainTo_congr H d0 hag
      _ = b.previous := by rw [hboundary]; exact hb.2.1.symm
  · exact Or.inr (by simp [BatchSeal.Equivocates, hlast, hboundary])

/-- **P1, proof-walk soundness.** A record `r` at position `p`, verified by extending the chain
from `H prev r` at `p` with records `ext (p + 1) .. ext through` to a verified checkpoint's
`chain`, is the history's record at `p`; and `p` is sealed history or committed on the
current segment. The only cryptographic premise is `H-inj`. -/
theorem p1_proof_walk_sound (hinj : ChainInjective H) {s : Sys K W R X} (hs : Reachable H d0 s)
    {c : Checkpoint D R} (hv : c.Verified H d0 s)
    {p : Nat} (hp0 : 0 < p) (hp : p ≤ c.through) (prev : D) (r : R) (ext : Nat → R)
    (hwalk : extend H (H prev r) ext p (c.through - p) = c.chain) :
    history s p = r ∧ (p ≤ s.frontier ∨ ∃ S, s.head = .hot S ∧ Committed s S p) := by
  have h := reachable_inv hinj hs
  obtain ⟨hch, hext⟩ := h.verified_history hv
  have hsplit := chainTo_eq_extend H d0 (history s) p (c.through - p)
  rw [Nat.add_sub_cancel' hp, hch] at hsplit
  have hstart := extend_start_eq hinj (c.through - p) (hwalk.trans hsplit)
  obtain ⟨q, rfl⟩ : ∃ q, p = q + 1 := ⟨p - 1, by omega⟩
  simp only [chainTo] at hstart
  refine ⟨((hinj _ _ _ _ hstart).2).symm, ?_⟩
  rcases hext with hle | ⟨S, hh, g, hg, A, hA, hpos⟩
  · exact Or.inl (by omega)
  · exact Or.inr ⟨S, hh, g, hg, A, hA, fun k hk hAk => Nat.le_trans hp (hpos k hk hAk)⟩


/-! ## Repair and re-replication -/

/-- **T1(c), first clause.** Once a keeper is fenced for `S`, no step changes what it admitted
by `append`, so nothing it receives afterwards (a `repair` included) counts toward a commit. -/
theorem t1c_no_count_after_fence {s s' : Sys K W R X} (hstep : Step H d0 s s') {k : K} {S : Nat}
    {g : Genesis K W} (hg : s.gen S = some g) (hf : s.fenced k S = true) :
    s'.fenced k S = true ∧ s'.aacc k S = s.aacc k S := by
  cases hstep with
  | genesis S' g' pre hfresh _ =>
    have : S ≠ S' := by intro e; subst e; rw [hg] at hfresh; cases hfresh
    simp [this, hf]
  | accept k' S' _ pos _ _ _ _ _ _ hf' _ _ _ =>
    by_cases e : k = k' ∧ S = S'
    · obtain ⟨rfl, rfl⟩ := e; rw [hf] at hf'; cases hf'
    · constructor <;> simp_all
  | fence k' S' _ _ _ _ => simp only; split <;> simp_all
  | _ => exact ⟨hf, rfl⟩

/-- Every keeper holds a prefix of its segment's writer log: `repair` copies only records some
member already holds (K5), so a keeper's chain is the writer's chain cut at `accepted`. -/
theorem keeper_holds_writer_prefix (hinj : ChainInjective H) {s : Sys K W R X}
    (hs : Reachable H d0 s) {S : Nat} {g : Genesis K W} (hg : s.gen S = some g) (k : K) :
    s.aacc k S ≤ s.acc k S ∧ s.acc k S ≤ s.wlen S :=
  let h := (reachable_inv hinj hs).acc_bounds S g k hg
  ⟨h.2.1, h.2.2.1⟩

/-! ## Declared loss -/

/-- **No commit after a declared loss.** Under `LossEvidence` (every member gone for good or
fenced), what each member admitted by `append` is frozen at the declaration. -/
theorem loss_freezes_appends (hinj : ChainInjective H) {s : Sys K W R X} (hs : Reachable H d0 s)
    {S : Nat} {L : LostRec K R} (hL : s.lost S = some L) (k : K) : s.aacc k S = L.snap k :=
  ((reachable_inv hinj hs).lost_ok S L hL).2.2.2.2.1 k

/-- **No commit after a declared loss**, as commits: a position is committed on a lost segment
now iff it was committed at the declaration. -/
theorem loss_no_commit_after (hinj : ChainInjective H) {s : Sys K W R X} (hs : Reachable H d0 s)
    {S p : Nat} {L : LostRec K R} (hL : s.lost S = some L) :
    Committed s S p ↔
      ∃ g, s.gen S = some g ∧ ∃ A, Quorum g.members A ∧ ∀ k ∈ g.members, A k = true → p ≤ L.snap k := by
  have hfz := loss_freezes_appends hinj hs hL
  constructor
  · rintro ⟨g, hg, A, hA, hp⟩; exact ⟨g, hg, A, hA, fun k hk hAk => hfz k ▸ hp k hk hAk⟩
  · rintro ⟨g, hg, A, hA, hp⟩; exact ⟨g, hg, A, hA, fun k hk hAk => (hfz k).symm ▸ hp k hk hAk⟩

/-- **The RPO of a declared loss is exactly the records above the durable checkpoint.** After
`End{lost}` the history ends at the durable checkpoint's `through`; up to it, the history is
both the checkpoint's root and the lost segment's log; and every acknowledged record of every
other segment is at or below it, so only the lost segment's records above `through` are lost. -/
theorem loss_rpo (hinj : ChainInjective H) {s : Sys K W R X} (hs : Reachable H d0 s)
    {S : Nat} {L : LostRec K R} (hL : s.lost S = some L) :
    s.head = .done ∧ s.frontier = L.through ∧
    (∀ p, 0 < p → p ≤ L.through → history s p = L.root p ∧ history s p = s.log S p) ∧
    (∀ T p, Acked s T p → T ≠ S → p ≤ L.through) := by
  have h := reachable_inv hinj hs
  obtain ⟨hd, _, _, _, _, hfr, hagS, hagR, _⟩ := h.lost_ok S L hL
  have hhist : history s = s.hist := by unfold history; rw [hd]
  refine ⟨hd, hfr, fun p hp0 hp => ⟨?_, ?_⟩, ?_⟩
  · rw [hhist]; exact (hagR p hp0 hp).symm
  · rw [hhist]; exact (hagS p hp0 hp).symm
  · intro T p hack hne
    obtain ⟨_, f, hf, _, rfl, rfl, _⟩ := hack
    obtain ⟨_, t, _, ht, _⟩ := h.facts_ok f hf
    rcases h.current_or_sealed ht with hh | ⟨sr, hsr⟩ | ⟨L', hL'⟩
    · rw [hd] at hh; cases hh
    · have := h.committed_le_E hsr (h.fact_committed hf)
      have := (h.history_agree hsr).2
      omega
    · exact absurd (h.lost_unique _ _ _ _ hL' hL) hne

/-! ## Keeper restarts -/

/-- **An empty restart reports nothing it cannot vouch for.** Once a keeper restarted empty for
`S`, no step lets it accept, be repaired, fence or answer a query for `S` again. (T1 and T2 are
proved above over runs that include these restarts.) -/
theorem empty_restart_silent (hinj : ChainInjective H) {s s' : Sys K W R X}
    (hs : Reachable H d0 s) (hstep : Step H d0 s s') {k : K} {S : Nat}
    (hgone : s.gone k S = true) :
    s'.gone k S = true ∧ s'.acc k S = s.acc k S ∧ s'.aacc k S = s.aacc k S ∧
    s'.fenced k S = s.fenced k S ∧
    ∀ r sn, s'.resp r k = some sn → sn.seg = S → s.resp r k = some sn := by
  have hgen := (reachable_inv hinj hs).gone_gen k S hgone
  cases hstep with
  | genesis S' g' pre hfresh _ =>
    obtain ⟨g, hg⟩ := hgen
    have : S ≠ S' := by intro e; subst e; rw [hg] at hfresh; cases hfresh
    refine ⟨?_, ?_, ?_, ?_, fun _ _ x _ => x⟩ <;> simp [this, hgone]
  | accept k' S' _ pos _ _ _ _ _ hg' _ _ _ _ =>
    by_cases e : k = k' ∧ S = S'
    · obtain ⟨rfl, rfl⟩ := e; rw [hgone] at hg'; cases hg'
    · refine ⟨?_, ?_, ?_, ?_, fun _ _ x _ => x⟩ <;> simp_all
  | fence k' S' _ _ _ hg' =>
    by_cases e : k = k' ∧ S = S'
    · obtain ⟨rfl, rfl⟩ := e; rw [hgone] at hg'; cases hg'
    · refine ⟨?_, ?_, ?_, ?_, fun _ _ x _ => x⟩ <;> simp_all
  | repair k' _ S' n _ _ _ hg' _ _ _ =>
    by_cases e : k = k' ∧ S = S'
    · obtain ⟨rfl, rfl⟩ := e; rw [hgone] at hg'; cases hg'
    · refine ⟨?_, ?_, ?_, ?_, fun _ _ x _ => x⟩ <;> simp_all
  | wipe k' S' _ _ =>
    refine ⟨?_, rfl, rfl, rfl, fun _ _ x _ => x⟩
    simp only; split <;> simp_all
  | respond r' k' S' _ _ _ _ _ hg' =>
    refine ⟨hgone, rfl, rfl, rfl, ?_⟩
    intro r sn hr hseg
    simp only at hr
    split at hr
    · rename_i e; obtain ⟨rfl, rfl⟩ := e
      cases hr; simp only at hseg; subst hseg; rw [hgone] at hg'; cases hg'
    · exact hr
  | _ => exact ⟨hgone, rfl, rfl, rfl, fun _ _ x _ => x⟩

end Logkeeper.Ideal
