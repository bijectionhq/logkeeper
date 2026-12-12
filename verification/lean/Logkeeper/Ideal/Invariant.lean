import Logkeeper.Ideal.System

/-!
# The inductive invariant of the §0 system

`Inv` holds in every reachable state (`reachable_inv`). Each field is a fact the theorems in
`Logkeeper.Ideal.Theorems` read off; preservation is checked step by step.
-/

namespace Logkeeper.Ideal

variable {K W R D X : Type} [DecidableEq K]
set_option linter.unusedSectionVars false
set_option linter.unusedVariables false

/-- What the head value implies. -/
def HeadOk (s : Sys K W R X) : Prop :=
  match s.head with
  | .hot S => (∃ t, s.installed S = some t) ∧ s.sealed S = none ∧
      (∃ g, s.gen S = some g ∧ g.base = s.frontier + 1) ∧ Agree (s.log S) s.hist s.frontier
  | .cold th root => th = s.frontier ∧ Agree root s.hist th ∧
      ∀ S t, s.installed S = some t → ∃ sr, s.sealed S = some sr
  | .done => ∀ S t, s.installed S = some t → (∃ sr, s.sealed S = some sr) ∨ ∃ L, s.lost S = some L
  | .moved last E root => E = s.frontier ∧
      (match last with
      | some S => ∃ sr, s.sealed S = some sr ∧ sr.E = E
      | none => Agree root s.hist E) ∧
      ∀ T t, s.installed T = some t → ∃ sr, s.sealed T = some sr

structure Inv (s : Sys K W R X) : Prop where
  inst_gen : ∀ S t, s.installed S = some t → ∃ g, s.gen S = some g
  inst_time : ∀ S t, s.installed S = some t → t < s.now
  inst_inj : ∀ S1 S2 t, s.installed S1 = some t → s.installed S2 = some t → S1 = S2
  sealed_inst : ∀ S sr, s.sealed S = some sr →
    ∃ t, s.installed S = some t ∧ t < sr.time ∧ sr.time < s.now
  acc_bounds : ∀ S g k, s.gen S = some g → g.base - 1 ≤ s.aacc k S ∧ s.aacc k S ≤ s.acc k S ∧
    s.acc k S ≤ s.wlen S ∧ (s.fenced k S = false → s.acc k S = s.aacc k S)
  cert : ∀ S sr g, s.sealed S = some sr → s.gen S = some g →
    Quorum g.members sr.F ∧ ∀ k ∈ g.members, sr.F k = true → s.fenced k S = true ∧ s.aacc k S ≤ sr.E
  sealed_shape : ∀ S sr g, s.sealed S = some sr → s.gen S = some g →
    g.base ≤ sr.E + 1 ∧ sr.E ≤ s.wlen S ∧ sr.E ≤ s.frontier ∧ Agree (s.log S) s.hist sr.E
  order : ∀ S1 S2 t1 t2, s.installed S1 = some t1 → s.installed S2 = some t2 → t1 < t2 →
    ∃ sr g2, s.sealed S1 = some sr ∧ sr.time ≤ t2 ∧ s.gen S2 = some g2 ∧ sr.E < g2.base
  head_ok : HeadOk s
  frontier_src : s.frontier = 0 ∨ (∃ S sr, s.sealed S = some sr ∧ sr.E = s.frontier ∧ sr.time < s.now) ∨
    s.head = .done
  facts_ok : ∀ f ∈ s.facts, ∃ g t, s.gen f.seg = some g ∧ s.installed f.seg = some t ∧
    t < f.time ∧ f.time < s.now ∧ Quorum g.members f.A ∧
    (∀ k ∈ g.members, f.A k = true → f.pos ≤ s.aacc k f.seg) ∧ (f.src = .writer → g.base ≤ f.pos)
  cseen_le : ∀ k S, s.cseen k S ≤ s.wcommit S
  wcommit_src : ∀ S, s.wcommit S = 0 ∨ ∃ f ∈ s.facts, f.seg = S ∧ f.pos = s.wcommit S
  inv_time : ∀ r t0, s.inv r = some t0 → t0 < s.now
  resp_ok : ∀ r k sn, s.resp r k = some sn → ∃ g t0, s.gen sn.seg = some g ∧
    s.inv r = some t0 ∧ sn.acc ≤ s.acc k sn.seg ∧ g.base - 1 ≤ sn.acc ∧
    sn.cseen ≤ s.wcommit sn.seg ∧ (sn.fenced = false → sn.acc ≤ s.aacc k sn.seg) ∧
    (∀ f ∈ s.facts, f.seg = sn.seg → f.time < t0 → f.A k = true → f.pos ≤ sn.acc) ∧
    (∀ sr, s.sealed sn.seg = some sr → sr.time < t0 → sr.F k = true → sn.fenced = true)
  ans_ok : ∀ r x t1, s.ans r = some (x, t1) → ∃ t0, s.inv r = some t0 ∧ t0 < t1 ∧ t1 < s.now ∧
    (∀ f ∈ s.facts, f.time < t0 → f.pos ≤ x) ∧
    (∀ S sr, s.sealed S = some sr → sr.time < t0 → sr.E ≤ x) ∧
    (x = 0 ∨ (∃ f ∈ s.facts, f.time ≤ t1 ∧ x ≤ f.pos) ∨
      (∃ S sr, s.sealed S = some sr ∧ sr.time ≤ t1 ∧ x ≤ sr.E))
  wlen_base : ∀ S g, s.gen S = some g → g.base - 1 ≤ s.wlen S
  gone_gen : ∀ k S, s.gone k S = true → ∃ g, s.gen S = some g
  lost_ok : ∀ S L, s.lost S = some L → s.head = .done ∧
    (∃ t, s.installed S = some t ∧ t < L.time ∧ L.time < s.now) ∧ s.sealed S = none ∧
    (∃ g, s.gen S = some g ∧ ∀ k ∈ g.members, s.gone k S = true ∨ s.fenced k S = true) ∧
    (∀ k, s.aacc k S = L.snap k) ∧ s.frontier = L.through ∧
    Agree (s.log S) s.hist L.through ∧ Agree L.root s.hist L.through ∧ L.through ≤ s.wlen S
  lost_unique : ∀ S1 S2 L1 L2, s.lost S1 = some L1 → s.lost S2 = some L2 → S1 = S2

theorem inv_init (root : Nat → R) (log0 : Nat → Nat → R) :
    Inv (Sys.init (K := K) (W := W) (X := X) root log0) := by
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩ <;>
    simp [Sys.init, HeadOk, Agree]

theorem inv_beacon {s : Sys K W R X} (h : Inv s) (k : K) (S : Nat) (g : Genesis K W)
      (hg : s.gen S = some g) (hk : k ∈ g.members) :
    Inv { s with
        cseen := fun k' T => if k' = k ∧ T = S then max (s.cseen k S) (s.wcommit S)
          else s.cseen k' T,
        now := s.now + 1 } := by
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15, h16, h17, h18, h19, h20⟩ := h
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, h9, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  all_goals first | assumption | grind

theorem inv_fence {s : Sys K W R X} (h : Inv s) (k : K) (S : Nat) (g : Genesis K W)
      (hg : s.gen S = some g) (hk : k ∈ g.members) (hgone : s.gone k S = false) :
    Inv { s with
        fenced := fun k' T => if k' = k ∧ T = S then true else s.fenced k' T,
        now := s.now + 1 } := by
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15, h16, h17, h18, h19, h20⟩ := h
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, h9, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  all_goals first | assumption | grind

theorem inv_drop {s : Sys K W R X} (h : Inv s) (S : Nat) :
    Inv { s with dropped := upd s.dropped S true, now := s.now + 1 } := by
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15, h16, h17, h18, h19, h20⟩ := h
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, h9, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  all_goals first | assumption | grind

/-- A step of the key home or the orphan list touches nothing the invariant reads. -/
theorem inv_keys {s : Sys K W R X} (h : Inv s) (keys : Nat → KeyState X)
    (kmade : Nat → Option (X × Nat)) (keyExpected : Nat → Option Nat)
    (drawn : List X) (orphan : Nat → Option Nat)
    (erased : Nat → Bool) :
    Inv { s with
      keys := keys, kmade := kmade, keyExpected := keyExpected, drawn := drawn,
      orphan := orphan, erased := erased, now := s.now + 1 } := by
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15, h16, h17, h18, h19, h20⟩ := h
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, h9, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  all_goals first | assumption | grind

theorem inv_repair {s : Sys K W R X} (h : Inv s) (k src : K) (S n : Nat) (g : Genesis K W)
      (hg : s.gen S = some g) (hk : k ∈ g.members)
      (hf : s.fenced k S = true) (hle : s.acc k S ≤ n) (hsrc : n ≤ s.acc src S) :
    Inv { s with
        acc := fun k' T => if k' = k ∧ T = S then n else s.acc k' T,
        now := s.now + 1 } := by
  have hsw := (h.acc_bounds S g src hg).2.2.1
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15, h16, h17, h18, h19, h20⟩ := h
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, h9, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  all_goals first | assumption | grind

theorem inv_restart {s : Sys K W R X} (h : Inv s) (k : K) (S c : Nat) (hc : c ≤ s.cseen k S) :
    Inv { s with
        cseen := fun k' T => if k' = k ∧ T = S then c else s.cseen k' T,
        now := s.now + 1 } := by
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15, h16, h17, h18, h19, h20⟩ := h
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, h9, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  all_goals first | assumption | grind

theorem inv_wipe {s : Sys K W R X} (h : Inv s) (k : K) (S : Nat) (g : Genesis K W)
      (hg : s.gen S = some g) :
    Inv { s with
        gone := fun k' T => if k' = k ∧ T = S then true else s.gone k' T,
        now := s.now + 1 } := by
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15, h16, h17, h18, h19, h20⟩ := h
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, h9, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  all_goals first | assumption | grind

theorem inv_write {s : Sys K W R X} (h : Inv s) (S : Nat) (r : R) (g : Genesis K W) (t : Nat)
      (hg : s.gen S = some g) (hinst : s.installed S = some t) :
    Inv { s with
        log := fun T p => if T = S ∧ p = s.wlen S + 1 then r else s.log T p,
        wlen := upd s.wlen S (s.wlen S + 1), now := s.now + 1 } := by
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15, h16, h17, h18, h19, h20⟩ := h
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?hd, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  case hd =>
    revert h9; unfold HeadOk; simp only
    cases s.head with
    | hot S0 =>
      rintro ⟨hi, hs, ⟨g0, hg0, hb⟩, ha⟩
      refine ⟨hi, hs, ⟨g0, hg0, hb⟩, ?_⟩
      intro p hp0 hp
      have hw := h17 S0 g0 hg0
      by_cases hS : S0 = S
      · subst hS
        have : p ≠ s.wlen S0 + 1 := by omega
        simp [this, ha p hp0 hp]
      · simp [hS, ha p hp0 hp]
    | cold th root => simp only; grind
    | done => simp only; grind
    | moved S0 E root => simp only; grind
  all_goals first | assumption | (simp only [upd_apply, Agree] at *; grind)

theorem inv_accept {s : Sys K W R X} (h : Inv s) (k : K) (S : Nat) (pos : Nat) (g : Genesis K W)
      (hg : s.gen S = some g) (hk : k ∈ g.members) (hgone : s.gone k S = false)
      (hf : s.fenced k S = false) (hpos : pos = s.acc k S + 1) (hlen : pos ≤ s.wlen S) :
    Inv { s with
        acc := fun k' T => if k' = k ∧ T = S then pos else s.acc k' T,
        aacc := fun k' T => if k' = k ∧ T = S then pos else s.aacc k' T,
        cseen := fun k' T => if k' = k ∧ T = S then max (s.cseen k S) (s.wcommit S)
          else s.cseen k' T,
        now := s.now + 1 } := by
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15, h16, h17, h18, h19, h20⟩ := h
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, h9, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  all_goals first | assumption | grind

theorem inv_commit {s : Sys K W R X} (h : Inv s) (S c : Nat) (A : K → Bool) (g : Genesis K W)
      (t : Nat) (hg : s.gen S = some g) (hinst : s.installed S = some t)
      (hq : Quorum g.members A)
      (hacc : ∀ k ∈ g.members, A k = true → c ≤ s.aacc k S) (hbase : g.base ≤ c)
      (hmono : s.wcommit S ≤ c) :
    Inv { s with
        wcommit := upd s.wcommit S c,
        facts := ⟨S, c, A, s.now, .writer⟩ :: s.facts, now := s.now + 1 } := by
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15, h16, h17, h18, h19, h20⟩ := h
  refine ⟨h1, ?_, h3, ?_, h5, h6, h7, h8, h9, ?_, ?_, ?_, ?wc, ?_, ?_, ?_, h17, ?_, ?_, ?_⟩
  case wc =>
    intro T
    by_cases hT : T = S
    · subst hT; right; exact ⟨_, List.mem_cons_self, rfl, by simp⟩
    · rcases h13 T with h0 | ⟨f, hf, hfs, hfp⟩
      · left; simp [upd_apply, hT, h0]
      · right; exact ⟨f, List.mem_cons_of_mem _ hf, hfs, by simp [upd_apply, hT, hfp]⟩
  all_goals simp only [upd_apply] at *
  all_goals grind

theorem inv_respond {s : Sys K W R X} (h : Inv s) (r : Nat) (k : K) (S : Nat) (g : Genesis K W)
      (t0 : Nat) (hr : s.inv r = some t0) (hg : s.gen S = some g) (hk : k ∈ g.members)
      (hgone : s.gone k S = false) :
    Inv { s with
        resp := fun r' k' => if r' = r ∧ k' = k
          then some ⟨S, s.acc k S, s.cseen k S, s.fenced k S⟩ else s.resp r' k',
        now := s.now + 1 } := by
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15, h16, h17, h18, h19, h20⟩ := h
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, h9, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  all_goals first | assumption | grind

theorem inv_genesis {s : Sys K W R X} (h : Inv s) (S : Nat) (g : Genesis K W) (pre : Nat → R)
      (hfresh : s.gen S = none) (hbase : 1 ≤ g.base) :
    Inv { s with
        gen := upd s.gen S (some g), log := upd s.log S pre,
        wlen := upd s.wlen S (g.base - 1), wcommit := upd s.wcommit S 0,
        acc := fun k T => if T = S then g.base - 1 else s.acc k T,
        aacc := fun k T => if T = S then g.base - 1 else s.aacc k T,
        fenced := fun k T => if T = S then false else s.fenced k T,
        cseen := fun k T => if T = S then 0 else s.cseen k T,
        now := s.now + 1 } := by
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15, h16, h17, h18, h19, h20⟩ := h
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?hd, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  case hd =>
    revert h9; unfold HeadOk; simp only
    cases s.head with
    | hot S0 => simp only [upd_apply, Agree]; grind
    | cold th root => simp only; grind
    | done => simp only; grind
    | moved S0 E root => simp only; grind
  all_goals first | assumption | (simp only [upd_apply, Agree] at *; grind)

theorem Inv.others_sealed {s : Sys K W R X} (h : Inv s) {S : Nat} (hh : s.head = .hot S)
    {T t : Nat} (hT : s.installed T = some t) (hne : T ≠ S) : ∃ sr, s.sealed T = some sr := by
  have h9 := h.head_ok
  unfold HeadOk at h9; rw [hh] at h9
  obtain ⟨⟨tS, htS⟩, hsS, _⟩ := h9
  rcases Nat.lt_trichotomy t tS with hlt | heq | hgt
  · obtain ⟨sr, _, hsr, _⟩ := h.order T S t tS hT htS hlt
    exact ⟨sr, hsr⟩
  · subst heq; exact absurd (h.inst_inj T S t hT htS) hne
  · obtain ⟨sr, _, hsr, _⟩ := h.order S T tS t htS hT hgt
    rw [hsS] at hsr; cases hsr

theorem inv_seal {H : D → R → D} {d0 : D} (hinj : ChainInjective H) {s : Sys K W R X} (h : Inv s)
      (S : Nat) (F : K → Bool) (E : Nat) (nx : Next R)
      (hh : s.head = .hot S) (hcert : Cert s S F E) (hnext : NextOk H d0 s S E nx) :
    Inv { s with
        head := nx.toHead (some S) E, ver := s.ver + 1,
        sealed := upd s.sealed S (some ⟨E, F, s.now⟩),
        installed := nx.install s.now s.installed,
        hotAt := nx.recordHotCAS s.ver s.hotAt,
        hotTerminal := nx.terminalRequest,
        hist := s.log S, frontier := E, now := s.now + 1 } := by
  have hos := fun T t hT hne => h.others_sealed hh (T := T) (t := t) hT hne
  have h9 := h.head_ok
  unfold HeadOk at h9; rw [hh] at h9
  obtain ⟨⟨tS, htS⟩, hsS, ⟨g, hg, hgb⟩, hagS⟩ := h9
  obtain ⟨g', hg', hq, hF, k0, hk0, hFk0, hk0E⟩ := hcert
  rw [hg] at hg'; cases hg'
  have hb0 := (h.acc_bounds S g k0 hg)
  have hnolost : ∀ T L, s.lost T = some L → False := by
    intro T L hL; have := (h.lost_ok T L hL).1; rw [hh] at this; cases this
  have hfE : s.frontier ≤ E := by omega
  have hEw : E ≤ s.wlen S := by omega
  have htS' := h.inst_time S tS htS
  -- The nx-independent fields.
  have f_cert : ∀ T sr g, upd s.sealed S (some ⟨E, F, s.now⟩) T = some sr → s.gen T = some g →
      Quorum g.members sr.F ∧ ∀ k ∈ g.members, sr.F k = true → s.fenced k T = true ∧ s.aacc k T ≤ sr.E := by
    intro T sr g0 hT hg0
    by_cases e : T = S
    · subst e; simp at hT; subst hT; rw [hg] at hg0; cases hg0
      refine ⟨hq, fun k hk hFk => ⟨(hF k hk hFk).1, ?_⟩⟩
      have := (h.acc_bounds _ _ k hg).2.1; have := (hF k hk hFk).2; simp; omega
    · simp only [upd_apply, e, ite_false] at hT; exact h.cert T sr g0 hT hg0
  have f_shape : ∀ T sr g, upd s.sealed S (some ⟨E, F, s.now⟩) T = some sr → s.gen T = some g →
      g.base ≤ sr.E + 1 ∧ sr.E ≤ s.wlen T ∧ sr.E ≤ E ∧ Agree (s.log T) (s.log S) sr.E := by
    intro T sr g0 hT hg0
    by_cases e : T = S
    · subst e; simp at hT; subst hT; rw [hg] at hg0; cases hg0
      exact ⟨by simp; omega, hEw, Nat.le_refl _, Agree.refl _ _⟩
    · simp only [upd_apply, e, ite_false] at hT
      obtain ⟨a, b, c, d⟩ := h.sealed_shape T sr g0 hT hg0
      exact ⟨a, b, by omega, d.trans (hagS.mono c).symm⟩
  have f_old : ∀ T sr, s.sealed T = some sr → upd s.sealed S (some ⟨E, F, s.now⟩) T = some sr := by
    intro T sr hT
    have : T ≠ S := by intro e; subst e; rw [hsS] at hT; cases hT
    simp [upd_apply, this, hT]
  have f_new : ∀ T sr, upd s.sealed S (some ⟨E, F, s.now⟩) T = some sr →
      s.sealed T = some sr ∨ (T = S ∧ sr = ⟨E, F, s.now⟩) := by
    intro T sr hT
    by_cases e : T = S
    · subst e; simp at hT; exact Or.inr ⟨rfl, hT.symm⟩
    · simp only [upd_apply, e, ite_false] at hT; exact Or.inl hT
  have f_src : ∀ hd : Head R, E = 0 ∨ (∃ T sr, upd s.sealed S (some ⟨E, F, s.now⟩) T = some sr ∧
      sr.E = E ∧ sr.time < s.now + 1) ∨ hd = .done :=
    fun _ => Or.inr (Or.inl ⟨S, ⟨E, F, s.now⟩, by simp, rfl, by simp⟩)
  have f_lost : ∀ T L, s.lost T = some L → False := hnolost
  have f_resp : ∀ r k sn, s.resp r k = some sn → ∃ g t0, s.gen sn.seg = some g ∧
      s.inv r = some t0 ∧ sn.acc ≤ s.acc k sn.seg ∧ g.base - 1 ≤ sn.acc ∧
      sn.cseen ≤ s.wcommit sn.seg ∧ (sn.fenced = false → sn.acc ≤ s.aacc k sn.seg) ∧
      (∀ f ∈ s.facts, f.seg = sn.seg → f.time < t0 → f.A k = true → f.pos ≤ sn.acc) ∧
      (∀ sr, upd s.sealed S (some ⟨E, F, s.now⟩) sn.seg = some sr → sr.time < t0 →
        sr.F k = true → sn.fenced = true) := by
    intro r k sn hr
    obtain ⟨g0, t0, a, b, c, d, e, e', f, i⟩ := h.resp_ok r k sn hr
    refine ⟨g0, t0, a, b, c, d, e, e', f, ?_⟩
    intro sr hsr ht hk
    rcases f_new _ _ hsr with hsr | ⟨_, rfl⟩
    · exact i sr hsr ht hk
    · have := h.inv_time r t0 b; simp at ht; omega
  have f_ans : ∀ r x t1, s.ans r = some (x, t1) → ∃ t0, s.inv r = some t0 ∧ t0 < t1 ∧
      t1 < s.now + 1 ∧ (∀ f ∈ s.facts, f.time < t0 → f.pos ≤ x) ∧
      (∀ T sr, upd s.sealed S (some ⟨E, F, s.now⟩) T = some sr → sr.time < t0 → sr.E ≤ x) ∧
      (x = 0 ∨ (∃ f ∈ s.facts, f.time ≤ t1 ∧ x ≤ f.pos) ∨
        (∃ T sr, upd s.sealed S (some ⟨E, F, s.now⟩) T = some sr ∧ sr.time ≤ t1 ∧ x ≤ sr.E)) := by
    intro r x t1 ha
    obtain ⟨t0, a, b, c, d, e, i⟩ := h.ans_ok r x t1 ha
    refine ⟨t0, a, b, by omega, d, ?_, ?_⟩
    · intro T sr hsr ht
      rcases f_new _ _ hsr with hsr | ⟨_, rfl⟩
      · exact e T sr hsr ht
      · simp at ht; omega
    · rcases i with i | i | ⟨T, sr, hsr, j⟩
      · exact Or.inl i
      · exact Or.inr (Or.inl i)
      · exact Or.inr (Or.inr ⟨T, sr, f_old T sr hsr, j⟩)
  have f_sealed_inst : ∀ (inst : Nat → Option Nat),
      (∀ T t, s.installed T = some t → inst T = some t) →
      ∀ T sr, upd s.sealed S (some ⟨E, F, s.now⟩) T = some sr →
        ∃ t, inst T = some t ∧ t < sr.time ∧ sr.time < s.now + 1 := by
    intro inst hinst T sr hT
    rcases f_new _ _ hT with hT | ⟨rfl, rfl⟩
    · obtain ⟨t, a, b, c⟩ := h.sealed_inst T sr hT
      exact ⟨t, hinst T t a, b, by omega⟩
    · exact ⟨tS, hinst _ _ htS, htS', by simp⟩
  have f_order_old : ∀ S1 S2 t1 t2, s.installed S1 = some t1 → s.installed S2 = some t2 →
      t1 < t2 → ∃ sr g2, upd s.sealed S (some ⟨E, F, s.now⟩) S1 = some sr ∧ sr.time ≤ t2 ∧
        s.gen S2 = some g2 ∧ sr.E < g2.base := by
    intro S1 S2 t1 t2 a b c
    obtain ⟨sr, g2, d, e, i, j⟩ := h.order S1 S2 t1 t2 a b c
    exact ⟨sr, g2, f_old _ _ d, e, i, j⟩
  have f_facts : ∀ (inst : Nat → Option Nat),
      (∀ T t, s.installed T = some t → inst T = some t) →
      ∀ f ∈ s.facts, ∃ g t, s.gen f.seg = some g ∧ inst f.seg = some t ∧
        t < f.time ∧ f.time < s.now + 1 ∧ Quorum g.members f.A ∧
        (∀ k ∈ g.members, f.A k = true → f.pos ≤ s.aacc k f.seg) ∧
        (f.src = .writer → g.base ≤ f.pos) := by
    intro inst hinst f hf
    obtain ⟨g0, t, a, b, c, d, e, i, j⟩ := h.facts_ok f hf
    exact ⟨g0, t, a, hinst _ _ b, c, by omega, e, i, j⟩
  have f_all_sealed : ∀ T t, s.installed T = some t →
      ∃ sr, upd s.sealed S (some ⟨E, F, s.now⟩) T = some sr := by
    intro T t hT
    by_cases e : T = S
    · subst e; exact ⟨⟨E, F, s.now⟩, by simp⟩
    · obtain ⟨sr, hsr⟩ := hos T t hT e
      exact ⟨sr, f_old _ _ hsr⟩
  have f_inv_time : ∀ r t0, s.inv r = some t0 → t0 < s.now + 1 :=
    fun r t0 hr => Nat.lt_succ_of_lt (h.inv_time r t0 hr)
  cases nx with
  | hot S' =>
    obtain ⟨g', hg', hb', hi', hc'⟩ := hnext
    have hag' := agree_of_chainTo hinj d0 hc'
    have hSS' : S ≠ S' := by intro e; subst e; rw [htS] at hi'; cases hi'
    have hold : ∀ T t, s.installed T = some t → upd s.installed S' (some s.now) T = some t := by
      intro T t hT
      have : T ≠ S' := by intro e; subst e; rw [hi'] at hT; cases hT
      simp [upd_apply, this, hT]
    have hinst' : ∀ T t, upd s.installed S' (some s.now) T = some t →
        s.installed T = some t ∨ (T = S' ∧ t = s.now) := by
      intro T t hT
      simp only [upd_apply] at hT
      split at hT
      · cases hT; exact Or.inr ⟨by assumption, rfl⟩
      · exact Or.inl hT
    simp only [Next.install, Next.toHead]
    refine ⟨?_, ?_, ?_, f_sealed_inst _ hold, h.acc_bounds, f_cert, f_shape, ?_, ?_, f_src _,
      f_facts _ hold, h.cseen_le, h.wcommit_src, f_inv_time, f_resp, f_ans, h.wlen_base, h.gone_gen,
      fun T L hL => (hnolost T L hL).elim, h.lost_unique⟩
    · intro T t hT
      rcases hinst' T t hT with hT | ⟨rfl, rfl⟩
      · exact h.inst_gen T t hT
      · exact ⟨g', hg'⟩
    · intro T t hT
      rcases hinst' T t hT with hT | ⟨rfl, rfl⟩
      · exact Nat.lt_succ_of_lt (h.inst_time T t hT)
      · simp
    · intro S1 S2 t hT1 hT2
      rcases hinst' _ _ hT1 with h1 | ⟨rfl, rfl⟩ <;> rcases hinst' _ _ hT2 with h2 | ⟨rfl, e⟩
      · exact h.inst_inj _ _ _ h1 h2
      · have := h.inst_time _ _ h1; omega
      · have := h.inst_time _ _ h2; omega
      · rfl
    · intro S1 S2 t1 t2 hT1 hT2 hlt
      rcases hinst' _ _ hT1 with h1 | ⟨rfl, rfl⟩ <;> rcases hinst' _ _ hT2 with h2 | ⟨rfl, rfl⟩
      · exact f_order_old _ _ _ _ h1 h2 hlt
      · obtain ⟨sr, hsr⟩ := f_all_sealed _ _ h1
        refine ⟨sr, g', hsr, ?_, hg', ?_⟩
        · rcases f_new _ _ hsr with hsr' | ⟨_, rfl⟩
          · obtain ⟨_, _, _, _⟩ := h.sealed_inst _ _ hsr'; omega
          · simp
        · rcases f_new _ _ hsr with hsr' | ⟨_, rfl⟩
          · obtain ⟨g1, hg1⟩ := h.inst_gen _ _ h1
            have := (h.sealed_shape _ _ _ hsr' hg1).2.2.1; omega
          · simp; omega
      · have := h.inst_time _ _ h2; omega
      · omega
    · unfold HeadOk
      simp only
      refine ⟨⟨s.now, by simp⟩, ?_, ⟨g', hg', by omega⟩, hag'⟩
      have : s.sealed S' = none := by
        cases e : s.sealed S' with
        | none => rfl
        | some sr =>
          obtain ⟨t, ht, _⟩ := h.sealed_inst _ _ e
          rw [hi'] at ht; cases ht
      simp [upd_apply, hSS'.symm, this]
  | cold root =>
    have hag' := agree_of_chainTo hinj d0 hnext
    have hold : ∀ T t, s.installed T = some t → s.installed T = some t := fun _ _ x => x
    simp only [Next.install, Next.toHead]
    refine ⟨h.inst_gen, fun T t hT => Nat.lt_succ_of_lt (h.inst_time T t hT), h.inst_inj,
      f_sealed_inst _ hold, h.acc_bounds, f_cert, f_shape, f_order_old, ?_, f_src _,
      f_facts _ hold, h.cseen_le, h.wcommit_src, f_inv_time, f_resp, f_ans, h.wlen_base, h.gone_gen,
      fun T L hL => (hnolost T L hL).elim, h.lost_unique⟩
    unfold HeadOk
    exact ⟨rfl, hag', f_all_sealed⟩
  | done _ =>
    have hold : ∀ T t, s.installed T = some t → s.installed T = some t := fun _ _ x => x
    simp only [Next.install, Next.toHead]
    refine ⟨h.inst_gen, fun T t hT => Nat.lt_succ_of_lt (h.inst_time T t hT), h.inst_inj,
      f_sealed_inst _ hold, h.acc_bounds, f_cert, f_shape, f_order_old, ?_, f_src _,
      f_facts _ hold, h.cseen_le, h.wcommit_src, f_inv_time, f_resp, f_ans, h.wlen_base, h.gone_gen,
      fun T L hL => (hnolost T L hL).elim, h.lost_unique⟩
    unfold HeadOk
    exact fun T t hT => Or.inl (f_all_sealed T t hT)
  | moved root =>
    have hold : ∀ T t, s.installed T = some t → s.installed T = some t := fun _ _ x => x
    simp only [Next.install, Next.toHead]
    refine ⟨h.inst_gen, fun T t hT => Nat.lt_succ_of_lt (h.inst_time T t hT), h.inst_inj,
      f_sealed_inst _ hold, h.acc_bounds, f_cert, f_shape, f_order_old, ?_, f_src _,
      f_facts _ hold, h.cseen_le, h.wcommit_src, f_inv_time, f_resp, f_ans, h.wlen_base, h.gone_gen,
      fun T L hL => (hnolost T L hL).elim, h.lost_unique⟩
    unfold HeadOk
    exact ⟨rfl, ⟨⟨E, F, s.now⟩, by simp, rfl⟩, f_all_sealed⟩

theorem inv_endCold {s : Sys K W R X} (h : Inv s) (through : Nat) (root : Nat → R)
    (nx : Next R) (hh : s.head = .cold through root) (hnext : EndColdOk through root nx) :
    Inv (s.endCold through root nx) := by
  have hCold := h.head_ok
  unfold HeadOk at hCold
  rw [hh] at hCold
  obtain ⟨hthrough, hag, hall⟩ := hCold
  subst through
  have hHead : HeadOk (s.endCold s.frontier root nx) := by
    cases nx with
    | hot _ => exact False.elim hnext
    | cold _ => exact False.elim hnext
    | done _ =>
      simp only [HeadOk, Sys.endCold, Next.toHead]
      exact fun T t ht => Or.inl (hall T t ht)
    | moved nextRoot =>
      have hroot : nextRoot = root := hnext
      subst nextRoot
      simp only [HeadOk, Sys.endCold, Next.toHead]
      exact ⟨True.intro, hag, hall⟩
  refine ⟨h.inst_gen, ?_, h.inst_inj, ?_, h.acc_bounds, h.cert, h.sealed_shape,
    h.order, hHead, ?_, ?_, h.cseen_le, h.wcommit_src, ?_, h.resp_ok, ?_, h.wlen_base,
    h.gone_gen, ?_, h.lost_unique⟩
  · intro S t ht
    exact Nat.lt_succ_of_lt (h.inst_time S t ht)
  · intro S sr hsr
    obtain ⟨t, ht, hseal, htime⟩ := h.sealed_inst S sr hsr
    exact ⟨t, ht, hseal, Nat.lt_succ_of_lt htime⟩
  · rcases h.frontier_src with hzero | ⟨S, sr, hsr, hE, htime⟩ | hdone
    · exact Or.inl hzero
    · exact Or.inr (Or.inl ⟨S, sr, hsr, hE, Nat.lt_succ_of_lt htime⟩)
    · rw [hh] at hdone
      cases hdone
  · intro f hf
    obtain ⟨g, t, hg, ht, hinst, htime, hq, hacc, hbase⟩ := h.facts_ok f hf
    exact ⟨g, t, hg, ht, hinst, Nat.lt_succ_of_lt htime, hq, hacc, hbase⟩
  · intro r t0 hr
    exact Nat.lt_succ_of_lt (h.inv_time r t0 hr)
  · intro r x t1 ha
    obtain ⟨t0, hinv, hafter, htime, hfacts, hseals, hsource⟩ := h.ans_ok r x t1 ha
    exact ⟨t0, hinv, hafter, Nat.lt_succ_of_lt htime, hfacts, hseals, hsource⟩
  · intro S L hL
    have hdone := (h.lost_ok S L hL).1
    rw [hh] at hdone
    cases hdone

theorem inv_wake {H : D → R → D} {d0 : D} (hinj : ChainInjective H) {s : Sys K W R X} (h : Inv s)
      (S' th : Nat) (root : Nat → R) (g' : Genesis K W)
      (hh : s.head = .cold th root) (hg' : s.gen S' = some g') (hb : g'.base = th + 1)
      (hi' : s.installed S' = none)
      (hc : chainTo H d0 (s.log S') th = chainTo H d0 root th) :
    Inv { s with
        head := .hot S', ver := s.ver + 1,
        installed := upd s.installed S' (some s.now),
        hotAt := upd s.hotAt s.ver (some S'), now := s.now + 1 } := by
  have h9 := h.head_ok
  unfold HeadOk at h9; rw [hh] at h9
  obtain ⟨hth, hroot, hall⟩ := h9
  subst hth
  have hag := (agree_of_chainTo hinj d0 hc).trans hroot
  have hold : ∀ T t, s.installed T = some t → upd s.installed S' (some s.now) T = some t := by
    intro T t hT
    have : T ≠ S' := by intro e; subst e; rw [hi'] at hT; cases hT
    simp [upd_apply, this, hT]
  have hinst' : ∀ T t, upd s.installed S' (some s.now) T = some t →
      s.installed T = some t ∨ (T = S' ∧ t = s.now) := by
    intro T t hT
    by_cases e : T = S'
    · subst e; simp at hT; exact Or.inr ⟨rfl, hT.symm⟩
    · simp only [upd_apply, e, ite_false] at hT; exact Or.inl hT
  refine ⟨?_, ?_, ?_, ?_, h.acc_bounds, h.cert, h.sealed_shape, ?_, ?_, ?_, ?_, h.cseen_le,
    h.wcommit_src, fun r t0 hr => Nat.lt_succ_of_lt (h.inv_time r t0 hr), h.resp_ok, ?_,
    h.wlen_base, h.gone_gen, ?_, h.lost_unique⟩
  · intro T t hT
    rcases hinst' T t hT with hT | ⟨rfl, rfl⟩
    · exact h.inst_gen T t hT
    · exact ⟨g', hg'⟩
  · intro T t hT
    rcases hinst' T t hT with hT | ⟨rfl, rfl⟩
    · exact Nat.lt_succ_of_lt (h.inst_time T t hT)
    · simp
  · intro S1 S2 t hT1 hT2
    rcases hinst' _ _ hT1 with h1 | ⟨rfl, rfl⟩ <;> rcases hinst' _ _ hT2 with h2 | ⟨rfl, e⟩
    · exact h.inst_inj _ _ _ h1 h2
    · have := h.inst_time _ _ h1; omega
    · have := h.inst_time _ _ h2; omega
    · rfl
  · intro T sr hT
    obtain ⟨t, a, b, c⟩ := h.sealed_inst T sr hT
    exact ⟨t, hold _ _ a, b, Nat.lt_succ_of_lt c⟩
  · intro S1 S2 t1 t2 hT1 hT2 hlt
    rcases hinst' _ _ hT1 with h1 | ⟨rfl, rfl⟩ <;> rcases hinst' _ _ hT2 with h2 | ⟨rfl, rfl⟩
    · exact h.order _ _ _ _ h1 h2 hlt
    · obtain ⟨sr, hsr⟩ := hall _ _ h1
      obtain ⟨_, _, _, htime⟩ := h.sealed_inst _ _ hsr
      obtain ⟨g1, hg1⟩ := h.inst_gen _ _ h1
      obtain ⟨_, _, hfr, _⟩ := h.sealed_shape _ _ _ hsr hg1
      exact ⟨sr, g', hsr, by omega, hg', by omega⟩
    · have := h.inst_time _ _ h2; omega
    · omega
  · unfold HeadOk
    simp only
    refine ⟨⟨s.now, by simp⟩, ?_, ⟨g', hg', hb⟩, hag⟩
    cases e : s.sealed S' with
    | none => rfl
    | some sr =>
      obtain ⟨t, ht, _⟩ := h.sealed_inst _ _ e
      rw [hi'] at ht; cases ht
  · rcases h.frontier_src with h0 | ⟨T, sr, a, b, c⟩ | hd
    · exact Or.inl h0
    · exact Or.inr (Or.inl ⟨T, sr, a, b, Nat.lt_succ_of_lt c⟩)
    · rw [hh] at hd; cases hd
  · intro f hf
    obtain ⟨g0, t, a, b, c, d, e, i, j⟩ := h.facts_ok f hf
    exact ⟨g0, t, a, hold _ _ b, c, Nat.lt_succ_of_lt d, e, i, j⟩
  · intro r x t1 ha
    obtain ⟨t0, a, b, c, d, e, i⟩ := h.ans_ok r x t1 ha
    exact ⟨t0, a, b, Nat.lt_succ_of_lt c, d, e, i⟩

  · intro T L hL
    have := (h.lost_ok T L hL).1; rw [hh] at this; cases this

/-- **T1(c)** at the level of the invariant: a quorum holding `p` on a sealed segment meets the
fence certificate, whose frozen `accepted` values are at most `E`. -/
theorem Inv.quorum_le_E {s : Sys K W R X} (h : Inv s) {S : Nat} {sr : SealRec K} {g : Genesis K W}
    (hs : s.sealed S = some sr) (hg : s.gen S = some g) {A : K → Bool} {p : Nat}
    (hA : Quorum g.members A) (hp : ∀ k ∈ g.members, A k = true → p ≤ s.aacc k S) : p ≤ sr.E := by
  obtain ⟨hF, hFk⟩ := h.cert S sr g hs hg
  obtain ⟨k, hk, hAk, hFk'⟩ := quorum_intersect hA hF
  exact Nat.le_trans (hp k hk hAk) (hFk k hk hFk').2

/-- The heart of T2: an answer from an all-unfenced quorum of responses received after
invocation is at least every quorum fact and every recorded `E` from before invocation. -/
theorem Inv.hot_answer {s : Sys K W R X} (h : Inv s) {r t0 S t : Nat} {g : Genesis K W}
    {Q : K → Bool} {x : Nat}
    (hr : s.inv r = some t0) (hinst : s.installed S = some t)
    (hg : s.gen S = some g) (hq : Quorum g.members Q)
    (hresp : ∀ k ∈ g.members, Q k = true → ∃ sn, s.resp r k = some sn ∧ sn.seg = S ∧
      sn.fenced = false ∧ sn.acc ≤ x)
    (htarget : ∃ k ∈ g.members, Q k = true ∧ ∃ sn, s.resp r k = some sn ∧ sn.acc = x) :
    (∀ f ∈ s.facts, f.time < t0 → f.pos ≤ x) ∧
    (∀ T sr, s.sealed T = some sr → sr.time < t0 → sr.E ≤ x) := by
  -- The answer is at least `base - 1`.
  have hbase : g.base - 1 ≤ x := by
    obtain ⟨k, hk, hQk, sn, hsn, hx⟩ := htarget
    obtain ⟨sn', hsn', hseg, _, _⟩ := hresp k hk hQk
    rw [hsn] at hsn'; cases hsn'
    obtain ⟨g0, _, hg0, _, _, hb, _⟩ := h.resp_ok r k sn hsn
    rw [hseg, hg] at hg0; cases hg0; omega
  -- No seal of `S` completed before invocation: its certificate meets `Q`.
  have hnoseal : ∀ sr, s.sealed S = some sr → sr.time < t0 → False := by
    intro sr hs ht
    obtain ⟨hF, _⟩ := h.cert S sr g hs hg
    obtain ⟨k, hk, hQk, hFk⟩ := quorum_intersect hq hF
    obtain ⟨sn, hsn, hseg, hfen, _⟩ := hresp k hk hQk
    obtain ⟨g0, t0', _, hr', _, _, _, _, _, hfenced⟩ := h.resp_ok r k sn hsn
    rw [hr] at hr'; cases hr'
    rw [hseg] at hfenced
    rw [hfenced sr hs ht hFk] at hfen; cases hfen
  -- A segment installed before `S` is sealed below `base`; one installed after means `S`
  -- was sealed before it.
  have hbefore : ∀ T tT, s.installed T = some tT → tT < t0 → T ≠ S →
      tT < t ∧ ∃ sr g2, s.sealed T = some sr ∧ s.gen S = some g2 ∧ sr.E < g2.base := by
    intro T tT hT ht hne
    rcases Nat.lt_trichotomy tT t with hlt | heq | hgt
    · obtain ⟨sr, g2, a, _, b, c⟩ := h.order T S tT t hT hinst hlt
      exact ⟨hlt, sr, g2, a, b, c⟩
    · subst heq; exact absurd (h.inst_inj _ _ _ hT hinst) hne
    · obtain ⟨sr, _, a, b, _, _⟩ := h.order S T t tT hinst hT hgt
      exact absurd (hnoseal sr a (by omega)) id
  constructor
  · intro f hf ht
    obtain ⟨gw, tw, hgw, htw, htwf, _, hqA, hpos, _⟩ := h.facts_ok f hf
    by_cases e : f.seg = S
    · rw [e, hg] at hgw; cases hgw
      obtain ⟨k, hk, hAk, hQk⟩ := quorum_intersect hqA hq
      obtain ⟨sn, hsn, hseg, _, hle⟩ := hresp k hk hQk
      obtain ⟨_, t0', _, hr', _, _, _, _, hfacts, _⟩ := h.resp_ok r k sn hsn
      rw [hr] at hr'; cases hr'
      exact Nat.le_trans (hfacts f hf (by rw [hseg, e]) ht hAk) hle
    · obtain ⟨_, sr, g2, hs, hg2, hlt⟩ := hbefore _ _ htw (by omega) e
      rw [hg] at hg2; cases hg2
      have := h.quorum_le_E hs hgw hqA hpos
      omega
  · intro T sr hs ht
    by_cases e : T = S
    · subst e; exact absurd (hnoseal sr hs ht) id
    · obtain ⟨tT, htT, htTs, _⟩ := h.sealed_inst T sr hs
      obtain ⟨_, sr', g2, hs', hg2, hlt⟩ := hbefore _ _ htT (by omega) e
      rw [hs] at hs'; cases hs'
      rw [hg] at hg2; cases hg2
      omega

theorem inv_answerQuorum {s : Sys K W R X} (h : Inv s) (r t0 S t : Nat) (g : Genesis K W)
      (Q : K → Bool) (x : Nat)
      (hr : s.inv r = some t0) (ha : s.ans r = none) (hinst : s.installed S = some t)
      (hg : s.gen S = some g) (hq : Quorum g.members Q)
      (hresp : ∀ k ∈ g.members, Q k = true → ∃ sn, s.resp r k = some sn ∧ sn.seg = S ∧
        sn.fenced = false ∧ sn.acc = x) :
    Inv { s with
        ans := upd s.ans r (some (x, s.now)),
        facts := ⟨S, x, Q, s.now, .reader⟩ :: s.facts, now := s.now + 1 } := by
  have hresp' : ∀ k ∈ g.members, Q k = true → ∃ sn, s.resp r k = some sn ∧ sn.seg = S ∧
      sn.fenced = false ∧ sn.acc ≤ x := by
    intro k hk hQk
    obtain ⟨sn, a, b, c, d⟩ := hresp k hk hQk
    exact ⟨sn, a, b, c, Nat.le_of_eq d⟩
  have htarget : ∃ k ∈ g.members, Q k = true ∧ ∃ sn, s.resp r k = some sn ∧ sn.acc = x := by
    obtain ⟨k, hk, hQk⟩ := quorum_nonempty hq
    obtain ⟨sn, a, _, _, d⟩ := hresp k hk hQk
    exact ⟨k, hk, hQk, sn, a, d⟩
  obtain ⟨hfacts, hseals⟩ := h.hot_answer hr hinst hg hq hresp' htarget
  have ht0 := h.inv_time r t0 hr
  have htnow := h.inst_time S t hinst
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15, h16, h17, h18, h19, h20⟩ := h
  refine ⟨h1, ?_, h3, ?_, h5, h6, h7, h8, h9, ?_, ?_, h12, ?_, ?_, ?_, ?_, h17, ?_, ?_, ?_⟩
  · intro S t hS; exact Nat.lt_succ_of_lt (h2 S t hS)
  · intro S sr hS
    obtain ⟨t, a, b, c⟩ := h4 S sr hS
    exact ⟨t, a, b, Nat.lt_succ_of_lt c⟩
  · rcases h10 with h0 | ⟨T, sr, a, b, c⟩ | hd
    · exact Or.inl h0
    · exact Or.inr (Or.inl ⟨T, sr, a, b, Nat.lt_succ_of_lt c⟩)
    · exact Or.inr (Or.inr hd)
  · intro f hf
    rcases List.mem_cons.mp hf with rfl | hf
    · refine ⟨g, t, hg, hinst, htnow, Nat.lt_succ_self _, hq, ?_, by simp⟩
      intro k hk hQk
      obtain ⟨sn, a, b, hfen, d⟩ := hresp k hk hQk
      obtain ⟨_, _, _, _, _, _, _, hle, _⟩ := h15 r k sn a
      have := hle hfen
      rw [b] at this; simp only; omega
    · obtain ⟨g0, t, a, b, c, d, e, i, j⟩ := h11 f hf
      exact ⟨g0, t, a, b, c, Nat.lt_succ_of_lt d, e, i, j⟩
  · intro T
    rcases h13 T with h0 | ⟨f, hf, a, b⟩
    · exact Or.inl h0
    · exact Or.inr ⟨f, List.mem_cons_of_mem _ hf, a, b⟩
  · intro r' t0' hr'; exact Nat.lt_succ_of_lt (h14 r' t0' hr')
  · intro r' k sn hsn
    obtain ⟨g0, t0', a, b, c, d, e, e', i, j⟩ := h15 r' k sn hsn
    refine ⟨g0, t0', a, b, c, d, e, e', ?_, j⟩
    intro f hf
    rcases List.mem_cons.mp hf with rfl | hf
    · intro _ ht; have := h14 r' t0' b; simp at ht; omega
    · exact i f hf
  · intro r' x' t1 ha'
    by_cases e : r' = r
    · subst e
      simp at ha'
      obtain ⟨rfl, rfl⟩ := ha'
      refine ⟨t0, hr, ht0, Nat.lt_succ_self _, ?_, hseals, ?_⟩
      · intro f hf ht
        rcases List.mem_cons.mp hf with rfl | hf
        · simp
        · exact hfacts f hf ht
      · exact Or.inr (Or.inl ⟨_, List.mem_cons_self, Nat.le_refl _, Nat.le_refl _⟩)
    · simp only [upd_apply, e, ite_false] at ha'
      obtain ⟨t0', a, b, c, d, e', i⟩ := h16 r' x' t1 ha'
      refine ⟨t0', a, b, Nat.lt_succ_of_lt c, ?_, e', ?_⟩
      · intro f hf ht
        rcases List.mem_cons.mp hf with rfl | hf
        · simp at ht; omega
        · exact d f hf ht
      · rcases i with i | ⟨f, hf, j⟩ | i
        · exact Or.inl i
        · exact Or.inr (Or.inl ⟨f, List.mem_cons_of_mem _ hf, j⟩)
        · exact Or.inr (Or.inr i)
  all_goals first | assumption | grind

theorem inv_answerBeacon {s : Sys K W R X} (h : Inv s) (r t0 S t : Nat) (g : Genesis K W)
      (Q : K → Bool) (x : Nat)
      (hr : s.inv r = some t0) (ha : s.ans r = none) (hinst : s.installed S = some t)
      (hg : s.gen S = some g) (hq : Quorum g.members Q)
      (hresp : ∀ k ∈ g.members, Q k = true → ∃ sn, s.resp r k = some sn ∧ sn.seg = S ∧
        sn.fenced = false ∧ sn.acc ≤ x)
      (htarget : ∃ k ∈ g.members, Q k = true ∧ ∃ sn, s.resp r k = some sn ∧ sn.acc = x)
      (hcommit : ∃ k ∈ g.members, Q k = true ∧ ∃ sn, s.resp r k = some sn ∧ x ≤ sn.cseen) :
    Inv { s with ans := upd s.ans r (some (x, s.now)), now := s.now + 1 } := by
  obtain ⟨hfacts, hseals⟩ := h.hot_answer hr hinst hg hq hresp htarget
  have ht0 := h.inv_time r t0 hr
  -- The piggybacked commit index is a writer fact (or 0).
  have hest : x = 0 ∨ ∃ f ∈ s.facts, f.time ≤ s.now ∧ x ≤ f.pos := by
    obtain ⟨k, hk, hQk, sn, hsn, hx⟩ := hcommit
    obtain ⟨sn', hsn', hseg, _, _⟩ := hresp k hk hQk
    rw [hsn] at hsn'; cases hsn'
    obtain ⟨_, _, _, _, _, _, hcs, _⟩ := h.resp_ok r k sn hsn
    rw [hseg] at hcs
    rcases h.wcommit_src S with h0 | ⟨f, hf, _, hpos⟩
    · left; omega
    · right
      obtain ⟨_, _, _, _, _, hft, _⟩ := h.facts_ok f hf
      exact ⟨f, hf, Nat.le_of_lt hft, by omega⟩
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15, h16, h17, h18, h19, h20⟩ := h
  refine ⟨h1, ?_, h3, ?_, h5, h6, h7, h8, h9, ?_, ?_, h12, h13, ?_, h15, ?_, h17, ?_, ?_, ?_⟩
  · intro S t hS; exact Nat.lt_succ_of_lt (h2 S t hS)
  · intro S sr hS
    obtain ⟨t, a, b, c⟩ := h4 S sr hS
    exact ⟨t, a, b, Nat.lt_succ_of_lt c⟩
  · rcases h10 with h0 | ⟨T, sr, a, b, c⟩ | hd
    · exact Or.inl h0
    · exact Or.inr (Or.inl ⟨T, sr, a, b, Nat.lt_succ_of_lt c⟩)
    · exact Or.inr (Or.inr hd)
  · intro f hf
    obtain ⟨g0, t, a, b, c, d, e, i, j⟩ := h11 f hf
    exact ⟨g0, t, a, b, c, Nat.lt_succ_of_lt d, e, i, j⟩
  · intro r' t0' hr'; exact Nat.lt_succ_of_lt (h14 r' t0' hr')
  · intro r' x' t1 ha'
    by_cases e : r' = r
    · subst e
      simp at ha'
      obtain ⟨rfl, rfl⟩ := ha'
      refine ⟨t0, hr, ht0, Nat.lt_succ_self _, hfacts, hseals, ?_⟩
      rcases hest with i | i
      · exact Or.inl i
      · exact Or.inr (Or.inl i)
    · simp only [upd_apply, e, ite_false] at ha'
      obtain ⟨t0', a, b, c, d, e', i⟩ := h16 r' x' t1 ha'
      exact ⟨t0', a, b, Nat.lt_succ_of_lt c, d, e', i⟩
  all_goals first | assumption | grind

theorem inv_answerCold {s : Sys K W R X} (h : Inv s) (r t0 th : Nat) (root : Nat → R)
      (hr : s.inv r = some t0) (ha : s.ans r = none) (hh : s.head = .cold th root) :
    Inv { s with ans := upd s.ans r (some (th, s.now)), now := s.now + 1 } := by
  have h9 := h.head_ok
  unfold HeadOk at h9; rw [hh] at h9
  obtain ⟨hth, _, hall⟩ := h9
  subst hth
  have ht0 := h.inv_time r t0 hr
  have hseals : ∀ T sr, s.sealed T = some sr → sr.E ≤ s.frontier := by
    intro T sr hs
    obtain ⟨t, ht, _⟩ := h.sealed_inst T sr hs
    obtain ⟨g, hg⟩ := h.inst_gen T t ht
    exact (h.sealed_shape T sr g hs hg).2.2.1
  have hfacts : ∀ f ∈ s.facts, f.pos ≤ s.frontier := by
    intro f hf
    obtain ⟨g, t, hg, ht, _, _, hq, hpos, _⟩ := h.facts_ok f hf
    obtain ⟨sr, hs⟩ := hall _ _ ht
    exact Nat.le_trans (h.quorum_le_E hs hg hq hpos) (hseals _ _ hs)
  have hest := h.frontier_src
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15, h16, h17, h18, h19, h20⟩ := h
  refine ⟨h1, ?_, h3, ?_, h5, h6, h7, h8, h9, ?_, ?_, h12, h13, ?_, h15, ?_, h17, ?_, ?_, ?_⟩
  · intro S t hS; exact Nat.lt_succ_of_lt (h2 S t hS)
  · intro S sr hS
    obtain ⟨t, a, b, c⟩ := h4 S sr hS
    exact ⟨t, a, b, Nat.lt_succ_of_lt c⟩
  · rcases h10 with h0 | ⟨T, sr, a, b, c⟩ | hd
    · exact Or.inl h0
    · exact Or.inr (Or.inl ⟨T, sr, a, b, Nat.lt_succ_of_lt c⟩)
    · exact Or.inr (Or.inr hd)
  · intro f hf
    obtain ⟨g0, t, a, b, c, d, e, i, j⟩ := h11 f hf
    exact ⟨g0, t, a, b, c, Nat.lt_succ_of_lt d, e, i, j⟩
  · intro r' t0' hr'; exact Nat.lt_succ_of_lt (h14 r' t0' hr')
  · intro r' x' t1 ha'
    by_cases e : r' = r
    · subst e
      simp at ha'
      obtain ⟨rfl, rfl⟩ := ha'
      refine ⟨t0, hr, ht0, Nat.lt_succ_self _, fun f hf _ => hfacts f hf,
        fun T sr hs _ => hseals T sr hs, ?_⟩
      rcases hest with i | ⟨T, sr, a, b, c⟩ | hd
      · exact Or.inl i
      · exact Or.inr (Or.inr ⟨T, sr, a, Nat.le_of_lt c, Nat.le_of_eq b.symm⟩)
      · rw [hh] at hd; cases hd
    · simp only [upd_apply, e, ite_false] at ha'
      obtain ⟨t0', a, b, c, d, e', i⟩ := h16 r' x' t1 ha'
      exact ⟨t0', a, b, Nat.lt_succ_of_lt c, d, e', i⟩
  all_goals first | assumption | grind

theorem Inv.fact_committed {s : Sys K W R X} (h : Inv s) {f : Fact K} (hf : f ∈ s.facts) :
    Committed s f.seg f.pos := by
  obtain ⟨g, _, hg, _, _, _, hq, hpos, _⟩ := h.facts_ok f hf
  exact ⟨g, hg, f.A, hq, hpos⟩

theorem Inv.committed_le_E {s : Sys K W R X} (h : Inv s) {S p : Nat} {sr : SealRec K}
    (hs : s.sealed S = some sr) (hc : Committed s S p) : p ≤ sr.E := by
  obtain ⟨g, hg, A, hA, hp⟩ := hc
  exact h.quorum_le_E hs hg hA hp

/-- An installed segment is the current `Hot` one, sealed, or declared lost. -/
theorem Inv.current_or_sealed {s : Sys K W R X} (h : Inv s) {S t : Nat}
    (ht : s.installed S = some t) :
    s.head = .hot S ∨ (∃ sr, s.sealed S = some sr) ∨ ∃ L, s.lost S = some L := by
  have h9 := h.head_ok
  unfold HeadOk at h9
  cases hh : s.head with
  | hot S0 =>
    by_cases e : S = S0
    · subst e; exact Or.inl rfl
    · exact Or.inr (Or.inl (h.others_sealed hh ht e))
  | cold th root => rw [hh] at h9; exact Or.inr (Or.inl (h9.2.2 S t ht))
  | done => rw [hh] at h9; exact Or.inr (h9 S t ht)
  | moved _ _ _ => rw [hh] at h9; exact Or.inr (Or.inl (h9.2.2 S t ht))

/-- A sealed segment's log is the history up to its recorded `E`. -/
theorem Inv.history_agree {s : Sys K W R X} (h : Inv s) {S : Nat} {sr : SealRec K}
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
  | moved _ _ _ => exact hag.symm

/-- A verified checkpoint's `chain` is the history's chain at `through`, and `through` is
within sealed history or committed on the current segment. -/
theorem Inv.verified_history {H : D → R → D} {d0 : D} {s : Sys K W R X} (h : Inv s)
    {c : Checkpoint D R} (hv : c.Verified H d0 s) :
    chainTo H d0 (history s) c.through = c.chain ∧
    (c.through ≤ s.frontier ∨ ∃ S, s.head = .hot S ∧ Committed s S c.through) := by
  obtain ⟨_, hev⟩ := hv
  cases he : c.evidence with
  | committed S batch =>
    rw [he] at hev
    obtain ⟨hlast, hcommit, hseal, ⟨_, hbatch, f, hf, hseg, _, hfcommit⟩, hlost⟩ := hev
    have hle : c.through ≤ f.pos := Nat.le_trans hcommit hfcommit
    have hch : chainTo H d0 (s.log S) c.through = c.chain := by
      rw [← hlast, ← hbatch]
      exact hseal
    obtain ⟨g, t, hg, ht, _, _, hq, hpos, _⟩ := h.facts_ok f hf
    rw [hseg] at hg ht hpos
    rcases h.current_or_sealed ht with hh | ⟨sr, hsr⟩ | ⟨L, hL⟩
    · refine ⟨?_, Or.inr ⟨S, hh, g, hg, f.A, hq, fun k hk hA => Nat.le_trans hle (hpos k hk hA)⟩⟩
      unfold history; rw [hh]; exact hch
    · have hE := h.quorum_le_E hsr hg hq hpos
      obtain ⟨hag, hfr⟩ := h.history_agree hsr
      refine ⟨?_, Or.inl (by omega)⟩
      rw [chainTo_congr H d0 (hag.mono (Nat.le_trans hle hE))]; exact hch
    · obtain ⟨hd, _, _, _, _, hfr, hagL, _⟩ := h.lost_ok S L hL
      have hl := hlost L hL
      refine ⟨?_, Or.inl (by omega)⟩
      unfold history; rw [hd]
      rw [chainTo_congr H d0 (hagL.mono hl).symm]; exact hch
  | sealed S =>
    rw [he] at hev
    obtain ⟨sr, hsr, hE, hch⟩ := hev
    obtain ⟨hag, hfr⟩ := h.history_agree hsr
    refine ⟨?_, Or.inl (by omega)⟩
    rw [chainTo_congr H d0 (hag.mono (Nat.le_of_eq hE.symm))]; exact hch

theorem inv_adopt {H : D → R → D} {d0 : D} (hinj : ChainInjective H) {s : Sys K W R X}
    (h : Inv s) (last : Option Nat) (E : Nat) (root : Nat → R)
    (hh : s.head = .moved last E root) (hc : AdoptOk H d0 s last E root) :
    Inv { s with head := .cold E root, ver := s.ver + 1, now := s.now + 1 } := by
  have h9 := h.head_ok
  unfold HeadOk at h9; rw [hh] at h9
  obtain ⟨hE, hsource, hall⟩ := h9
  have hroot : Agree root s.hist E := by
    cases last with
    | none => exact hsource
    | some S =>
      obtain ⟨sr, hsr, hsrE⟩ := hsource
      obtain ⟨t, ht, _⟩ := h.sealed_inst S sr hsr
      obtain ⟨g, hg⟩ := h.inst_gen S t ht
      obtain ⟨_, _, _, hag⟩ := h.sealed_shape S sr g hsr hg
      rw [hsrE] at hag
      have hchain : chainTo H d0 root E = chainTo H d0 (s.log S) E := hc
      exact (agree_of_chainTo hinj d0 hchain).trans hag
  have hnolost : ∀ T L, s.lost T = some L → False := by
    intro T L hL; have := (h.lost_ok T L hL).1; rw [hh] at this; cases this
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, _, h10, h11, h12, h13, h14, h15, h16, h17, h18, h19, h20⟩ := h
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?hd, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  case hd => unfold HeadOk; exact ⟨hE, hroot, hall⟩
  all_goals first | assumption | grind

theorem inv_declareLoss {H : D → R → D} {d0 : D} (hinj : ChainInjective H) {s : Sys K W R X}
    (h : Inv s) (S : Nat) (g : Genesis K W) (c : Checkpoint D R)
    (hh : s.head = .hot S) (hg : s.gen S = some g)
    (hev : ∀ k ∈ g.members, s.gone k S = true ∨ s.fenced k S = true)
    (hv : c.Verified H d0 s) (hcov : s.frontier ≤ c.through) :
    Inv { s with
        head := .done, ver := s.ver + 1,
        lost := upd s.lost S (some ⟨c.through, c.root, s.now, fun k => s.aacc k S⟩),
        hist := s.log S, frontier := c.through, now := s.now + 1 } := by
  have hos := fun T t hT hne => h.others_sealed hh (T := T) (t := t) hT hne
  have h9 := h.head_ok
  unfold HeadOk at h9; rw [hh] at h9
  obtain ⟨⟨tS, htS⟩, hsS, ⟨g', hg', hgb⟩, hagS⟩ := h9
  rw [hg] at hg'; cases hg'
  have htS' := h.inst_time S tS htS
  have hnolost : ∀ T L, s.lost T = some L → False := by
    intro T L hL; have := (h.lost_ok T L hL).1; rw [hh] at this; cases this
  obtain ⟨hch, hext⟩ := h.verified_history hv
  have hhist : history s = s.log S := by unfold history; rw [hh]
  rw [hhist] at hch
  have hroot : Agree c.root (s.log S) c.through := agree_of_chainTo hinj d0 (hv.1.trans hch.symm)
  have hwlen : c.through ≤ s.wlen S := by
    have hw := h.wlen_base S g hg
    rcases hext with hle | ⟨S0, hh0, g0, hg0, A, hA, hp⟩
    · omega
    · rw [hh] at hh0; cases hh0; rw [hg] at hg0; cases hg0
      obtain ⟨k, hk, hAk⟩ := quorum_nonempty hA
      have := hp k hk hAk
      have := (h.acc_bounds S g k hg).2
      omega
  have hlost' : ∀ T L, upd s.lost S (some ⟨c.through, c.root, s.now, fun k => s.aacc k S⟩) T =
      some L → T = S ∧ L = ⟨c.through, c.root, s.now, fun k => s.aacc k S⟩ := by
    intro T L hT
    by_cases e : T = S
    · subst e; simp at hT; exact ⟨rfl, hT.symm⟩
    · simp only [upd_apply, e, ite_false] at hT; exact (hnolost T L hT).elim
  refine ⟨h.inst_gen, fun T t hT => Nat.lt_succ_of_lt (h.inst_time T t hT), h.inst_inj, ?_,
    h.acc_bounds, h.cert, ?_, h.order, ?_, Or.inr (Or.inr rfl), ?_, h.cseen_le, h.wcommit_src,
    fun r t0 hr => Nat.lt_succ_of_lt (h.inv_time r t0 hr), h.resp_ok, ?_, h.wlen_base,
    h.gone_gen, ?_, ?_⟩
  · intro T sr hT
    obtain ⟨t, a, b, c⟩ := h.sealed_inst T sr hT
    exact ⟨t, a, b, Nat.lt_succ_of_lt c⟩
  · intro T sr g0 hT hg0
    obtain ⟨a, b, c', d⟩ := h.sealed_shape T sr g0 hT hg0
    exact ⟨a, b, Nat.le_trans c' hcov, d.trans (hagS.mono c').symm⟩
  · unfold HeadOk
    intro T t hT
    by_cases e : T = S
    · subst e; exact Or.inr ⟨⟨c.through, c.root, s.now, fun k => s.aacc k T⟩, by simp⟩
    · exact Or.inl (hos T t hT e)
  · intro f hf
    obtain ⟨g0, t, a, b, c', d, e, i, j⟩ := h.facts_ok f hf
    exact ⟨g0, t, a, b, c', Nat.lt_succ_of_lt d, e, i, j⟩
  · intro r x t1 ha
    obtain ⟨t0, a, b, c', d, e, i⟩ := h.ans_ok r x t1 ha
    exact ⟨t0, a, b, Nat.lt_succ_of_lt c', d, e, i⟩
  · intro T L hT
    obtain ⟨rfl, rfl⟩ := hlost' T L hT
    exact ⟨rfl, ⟨tS, htS, htS', Nat.lt_succ_self _⟩, hsS, ⟨g, hg, hev⟩, fun _ => rfl, rfl,
      Agree.refl _ _, hroot, hwlen⟩
  · intro S1 S2 L1 L2 h1 h2
    rw [(hlost' _ _ h1).1, (hlost' _ _ h2).1]

theorem inv_invoke {s : Sys K W R X} (h : Inv s) (r : Nat) (hr : s.inv r = none) :
    Inv { s with inv := upd s.inv r (some s.now), now := s.now + 1 } := by
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15, h16, h17, h18, h19, h20⟩ := h
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, h9, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  all_goals first | assumption | (simp only [upd_apply]; grind)

/-- Every step preserves the invariant. -/
theorem inv_step {H : D → R → D} {d0 : D} (hinj : ChainInjective H) {s s' : Sys K W R X}
    (h : Inv s) (hs : Step H d0 s s') : Inv s' := by
  cases hs with
  | genesis S g pre hfresh hbase => exact inv_genesis h S g pre hfresh hbase
  | write S r g t hg hinst => exact inv_write h S r g t hg hinst
  | accept k S caller pos r g hg hk _ hgone hf hpos hlen _ =>
    exact inv_accept h k S pos g hg hk hgone hf hpos hlen
  | beacon k S g hg hk _ => exact inv_beacon h k S g hg hk
  | commit S c A g t hg hinst hq hacc hbase hmono =>
    exact inv_commit h S c A g t hg hinst hq hacc hbase hmono
  | fence k S g hg hk hgone => exact inv_fence h k S g hg hk hgone
  | repair k src S n g hg hk _ hf hle hsrc => exact inv_repair h k src S n g hg hk hf hle hsrc
  | restart k S c hc => exact inv_restart h k S c hc
  | wipe k S g hg => exact inv_wipe h k S g hg
  | sealTo S F E nx hh hcert _ hnext _ => exact inv_seal hinj h S F E nx hh hcert hnext
  | endCold through root nx hh hnext => exact inv_endCold h through root nx hh hnext
  | adopt last E root hh hc => exact inv_adopt hinj h last E root hh hc
  | declareLoss S g c hh hg hev _ hv hcov => exact inv_declareLoss hinj h S g c hh hg hev hv hcov
  | wake S' th root g' hh hg hb hi hc _ => exact inv_wake hinj h S' th root g' hh hg hb hi hc
  | drop S c sr _ _ _ _ => exact inv_drop h S
  | dropKey S c sr _ _ _ => exact inv_keys h _ _ _ _ _ _
  | createKey S k expected _ _ => exact inv_keys h _ _ _ _ _ _
  | casFail S b _ _ => exact inv_keys h _ _ _ _ _ _
  | dropOrphan S T g b _ _ _ _ _ => exact inv_keys h _ _ _ _ _ _
  | dropListed T wonAt expected walk hdel => exact inv_keys h _ _ _ _ _ _
  | invoke r hr => exact inv_invoke h r hr
  | respond r k S g t0 hr hg hk hgone => exact inv_respond h r k S g t0 hr hg hk hgone
  | answerQuorum r t0 S t g Q x hr ha hinst hg hq hresp =>
    exact inv_answerQuorum h r t0 S t g Q x hr ha hinst hg hq hresp
  | answerBeacon r t0 S t g Q x hr ha hinst hg hq hresp htarget hcommit =>
    exact inv_answerBeacon h r t0 S t g Q x hr ha hinst hg hq hresp htarget hcommit
  | answerCold r t0 th root hr ha hh => exact inv_answerCold h r t0 th root hr ha hh

/-- The invariant holds in every reachable state (under `H-inj`). -/
theorem reachable_inv {H : D → R → D} {d0 : D} (hinj : ChainInjective H) {s : Sys K W R X}
    (hs : Reachable H d0 s) : Inv s := by
  induction hs with
  | init root log0 => exact inv_init root log0
  | step _ hstep ih => exact inv_step hinj ih hstep

end Logkeeper.Ideal
