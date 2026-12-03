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

variable {K W R D : Type} [DecidableEq K] {H : D → R → D} {d0 : D}
set_option linter.unusedSectionVars false

/-- The writer acknowledged position `p` of segment `S` at time `t`: it counted `p` committed
on a quorum of `S` (`Step.commit`). -/
def AckedAt (s : Sys K W R) (S p t : Nat) : Prop :=
  ∃ f ∈ s.facts, f.src = .writer ∧ f.seg = S ∧ f.pos = p ∧ f.time = t

def Acked (s : Sys K W R) (S p : Nat) : Prop := ∃ t, AckedAt s S p t

theorem Inv.fact_committed {s : Sys K W R} (h : Inv s) {f : Fact K} (hf : f ∈ s.facts) :
    Committed s f.seg f.pos := by
  obtain ⟨g, _, hg, _, _, _, hq, hpos, _⟩ := h.facts_ok f hf
  exact ⟨g, hg, f.A, hq, hpos⟩

theorem Inv.committed_le_E {s : Sys K W R} (h : Inv s) {S p : Nat} {sr : SealRec K}
    (hs : s.sealed S = some sr) (hc : Committed s S p) : p ≤ sr.E := by
  obtain ⟨g, hg, A, hA, hp⟩ := hc
  exact h.quorum_le_E hs hg hA hp

/-- An installed segment is the current `Hot` one or sealed. -/
theorem Inv.current_or_sealed {s : Sys K W R} (h : Inv s) {S t : Nat}
    (ht : s.installed S = some t) : s.head = .hot S ∨ ∃ sr, s.sealed S = some sr := by
  have h9 := h.head_ok
  unfold HeadOk at h9
  cases hh : s.head with
  | hot S0 =>
    by_cases e : S = S0
    · subst e; exact Or.inl rfl
    · exact Or.inr (h.others_sealed hh ht e)
  | cold th root => rw [hh] at h9; exact Or.inr (h9.2.2 S t ht)
  | done => rw [hh] at h9; exact Or.inr (h9 S t ht)

/-- A sealed segment's log is the history up to its recorded `E`. -/
theorem Inv.history_agree {s : Sys K W R} (h : Inv s) {S : Nat} {sr : SealRec K}
    (hs : s.sealed S = some sr) : Agree (history s) (s.log S) sr.E ∧ sr.E ≤ s.frontier := by
  obtain ⟨t, ht, _⟩ := h.sealed_inst S sr hs
  obtain ⟨g, hg⟩ := h.inst_gen S t ht
  obtain ⟨_, _, hfr, hag⟩ := h.sealed_shape S sr g hs hg
  refine ⟨?_, hfr⟩
  have h9 := h.head_ok
  unfold HeadOk at h9
  unfold history
  cases hh : s.head with
  | hot S0 =>
    rw [hh] at h9
    exact (h9.2.2.2.mono hfr).trans hag.symm
  | cold _ _ => exact hag.symm
  | done => exact hag.symm

/-! ## T1: one writer at a time -/

/-- **T1(c).** Every record committed on a sealed segment `S` (held by a quorum of its members,
at any time, including after the CAS) is at or below the `E` the seal recorded. -/
theorem t1c_committed_le_end (hinj : ChainInjective H) {s : Sys K W R}
    (hs : Reachable H d0 s) {S p : Nat} {sr : SealRec K}
    (hsr : s.sealed S = some sr) (hc : Committed s S p) : p ≤ sr.E :=
  (reachable_inv hinj hs).committed_le_E hsr hc

/-- **T1(a).** An acknowledged append on a segment later replaced by a seal is at or below the
`E` that seal recorded. (Declared loss, the one CAS without a fence quorum, is not a step of
this model: it is the exception SPEC r4 §7.2 names.) -/
theorem t1a_acked_le_end (hinj : ChainInjective H) {s : Sys K W R}
    (hs : Reachable H d0 s) {S p : Nat} {sr : SealRec K}
    (hack : Acked s S p) (hsr : s.sealed S = some sr) : p ≤ sr.E := by
  have h := reachable_inv hinj hs
  obtain ⟨_, f, hf, _, rfl, rfl, _⟩ := hack
  exact h.committed_le_E hsr (h.fact_committed hf)

/-- **T1(a), in history form.** An acknowledged record is the history's record at its position,
and that position is sealed history or on the current segment. -/
theorem t1a_acked_in_history (hinj : ChainInjective H) {s : Sys K W R}
    (hs : Reachable H d0 s) {S p : Nat} (hack : Acked s S p) (hp : 0 < p) :
    history s p = s.log S p ∧ (p ≤ s.frontier ∨ s.head = .hot S) := by
  have h := reachable_inv hinj hs
  obtain ⟨_, f, hf, _, rfl, rfl, _⟩ := hack
  obtain ⟨_, t, _, ht, _⟩ := h.facts_ok f hf
  rcases h.current_or_sealed ht with hh | ⟨sr, hsr⟩
  · refine ⟨?_, Or.inr hh⟩
    unfold history; rw [hh]
  · have hle := h.committed_le_E hsr (h.fact_committed hf)
    obtain ⟨hag, hfr⟩ := h.history_agree hsr
    exact ⟨hag f.pos hp hle, Or.inl (Nat.le_trans hle hfr)⟩

/-- **T1(b).** Acknowledged appends of different segments of one database never share a
position. -/
theorem t1b_acked_positions_unique (hinj : ChainInjective H) {s : Sys K W R}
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
theorem t2i_fresh_read_covers_acks (hinj : ChainInjective H) {s : Sys K W R}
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
theorem t2iii_fresh_reads_monotone (hinj : ChainInjective H) {s : Sys K W R}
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

/-- A verified checkpoint's `chain` is the history's chain at `through`, and `through` is
within sealed history or committed on the current segment. -/
theorem Inv.verified_history {s : Sys K W R} (h : Inv s) {c : Checkpoint D R}
    (hv : c.Verified H d0 s) :
    chainTo H d0 (history s) c.through = c.chain ∧
    (c.through ≤ s.frontier ∨ ∃ S, s.head = .hot S ∧ Committed s S c.through) := by
  obtain ⟨_, hev⟩ := hv
  cases he : c.evidence with
  | committed S =>
    rw [he] at hev
    obtain ⟨⟨f, hf, hseg, _, hle⟩, hch⟩ := hev
    obtain ⟨g, t, hg, ht, _, _, hq, hpos, _⟩ := h.facts_ok f hf
    rw [hseg] at hg ht hpos
    rcases h.current_or_sealed ht with hh | ⟨sr, hsr⟩
    · refine ⟨?_, Or.inr ⟨S, hh, g, hg, f.A, hq, fun k hk hA => Nat.le_trans hle (hpos k hk hA)⟩⟩
      unfold history; rw [hh]; exact hch
    · have hE := h.quorum_le_E hsr hg hq hpos
      obtain ⟨hag, hfr⟩ := h.history_agree hsr
      refine ⟨?_, Or.inl (by omega)⟩
      rw [chainTo_congr H d0 (hag.mono (Nat.le_trans hle hE))]; exact hch
  | sealed S =>
    rw [he] at hev
    obtain ⟨sr, hsr, hE, hch⟩ := hev
    obtain ⟨hag, hfr⟩ := h.history_agree hsr
    refine ⟨?_, Or.inl (by omega)⟩
    rw [chainTo_congr H d0 (hag.mono (Nat.le_of_eq hE.symm))]; exact hch

/-- **Drop safety.** If `S` is dropped with a verified checkpoint whose `through ≥ E(S)` (the
`Step.drop` guard), every record committed on `S` is covered by the checkpoint's root. -/
theorem drop_safe (hinj : ChainInjective H) {s : Sys K W R} (hs : Reachable H d0 s)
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
theorem drop_requires_cover {s s' : Sys K W R} (hstep : Step H d0 s s') {S : Nat}
    (hbefore : s.dropped S = false) (hafter : s'.dropped S = true) :
    ∃ (c : Checkpoint D R) (sr : SealRec K), s.sealed S = some sr ∧ c.Verified H d0 s ∧
      sr.E ≤ c.through := by
  cases hstep with
  | drop S' c sr hs hv hcov =>
    by_cases e : S = S'
    · subst e; exact ⟨c, sr, hs, hv, hcov⟩
    · simp [upd_apply, e, hbefore] at hafter
  | _ => simp_all

/-- **P1, proof-walk soundness.** A record `r` at position `p`, verified by extending the chain
from `H prev r` at `p` with records `ext (p + 1) .. ext through` to a verified checkpoint's
`chain`, is the history's record at `p`; and `p` is sealed history or committed on the
current segment. The only cryptographic premise is `H-inj`. -/
theorem p1_proof_walk_sound (hinj : ChainInjective H) {s : Sys K W R} (hs : Reachable H d0 s)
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

end Logkeeper.Ideal
