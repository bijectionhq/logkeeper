import Logkeeper.Keeper.GroupCommit

/-!
AUDIT3-S13: `keeper/src/store/commit.rs` (`Committer::decide`, `flush`,
`latch_failure`, `run`).

The queue mutex guards the decision state. `flush` swaps the pending buffer
out and records its ticket frontier `queue.latest` before it drops the mutex,
so decisions keep landing in the next buffer while the detached group writes
and syncs. After the sync the worker applies the group to `Published`, then
retakes the mutex, sets `durable` to the recorded frontier and releases the
slot tickets the group covers. A decision replies once its slot's ticket is
durable. A failed write or sync latches under the mutex before `flush`
returns, and `run` joins the checkpoint worker only afterwards.

`published` counts tickets applied to `Published`; the group application is
one step here (its per-change interleaving is `Logkeeper.Keeper.Publication`).
`log` records every decided `(slot, ticket)` as ghost state.
-/

namespace Logkeeper.Keeper.DoubleBuffer

open Logkeeper.Keeper.GroupCommit (pushTicket afterRelease waitForTicket TicketResult)

structure Queue where
  latest : Nat
  durable : Nat
  frontier : Option Nat
  ids : Nat → Nat
  failed : Bool
  published : Nat
  log : List (Nat × Nat)

def Queue.initial : Queue := ⟨0, 0, none, fun _ => 0, false, 0, []⟩

/-- `decide` holds the mutex and refuses after a failure. `detach` is the
swap. `syncOk` covers write, sync, publication and the release. `syncFails`
is `latch_failure` from `flush`, still before it returns. -/
inductive Step : Queue → Queue → Prop
  | decide (q : Queue) (slot : Nat) (open_ : q.failed = false) :
      Step q { q with latest := q.latest + 1, ids := pushTicket q.ids slot (q.latest + 1),
                      log := (slot, q.latest + 1) :: q.log }
  | detach (q : Queue) (idle : q.frontier = none) (open_ : q.failed = false) (nonempty : q.durable < q.latest) :
      Step q { q with frontier := some q.latest }
  | syncOk (q : Queue) (t : Nat) (staged : q.frontier = some t) (open_ : q.failed = false) :
      Step q { q with durable := t, published := t, frontier := none, ids := afterRelease q.ids t }
  | syncFails (q : Queue) (t : Nat) (staged : q.frontier = some t) :
      Step q { q with failed := true }

inductive Reach : Queue → Prop
  | initial : Reach Queue.initial
  | step {q q' : Queue} (reach : Reach q) (step : Step q q') : Reach q'

structure Inv (q : Queue) : Prop where
  durable_le : q.durable ≤ q.latest
  published_eq : q.published = q.durable
  frontier_ok : ∀ t, q.frontier = some t → q.durable < t ∧ t ≤ q.latest
  ids_le : ∀ slot, q.ids slot ≤ q.latest
  /-- Every decided ticket is durable or covered by its slot's pending ticket. -/
  covers : ∀ slot tk, (slot, tk) ∈ q.log → tk ≤ q.durable ∨ tk ≤ q.ids slot
  log_le : ∀ slot tk, (slot, tk) ∈ q.log → tk ≤ q.latest

theorem initial_inv : Inv Queue.initial where
  durable_le := Nat.le_refl _
  published_eq := rfl
  frontier_ok := fun t h => by simp [Queue.initial] at h
  ids_le := fun _ => Nat.le_refl _
  covers := fun _ _ h => by simp [Queue.initial] at h
  log_le := fun _ _ h => by simp [Queue.initial] at h

theorem step_inv {q q' : Queue} (inv : Inv q) (step : Step q q') : Inv q' := by
  cases step with
  | decide q slot open_ =>
    constructor
    · exact Nat.le_succ_of_le inv.durable_le
    · exact inv.published_eq
    · intro t h
      have := inv.frontier_ok t h
      exact ⟨this.1, Nat.le_succ_of_le this.2⟩
    · intro s
      simp only [pushTicket]
      split
      · exact Nat.le_refl _
      · exact Nat.le_succ_of_le (inv.ids_le s)
    · intro s tk mem
      simp only [List.mem_cons, Prod.mk.injEq] at mem
      rcases mem with ⟨rfl, rfl⟩ | old
      · right
        simp [pushTicket]
      · rcases inv.covers s tk old with done | pending
        · exact Or.inl done
        · right
          simp only [pushTicket]
          split
          · exact Nat.le_succ_of_le (Nat.le_trans pending (inv.ids_le _))
          · exact pending
    · intro s tk mem
      simp only [List.mem_cons, Prod.mk.injEq] at mem
      rcases mem with ⟨rfl, rfl⟩ | old
      · exact Nat.le_refl _
      · exact Nat.le_succ_of_le (inv.log_le s tk old)
  | detach q idle open_ nonempty =>
    constructor
    · exact inv.durable_le
    · exact inv.published_eq
    · intro t h
      cases h
      exact ⟨nonempty, Nat.le_refl _⟩
    · exact inv.ids_le
    · exact inv.covers
    · exact inv.log_le
  | syncOk q t staged open_ =>
    have bounds := inv.frontier_ok t staged
    constructor
    · exact bounds.2
    · rfl
    · intro t' h
      cases h
    · intro s
      simp only [afterRelease]
      split
      · exact Nat.zero_le _
      · exact inv.ids_le s
    · intro s tk mem
      rcases inv.covers s tk mem with done | pending
      · exact Or.inl (Nat.le_trans done (Nat.le_of_lt bounds.1))
      · by_cases synced : tk ≤ t
        · exact Or.inl synced
        · right
          have later : t < q.ids s := Nat.lt_of_lt_of_le (Nat.gt_of_not_le synced) pending
          show tk ≤ afterRelease q.ids t s
          rw [GroupCommit.releasing_group_preserves_newer_tickets q.ids t s later]
          exact pending
    · exact inv.log_le
  | syncFails q t staged =>
    constructor
    · exact inv.durable_le
    · exact inv.published_eq
    · exact inv.frontier_ok
    · exact inv.ids_le
    · exact inv.covers
    · exact inv.log_le

theorem reach_inv {q : Queue} (reach : Reach q) : Inv q := by
  induction reach with
  | initial => exact initial_inv
  | step _ step ih => exact step_inv ih step

/-! ## The guarantees -/

/-- The next buffer decides while the detached group syncs: a decision does
not move the recorded frontier, the durable ticket or publication. -/
theorem decide_during_sync {q : Queue} {t : Nat} (staged : q.frontier = some t) (open_ : q.failed = false)
    (slot : Nat) :
    ∃ q', Step q q' ∧ q'.frontier = some t ∧ q'.durable = q.durable ∧ q'.published = q.published :=
  ⟨_, Step.decide q slot open_, staged, rfl, rfl⟩

/-- A sync acknowledges exactly the frontier recorded at the swap: every
ticket decided into the next buffer is still pending. -/
theorem sync_acknowledges_recorded_frontier {q : Queue} {t : Nat}
    (staged : q.frontier = some t) (open_ : q.failed = false) :
    ∃ q', Step q q' ∧ q'.durable = t ∧ q'.published = t ∧
      ∀ slot, q'.ids slot = 0 ∨ t < q'.ids slot := by
  refine ⟨_, Step.syncOk q t staged open_, rfl, rfl, ?_⟩
  intro slot
  show afterRelease q.ids t slot = 0 ∨ t < afterRelease q.ids t slot
  by_cases released : q.ids slot ≤ t
  · left
    show (if q.ids slot ≤ t then 0 else q.ids slot) = 0
    rw [if_pos released]
  · right
    show t < (if q.ids slot ≤ t then 0 else q.ids slot)
    rw [if_neg released]
    exact Nat.gt_of_not_le released

/-- A reply for a slot covers every change any decision decided on it, in
either buffer: each is durable and published. -/
theorem reply_covers_both_buffers {q : Queue} (reach : Reach q) {slot : Nat}
    (replied : waitForTicket q.durable (q.ids slot) q.failed = .reply) :
    ∀ tk, (slot, tk) ∈ q.log → tk ≤ q.durable ∧ tk ≤ q.published := by
  have inv := reach_inv reach
  have ready : q.ids slot ≤ q.durable := by
    unfold waitForTicket at replied
    split at replied
    · assumption
    · split at replied <;> cases replied
  intro tk mem
  have synced : tk ≤ q.durable := by
    rcases inv.covers slot tk mem with done | pending
    · exact done
    · exact Nat.le_trans pending ready
  refine ⟨synced, ?_⟩
  rw [inv.published_eq]
  exact synced

/-- After the latch, decisions are refused and every outstanding ticket
refuses instead of waiting. -/
theorem latched_failure_refuses {q : Queue} (failed : q.failed = true) {slot : Nat}
    (outstanding : q.durable < q.ids slot) :
    (∀ q', Step q q' → q'.latest = q.latest) ∧
      waitForTicket q.durable (q.ids slot) q.failed = .refuseFailure := by
  refine ⟨?_, ?_⟩
  · intro q' step
    cases step with
    | decide _ _ open_ => rw [failed] at open_; cases open_
    | detach _ _ _ _ => rfl
    | syncOk _ _ _ _ => rfl
    | syncFails _ _ _ => rfl
  · rw [failed]
    exact GroupCommit.error_releases_waiters_with_failure _ _ outstanding

/-- The worker's error path: `flush` latches, returns, and only then does
`run` join the checkpoint worker. -/
inductive Event where
  | syncFailed | latch | cleanup
  deriving DecidableEq

def errorPath : List Event := [.syncFailed, .latch, .cleanup]

theorem latch_precedes_cleanup : errorPath.idxOf .latch < errorPath.idxOf .cleanup := by decide

/-! ## Controls -/

/-- Mutation: decisions wait for the mutex the sync holds. -/
def decideHeld (q : Queue) : Bool := q.failed == false && q.frontier == none

/-- Mutation: the sync acknowledges the newest ticket, not the recorded one. -/
def ackLatest (q : Queue) : Queue := { q with durable := q.latest, frontier := none }

/-- Mutation: the latch waits for checkpoint cleanup. -/
def deferredPath : List Event := [.syncFailed, .cleanup, .latch]

/-- One decision on slot 1, its swap, then a decision on slot 2 into the
next buffer. -/
def twoBuffers : Queue :=
  ⟨2, 0, some 1, fun s => if s = 1 then 1 else if s = 2 then 2 else 0, false, 0, [(2, 2), (1, 1)]⟩

theorem double_buffer_controls :
    decideHeld twoBuffers = false ∧
    waitForTicket (ackLatest twoBuffers).durable (twoBuffers.ids 2) false = .reply ∧
    waitForTicket 1 (twoBuffers.ids 2) false = .wait ∧
    deferredPath.idxOf .cleanup < deferredPath.idxOf .latch := by
  refine ⟨rfl, ?_, ?_, by decide⟩
  · decide
  · decide

end Logkeeper.Keeper.DoubleBuffer
