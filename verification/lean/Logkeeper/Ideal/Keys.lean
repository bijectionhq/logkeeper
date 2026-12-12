import Logkeeper.Ideal.Invariant

/-!
# The segment-key lifecycle (`K_S`, IDEAL §0.1)

Each segment's records are sealed under one data key, wrapped by its `K_S` in the key home.
A genesis attempt draws a fresh data key and writes `K_S` create-only (`Step.createKey`); the
head CAS installs a segment only once its `K_S` is live (`Step.wake`, `KeyReady` in
`Step.sealTo`); a lost or ambiguous CAS only records an orphan candidate (`Step.casFail`);
orphan cleanup deletes the `K_S` of a never-installed orphan at or below the installed head's
base (`Step.dropOrphan`), or from a database listing subject to KS-ORPHAN-v1
(`Step.dropListed`); Drop deletes `K_S` first (`Step.dropKey`), then the bytes
(`Step.drop`).

Encryption is abstract: a record sealed under data key `k` is a `Cipher` with `key = k`, and it
opens only under `k` (`Opens`). This is the authenticated-cipher premise, stated as a
definition, not an axiom.

`KInv` is the key home's invariant; it needs no hash premise (`reachable_kinv`).

| Property | Theorem |
| --- | --- |
| `K_S` is created before any segment becomes head | `ks_created_before_head`, `ks_live_while_hot` |
| A lost or ambiguous CAS never deletes `K_S` | `ks_cas_fail_keeps_keys`, `ks_delete_only_by_drop_or_orphan`, `ks_installed_kept_until_drop` |
| Data keys are pairwise distinct across all `K_S` ever created | `ks_keys_distinct` |
| An orphan `K_S` decrypts nothing of another segment | `ks_other_key_opens_nothing`, `ks_orphan_decrypts_nothing` |
| After Drop no `K_S` opens the dropped segment's records | `ks_deleted_opens_nothing`, `ks_drop_erases` |
-/

namespace Logkeeper.Ideal

variable {K W R D X : Type} [DecidableEq K] {H : D → R → D} {d0 : D}
set_option linter.unusedSectionVars false
set_option linter.unusedVariables false

theorem upd_of_ne {α β : Type} [DecidableEq α] (f : α → β) {a x : α} (v : β) (h : x ≠ a) :
    upd f a v x = f x := by
  simp [upd, h]

/-- A record of segment `seg` at `pos`, sealed under the data key `key` (AES-256-GCM in the
code). -/
structure Cipher (X : Type) where
  key : X
  seg : Nat
  pos : Nat

/-- Decryption, abstractly: a cipher opens under `k` iff it was sealed under `k`. -/
def Opens (k : X) (c : Cipher X) : Prop := c.key = k

/-- `c` is a record of segment `S`: the writer sealed it under the data key that `S`'s `K_S`
was created with. -/
def Sys.RecordOf (s : Sys K W R X) (S : Nat) (c : Cipher X) : Prop :=
  c.seg = S ∧ ∃ t, s.kmade S = some (c.key, t)

/-- The key home's invariant. -/
structure KInv (s : Sys K W R X) : Prop where
  made_absent : ∀ S, s.keys S = .absent → s.kmade S = none
  live_made : ∀ S k, s.keys S = .live k → ∃ t, s.kmade S = some (k, t)
  made_time : ∀ S k t, s.kmade S = some (k, t) → t < s.now ∧ k ∈ s.drawn
  made_inj : ∀ S1 S2 k t1 t2, s.kmade S1 = some (k, t1) → s.kmade S2 = some (k, t2) → S1 = S2
  inst_made : ∀ S t, s.installed S = some t → ∃ k tk, s.kmade S = some (k, tk) ∧ tk < t
  inst_live : ∀ S t, s.installed S = some t → s.erased S = false → ∃ k, s.keys S = .live k
  erased_del : ∀ S, s.erased S = true → s.keys S = .deleted
  erased_sealed : ∀ S, s.erased S = true → ∃ sr, s.sealed S = some sr
  dropped_del : ∀ S, s.dropped S = true → s.keys S = .deleted

theorem kinv_init (root : Nat → R) (log0 : Nat → Nat → R) :
    KInv (Sys.init (K := K) (W := W) (X := X) root log0) := by
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩ <;> simp [Sys.init]

/-- Installation time and CAS version are two indexes of the same installed segments.
When an installed segment has a recorded expected version, it is the CAS's prior version. -/
structure VersionInv (s : Sys K W R X) : Prop where
  past : ∀ v S, s.hotAt v = some S → v < s.ver
  time_to_version : ∀ S t, s.installed S = some t → ∃ v, s.hotAt v = some S
  version_to_time : ∀ v S, s.hotAt v = some S → ∃ t, s.installed S = some t
  agrees : ∀ v S e, s.hotAt v = some S → s.keyExpected S = some e → v = e

private theorem VersionInv.advance {s s' : Sys K W R X} (h : VersionInv s)
    (hver : s.ver ≤ s'.ver) (hhot : s'.hotAt = s.hotAt)
    (hinst : s'.installed = s.installed) (hexp : s'.keyExpected = s.keyExpected) :
    VersionInv s' := by
  constructor
  · intro v S hv
    rw [hhot] at hv
    exact Nat.lt_of_lt_of_le (h.past v S hv) hver
  · intro S t ht
    rw [hinst] at ht
    rw [hhot]
    exact h.time_to_version S t ht
  · intro v S hv
    rw [hhot] at hv
    rw [hinst]
    exact h.version_to_time v S hv
  · intro v S e hv he
    rw [hhot] at hv
    rw [hexp] at he
    exact h.agrees v S e hv he

private theorem VersionInv.install_hot {s : Sys K W R X} (h : VersionInv s)
    (S : Nat) (hexp : s.CasExpected S) :
    VersionInv { s with
      ver := s.ver + 1
      installed := upd s.installed S (some s.now)
      hotAt := upd s.hotAt s.ver (some S) } := by
  constructor
  · intro v T hT
    change upd s.hotAt s.ver (some S) v = some T at hT
    change v < s.ver + 1
    by_cases hv : v = s.ver
    · omega
    · rw [upd_of_ne _ _ hv] at hT
      exact Nat.lt_succ_of_lt (h.past v T hT)
  · intro T t ht
    change upd s.installed S (some s.now) T = some t at ht
    change ∃ v, upd s.hotAt s.ver (some S) v = some T
    by_cases hT : T = S
    · subst T
      exact ⟨s.ver, upd_same _ _ _⟩
    · rw [upd_of_ne _ _ hT] at ht
      obtain ⟨v, hv⟩ := h.time_to_version T t ht
      exact ⟨v, (upd_of_ne _ _ (Nat.ne_of_lt (h.past v T hv))).trans hv⟩
  · intro v T hv
    change upd s.hotAt s.ver (some S) v = some T at hv
    change ∃ t, upd s.installed S (some s.now) T = some t
    by_cases hT : T = S
    · subst T
      exact ⟨s.now, upd_same _ _ _⟩
    · have hne : v ≠ s.ver := by
        intro he
        rw [he, upd_same] at hv
        exact hT (Option.some.inj hv).symm
      rw [upd_of_ne _ _ hne] at hv
      obtain ⟨t, ht⟩ := h.version_to_time v T hv
      exact ⟨t, (upd_of_ne _ _ hT).trans ht⟩
  · intro v T e hv he
    change upd s.hotAt s.ver (some S) v = some T at hv
    change s.keyExpected T = some e at he
    by_cases hv' : v = s.ver
    · subst v
      rw [upd_same] at hv
      have hT := Option.some.inj hv
      subst T
      exact (hexp e he).symm
    · rw [upd_of_ne _ _ hv'] at hv
      exact h.agrees v T e hv he

private theorem VersionInv.step {s s' : Sys K W R X} (h : VersionInv s)
    (hk : KInv s) (hstep : Step H d0 s s') : VersionInv s' := by
  cases hstep with
  | sealTo S F E nx hh hcert hrep hnext hkey =>
    cases nx with
    | hot T =>
      have hv := h.install_hot T hkey.2
      exact ⟨hv.past, hv.time_to_version, hv.version_to_time, hv.agrees⟩
    | cold _ => exact h.advance (Nat.le_succ _) rfl rfl rfl
    | done _ => exact h.advance (Nat.le_succ _) rfl rfl rfl
    | moved _ => exact h.advance (Nat.le_succ _) rfl rfl rfl
  | wake T th root g hh hg hb hi hc hkey =>
    have hv := h.install_hot T hkey.2
    exact ⟨hv.past, hv.time_to_version, hv.version_to_time, hv.agrees⟩
  | createKey S k expected hab hfresh =>
    refine ⟨h.past, h.time_to_version, h.version_to_time, ?_⟩
    intro v T e hv he
    change upd s.keyExpected S expected T = some e at he
    have hne : T ≠ S := by
      intro ht
      subst T
      obtain ⟨t, ht⟩ := h.version_to_time v S hv
      obtain ⟨k', tk, hm, _⟩ := hk.inst_made S t ht
      rw [hk.made_absent S hab] at hm
      cases hm
    rw [upd_of_ne _ _ hne] at he
    exact h.agrees v T e hv he
  | endCold through root nx hh hnext => exact h.advance (Nat.le_succ _) rfl rfl rfl
  | adopt last E root hh hc => exact h.advance (Nat.le_succ _) rfl rfl rfl
  | declareLoss S g c hh hg hev hminority hv hcov => exact h.advance (Nat.le_succ _) rfl rfl rfl
  | _ => exact h.advance (Nat.le_refl _) rfl rfl rfl

/-- Every installed segment either follows the winning snapshot, is named by the walk,
or precedes its floor. In particular a listed deletion cannot target an installed key. -/
theorem ListedWalk.uninstalled {s : Sys K W R X} {wonAt T expected : Nat}
    (walk : ListedWalk s wonAt) (h : VersionInv s) (hdel : walk.Deletable T expected) :
    s.installed T = none := by
  obtain ⟨he, hnotNamed, hbefore, hfloor⟩ := hdel
  have hlt : expected < wonAt + 1 := hbefore
  cases hi : s.installed T with
  | none => rfl
  | some t =>
    obtain ⟨v, hv⟩ := h.time_to_version T t hi
    have heq : v = expected := h.agrees v T expected hv he
    subst v
    exact (hnotNamed (Or.inl ⟨expected, Nat.le_trans walk.covers hfloor, by omega, hv⟩)).elim

/-- A listed deletion has already lost its opportunity to win a CAS. -/
theorem ListedWalk.stale {s : Sys K W R X} {wonAt T expected : Nat}
    (walk : ListedWalk s wonAt) (h : VersionInv s) (hdel : walk.Deletable T expected) :
    expected < s.ver := by
  have hw := h.past wonAt walk.head walk.won
  have he : expected < wonAt + 1 := hdel.2.2.1
  omega

/-- A step that keeps the key home, may grow `sealed` and may install only segments whose
`K_S` is live preserves `KInv`. -/
theorem KInv.install {s s' : Sys K W R X} (h : KInv s)
    (hk : s'.keys = s.keys) (hm : s'.kmade = s.kmade) (hd : s'.drawn = s.drawn)
    (he : s'.erased = s.erased) (hdr : s'.dropped = s.dropped)
    (hs : ∀ S sr, s.sealed S = some sr → ∃ sr', s'.sealed S = some sr')
    (hn : s'.now = s.now + 1)
    (hi : ∀ S t, s'.installed S = some t →
      s.installed S = some t ∨ (t = s.now ∧ ∃ k, s.keys S = .live k)) :
    KInv s' := by
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9⟩ := h
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  · intro S hS
    rw [hk] at hS
    rw [hm]
    exact h1 S hS
  · intro S k hS
    rw [hk] at hS
    rw [hm]
    exact h2 S k hS
  · intro S k t hS
    rw [hm] at hS
    rw [hd, hn]
    obtain ⟨a, b⟩ := h3 S k t hS
    exact ⟨Nat.lt_succ_of_lt a, b⟩
  · intro S1 S2 k t1 t2 a b
    rw [hm] at a b
    exact h4 S1 S2 k t1 t2 a b
  · intro S t hS
    rw [hm]
    rcases hi S t hS with hS | ⟨rfl, k, hk'⟩
    · exact h5 S t hS
    · obtain ⟨tk, htk⟩ := h2 S k hk'
      exact ⟨k, tk, htk, (h3 S k tk htk).1⟩
  · intro S t hS he'
    rw [he] at he'
    rw [hk]
    rcases hi S t hS with hS | ⟨_, k, hk'⟩
    · exact h6 S t hS he'
    · exact ⟨k, hk'⟩
  · intro S hS
    rw [he] at hS
    rw [hk]
    exact h7 S hS
  · intro S hS
    rw [he] at hS
    obtain ⟨sr, hsr⟩ := h8 S hS
    exact hs S sr hsr
  · intro S hS
    rw [hdr] at hS
    rw [hk]
    exact h9 S hS

private theorem KInv.orphan_delete {s : Sys K W R X} (h : KInv s)
    (T : Nat) (hout : s.installed T = none) :
    KInv { s with
      keys := upd s.keys T .deleted
      orphan := upd s.orphan T none
      now := s.now + 1 } := by
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9⟩ := h
  refine ⟨?_, ?_, ?_, h4, h5, ?_, ?_, h8, ?_⟩
  · intro U hU
    change upd s.keys T .deleted U = .absent at hU
    by_cases e : U = T
    · subst e
      rw [upd_same] at hU
      cases hU
    · rw [upd_of_ne _ _ e] at hU
      exact h1 U hU
  · intro U k hU
    change upd s.keys T .deleted U = .live k at hU
    by_cases e : U = T
    · subst e
      rw [upd_same] at hU
      cases hU
    · rw [upd_of_ne _ _ e] at hU
      exact h2 U k hU
  · intro U k t hU
    obtain ⟨a, b⟩ := h3 U k t hU
    exact ⟨Nat.lt_succ_of_lt a, b⟩
  · intro U t hU he
    change s.installed U = some t at hU
    change ∃ k, upd s.keys T .deleted U = .live k
    by_cases e : U = T
    · subst e
      rw [hout] at hU
      cases hU
    · rw [upd_of_ne _ _ e]
      exact h6 U t hU he
  · intro U hU
    change upd s.keys T .deleted U = .deleted
    by_cases e : U = T
    · subst e
      exact upd_same _ _ _
    · rw [upd_of_ne _ _ e]
      exact h7 U hU
  · intro U hU
    change upd s.keys T .deleted U = .deleted
    by_cases e : U = T
    · subst e
      exact upd_same _ _ _
    · rw [upd_of_ne _ _ e]
      exact h9 U hU

/-- Every step preserves `KInv`. -/
theorem kinv_step {s s' : Sys K W R X} (h : KInv s) (hv : VersionInv s)
    (hstep : Step H d0 s s') : KInv s' := by
  cases hstep with
  | sealTo S F E nx hh hcert hrep hnext hkey =>
    refine h.install ?_ ?_ ?_ ?_ ?_ ?_ ?_ ?_
    any_goals rfl
    · intro T sr hT
      show ∃ sr', upd s.sealed S (some ⟨E, F, s.now⟩) T = some sr'
      by_cases e : T = S
      · subst e
        exact ⟨⟨E, F, s.now⟩, upd_same _ _ _⟩
      · refine ⟨sr, ?_⟩
        rw [upd_of_ne _ _ e]
        exact hT
    · intro T t hT
      change nx.install s.now s.installed T = some t at hT
      cases nx with
      | hot S' =>
        change upd s.installed S' (some s.now) T = some t at hT
        by_cases e : T = S'
        · subst e
          rw [upd_same] at hT
          exact Or.inr ⟨(Option.some.inj hT).symm, hkey.1⟩
        · rw [upd_of_ne _ _ e] at hT
          exact Or.inl hT
      | cold root => exact Or.inl hT
      | done _ => exact Or.inl hT
      | moved root => exact Or.inl hT
  | endCold _ _ _ _ _ =>
    exact h.install rfl rfl rfl rfl rfl (fun _ sr hsr => ⟨sr, hsr⟩) rfl
      (fun _ _ hT => Or.inl hT)
  | wake S' th root g' hh hg hb hi hc hkey =>
    refine h.install ?_ ?_ ?_ ?_ ?_ ?_ ?_ ?_
    any_goals rfl
    · intro T sr hT
      exact ⟨sr, hT⟩
    · intro T t hT
      change upd s.installed S' (some s.now) T = some t at hT
      by_cases e : T = S'
      · subst e
        rw [upd_same] at hT
        exact Or.inr ⟨(Option.some.inj hT).symm, hkey.1⟩
      · rw [upd_of_ne _ _ e] at hT
        exact Or.inl hT
  | drop S c sr hsr hv hcov hkey =>
    obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9⟩ := h
    refine ⟨h1, h2, ?_, h4, h5, h6, h7, h8, ?_⟩
    · intro T k t hT
      obtain ⟨a, b⟩ := h3 T k t hT
      exact ⟨Nat.lt_succ_of_lt a, b⟩
    · intro T hT
      change upd s.dropped S true T = true at hT
      by_cases e : T = S
      · subst e
        exact hkey
      · rw [upd_of_ne _ _ e] at hT
        exact h9 T hT
  | dropKey S c sr hsr hv hcov =>
    obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9⟩ := h
    refine ⟨?_, ?_, ?_, h4, h5, ?_, ?_, ?_, ?_⟩
    · intro T hT
      change upd s.keys S .deleted T = .absent at hT
      by_cases e : T = S
      · subst e
        rw [upd_same] at hT
        cases hT
      · rw [upd_of_ne _ _ e] at hT
        exact h1 T hT
    · intro T k hT
      change upd s.keys S .deleted T = .live k at hT
      by_cases e : T = S
      · subst e
        rw [upd_same] at hT
        cases hT
      · rw [upd_of_ne _ _ e] at hT
        exact h2 T k hT
    · intro T k t hT
      obtain ⟨a, b⟩ := h3 T k t hT
      exact ⟨Nat.lt_succ_of_lt a, b⟩
    · intro T t hT he
      change upd s.erased S true T = false at he
      change ∃ k, upd s.keys S .deleted T = .live k
      by_cases e : T = S
      · subst e
        rw [upd_same] at he
        cases he
      · rw [upd_of_ne _ _ e] at he
        rw [upd_of_ne _ _ e]
        exact h6 T t hT he
    · intro T hT
      change upd s.erased S true T = true at hT
      change upd s.keys S .deleted T = .deleted
      by_cases e : T = S
      · subst e
        exact upd_same _ _ _
      · rw [upd_of_ne _ _ e] at hT
        rw [upd_of_ne _ _ e]
        exact h7 T hT
    · intro T hT
      change upd s.erased S true T = true at hT
      by_cases e : T = S
      · subst e
        exact ⟨sr, hsr⟩
      · rw [upd_of_ne _ _ e] at hT
        exact h8 T hT
    · intro T hT
      change upd s.keys S .deleted T = .deleted
      by_cases e : T = S
      · subst e
        exact upd_same _ _ _
      · rw [upd_of_ne _ _ e]
        exact h9 T hT
  | createKey S k expected hab hfresh =>
    have hS0 : s.kmade S = none := h.made_absent S hab
    have hnI : ∀ t, s.installed S ≠ some t := by
      intro t ht
      obtain ⟨_, _, hm, _⟩ := h.inst_made S t ht
      rw [hS0] at hm
      cases hm
    obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9⟩ := h
    refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, h8, ?_⟩
    · intro T hT
      change upd s.keys S (.live k) T = .absent at hT
      change upd s.kmade S (some (k, s.now)) T = none
      by_cases e : T = S
      · subst e
        rw [upd_same] at hT
        cases hT
      · rw [upd_of_ne _ _ e] at hT
        rw [upd_of_ne _ _ e]
        exact h1 T hT
    · intro T k' hT
      change upd s.keys S (.live k) T = .live k' at hT
      change ∃ t, upd s.kmade S (some (k, s.now)) T = some (k', t)
      by_cases e : T = S
      · subst e
        rw [upd_same] at hT
        cases hT
        exact ⟨s.now, upd_same _ _ _⟩
      · rw [upd_of_ne _ _ e] at hT
        rw [upd_of_ne _ _ e]
        exact h2 T k' hT
    · intro T k' t hT
      change upd s.kmade S (some (k, s.now)) T = some (k', t) at hT
      change t < s.now + 1 ∧ k' ∈ k :: s.drawn
      by_cases e : T = S
      · subst e
        rw [upd_same] at hT
        cases hT
        exact ⟨Nat.lt_succ_self _, List.mem_cons.mpr (Or.inl rfl)⟩
      · rw [upd_of_ne _ _ e] at hT
        obtain ⟨a, b⟩ := h3 T k' t hT
        exact ⟨Nat.lt_succ_of_lt a, List.mem_cons.mpr (Or.inr b)⟩
    · intro S1 S2 k' t1 t2 a b
      change upd s.kmade S (some (k, s.now)) S1 = some (k', t1) at a
      change upd s.kmade S (some (k, s.now)) S2 = some (k', t2) at b
      by_cases e1 : S1 = S <;> by_cases e2 : S2 = S
      · rw [e1, e2]
      · subst e1
        rw [upd_same] at a
        have hkk : k = k' := (Prod.mk.inj (Option.some.inj a)).1
        rw [upd_of_ne _ _ e2, ← hkk] at b
        exact absurd (h3 S2 k t2 b).2 hfresh
      · subst e2
        rw [upd_same] at b
        have hkk : k = k' := (Prod.mk.inj (Option.some.inj b)).1
        rw [upd_of_ne _ _ e1, ← hkk] at a
        exact absurd (h3 S1 k t1 a).2 hfresh
      · rw [upd_of_ne _ _ e1] at a
        rw [upd_of_ne _ _ e2] at b
        exact h4 S1 S2 k' t1 t2 a b
    · intro T t hT
      change s.installed T = some t at hT
      change ∃ k' tk, upd s.kmade S (some (k, s.now)) T = some (k', tk) ∧ tk < t
      by_cases e : T = S
      · subst e
        exact absurd hT (hnI t)
      · rw [upd_of_ne _ _ e]
        exact h5 T t hT
    · intro T t hT he
      change s.installed T = some t at hT
      change ∃ k', upd s.keys S (.live k) T = .live k'
      by_cases e : T = S
      · subst e
        exact absurd hT (hnI t)
      · rw [upd_of_ne _ _ e]
        exact h6 T t hT he
    · intro T hT
      change upd s.keys S (.live k) T = .deleted
      by_cases e : T = S
      · rw [e] at hT
        rw [h7 S hT] at hab
        cases hab
      · rw [upd_of_ne _ _ e]
        exact h7 T hT
    · intro T hT
      change upd s.keys S (.live k) T = .deleted
      by_cases e : T = S
      · rw [e] at hT
        rw [h9 S hT] at hab
        cases hab
      · rw [upd_of_ne _ _ e]
        exact h9 T hT
  | dropOrphan S T g b hh hg ho hb hout =>
    exact h.orphan_delete T hout
  | dropListed T wonAt expected walk hdel =>
    exact h.orphan_delete T (walk.uninstalled hv hdel)
  | _ =>
    refine h.install ?_ ?_ ?_ ?_ ?_ ?_ ?_ ?_
    any_goals rfl
    · intro T sr hT
      exact ⟨sr, hT⟩
    · intro T t hT
      exact Or.inl hT

/-- The key and version invariants hold together in every reachable state. -/
theorem reachable_key_invariants {s : Sys K W R X} (hs : Reachable H d0 s) :
    KInv s ∧ VersionInv s := by
  induction hs with
  | init root log0 =>
    refine ⟨kinv_init root log0, ⟨?_, ?_, ?_, ?_⟩⟩ <;> simp [Sys.init]
  | step _ hstep ih => exact ⟨kinv_step ih.1 ih.2 hstep, ih.2.step ih.1 hstep⟩

/-- `KInv` holds in every reachable state. No hash premise is needed. -/
theorem reachable_kinv {s : Sys K W R X} (hs : Reachable H d0 s) : KInv s :=
  (reachable_key_invariants hs).1

/-- A CAS for a recorded older version cannot install this segment. -/
theorem Step.keeps_stale_uninstalled {s s' : Sys K W R X} (hstep : Step H d0 s s')
    {T expected : Nat} (hi : s.installed T = none)
    (he : s.keyExpected T = some expected) (hstale : expected < s.ver) :
    s'.installed T = none := by
  have hno : ¬ s.CasExpected T := fun h => (Nat.ne_of_lt hstale) (h expected he)
  cases hstep with
  | sealTo S F E nx hh hcert hrep hnext hkey =>
    cases nx with
    | hot U =>
      change upd s.installed U (some s.now) T = none
      by_cases hTU : T = U
      · subst U
        exact (hno hkey.2).elim
      · exact (upd_of_ne _ _ hTU).trans hi
    | cold _ => exact hi
    | done _ => exact hi
    | moved _ => exact hi
  | wake U th root g hh hg hb hiU hc hkey =>
    change upd s.installed U (some s.now) T = none
    by_cases hTU : T = U
    · subst U
      exact (hno hkey.2).elim
    · exact (upd_of_ne _ _ hTU).trans hi
  | _ => exact hi

/-- A deleted key's expectation is immutable, and head versions never decrease. -/
theorem Step.keeps_deleted_expectation {s s' : Sys K W R X} (hstep : Step H d0 s s')
    {T expected : Nat} (hk : s.keys T = .deleted)
    (he : s.keyExpected T = some expected) (hstale : expected < s.ver) :
    s'.keys T = .deleted ∧ s'.keyExpected T = some expected ∧ expected < s'.ver := by
  have hle : s.ver ≤ s'.ver := by
    cases hstep <;> first | exact Nat.le_refl _ | exact Nat.le_succ _
  refine ⟨?_, ?_, Nat.lt_of_lt_of_le hstale hle⟩
  · cases hstep with
    | createKey S k version hab hfresh =>
      have hne : T ≠ S := by
        intro hTS
        subst S
        rw [hk] at hab
        cases hab
      exact (upd_of_ne _ _ hne).trans hk
    | dropKey S c sr hs hv hcov =>
      change upd s.keys S .deleted T = .deleted
      simp [upd, hk]
    | dropOrphan S U g b hh hg ho hb hout =>
      change upd s.keys U .deleted T = .deleted
      simp [upd, hk]
    | dropListed U wonAt expected' walk hdel =>
      change upd s.keys U .deleted T = .deleted
      simp [upd, hk]
    | _ => exact hk
  · cases hstep with
    | createKey S k version hab hfresh =>
      have hne : T ≠ S := by
        intro hTS
        subst S
        rw [hk] at hab
        cases hab
      exact (upd_of_ne _ _ hne).trans he
    | _ => exact he

/-! ## Creation before the head CAS -/

/-- **`K_S` is created before any segment becomes head.** Every segment the head ever named
(`installed`, set only by the CAS of `wake` or a seal to `Hot`) had its `K_S` created, with
its data key, strictly before that CAS. -/
theorem ks_created_before_head {s : Sys K W R X} (hs : Reachable H d0 s) {S t : Nat}
    (ht : s.installed S = some t) : ∃ k tk, s.kmade S = some (k, tk) ∧ tk < t :=
  (reachable_kinv hs).inst_made S t ht

/-- While the head is `Hot S`, `S`'s `K_S` is live. -/
theorem ks_live_while_hot (hinj : ChainInjective H) {s : Sys K W R X} (hs : Reachable H d0 s)
    {S : Nat} (hh : s.head = .hot S) : ∃ k, s.keys S = .live k := by
  have h := reachable_inv hinj hs
  have hk := reachable_kinv hs
  have h9 := h.head_ok
  unfold HeadOk at h9
  rw [hh] at h9
  obtain ⟨⟨t, ht⟩, hsS, _⟩ := h9
  cases he : s.erased S with
  | false => exact hk.inst_live S t ht he
  | true =>
    obtain ⟨sr, hsr⟩ := hk.erased_sealed S he
    rw [hsS] at hsr
    cases hsr

/-! ## No deletion on a lost or ambiguous CAS -/

/-- **A lost or ambiguous CAS never deletes `K_S`** (`law::after_cas`): the `casFail` step only
records the prepared segment as an orphan candidate. -/
theorem ks_cas_fail_keeps_keys (s : Sys K W R X) (S b : Nat)
    (hkey : ∃ k, s.keys S = .live k) (hb : ∀ g, s.gen S = some g → b = g.base) :
    Step H d0 s { s with orphan := upd s.orphan S (some b), now := s.now + 1 } ∧
    ({ s with orphan := upd s.orphan S (some b), now := s.now + 1 } : Sys K W R X).keys =
      s.keys :=
  ⟨Step.casFail s S b hkey hb, rfl⟩

/-- Key deletion requires either verified Drop coverage or an orphan cleanup guard. -/
theorem ks_delete_only_by_drop_or_orphan {s s' : Sys K W R X} (hstep : Step H d0 s s')
    {S : Nat} (hbefore : s.keys S ≠ .deleted) (hafter : s'.keys S = .deleted) :
    (∃ (c : Checkpoint D R) (sr : SealRec K), s.sealed S = some sr ∧ c.Verified H d0 s ∧
      sr.E ≤ c.through) ∨
    (∃ T g b, s.head = .hot T ∧ s.gen T = some g ∧ s.orphan S = some b ∧ b ≤ g.base ∧
      s.installed S = none) ∨
    (∃ wonAt expected, ∃ walk : ListedWalk s wonAt, walk.Deletable S expected) := by
  cases hstep with
  | createKey T k expected hab hfresh =>
    exfalso
    change upd s.keys T (.live k) S = .deleted at hafter
    by_cases e : S = T
    · subst e
      rw [upd_same] at hafter
      cases hafter
    · rw [upd_of_ne _ _ e] at hafter
      exact hbefore hafter
  | dropKey T c sr hsr hv hcov =>
    by_cases e : S = T
    · subst e
      exact Or.inl ⟨c, sr, hsr, hv, hcov⟩
    · exfalso
      change upd s.keys T .deleted S = .deleted at hafter
      rw [upd_of_ne _ _ e] at hafter
      exact hbefore hafter
  | dropOrphan T U g b hh hg ho hb hout =>
    by_cases e : S = U
    · subst e
      exact Or.inr (Or.inl ⟨T, g, b, hh, hg, ho, hb, hout⟩)
    · exfalso
      change upd s.keys U .deleted S = .deleted at hafter
      rw [upd_of_ne _ _ e] at hafter
      exact hbefore hafter
  | dropListed T wonAt expected walk hdel =>
    by_cases e : S = T
    · subst e
      exact Or.inr (Or.inr ⟨wonAt, expected, walk, hdel⟩)
    · exfalso
      change upd s.keys T .deleted S = .deleted at hafter
      rw [upd_of_ne _ _ e] at hafter
      exact hbefore hafter
  | _ => exact (hbefore hafter).elim

/-- **An installed segment's `K_S` is deleted only by Drop.** A CAS that was ambiguous but
landed (its segment is both installed and an orphan candidate) keeps its `K_S`: orphan cleanup
skips every installed segment, and Drop needs the segment sealed. -/
theorem ks_installed_kept_until_drop {s : Sys K W R X} (hs : Reachable H d0 s) {S t : Nat}
    (ht : s.installed S = some t) :
    (∃ k, s.keys S = .live k) ∨
      (s.erased S = true ∧ s.keys S = .deleted ∧ ∃ sr, s.sealed S = some sr) := by
  have hk := reachable_kinv hs
  cases he : s.erased S with
  | false => exact Or.inl (hk.inst_live S t ht he)
  | true => exact Or.inr ⟨rfl, hk.erased_del S he, hk.erased_sealed S he⟩

/-! ## Distinct data keys -/

/-- **Data keys are pairwise distinct across all `K_S` ever created** (live or deleted): each
genesis attempt draws a fresh data key. -/
theorem ks_keys_distinct {s : Sys K W R X} (hs : Reachable H d0 s) {S1 S2 : Nat} {k : X}
    {t1 t2 : Nat} (h1 : s.kmade S1 = some (k, t1)) (h2 : s.kmade S2 = some (k, t2)) :
    S1 = S2 :=
  (reachable_kinv hs).made_inj S1 S2 k t1 t2 h1 h2

/-- The data key a `K_S` was created with opens no record of another segment. -/
theorem ks_other_key_opens_nothing {s : Sys K W R X} (hs : Reachable H d0 s) {S T t : Nat}
    {k : X} {c : Cipher X} (hc : s.RecordOf S c) (hT : s.kmade T = some (k, t)) (hne : T ≠ S) :
    ¬ Opens k c := by
  intro hop
  have hop' : c.key = k := hop
  have hc' : c.seg = S ∧ ∃ t, s.kmade S = some (c.key, t) := hc
  obtain ⟨_, t', hS⟩ := hc'
  rw [hop'] at hS
  exact hne ((reachable_kinv hs).made_inj T S k t t' hT hS)

/-- **An orphan `K_S` decrypts nothing of another segment.** The `K_S` of an orphan candidate
`T` (a lost or ambiguous attempt) opens no record of any segment `S ≠ T`. -/
theorem ks_orphan_decrypts_nothing {s : Sys K W R X} (hs : Reachable H d0 s) {S T b : Nat}
    {k : X} {c : Cipher X} (horph : s.orphan T = some b) (hk : s.keys T = .live k)
    (hne : T ≠ S) (hc : s.RecordOf S c) : ¬ Opens k c := by
  obtain ⟨t, hT⟩ := (reachable_kinv hs).live_made T k hk
  exact ks_other_key_opens_nothing hs hc hT hne

/-! ## Drop erases -/

/-- Once `S`'s `K_S` is deleted, no live `K_S`, orphans included, opens a record of `S`. -/
theorem ks_deleted_opens_nothing {s : Sys K W R X} (hs : Reachable H d0 s) {S T : Nat}
    {k : X} {c : Cipher X} (hdel : s.keys S = .deleted) (hc : s.RecordOf S c)
    (hk : s.keys T = .live k) : ¬ Opens k c := by
  by_cases e : T = S
  · subst e
    rw [hdel] at hk
    cases hk
  · obtain ⟨t, hT⟩ := (reachable_kinv hs).live_made T k hk
    exact ks_other_key_opens_nothing hs hc hT e

/-- **Drop erases.** After Drop (its `K_S` deleted first, `dropKey`; then its bytes, `drop`),
no live `K_S` opens a record of the dropped segment. -/
theorem ks_drop_erases {s : Sys K W R X} (hs : Reachable H d0 s) {S T : Nat} {k : X}
    {c : Cipher X} (hdrop : s.dropped S = true ∨ s.erased S = true) (hc : s.RecordOf S c)
    (hk : s.keys T = .live k) : ¬ Opens k c := by
  have hkinv := reachable_kinv hs
  have hdel : s.keys S = .deleted := by
    rcases hdrop with hd | he
    · exact hkinv.dropped_del S hd
    · exact hkinv.erased_del S he
  exact ks_deleted_opens_nothing hs hdel hc hk

end Logkeeper.Ideal
