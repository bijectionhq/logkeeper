import Std

/-!
# W2d-successor-effects: a seal plan carries the cut into the committed head

A projection of `src/seal_plan.rs` with the 42eb98ff and eeb6b497
fixes. Digests, roots, certificates, seals and evidence are opaque numbers;
`Fns` supplies the hash folds. `successor` takes the transition that
`admission` (`law::transition`, proved in the `log_rules` Verus area)
returned, so every theorem holds for every admitted transition. A refusal
is `none`.

| Model | Rust |
| --- | --- |
| `successor` | `successor` |
| `coldSuccessor`, `coldPredecessor` | `cold_successor` |
| `fencedSuccessor`, `endedOf` | `fenced_successor` |
| `fold` | `RootBasis::fold` |
| `BirthLoss.head`, `BirthLoss.finish` | `BirthLoss::{head,finish}` (`verifyFetch` is `Checkpoint::verify(..).ok()`) |
| `step`, `walk` | `BirthLoss::step`, `Log::birth_durable_point` (`MAX_LOOKUPS`) |
| `endRules` | the End rules of `Head::check_basis`: a Lost cause needs a Lost basis, a checkpoint-backed Lost basis needs its root, a Lost basis needs verifying evidence (`RootBasis::check`) |
| `sealCommit` | `seal_attempt`: `check_planned` before the CAS |
-/

namespace Logkeeper.SealPlan

inductive Evidence
  | sealed (genesis : Nat) (cert : Nat)
  | committed («seal» : Nat)
deriving DecidableEq

structure Checkpoint where
  db : Nat
  through : Nat
  chain : Nat
  root : Nat
  masking : Nat
  evidence : Evidence
deriving DecidableEq

structure Segment where
  id : Nat
  db : Nat
  base : Nat
  members : Nat
  header : Nat
deriving DecidableEq

/-- `Checkpoint::sealed`. -/
def Checkpoint.sealed (s : Segment) (through chain root masking cert : Nat) : Checkpoint :=
  ⟨s.db, through, chain, root, masking, .sealed s.header cert⟩

inductive DurablePoint
  | empty
  | fork (parent : Checkpoint) (cap : Nat)
  | checkpoint (cp : Checkpoint)
deriving DecidableEq

inductive RootBasis
  | empty
  | checkpoint (cp : Checkpoint)
  | fork (parent : Checkpoint) (cap : Nat)
  | reroot (prev : Checkpoint) (leaves : List Nat)
  | lost (durable : DurablePoint) (evidence : Nat)
deriving DecidableEq

inductive EndCause
  | moved (dest : Nat)
  | terminal (genesis : Option Nat) (memo : Nat)
  | splitEnd (successors : Nat)
  | lost (successor : Nat)
deriving DecidableEq

structure Cut where
  through : Nat
  chain : Nat
  masking : Nat
deriving DecidableEq

inductive Head
  | hot (genesis : Segment)
  | cold (root : Nat) (basis : RootBasis) (cut : Cut)
  | ended (last : Nat) (root : Option Nat) (chain : Nat) (basis : RootBasis) (cause : EndCause)
      (masking : Nat)
deriving DecidableEq

/-- A head ready for the register: never `Hot` (an install goes through
`Planned.install`). -/
def Settled : Head → Prop
  | .hot _ => False
  | .cold .. => True
  | .ended .. => True

inductive Predecessor
  | empty
  | checkpoint (cp : Checkpoint)
  | root (digest through chain : Nat) (basis : RootBasis)
  | segment (id base last members chain : Nat) («seal» : Option Nat) (fence : Nat)
      (checkpoint : Option Checkpoint)
deriving DecidableEq

inductive Next
  | hot (checkpoint : Option Checkpoint)
  | park (root chain masking : Nat)
  | reroot (root through chain : Nat) (leaves : List Nat) (masking : Nat)
  | moved (dest : Nat) (checkpoint : Option Checkpoint)
  | terminal (memo : Nat)
  | splitEnd (successors : Nat)
  | lost (evidence : Nat) (durable : Option Checkpoint) (successor : Nat)

inductive Transition
  | fence
  | install (base : Nat)
  | park (through : Nat)
  | reroot
  | moved
  | terminal
  | splitEnd
  | declareLoss
  | keepHead
deriving DecidableEq

structure Recovery where
  cut : Cut
  «seal» : Option Nat
  cert : Nat

inductive Outcome
  | notRun
  | noQuorum
  | fenced (r : Recovery)

structure BirthLoss where
  evidence : Nat
  cause : EndCause
deriving DecidableEq

inductive Planned
  | fence (s : Segment)
  | install (base : Nat) (predecessor : Predecessor) (masking : Nat)
  | commit (h : Head)
  | findBirth (s : Segment) (loss : BirthLoss)
deriving DecidableEq

structure Fns where
  rootDigest : Nat → Nat
  foldLeaves : Nat → List Nat → Nat
  forkChain : Checkpoint → Nat → Nat
  emptyChain : Nat
  noRoot : Nat

/-! ## The plan -/

def BirthLoss.head (F : Fns) (loss : BirthLoss) (durable : DurablePoint) (root : Option Nat) : Head :=
  match durable with
  | .empty => .ended 0 root F.emptyChain (.lost .empty loss.evidence) loss.cause 0
  | .checkpoint cp =>
    .ended cp.through root cp.chain (.lost (.checkpoint cp) loss.evidence) loss.cause cp.masking
  | .fork parent cap =>
    .ended cap root (F.forkChain parent cap) (.lost (.fork parent cap) loss.evidence) loss.cause
      (min parent.masking cap)

def BirthLoss.finish (F : Fns) (loss : BirthLoss) (db : Nat) (durable : DurablePoint)
    (verifyFetch : Checkpoint → Option Nat) : Head :=
  match durable with
  | .checkpoint cp =>
    match (if cp.db = db then verifyFetch cp else none) with
    | some root => loss.head F (.checkpoint cp) (some root)
    | none => loss.head F .empty none
  | .empty => loss.head F .empty none
  | .fork parent cap => loss.head F (.fork parent cap) none

def fold (F : Fns) (prevThrough prevChain : Nat) (prevBasis : RootBasis) (through chain : Nat)
    (leaves : List Nat) : Option RootBasis :=
  if through ≤ prevThrough then none
  else if leaves.length ≠ through - prevThrough then none
  else if F.foldLeaves prevChain leaves ≠ chain then none
  else
    match prevBasis with
    | .checkpoint cp => some (.reroot cp leaves)
    | .reroot prev prior => some (.reroot prev (prior ++ leaves))
    | .lost (.checkpoint cp) _ => some (.reroot cp leaves)
    | _ => none

def coldPredecessor (F : Fns) (root : Nat) (basis : RootBasis) (cut : Cut) : Predecessor :=
  match basis with
  | .empty => .empty
  | .checkpoint cp => .checkpoint cp
  | b => .root (F.rootDigest root) cut.through cut.chain b

def coldSuccessor (F : Fns) (root : Nat) (basis : RootBasis) (cut : Cut) (t : Transition)
    (next : Next) : Option Planned :=
  match t, next with
  | .install base, .hot none => some (.install base (coldPredecessor F root basis cut) cut.masking)
  | .reroot, .reroot newRoot to folded leaves masking =>
    (fold F cut.through cut.chain basis to folded leaves).map fun b =>
      .commit (.cold newRoot b ⟨to, folded, min (max masking cut.masking) to⟩)
  | .moved, .moved dest none =>
    some (.commit (.ended cut.through (some root) cut.chain basis (.moved dest) cut.masking))
  | .terminal, .terminal memo =>
    some (.commit (.ended cut.through (some root) cut.chain basis (.terminal none memo) cut.masking))
  | .splitEnd, .splitEnd successors =>
    some (.commit (.ended cut.through (some root) cut.chain basis (.splitEnd successors) cut.masking))
  | _, _ => none

def endedOf (s : Segment) (r : Recovery) (cause : EndCause) (root : Option Nat) (digest masking : Nat) :
    Head :=
  .ended r.cut.through root r.cut.chain
    (.checkpoint (Checkpoint.sealed s r.cut.through r.cut.chain digest masking r.cert)) cause masking

def fencedSuccessor (F : Fns) (s : Segment) (t : Transition) (next : Next) (r : Recovery)
    (fetched : Option Nat) : Option Planned :=
  match t, next with
  | .install base, .hot cp =>
    some (.install base (.segment s.id s.base r.cut.through s.members r.cut.chain r.«seal» r.cert cp)
      r.cut.masking)
  | .park through, .park root chain masking =>
    some (.commit (.cold root
      (.checkpoint (Checkpoint.sealed s r.cut.through r.cut.chain (F.rootDigest root)
        (min (max masking r.cut.masking) through) r.cert))
      ⟨through, chain, min (max masking r.cut.masking) through⟩))
  | .moved, .moved dest (some cp) =>
    fetched.map fun root =>
      .commit (endedOf s r (.moved dest) (some root) cp.root
        (min (max cp.masking r.cut.masking) r.cut.through))
  | .terminal, .terminal memo =>
    some (.commit (endedOf s r (.terminal (some s.header) memo) none F.noRoot r.cut.masking))
  | .splitEnd, .splitEnd successors =>
    some (.commit (endedOf s r (.splitEnd successors) none F.noRoot r.cut.masking))
  | _, _ => none

def successor (F : Fns) (current : Head) (next : Next) (t : Transition) (recovered : Outcome)
    (fetched : Option Nat) : Option Planned :=
  match current, recovered with
  | .hot g, .notRun => if t = .fence then some (.fence g) else none
  | .hot g, .fenced r => fencedSuccessor F g t next r fetched
  | .hot g, .noQuorum =>
    match t, next with
    | .declareLoss, .lost evidence durable succ =>
      match durable with
      | some cp =>
        fetched.map fun root =>
          .commit (BirthLoss.head F ⟨evidence, .lost succ⟩ (.checkpoint cp) (some root))
      | none => some (.findBirth g ⟨evidence, .lost succ⟩)
    | _, _ => none
  | .cold root basis cut, .notRun => coldSuccessor F root basis cut t next
  | _, _ => none

/-! ## Plan shape -/

theorem map_commit {α : Type} {o : Option α} {f : α → Head} {hd : Head}
    (h : o.map (fun a => Planned.commit (f a)) = some (.commit hd)) : ∃ a, o = some a ∧ f a = hd := by
  cases o with
  | none => simp at h
  | some a =>
    simp at h
    exact ⟨a, rfl, h⟩

theorem map_commit_only {α : Type} {o : Option α} {f : α → Head} {p : Planned}
    (h : o.map (fun a => Planned.commit (f a)) = some p) : ∃ hd, p = .commit hd := by
  cases o with
  | none => simp at h
  | some a =>
    simp at h
    subst h
    exact ⟨_, rfl⟩

theorem fenced_commit_settled {F : Fns} {s : Segment} {t : Transition} {next : Next} {r : Recovery}
    {fetched : Option Nat} {hd : Head} (h : fencedSuccessor F s t next r fetched = some (.commit hd)) :
    Settled hd := by
  unfold fencedSuccessor at h
  split at h
  · cases h
  · cases h
    exact True.intro
  · obtain ⟨_, _, e⟩ := map_commit h
    subst e
    exact True.intro
  · cases h
    exact True.intro
  · cases h
    exact True.intro
  · cases h

theorem cold_commit_settled {F : Fns} {root : Nat} {basis : RootBasis} {cut : Cut} {t : Transition}
    {next : Next} {hd : Head} (h : coldSuccessor F root basis cut t next = some (.commit hd)) :
    Settled hd := by
  unfold coldSuccessor at h
  split at h
  · cases h
  · obtain ⟨_, _, e⟩ := map_commit h
    subst e
    exact True.intro
  · cases h
    exact True.intro
  · cases h
    exact True.intro
  · cases h
    exact True.intro
  · cases h

/-- A committed plan is a complete settled head. -/
theorem commit_settled {F : Fns} {current : Head} {next : Next} {t : Transition} {recovered : Outcome}
    {fetched : Option Nat} {hd : Head}
    (h : successor F current next t recovered fetched = some (.commit hd)) : Settled hd := by
  unfold successor at h
  split at h
  · split at h <;> cases h
  · exact fenced_commit_settled h
  · split at h
    · split at h
      · obtain ⟨_, _, e⟩ := map_commit h
        subst e
        exact True.intro
      · cases h
    · cases h
  · exact cold_commit_settled h
  · cases h

/-- A fence is requested only for an unfenced Hot head, of its own segment. -/
theorem fence_only_unfenced_hot {F : Fns} {current : Head} {next : Next} {t : Transition}
    {recovered : Outcome} {fetched : Option Nat} {s : Segment}
    (h : successor F current next t recovered fetched = some (.fence s)) :
    current = .hot s ∧ t = .fence := by
  unfold successor at h
  split at h
  · split at h
    · cases h
      try subst_vars
      exact ⟨rfl, rfl⟩
    · cases h
  · unfold fencedSuccessor at h
    split at h
    all_goals first | cases h | obtain ⟨_, e⟩ := map_commit_only h; cases e
  · split at h
    · split at h
      · obtain ⟨_, e⟩ := map_commit_only h
        cases e
      · cases h
    · cases h
  · unfold coldSuccessor at h
    split at h
    all_goals first | cases h | obtain ⟨_, e⟩ := map_commit_only h; cases e
  · cases h

/-- A birth lookup is requested only for a Hot head declared lost without
quorum and without a durable checkpoint: the lookup starts at its own
segment, and the loss keeps the request's evidence. -/
theorem find_birth_only_uncheckpointed_loss {F : Fns} {current : Head} {next : Next}
    {t : Transition} {recovered : Outcome} {fetched : Option Nat} {s : Segment} {loss : BirthLoss}
    (h : successor F current next t recovered fetched = some (.findBirth s loss)) :
    current = .hot s ∧ t = .declareLoss ∧ ∃ succ, next = .lost loss.evidence none succ ∧
      loss.cause = .lost succ := by
  unfold successor at h
  split at h
  · split at h <;> cases h
  · unfold fencedSuccessor at h
    split at h
    all_goals first | cases h | obtain ⟨_, e⟩ := map_commit_only h; cases e
  · split at h
    · split at h
      · obtain ⟨_, e⟩ := map_commit_only h
        cases e
      · cases h
        try subst_vars
        exact ⟨rfl, rfl, _, rfl, rfl⟩
    · cases h
  · unfold coldSuccessor at h
    split at h
    all_goals first | cases h | obtain ⟨_, e⟩ := map_commit_only h; cases e
  · cases h

/-! ## Hot install -/

/-- A hot install inherits the recovered cut, certificate and seal. -/
theorem hot_install_inherits (F : Fns) (s : Segment) (base : Nat) (cp : Option Checkpoint)
    (r : Recovery) (fetched : Option Nat) :
    successor F (.hot s) (.hot cp) (.install base) (.fenced r) fetched =
      some (.install base (.segment s.id s.base r.cut.through s.members r.cut.chain r.«seal» r.cert cp)
        r.cut.masking) := rfl

/-! ## Park -/

/-- The parked head keeps the admitted cut, and its checkpoint seals the
recovered cut with the fence certificate. The masking fold stays at or below
the cut and at or above both the requested and the recovered masking. -/
abbrev ParkLaw (F : Fns) (s : Segment) (r : Recovery) (through root chain masking : Nat) (hd : Head) :
    Prop :=
  ∃ m cp, hd = .cold root (.checkpoint cp) ⟨through, chain, m⟩ ∧
    cp.db = s.db ∧ cp.through = r.cut.through ∧ cp.chain = r.cut.chain ∧
    cp.root = F.rootDigest root ∧ cp.masking = m ∧ cp.evidence = .sealed s.header r.cert ∧
    m ≤ through ∧ (r.cut.masking ≤ through → r.cut.masking ≤ m) ∧ (masking ≤ through → masking ≤ m)

theorem park_preserves_cut (F : Fns) (s : Segment) (r : Recovery) (through root chain masking : Nat)
    (fetched : Option Nat) :
    ∃ hd, successor F (.hot s) (.park root chain masking) (.park through) (.fenced r) fetched =
      some (.commit hd) ∧ ParkLaw F s r through root chain masking hd := by
  refine ⟨_, rfl, _, _, rfl, rfl, rfl, rfl, rfl, rfl, rfl, ?_, ?_, ?_⟩
  · omega
  · intro _
    omega
  · intro _
    omega

/-! ## Ends of a fenced Hot head -/

/-- An end of a fenced Hot head keeps the recovered cut, and its basis seals
that cut with the fence certificate. -/
abbrev FencedEndLaw (s : Segment) (r : Recovery) (cause : EndCause) (hd : Head) : Prop :=
  ∃ root digest m, hd = .ended r.cut.through root r.cut.chain
      (.checkpoint (Checkpoint.sealed s r.cut.through r.cut.chain digest m r.cert)) cause m ∧
    m ≤ r.cut.through ∧ r.cut.masking ≤ m

theorem moved_preserves_cut (F : Fns) (s : Segment) (r : Recovery) (dest : Nat) (cp : Checkpoint)
    (root : Nat) (wf : r.cut.masking ≤ r.cut.through) :
    ∃ hd, successor F (.hot s) (.moved dest (some cp)) .moved (.fenced r) (some root) =
      some (.commit hd) ∧ FencedEndLaw s r (.moved dest) hd ∧
      ∃ m, hd = endedOf s r (.moved dest) (some root) cp.root m := by
  refine ⟨_, rfl, ⟨_, _, _, rfl, ?_, ?_⟩, _, rfl⟩
  · omega
  · omega

theorem moved_needs_its_root (F : Fns) (s : Segment) (r : Recovery) (dest : Nat) (cp : Checkpoint) :
    successor F (.hot s) (.moved dest (some cp)) .moved (.fenced r) none = none := rfl

theorem terminal_preserves_cut (F : Fns) (s : Segment) (r : Recovery) (memo : Nat)
    (fetched : Option Nat) (wf : r.cut.masking ≤ r.cut.through) :
    ∃ hd, successor F (.hot s) (.terminal memo) .terminal (.fenced r) fetched = some (.commit hd) ∧
      FencedEndLaw s r (.terminal (some s.header) memo) hd :=
  ⟨_, rfl, _, _, _, rfl, wf, Nat.le_refl _⟩

theorem split_preserves_cut (F : Fns) (s : Segment) (r : Recovery) (successors : Nat)
    (fetched : Option Nat) (wf : r.cut.masking ≤ r.cut.through) :
    ∃ hd, successor F (.hot s) (.splitEnd successors) .splitEnd (.fenced r) fetched = some (.commit hd) ∧
      FencedEndLaw s r (.splitEnd successors) hd :=
  ⟨_, rfl, _, _, _, rfl, wf, Nat.le_refl _⟩

/-! ## Ends of a Cold head -/

/-- An end of a Cold head keeps its cut, root and basis, evidence included. -/
theorem cold_end_preserves (F : Fns) (root : Nat) (basis : RootBasis) (cut : Cut) (dest memo successors : Nat)
    (fetched : Option Nat) :
    successor F (.cold root basis cut) (.moved dest none) .moved .notRun fetched =
        some (.commit (.ended cut.through (some root) cut.chain basis (.moved dest) cut.masking)) ∧
      successor F (.cold root basis cut) (.terminal memo) .terminal .notRun fetched =
        some (.commit (.ended cut.through (some root) cut.chain basis (.terminal none memo) cut.masking)) ∧
      successor F (.cold root basis cut) (.splitEnd successors) .splitEnd .notRun fetched =
        some (.commit (.ended cut.through (some root) cut.chain basis (.splitEnd successors) cut.masking)) :=
  ⟨rfl, rfl, rfl⟩

/-! ## The End rules of `check_basis` -/

def EndCause.isLost : EndCause → Bool
  | .lost _ => true
  | _ => false

def RootBasis.isLost : RootBasis → Bool
  | .lost .. => true
  | _ => false

/-- `RootBasis::check`'s evidence rule for a `Lost` basis; `evOk` decides
whether loss evidence covers a lost quorum. -/
def evidenceOk (evOk : Nat → Bool) : RootBasis → Bool
  | .lost _ ev => evOk ev
  | _ => true

def lostRootOk (root : Option Nat) : RootBasis → Bool
  | .lost (.checkpoint _) _ => root.isSome
  | _ => true

/-- The End rules of `Head::check_basis` after eeb6b497: a Lost cause needs
a Lost basis (not conversely), a checkpoint-backed Lost basis needs its
root, and a Lost basis needs its evidence to verify. -/
def endRules (evOk : Nat → Bool) : Head → Bool
  | .ended _ root _ basis cause _ =>
    (!cause.isLost || basis.isLost) && lostRootOk root basis && evidenceOk evOk basis
  | _ => true

/-- The Cold rule for the same basis: its evidence verifies. -/
def coldRules (evOk : Nat → Bool) : Head → Bool
  | .cold _ basis _ => evidenceOk evOk basis
  | _ => true

/-- The three ends of a Cold Lost head keep the evidence and pass the End
rules. -/
theorem cold_lost_end_admitted (F : Fns) (evOk : Nat → Bool) (root : Nat) (durable : DurablePoint)
    (ev : Nat) (cut : Cut) (admitted : coldRules evOk (.cold root (.lost durable ev) cut) = true)
    (dest memo successors : Nat) (fetched : Option Nat) :
    (∀ hd, (successor F (.cold root (.lost durable ev) cut) (.moved dest none) .moved .notRun fetched =
        some (.commit hd) ∨
      successor F (.cold root (.lost durable ev) cut) (.terminal memo) .terminal .notRun fetched =
        some (.commit hd) ∨
      successor F (.cold root (.lost durable ev) cut) (.splitEnd successors) .splitEnd .notRun fetched =
        some (.commit hd)) →
      (∃ c, hd = .ended cut.through (some root) cut.chain (.lost durable ev) c cut.masking) ∧
        endRules evOk hd = true) := by
  have evTrue : evOk ev = true := admitted
  have rootOk : lostRootOk (some root) (.lost durable ev) = true := by
    cases durable <;> rfl
  intro hd planned
  rcases planned with h | h | h
  · have h' : some (Planned.commit
        (.ended cut.through (some root) cut.chain (.lost durable ev) (.moved dest) cut.masking)) =
        some (.commit hd) := h
    have same := Planned.commit.inj (Option.some.inj h')
    subst hd
    refine ⟨⟨.moved dest, rfl⟩, ?_⟩
    simp [endRules, EndCause.isLost, RootBasis.isLost, evidenceOk, evTrue, rootOk]
  · have h' : some (Planned.commit
        (.ended cut.through (some root) cut.chain (.lost durable ev) (.terminal none memo) cut.masking)) =
        some (.commit hd) := h
    have same := Planned.commit.inj (Option.some.inj h')
    subst hd
    refine ⟨⟨.terminal none memo, rfl⟩, ?_⟩
    simp [endRules, EndCause.isLost, RootBasis.isLost, evidenceOk, evTrue, rootOk]
  · have h' : some (Planned.commit
        (.ended cut.through (some root) cut.chain (.lost durable ev) (.splitEnd successors) cut.masking)) =
        some (.commit hd) := h
    have same := Planned.commit.inj (Option.some.inj h')
    subst hd
    refine ⟨⟨.splitEnd successors, rfl⟩, ?_⟩
    simp [endRules, EndCause.isLost, RootBasis.isLost, evidenceOk, evTrue, rootOk]

/-! ## Reroot -/

inductive PrevOf : RootBasis → Checkpoint → List Nat → Prop
  | checkpoint (cp : Checkpoint) : PrevOf (.checkpoint cp) cp []
  | reroot (prev : Checkpoint) (prior : List Nat) : PrevOf (.reroot prev prior) prev prior
  | lost (cp : Checkpoint) (evidence : Nat) : PrevOf (.lost (.checkpoint cp) evidence) cp []

/-- A reroot keeps the previous checkpoint and extends its chain by exactly
the new leaves. -/
theorem reroot_extends {F : Fns} {prevThrough prevChain : Nat} {prevBasis : RootBasis}
    {through chain : Nat} {leaves : List Nat} {b : RootBasis}
    (h : fold F prevThrough prevChain prevBasis through chain leaves = some b) :
    prevThrough < through ∧ leaves.length = through - prevThrough ∧
      F.foldLeaves prevChain leaves = chain ∧
      ∃ prev prior, b = .reroot prev (prior ++ leaves) ∧ PrevOf prevBasis prev prior := by
  unfold fold at h
  split at h
  · cases h
  · rename_i stale
    split at h
    · cases h
    · rename_i len
      split at h
      · cases h
      · rename_i folded
        refine ⟨by omega, by simpa using len, by simpa using folded, ?_⟩
        split at h
        · cases h
          try subst_vars
          exact ⟨_, [], rfl, .checkpoint _⟩
        · cases h
          try subst_vars
          exact ⟨_, _, rfl, .reroot _ _⟩
        · cases h
          try subst_vars
          exact ⟨_, [], rfl, .lost _ _⟩
        · cases h

theorem cold_reroot_commits {F : Fns} {root : Nat} {basis : RootBasis} {cut : Cut}
    {newRoot to folded : Nat} {leaves : List Nat} {masking : Nat} {hd : Head}
    (h : successor F (.cold root basis cut) (.reroot newRoot to folded leaves masking) .reroot .notRun none =
      some (.commit hd)) :
    ∃ b, fold F cut.through cut.chain basis to folded leaves = some b ∧
      hd = .cold newRoot b ⟨to, folded, min (max masking cut.masking) to⟩ := by
  have h' : (fold F cut.through cut.chain basis to folded leaves).map
      (fun b => Planned.commit (Head.cold newRoot b ⟨to, folded, min (max masking cut.masking) to⟩)) =
      some (.commit hd) := h
  obtain ⟨b, e, f⟩ := map_commit h'
  exact ⟨b, e, f.symm⟩

/-! ## Loss -/

theorem loss_with_checkpoint (F : Fns) (s : Segment) (ev succ : Nat) (cp : Checkpoint) (root : Nat) :
    successor F (.hot s) (.lost ev (some cp) succ) .declareLoss .noQuorum (some root) =
      some (.commit (.ended cp.through (some root) cp.chain (.lost (.checkpoint cp) ev) (.lost succ)
        cp.masking)) := rfl

theorem loss_with_checkpoint_needs_root (F : Fns) (s : Segment) (ev succ : Nat) (cp : Checkpoint) :
    successor F (.hot s) (.lost ev (some cp) succ) .declareLoss .noQuorum none = none := rfl

theorem loss_without_checkpoint_walks (F : Fns) (s : Segment) (ev succ : Nat) (fetched : Option Nat) :
    successor F (.hot s) (.lost ev none succ) .declareLoss .noQuorum fetched =
      some (.findBirth s ⟨ev, .lost succ⟩) := rfl

/-- A discovered checkpoint of the database that verifies settles on its
fetched root. -/
theorem finish_verified (F : Fns) (loss : BirthLoss) (db : Nat) (cp : Checkpoint)
    (verifyFetch : Checkpoint → Option Nat) (root : Nat) (same : cp.db = db)
    (fetched : verifyFetch cp = some root) :
    loss.finish F db (.checkpoint cp) verifyFetch =
      .ended cp.through (some root) cp.chain (.lost (.checkpoint cp) loss.evidence) loss.cause cp.masking := by
  simp [BirthLoss.finish, BirthLoss.head, same, fetched]

/-- Otherwise the birth basis applies: `Empty`. -/
theorem finish_unverified (F : Fns) (loss : BirthLoss) (db : Nat) (cp : Checkpoint)
    (verifyFetch : Checkpoint → Option Nat) (fails : cp.db ≠ db ∨ verifyFetch cp = none) :
    loss.finish F db (.checkpoint cp) verifyFetch =
      .ended 0 none F.emptyChain (.lost .empty loss.evidence) loss.cause 0 := by
  rcases fails with other | none_
  · simp [BirthLoss.finish, BirthLoss.head, other]
  · by_cases same : cp.db = db
    · simp [BirthLoss.finish, BirthLoss.head, same, none_]
    · simp [BirthLoss.finish, BirthLoss.head, same]

theorem finish_birth_basis (F : Fns) (loss : BirthLoss) (db : Nat) (parent : Checkpoint) (cap : Nat)
    (verifyFetch : Checkpoint → Option Nat) :
    loss.finish F db .empty verifyFetch =
        .ended 0 none F.emptyChain (.lost .empty loss.evidence) loss.cause 0 ∧
      loss.finish F db (.fork parent cap) verifyFetch =
        .ended cap none (F.forkChain parent cap) (.lost (.fork parent cap) loss.evidence) loss.cause
          (min parent.masking cap) :=
  ⟨rfl, rfl⟩

/-- Every walked loss is a Lost end with the request's evidence that passes
the root rule: a checkpoint-backed Lost head carries its root (the defect
42eb98ff fixed). -/
theorem finish_root_rule (F : Fns) (loss : BirthLoss) (db : Nat) (durable : DurablePoint)
    (verifyFetch : Checkpoint → Option Nat) :
    ∃ last root chain d m, loss.finish F db durable verifyFetch =
      .ended last root chain (.lost d loss.evidence) loss.cause m ∧
      lostRootOk root (.lost d loss.evidence) = true := by
  cases durable with
  | empty => exact ⟨_, _, _, _, _, rfl, rfl⟩
  | fork parent cap => exact ⟨_, _, _, _, _, rfl, rfl⟩
  | checkpoint cp =>
    cases hv : (if cp.db = db then verifyFetch cp else none) with
    | none =>
      have e : loss.finish F db (.checkpoint cp) verifyFetch = loss.head F .empty none := by
        simp only [BirthLoss.finish, hv]
      rw [e]
      exact ⟨_, _, _, _, _, rfl, rfl⟩
    | some root =>
      have e : loss.finish F db (.checkpoint cp) verifyFetch = loss.head F (.checkpoint cp) (some root) := by
        simp only [BirthLoss.finish, hv]
      rw [e]
      exact ⟨_, _, _, _, _, rfl, rfl⟩

/-- A loss's End passes the End rules whenever its evidence verifies. -/
theorem finish_end_rules (F : Fns) (evOk : Nat → Bool) (ev succ db : Nat) (durable : DurablePoint)
    (verifyFetch : Checkpoint → Option Nat) (verified : evOk ev = true) :
    endRules evOk (BirthLoss.finish F ⟨ev, .lost succ⟩ db durable verifyFetch) = true := by
  obtain ⟨last, root, chain, d, m, e, rootOk⟩ :=
    finish_root_rule F ⟨ev, .lost succ⟩ db durable verifyFetch
  have rootOk' : lostRootOk root (.lost d ev) = true := rootOk
  have e' : BirthLoss.finish F ⟨ev, .lost succ⟩ db durable verifyFetch =
      .ended last root chain (.lost d ev) (.lost succ) m := e
  rw [e']
  simp [endRules, EndCause.isLost, RootBasis.isLost, evidenceOk, verified, rootOk']

/-! ## The birth walk -/

inductive Lookup
  | found (p : DurablePoint)
  | fetch (id members : Nat)

def rootPoint : RootBasis → DurablePoint
  | .empty => .empty
  | .fork parent cap => .fork parent cap
  | .checkpoint cp => .checkpoint cp
  | .reroot cp _ => .checkpoint cp
  | .lost durable _ => durable

def step : Predecessor → Lookup
  | .empty => .found .empty
  | .checkpoint cp => .found (.checkpoint cp)
  | .root _ _ _ basis => .found (rootPoint basis)
  | .segment _ _ _ _ _ _ _ (some cp) => .found (.checkpoint cp)
  | .segment id _ _ members _ _ _ none => .fetch id members

/-- `birth_durable_point`: `fetch id members` is the older genesis's
predecessor, `none` when the fetch fails. -/
def walk (fetch : Nat → Nat → Option Predecessor) : Nat → Predecessor → DurablePoint
  | 0, _ => .empty
  | n + 1, q =>
    match step q with
    | .found p => p
    | .fetch id members =>
      match fetch id members with
      | some older => walk fetch n older
      | none => .empty

/-- The durable points a predecessor records. A segment without a handover
checkpoint records none: its volatile end is not durable. -/
inductive Records : Predecessor → DurablePoint → Prop
  | empty : Records .empty .empty
  | parked (cp : Checkpoint) : Records (.checkpoint cp) (.checkpoint cp)
  | root (digest through chain : Nat) (basis : RootBasis) :
      Records (.root digest through chain basis) (rootPoint basis)
  | handover (id base last members chain : Nat) («seal» : Option Nat) (fence : Nat) (cp : Checkpoint) :
      Records (.segment id base last members chain «seal» fence (some cp)) (.checkpoint cp)

inductive Walked (fetch : Nat → Nat → Option Predecessor) : Predecessor → Predecessor → Prop
  | here (q : Predecessor) : Walked fetch q q
  | older {q q'' q' : Predecessor} {id members : Nat} :
      step q = .fetch id members → fetch id members = some q'' → Walked fetch q'' q' → Walked fetch q q'

theorem unrecorded_volatile_end {id base last members chain : Nat} {«seal» : Option Nat} {fence : Nat}
    {p : DurablePoint} : ¬ Records (.segment id base last members chain «seal» fence none) p := by
  intro r
  cases r

theorem step_found_records {q : Predecessor} {p : DurablePoint} (h : step q = .found p) : Records q p := by
  cases q with
  | empty =>
    have h' : Lookup.found .empty = .found p := h
    cases h'
    exact .empty
  | checkpoint cp =>
    have h' : Lookup.found (.checkpoint cp) = .found p := h
    cases h'
    exact .parked cp
  | root digest through chain basis =>
    have h' : Lookup.found (rootPoint basis) = .found p := h
    cases h'
    exact .root digest through chain basis
  | segment id base last members chain «seal» fence cp =>
    cases cp with
    | none =>
      have h' : Lookup.fetch id members = .found p := h
      cases h'
    | some cp =>
      have h' : Lookup.found (.checkpoint cp) = .found p := h
      cases h'
      exact .handover id base last members chain «seal» fence cp

/-- The walk settles on `Empty` or on a point some walked predecessor
records: never a lost segment's volatile end. -/
theorem walk_durable (fetch : Nat → Nat → Option Predecessor) (n : Nat) :
    ∀ q, walk fetch n q = .empty ∨ ∃ q', Walked fetch q q' ∧ Records q' (walk fetch n q) := by
  induction n with
  | zero => intro q; exact Or.inl rfl
  | succ n ih =>
    intro q
    cases hs : step q with
    | found p =>
      have e : walk fetch (n + 1) q = p := by simp [walk, hs]
      rw [e]
      exact Or.inr ⟨q, .here q, step_found_records hs⟩
    | fetch id members =>
      cases hf : fetch id members with
      | none =>
        refine Or.inl ?_
        simp [walk, hs, hf]
      | some older =>
        have e : walk fetch (n + 1) q = walk fetch n older := by simp [walk, hs, hf]
        rw [e]
        rcases ih older with h | ⟨q', w, r⟩
        · exact Or.inl h
        · exact Or.inr ⟨q', .older hs hf w, r⟩

/-! ## The seal guard -/

/-- `seal_attempt`: `check_planned` (`Head::check_basis` with no fetch) runs
on the planned head before the CAS; a rejected head is refused. -/
def sealCommit (checkPlanned : Head → Bool) (planned : Head) : Option Head :=
  if checkPlanned planned then some planned else none

/-- A seal never commits a head that `check_basis` rejects. -/
theorem seal_never_commits_rejected {checkPlanned : Head → Bool} {planned committed : Head}
    (h : sealCommit checkPlanned planned = some committed) :
    committed = planned ∧ checkPlanned committed = true := by
  unfold sealCommit at h
  split at h
  · rename_i ok
    cases h
    exact ⟨rfl, ok⟩
  · cases h

/-! ## Mutation controls -/

section Controls

def F0 : Fns := ⟨fun r => r + 100, fun c l => c + l.length, fun _ cap => cap, 0, 0⟩
def s0 : Segment := ⟨1, 9, 0, 3, 77⟩
def r0 : Recovery := ⟨⟨10, 55, 8⟩, some 4, 42⟩

/-- Control: drop the certificate from a park. -/
def parkNoCert (F : Fns) (s : Segment) (r : Recovery) (through root chain masking : Nat) : Head :=
  .cold root (.checkpoint (Checkpoint.sealed s r.cut.through r.cut.chain (F.rootDigest root)
    (min (max masking r.cut.masking) through) 0)) ⟨through, chain, min (max masking r.cut.masking) through⟩

theorem control_park_drops_certificate :
    parkNoCert F0 s0 r0 10 5 55 2 =
      .cold 5 (.checkpoint ⟨9, 10, 55, 105, 8, .sealed 77 0⟩) ⟨10, 55, 8⟩ ∧
    Evidence.sealed 77 0 ≠ .sealed s0.header r0.cert := by
  decide

/-- Control: change the park's masking fold to the requested masking alone.
The recovered masking 8 is lost below the cut 10. -/
def parkRequestedMasking (masking through : Nat) : Nat := min masking through

theorem control_park_masking_fold :
    parkRequestedMasking 2 10 = 2 ∧ r0.cut.masking ≤ 10 ∧ ¬ (r0.cut.masking ≤ parkRequestedMasking 2 10) := by
  decide

/-- Control: use a lost segment's volatile end as its durable point. -/
def stepVolatile : Predecessor → Lookup
  | .segment _ _ last _ chain _ _ none => .found (.checkpoint ⟨0, last, chain, 0, 0, .committed 0⟩)
  | q => step q

def lostSegment : Predecessor := .segment 1 0 12 3 66 none 42 none

theorem control_volatile_end :
    stepVolatile lostSegment = .found (.checkpoint ⟨0, 12, 66, 0, 0, .committed 0⟩) ∧
      ¬ Records lostSegment (.checkpoint ⟨0, 12, 66, 0, 0, .committed 0⟩) :=
  ⟨rfl, unrecorded_volatile_end⟩

/-- Control (End over a Cold Lost basis): an end that drops the loss
evidence. Its basis differs from the Cold head's and fails the End rules,
against `cold_lost_end_admitted`. -/
def endDropsEvidence (root : Nat) (durable : DurablePoint) (cut : Cut) (memo : Nat) : Head :=
  .ended cut.through (some root) cut.chain (.lost durable 0) (.terminal none memo) cut.masking

def evOk0 : Nat → Bool := fun ev => ev != 0

theorem control_end_drops_evidence :
    coldRules evOk0 (.cold 5 (.lost .empty 9) ⟨0, 0, 0⟩) = true ∧
      endRules evOk0 (endDropsEvidence 5 .empty ⟨0, 0, 0⟩ 3) = false ∧
      endDropsEvidence 5 .empty ⟨0, 0, 0⟩ 3 ≠
        .ended 0 (some 5) 0 (.lost .empty 9) (.terminal none 3) 0 := by
  decide

/-- Control (42eb98ff): settle a discovered checkpoint without its root. -/
def finishWithoutRoot (F : Fns) (loss : BirthLoss) (cp : Checkpoint) : Head :=
  loss.head F (.checkpoint cp) none

theorem control_finish_without_root :
    lostRootOk none (.lost (.checkpoint ⟨9, 10, 55, 105, 8, .committed 1⟩) 3) = false ∧
      finishWithoutRoot F0 ⟨3, .lost 0⟩ ⟨9, 10, 55, 105, 8, .committed 1⟩ =
        .ended 10 none 55 (.lost (.checkpoint ⟨9, 10, 55, 105, 8, .committed 1⟩) 3) (.lost 0) 8 := by
  decide

end Controls

end Logkeeper.SealPlan
