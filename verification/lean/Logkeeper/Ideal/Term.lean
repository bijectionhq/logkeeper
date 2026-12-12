import Logkeeper.Ideal.Keys

/-!
# TERM-v1: the terminal seal

`docs/endgame/API-v1.md` (TERM-v1, §3.5): a head's `End` has a cause, `EndCause = Moved | Lost |
Terminal`. In the model, `Head.moved` is `End{Moved}`. `Head.done` is `End{Lost}` after
`Step.declareLoss` and `End{Terminal}` after `Step.sealTo` or `Step.endCold` with
`Next.done expectedEnd`. A hot terminal seal needs a quorum fence certificate (`Cert`)
and the recovered end. A cold terminal seal uses the parked cut and carries the parked root.

| TERM-v1 | Theorem |
| --- | --- |
| Hot terminal seal needs a quorum fence and `expected_end = E` | `terminal_seal_requires` |
| Cold terminal seal needs `expected_end = through` and keeps the parked root | `terminal_seal_requires_cold` |
| Irrevocable: `End` has no successor step, a wake included (`Ended`) | `done_has_no_successor_step`, `terminal_irrevocable`, `terminal_irrevocable_run`, `terminal_wake_refused` |
| Reads at the final cut stay available until Drop | `terminal_reads_at_final_cut` |
-/

namespace Logkeeper.Ideal

variable {K W R D X : Type} [DecidableEq K]
set_option linter.unusedSectionVars false
set_option linter.unusedVariables false

/-- Why a head ended (`EndCause` in API-v1). -/
inductive EndCause where
  | moved
  | lost
  | terminal

/-- The head is `End` with cause `c`. -/
def EndedBy (s : Sys K W R X) : EndCause → Prop
  | .moved => ∃ last E root, s.head = .moved last E root
  | .lost => s.head = .done ∧ ∃ S L, s.lost S = some L
  | .terminal => s.head = .done ∧ ∀ S, s.lost S = none

/-- Zero or more steps from `s`. -/
inductive Steps (H : D → R → D) (d0 : D) (s : Sys K W R X) : Sys K W R X → Prop
  | refl : Steps H d0 s s
  | tail {s' s'' : Sys K W R X} : Steps H d0 s s' → Step H d0 s' s'' → Steps H d0 s s''

variable {H : D → R → D} {d0 : D}

theorem Steps.reachable {s s' : Sys K W R X} (hrun : Steps H d0 s s')
    (hs : Reachable H d0 s) : Reachable H d0 s' := by
  induction hrun with
  | refl => exact hs
  | tail _ hstep ih => exact ih.step hstep

theorem Steps.keeps_stale_deleted {s s' : Sys K W R X} (hrun : Steps H d0 s s')
    {T expected : Nat} (hi : s.installed T = none) (hk : s.keys T = .deleted)
    (he : s.keyExpected T = some expected) (hstale : expected < s.ver) :
    s'.installed T = none ∧ s'.keys T = .deleted ∧
      s'.keyExpected T = some expected ∧ expected < s'.ver := by
  induction hrun with
  | refl => exact ⟨hi, hk, he, hstale⟩
  | tail _ hstep ih =>
    obtain ⟨hi', hk', he', hs'⟩ := ih
    exact ⟨hstep.keeps_stale_uninstalled hi' he' hs',
      hstep.keeps_deleted_expectation hk' he' hs'⟩

/-- In every continuation after a listed cleanup, the deleted segment remains uninstalled. -/
theorem ks_listed_never_installs {s final : Sys K W R X} (hs : Reachable H d0 s)
    {T wonAt expected : Nat} (walk : ListedWalk s wonAt) (hdel : walk.Deletable T expected)
    (hrun : Steps H d0 (s.discardOrphan T) final) :
    final.installed T = none := by
  have hv := (reachable_key_invariants hs).2
  have hkey : (s.discardOrphan T).keys T = .deleted := upd_same _ _ _
  exact (hrun.keeps_stale_deleted (walk.uninstalled hv hdel) hkey hdel.1
    (walk.stale hv hdel)).1

/-- **A hot terminal seal needs a quorum fence and `expected_end = E`.** Entering
`End{Terminal}` from `Hot S` records a fence certificate for `S` at the recovered end `E`,
which is also the caller's expected end and the final cut. -/
theorem terminal_seal_requires {s s' : Sys K W R X} (hstep : Step H d0 s s')
    (hbefore : ∃ S, s.head = .hot S) (hafter : EndedBy s' .terminal) :
    ∃ S F E expectedEnd, s.head = .hot S ∧ Cert s S F E ∧
      s'.hotTerminal = some expectedEnd ∧ expectedEnd = E ∧
      s'.sealed S = some ⟨E, F, s.now⟩ ∧ s'.frontier = expectedEnd := by
  obtain ⟨S0, hhot⟩ := hbefore
  have hT : s'.head = .done ∧ ∀ S, s'.lost S = none := hafter
  obtain ⟨hd, hl⟩ := hT
  cases hstep with
  | sealTo S F E nx hh hcert hrep hnext hkey =>
    cases nx with
    | hot S' =>
      change Head.hot S' = .done at hd
      cases hd
    | cold root =>
      change Head.cold E root = .done at hd
      cases hd
    | moved root =>
      change Head.moved (some S) E root = .done at hd
      cases hd
    | done ee =>
      have hee : ee = E := hnext
      refine ⟨S, F, E, ee, hh, hcert, rfl, hee, ?_, hee.symm⟩
      show upd s.sealed S (some ⟨E, F, s.now⟩) S = some ⟨E, F, s.now⟩
      exact upd_same _ _ _
  | endCold th root nx hh hnext =>
    rw [hhot] at hh
    cases hh
  | wake S' th root g' hh hg hb hi hc hkey =>
    change Head.hot S' = .done at hd
    cases hd
  | adopt last E root hh hc =>
    change Head.cold E root = .done at hd
    cases hd
  | declareLoss S g c hh hg hev hmin hv hcov =>
    have hS : upd s.lost S (some ⟨c.through, c.root, s.now, fun k => s.aacc k S⟩) S = none := hl S
    rw [upd_same] at hS
    cases hS
  | _ =>
    change s.head = .done at hd
    rw [hhot] at hd
    cases hd

/-- **A cold terminal seal ends exactly at the parked cut.** The cold ending
records the actual request and parked root, sets the final cut, and preserves
the keeper and key state. -/
theorem terminal_seal_requires_cold {s s' : Sys K W R X} (hstep : Step H d0 s s')
    {through : Nat} {root : Nat → R} (hbefore : s.head = .cold through root)
    (hafter : EndedBy s' .terminal) :
    ∃ expectedEnd, expectedEnd = through ∧ s'.coldTerminal = some (expectedEnd, root) ∧
      s'.frontier = through ∧ s' = s.endCold through root (.done expectedEnd) := by
  have hT : s'.head = .done ∧ ∀ S, s'.lost S = none := hafter
  obtain ⟨hd, _⟩ := hT
  cases hstep with
  | sealTo S F E nx hh hcert hrep hnext hkey =>
    rw [hbefore] at hh
    cases hh
  | endCold th parked nx hh hnext =>
    have hmatch : Head.cold th parked = .cold through root := hh.symm.trans hbefore
    injection hmatch with hth hroot
    subst th
    subst parked
    cases nx with
    | hot _ => exact False.elim hnext
    | cold _ => exact False.elim hnext
    | moved nextRoot =>
      change Head.moved none through nextRoot = .done at hd
      cases hd
    | done expectedEnd =>
      have hexact : expectedEnd = through := hnext
      exact ⟨expectedEnd, hexact, rfl, rfl, rfl⟩
  | wake S' th parked g' hh hg hb hi hc hkey =>
    change Head.hot S' = .done at hd
    cases hd
  | adopt last E parked hh hc =>
    change Head.cold E parked = .done at hd
    cases hd
  | declareLoss S g c hh hg hev hmin hv hcov =>
    rw [hbefore] at hh
    cases hh
  | _ =>
    change s.head = .done at hd
    rw [hbefore] at hd
    cases hd

/-- **`End` has no successor step** (`done` is absorbing; API-v1 §3.5). From a `done` head every
step keeps the head, the installed segments, the final cut, the history and the declared
losses. -/
theorem done_has_no_successor_step {s s' : Sys K W R X} (hstep : Step H d0 s s')
    (hd : s.head = .done) :
    s'.head = .done ∧ s'.installed = s.installed ∧ s'.frontier = s.frontier ∧
      s'.hist = s.hist ∧ s'.lost = s.lost := by
  cases hstep with
  | sealTo S F E nx hh _ _ _ _ =>
    rw [hd] at hh
    cases hh
  | endCold th root nx hh _ =>
    rw [hd] at hh
    cases hh
  | wake S' th root g' hh _ _ _ _ _ =>
    rw [hd] at hh
    cases hh
  | adopt last E root hh _ =>
    rw [hd] at hh
    cases hh
  | declareLoss S g c hh _ _ _ _ _ =>
    rw [hd] at hh
    cases hh
  | _ => exact ⟨hd, rfl, rfl, rfl, rfl⟩

/-- **Irrevocable.** No step from a `Terminal` head yields a non-terminal head. -/
theorem terminal_irrevocable {s s' : Sys K W R X} (hstep : Step H d0 s s')
    (ht : EndedBy s .terminal) :
    EndedBy s' .terminal ∧ s'.installed = s.installed ∧ s'.frontier = s.frontier ∧
      s'.hist = s.hist := by
  have hT : s.head = .done ∧ ∀ S, s.lost S = none := ht
  obtain ⟨hd, hl⟩ := hT
  obtain ⟨hd', hi, hf, hh, hlost⟩ := done_has_no_successor_step hstep hd
  refine ⟨?_, hi, hf, hh⟩
  have hT' : s'.head = .done ∧ ∀ S, s'.lost S = none := ⟨hd', fun S => by rw [hlost]; exact hl S⟩
  exact hT'

/-- **Irrevocable, over runs.** Every state reached from a `Terminal` head is `Terminal`, with
the same installed segments, final cut and history. -/
theorem terminal_irrevocable_run {s s' : Sys K W R X} (hrun : Steps H d0 s s')
    (ht : EndedBy s .terminal) :
    EndedBy s' .terminal ∧ s'.installed = s.installed ∧ s'.frontier = s.frontier ∧
      s'.hist = s.hist := by
  induction hrun with
  | refl => exact ⟨ht, rfl, rfl, rfl⟩
  | tail _ hstep ih =>
    obtain ⟨ht', hi, hf, hh⟩ := ih
    obtain ⟨ht'', hi', hf', hh'⟩ := terminal_irrevocable hstep ht'
    exact ⟨ht'', hi'.trans hi, hf'.trans hf, hh'.trans hh⟩

/-- **Wake is refused** (`Ended`): a `Terminal` head is not `Cold`, so `Step.wake` does not
apply, and no step makes the head `Hot` again or installs a segment. -/
theorem terminal_wake_refused {s s' : Sys K W R X} (hstep : Step H d0 s s')
    (ht : EndedBy s .terminal) :
    (∀ th root, s.head ≠ .cold th root) ∧ (∀ S, s'.head ≠ .hot S) ∧
      s'.installed = s.installed := by
  have hT : s.head = .done ∧ ∀ S, s.lost S = none := ht
  obtain ⟨hd, _⟩ := hT
  obtain ⟨hd', hi, _⟩ := done_has_no_successor_step hstep hd
  refine ⟨fun th root h => ?_, fun S h => ?_, hi⟩
  · rw [hd] at h
    cases h
  · rw [hd'] at h
    cases h

/-- **Reads at the final cut stay available until Drop.** At a `Terminal` head whose last
segment `S` was sealed at the final cut `E`, every position up to `E` is in the history and
is `S`'s record there, and, until Drop deletes `S`'s `K_S`, that `K_S` is live and opens
every record of `S`. The seal disposes of nothing. -/
theorem terminal_reads_at_final_cut (hinj : ChainInjective H) {s : Sys K W R X}
    (hs : Reachable H d0 s) (ht : EndedBy s .terminal) {S : Nat} {sr : SealRec K}
    (hsr : s.sealed S = some sr) (hlast : sr.E = s.frontier) (hlive : s.erased S = false) :
    (∀ p, 0 < p → p ≤ s.frontier → history s p = s.log S p) ∧
    ∃ k, s.keys S = .live k ∧ ∀ c, s.RecordOf S c → Opens k c := by
  have h := reachable_inv hinj hs
  have hk := reachable_kinv hs
  obtain ⟨t, hti, _⟩ := h.sealed_inst S sr hsr
  obtain ⟨k, hkey⟩ := hk.inst_live S t hti hlive
  obtain ⟨hag, _⟩ := h.history_agree hsr
  refine ⟨fun p hp0 hp => hag p hp0 (by omega), k, hkey, fun c hc => ?_⟩
  have hc' : c.seg = S ∧ ∃ t, s.kmade S = some (c.key, t) := hc
  obtain ⟨_, t', hm⟩ := hc'
  obtain ⟨t'', hm'⟩ := hk.live_made S k hkey
  rw [hm'] at hm
  have hck : k = c.key := (Prod.mk.inj (Option.some.inj hm)).1
  exact hck.symm

end Logkeeper.Ideal
