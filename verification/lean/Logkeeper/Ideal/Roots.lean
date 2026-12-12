import Logkeeper.Ideal.Theorems

/-!
# Root bases: fork, re-root (restore) and adopt

IDEAL §0.2: every root names its basis, and the basis kinds are `Empty`, `Checkpoint(c)`,
`Fork{parent: Checkpoint, cap}`, `Reroot{prev: Checkpoint, leaves}` and
`Lost{durable: Checkpoint, evidence}`. A cold restore in place is a re-root of the current root
with the `Restored` leaf. Folding `n` leaves advances `through` by `n`. A root's `records`
are its object's records. The verifier uses `Admits` to check the root's digest and chain.
-/

namespace Logkeeper.Ideal

variable {K W R D X : Type} [DecidableEq K] {H : D → R → D} {d0 : D}
set_option linter.unusedSectionVars false

inductive RootBasis (D R : Type) where
  | empty
  | checkpoint (c : Checkpoint D R)
  | fork (parent : Checkpoint D R) (cap : Nat)
  /-- `prev` extended by `n` folded leaves `leaves (prev.through + 1) .. leaves (prev.through + n)`. -/
  | reroot (prev : Checkpoint D R) (n : Nat) (leaves : Nat → R)
  | lost (durable : Checkpoint D R)

structure Root (D R : Type) where
  through : Nat
  chain : D
  records : Nat → R
  basis : RootBasis D R

/-- The check a root's basis must pass. In every case the root's own records hash to its
`chain` at `through`. -/
def Root.Admits (H : D → R → D) (d0 : D) (r : Root D R) : Prop :=
  chainTo H d0 r.records r.through = r.chain ∧
  match r.basis with
  | .empty => r.through = 0
  | .checkpoint c => r.through = c.through ∧ r.chain = c.chain
  | .fork parent cap => cap ≤ parent.through ∧ r.through = cap ∧
      r.chain = chainTo H d0 parent.root cap
  | .reroot prev n leaves => r.through = prev.through + n ∧
      r.chain = extend H prev.chain leaves prev.through n
  | .lost durable => r.through = durable.through ∧ r.chain = durable.chain

/-- **Fork.** A child root admitted under `Fork{parent, cap}`, with the parent checkpoint
verified against the parent database, holds exactly the parent's history up to `cap`. -/
theorem fork_child_agrees_parent (hinj : ChainInjective H) {s : Sys K W R X}
    (hs : Reachable H d0 s) {parent : Checkpoint D R} (hv : parent.Verified H d0 s)
    {cap : Nat} {child : Root D R} (hb : child.basis = .fork parent cap)
    (ha : child.Admits H d0) :
    child.through = cap ∧ Agree child.records (history s) cap := by
  have h := reachable_inv hinj hs
  obtain ⟨hch, hbasis⟩ := ha
  rw [hb] at hbasis
  obtain ⟨hcap, hthr, hchain⟩ := hbasis
  obtain ⟨hroot, _⟩ := h.verified_history hv
  have hpr : Agree parent.root (history s) parent.through :=
    agree_of_chainTo hinj d0 (hv.1.trans hroot.symm)
  rw [hthr] at hch
  have hcr : Agree child.records parent.root cap :=
    agree_of_chainTo hinj d0 (hch.trans hchain)
  exact ⟨hthr, hcr.trans (hpr.mono hcap)⟩

/-- **Re-root.** A root admitted under `Reroot{prev, leaves}` only extends `prev`: up to
`prev.through` it is `prev`'s root, and above it it holds exactly the folded leaves. A cold
restore is the case of one `Restored` leaf. -/
theorem reroot_extends (hinj : ChainInjective H) {prev : Checkpoint D R}
    (hprev : chainTo H d0 prev.root prev.through = prev.chain)
    {n : Nat} {leaves : Nat → R} {r : Root D R} (hb : r.basis = .reroot prev n leaves)
    (ha : r.Admits H d0) :
    r.through = prev.through + n ∧ Agree r.records prev.root prev.through ∧
    ∀ i, i < n → r.records (prev.through + i + 1) = leaves (prev.through + i + 1) := by
  obtain ⟨hch, hbasis⟩ := ha
  rw [hb] at hbasis
  obtain ⟨hthr, hchain⟩ := hbasis
  rw [hthr, chainTo_eq_extend H d0 r.records prev.through n, hchain] at hch
  obtain ⟨hstart, hrecs⟩ := extend_eq_records hinj n hch
  exact ⟨hthr, agree_of_chainTo hinj d0 (hstart.trans hprev.symm), hrecs⟩

/-- **Re-root of a verified checkpoint** extends the database's history: up to `prev.through`
the new root is the history. -/
theorem reroot_extends_history (hinj : ChainInjective H) {s : Sys K W R X}
    (hs : Reachable H d0 s) {prev : Checkpoint D R} (hv : prev.Verified H d0 s)
    {n : Nat} {leaves : Nat → R} {r : Root D R} (hb : r.basis = .reroot prev n leaves)
    (ha : r.Admits H d0) : Agree r.records (history s) prev.through := by
  have h := reachable_inv hinj hs
  obtain ⟨hroot, _⟩ := h.verified_history hv
  obtain ⟨_, hag, _⟩ := reroot_extends hinj hv.1 hb ha
  exact hag.trans (agree_of_chainTo hinj d0 (hv.1.trans hroot.symm))

/-- **Adopt keeps continuity.** Adopting a pool move's `End{successor: root}` is a CAS to
`Cold{E, root}` with version `+1`; the history is unchanged and the adopted root is the history
up to `E`. -/
theorem adopt_continuity (hinj : ChainInjective H) {s : Sys K W R X} (hs : Reachable H d0 s)
    {last : Option Nat} {E : Nat} {root : Nat → R} (hh : s.head = .moved last E root)
    (hc : AdoptOk H d0 s last E root) :
    Step H d0 s { s with head := .cold E root, ver := s.ver + 1, now := s.now + 1 } ∧
    history { s with head := .cold E root, ver := s.ver + 1, now := s.now + 1 } = history s ∧
    Agree root (history s) E ∧ E = s.frontier := by
  have hstep := Step.adopt (H := H) (d0 := d0) s last E root hh hc
  have h' := reachable_inv hinj (hs.step hstep)
  have h9 := h'.head_ok
  unfold HeadOk at h9
  obtain ⟨hE, hag, _⟩ := h9
  have hhist : history s = s.hist := by unfold history; rw [hh]
  refine ⟨hstep, ?_, ?_, hE⟩
  · rw [hhist]; rfl
  · rw [hhist]; exact hag

end Logkeeper.Ideal
