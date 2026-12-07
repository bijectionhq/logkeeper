namespace Logkeeper.Feed.SourceDrain

/-! LKVIEW-DRAIN: completed source drain.

A projection of `Committer::drain_cut` in `keeper/src/store/commit.rs`, of
`drain_routes` in `server/src/forwarding.rs`, and of
`PoolView::{finish_drain,renew}` in `server/src/membership.rs`.

The committer admits an append only into a live segment and opens no new
segment while draining. `forward(owner, cut)` reports `WatermarkDelivered`
only after the owner acknowledged the cut together with the predecessor
markers it requires; `deliver owner` is that outcome. -/

/-! ## The final cut -/

structure Committer where
  draining : Bool
  live : Nat
  high : Nat

inductive Op where
  | openSegment
  | append
  | closeSegment

/-- The admission decisions of the committer. -/
def decideOp (c : Committer) : Op → Committer
  | .openSegment => if c.draining then c else { c with live := c.live + 1 }
  | .append => if 0 < c.live then { c with high := c.high + 1 } else c
  | .closeSegment => { c with live := c.live - 1 }

def run (c : Committer) : List Op → Committer
  | [] => c
  | op :: ops => run (decideOp c op) ops

/-- `drain_cut`: only once admission ends and no live segment remains. -/
def drainCut (c : Committer) : Option Nat :=
  if c.draining = true ∧ c.live = 0 then some c.high else none

theorem drainCut_some {c : Committer} {cut : Nat} (h : drainCut c = some cut) :
    c.draining = true ∧ c.live = 0 ∧ c.high = cut := by
  unfold drainCut at h
  by_cases ready : c.draining = true ∧ c.live = 0
  · rewrite [if_pos ready] at h
    exact ⟨ready.1, ready.2, Option.some.inj h⟩
  · rewrite [if_neg ready] at h
    cases h

theorem apply_closed {c : Committer} (draining : c.draining = true) (empty : c.live = 0) (op : Op) :
    (decideOp c op).draining = true ∧ (decideOp c op).live = 0 ∧ (decideOp c op).high = c.high := by
  cases op with
  | openSegment =>
    show (if c.draining then c else { c with live := c.live + 1 }).draining = true ∧
      (if c.draining then c else { c with live := c.live + 1 }).live = 0 ∧
      (if c.draining then c else { c with live := c.live + 1 }).high = c.high
    rewrite [if_pos draining]
    exact ⟨draining, empty, rfl⟩
  | append =>
    have noLive : ¬ 0 < c.live := by rewrite [empty]; exact Nat.lt_irrefl 0
    show (if 0 < c.live then { c with high := c.high + 1 } else c).draining = true ∧
      (if 0 < c.live then { c with high := c.high + 1 } else c).live = 0 ∧
      (if 0 < c.live then { c with high := c.high + 1 } else c).high = c.high
    rewrite [if_neg noLive]
    exact ⟨draining, empty, rfl⟩
  | closeSegment =>
    show c.draining = true ∧ c.live - 1 = 0 ∧ c.high = c.high
    rewrite [empty]
    exact ⟨draining, rfl, rfl⟩

theorem run_closed : ∀ (ops : List Op) (c : Committer), c.draining = true → c.live = 0 →
    (run c ops).high = c.high
  | [], _, _, _ => rfl
  | op :: ops, c, draining, empty => by
    obtain ⟨d', e', h'⟩ := apply_closed draining empty op
    show (run (decideOp c op) ops).high = c.high
    exact (run_closed ops (decideOp c op) d' e').trans h'

/-- The drain cut is final: once sampled, no later admission decision can
number another advance past it. -/
theorem drain_cut_is_final {c : Committer} {cut : Nat} (sampled : drainCut c = some cut) (ops : List Op) :
    (run c ops).high = cut := by
  obtain ⟨draining, empty, high⟩ := drainCut_some sampled
  exact (run_closed ops c draining empty).trans high

/-! ## Every ranked owner acknowledges the cut -/

/-- The `join_next` loop of `drain_routes`: `done` is sent only when every
spawned task returned `true`; a failed or cancelled task ends the drain. -/
def settle : List Bool → Bool
  | [] => true
  | true :: rest => settle rest
  | false :: _ => false

theorem settle_all : ∀ {rs : List Bool}, settle rs = true → ∀ r ∈ rs, r = true := by
  intro rs
  induction rs with
  | nil => intro _ r mem; simp at mem
  | cons a rest ih =>
    intro h r mem
    cases a with
    | false => cases h
    | true =>
      rcases List.mem_cons.mp mem with same | inner
      · exact same
      · exact ih h r inner

/-- One drain attempt, bound to the view epoch whose routes it drives:
one task per ranked owner, finishing in `order`. -/
structure Drain where
  epoch : Nat
  owners : List Nat
  order : List Nat
  deliver : Nat → Bool

def Drain.done (d : Drain) : Bool := settle (d.order.map d.deliver)

theorem done_covers_owners {d : Drain} (spawned : ∀ o ∈ d.owners, o ∈ d.order) (done : d.done = true) :
    ∀ o ∈ d.owners, d.deliver o = true :=
  fun o mem => settle_all done (d.deliver o) (List.mem_map.mpr ⟨o, spawned o mem, rfl⟩)

/-- `finish_drain` signs the drain fence only for a completion of the
drain started at the current, published epoch while still draining. -/
def signsFence (published base : Nat) (draining : Bool) : Option Drain → Bool
  | some d => decide (published = base) && draining && decide (d.epoch = base) && d.done
  | none => false

/-- The drain fence is signed only after every ranked owner of the current
view acknowledged the final cut. -/
theorem fence_after_every_owner {published base : Nat} {draining : Bool} {d : Drain}
    (spawned : ∀ o ∈ d.owners, o ∈ d.order) (signed : signsFence published base draining (some d) = true) :
    published = base ∧ d.epoch = base ∧ ∀ o ∈ d.owners, d.deliver o = true := by
  have parts : (decide (published = base) && draining && decide (d.epoch = base) && d.done) = true := signed
  simp only [Bool.and_eq_true, decide_eq_true_eq] at parts
  obtain ⟨⟨⟨atBase, _⟩, sameView⟩, done⟩ := parts
  exact ⟨atBase, sameView, done_covers_owners spawned done⟩

/-! ## Membership turns -/

inductive Action where
  | renew
  | proposeRemoval
  | join
  | idle
  deriving DecidableEq, Repr

/-- The decision of `PoolView::renew` after a caught-up refresh: a member
renews, and a renewal lost to a signed fence proposes its removal; a
non-member joins unless it is a drained, empty keeper. -/
def renewTurn (inView fenced draining : Bool) (live : Nat) : Action :=
  if inView = true then (if fenced = true then .proposeRemoval else .renew)
  else if draining = true ∧ live = 0 then .idle else .join

/-- Losing the publication of a removal retries from the signed fence: each
later turn that still sees the member proposes the removal again. -/
theorem lost_removal_retries_from_fence (draining : Bool) (live : Nat) :
    renewTurn true true draining live = .proposeRemoval := rfl

/-- A draining keeper with no live segment never rejoins itself. -/
theorem drained_keeper_never_rejoins (fenced : Bool) :
    renewTurn false fenced true 0 = .idle := rfl

/-! ## Mutation controls -/

section Controls

/-- Fence while the keeper still accepts an append: sample without the
live-segment check. -/
def drainCutEarly (c : Committer) : Option Nat :=
  if c.draining = true then some c.high else none

/-- Complete with one ranked owner missing: count the first task only. -/
def settleFirst : List Bool → Bool
  | [] => true
  | r :: _ => r

/-- Use a completion from a different view. -/
def signsAnyView (draining : Bool) : Option Drain → Bool
  | some d => draining && d.done
  | none => false

/-- Rejoin an empty drained keeper. -/
def renewTurnRejoining (inView fenced : Bool) : Action :=
  if inView = true then (if fenced = true then .proposeRemoval else .renew) else .join

def busy : Committer := ⟨true, 1, 4⟩
def drained : Committer := ⟨true, 0, 4⟩

theorem control_drain :
    -- an early cut is overtaken by an append into the live segment
    (drainCutEarly busy = some 4 ∧ (run busy [.append]).high = 5 ∧ drainCut busy = none ∧
      drainCut drained = some 4) ∧
    -- one owner missing still completes under the mutant
    (settleFirst [true, false] = true ∧ settle [true, false] = false) ∧
    -- a completion from view 3 fences at view 4
    (signsAnyView true (some ⟨3, [1], [1], fun _ => true⟩) = true ∧
      signsFence 4 4 true (some ⟨3, [1], [1], fun _ => true⟩) = false) ∧
    -- a drained empty keeper rejoins under the mutant
    (renewTurnRejoining false false = .join ∧ renewTurn false false true 0 = .idle) := by
  decide

end Controls

end Logkeeper.Feed.SourceDrain
