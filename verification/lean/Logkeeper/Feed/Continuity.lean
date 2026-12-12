import Logkeeper.Ideal.System

namespace Logkeeper.Feed

open Logkeeper.Ideal

structure Scope where
  cell : Nat
  pool : Nat

structure Database where
  scope : Scope
  id : Nat

/-- Feed keys are represented by their order; the canonical encoding and
segment hash are parameters of the boundary proof. -/
structure Genesis (W : Type) where
  db : Database
  feedKey : Nat
  base : Nat
  writerKey : W
  members : List Nat

structure Advance (D W : Type) where
  seq : Nat
  segment : Nat
  db : Database
  feedKey : Nat
  genesis : Genesis W
  «seal» : BatchSeal D
  signature : W × (String × (Nat × BatchSeal D))

structure Interval where
  start : Nat
  stop : Option Nat

def Interval.Contains (i : Interval) (key : Nat) : Prop :=
  i.start ≤ key ∧ match i.stop with
  | none => True
  | some stop => key < stop

/-- The scope, key, member, span and chain-base checks of `SealAdvance::verifies`. -/
def Advance.HeaderChecks (a : Advance D W) (keeper : Nat) (scope : Scope)
    (reserved : Nat → Prop) (wellFormed : Genesis W → Prop) (chainBase : Nat → D) : Prop :=
  a.db = a.genesis.db ∧ a.feedKey = a.genesis.feedKey ∧ a.db.scope = scope ∧
    ¬ reserved scope.pool ∧ keeper ∈ a.genesis.members ∧ wellFormed a.genesis ∧
    a.«seal».SpanValid a.genesis.base ∧
    (a.«seal».previousLast = a.genesis.base - 1 → a.«seal».previous = chainBase a.segment)

def Advance.Verifies (a : Advance D W) (keeper : Nat) (scope : Scope)
    (reserved : Nat → Prop) (wellFormed : Genesis W → Prop)
    (segmentId : Genesis W → Nat) (chainBase : Nat → D) : Prop :=
  a.HeaderChecks keeper scope reserved wellFormed chainBase ∧
    segmentId a.genesis = a.segment ∧
    a.signature = a.«seal».signedPayload a.genesis.writerKey (segmentId a.genesis)

/-- The entry loop of `page_verifies`, after the page shape and cursor checks.
Keeper sequence order is independent of the database's record positions. -/
def PageChecks (keeper : Nat) (scope : Scope) (range : Interval) (reserved : Nat → Prop)
    (wellFormed : Genesis W → Prop) (segmentId : Genesis W → Nat) (chainBase : Nat → D) :
    Nat → List (Advance D W) → Prop
  | _, [] => True
  | after, a :: rest => after < a.seq ∧ range.Contains a.feedKey ∧
      a.Verifies keeper scope reserved wellFormed segmentId chainBase ∧
      PageChecks keeper scope range reserved wellFormed segmentId chainBase a.seq rest

theorem returned_entry_binds_scope_interval_and_genesis {keeper : Nat} {scope : Scope} {range : Interval}
    {reserved : Nat → Prop} {wellFormed : Genesis W → Prop}
    {segmentId : Genesis W → Nat} {chainBase : Nat → D} {after : Nat}
    {entries : List (Advance D W)} (valid : PageChecks keeper scope range reserved wellFormed
      segmentId chainBase after entries) {a : Advance D W} (member : a ∈ entries) :
    a.db.scope = scope ∧ range.Contains a.genesis.feedKey ∧ a.segment = segmentId a.genesis ∧
      a.signature = a.«seal».signedPayload a.genesis.writerKey a.segment := by
  induction entries generalizing after with
  | nil => simp at member
  | cons first rest ih =>
    obtain ⟨_, within, ⟨header, segment, signature⟩, tail⟩ := valid
    rcases List.mem_cons.mp member with same | later
    · subst a
      have key := header.2.1
      exact ⟨header.2.2.1, by simpa only [key] using within, segment.symm,
        by simpa only [segment] using signature⟩
    · exact ih tail later

def Advance.LinksOnto (next prior : Advance D W) : Prop :=
  next.segment = prior.segment ∧ next.db = prior.db ∧
    ((next.«seal».previousLast = prior.«seal».last ∧ prior.«seal».last < next.«seal».last ∧
        next.«seal».previous = prior.«seal».chain) ∨
      (next.«seal».last = prior.«seal».last ∧ next.«seal».previousLast = prior.«seal».previousLast ∧
        next.«seal».previous = prior.«seal».previous ∧ next.«seal».chain = prior.«seal».chain ∧
        next.«seal».plainRoot = prior.«seal».plainRoot ∧
        prior.«seal».commit < next.«seal».commit))

theorem linked_advance_preserves_cut {next prior : Advance D W} (h : next.LinksOnto prior) :
    (next.«seal».previousLast = prior.«seal».last ∧ next.«seal».previous = prior.«seal».chain) ∨
    (next.«seal».previousLast = prior.«seal».previousLast ∧ next.«seal».last = prior.«seal».last ∧
      next.«seal».previous = prior.«seal».previous ∧ next.«seal».chain = prior.«seal».chain ∧
      next.«seal».plainRoot = prior.«seal».plainRoot ∧
      prior.«seal».commit < next.«seal».commit) := by
  rcases h.2.2 with ⟨pos, _, digest⟩ | ⟨last, start, previous, chain, root, commit⟩
  · exact Or.inl ⟨pos, digest⟩
  · exact Or.inr ⟨start, last, previous, chain, root, commit⟩

private def scope : Scope := ⟨0, 1⟩
private def db : Database := ⟨scope, 1⟩
private def genesis : Genesis Nat := ⟨db, 4, 1, 7, [1]⟩
private def segmentId (_ : Genesis Nat) : Nat := 9
private def chainBase (_ : Nat) : Nat := 0
private def reserved (_ : Nat) : Prop := False
private def wellFormed (_ : Genesis Nat) : Prop := True

private def advance (seq segment signer : Nat) («seal» : BatchSeal Nat) : Advance Nat Nat :=
  ⟨seq, segment, db, genesis.feedKey, genesis, «seal», «seal».signedPayload signer 9⟩

private def first : BatchSeal Nat := ⟨1, 0, 0, 4, 0, 1⟩

/-- Negative control for the genesis ID check: every remaining guard passes. -/
theorem wrong_genesis_id_control :
    let a := advance 1 10 7 first
    a.HeaderChecks 1 scope reserved wellFormed chainBase ∧
    a.signature = a.«seal».signedPayload a.genesis.writerKey (segmentId a.genesis) ∧
    ¬ a.Verifies 1 scope reserved wellFormed segmentId chainBase := by
  simp [Advance.HeaderChecks, Advance.Verifies, advance, db, genesis, segmentId, chainBase,
    reserved, wellFormed, first, BatchSeal.SpanValid]

/-- Negative control for verification under the genesis signing key. -/
theorem wrong_signer_control :
    let a := advance 1 9 8 first
    a.HeaderChecks 1 scope reserved wellFormed chainBase ∧ segmentId a.genesis = a.segment ∧
    ¬ a.Verifies 1 scope reserved wellFormed segmentId chainBase := by
  refine ⟨?_, rfl, ?_⟩
  · simp [Advance.HeaderChecks, advance, db, genesis, chainBase, reserved, wellFormed,
      first, BatchSeal.SpanValid]
  · intro h
    have key : (8 : Nat) = 7 := congrArg Prod.fst h.2.2
    omega

/-- Negative control for comparing only the predecessor position. Both entries
are signed under the genesis key and arrive in order, but their chains disagree. -/
theorem ordered_signatures_do_not_supply_continuity :
    let a := advance 1 9 7 first
    let b := advance 2 9 7 ⟨2, 1, 5, 6, 0, 2⟩
    PageChecks 1 scope ⟨0, none⟩ reserved wellFormed segmentId chainBase 0 [a, b] ∧
      b.«seal».previousLast = a.«seal».last ∧ ¬ b.LinksOnto a := by
  simp [PageChecks, Interval.Contains, Advance.Verifies, Advance.HeaderChecks, Advance.LinksOnto,
    advance, db, genesis, segmentId, chainBase, reserved, wellFormed, first, BatchSeal.SpanValid]

end Logkeeper.Feed
