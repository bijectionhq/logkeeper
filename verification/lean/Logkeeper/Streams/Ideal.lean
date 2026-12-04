import Logkeeper.Ideal.System

/-!
# Projection of interleaved IDEAL database steps

An entry records the effect of one abstract step and the database it belongs to.
A physical keeper has the same `K` identity in each database. Its local steps can
interleave with other keeper and client steps. A restart affecting several databases
contributes a tagged step for each affected database.

Recovery in this model selects a prefix of the interleaving. The correspondence
from decoded keeper WAL frames and synced replies to these abstract steps is a
separate obligation.
-/

namespace Logkeeper.Streams

open Ideal

set_option warningAsError true

abbrev State (Db K W R X : Type) := Db → Sys K W R X

structure Entry (Db K W R X : Type) where
  database : Db
  after : Sys K W R X

variable {Db K W R X D : Type} [DecidableEq Db]

def Entry.apply (entry : Entry Db K W R X) (state : State Db K W R X) : State Db K W R X :=
  upd state entry.database entry.after

@[simp] theorem Entry.apply_same (entry : Entry Db K W R X) (state : State Db K W R X) :
    entry.apply state entry.database = entry.after := by
  simp [Entry.apply]

theorem Entry.apply_other (entry : Entry Db K W R X) (state : State Db K W R X)
    (database : Db) (other : database ≠ entry.database) :
    entry.apply state database = state database := by
  simp [Entry.apply, upd, other]

def replay (state : State Db K W R X) : List (Entry Db K W R X) → State Db K W R X
  | [] => state
  | entry :: rest => replay (entry.apply state) rest

def projectTrace (database : Db) (entries : List (Entry Db K W R X)) : List (Sys K W R X) :=
  entries.filterMap fun entry => if entry.database = database then some entry.after else none

theorem independent (database : Db) (state : State Db K W R X) (entries : List (Entry Db K W R X))
    (other : ∀ entry ∈ entries, database ≠ entry.database) :
    replay state entries database = state database := by
  induction entries generalizing state with
  | nil => rfl
  | cons entry rest ih =>
      calc
        replay state (entry :: rest) database = entry.apply state database :=
          ih (entry.apply state) (fun e he => other e (List.mem_cons_of_mem _ he))
        _ = state database := entry.apply_other state database (other entry (List.mem_cons_self))

variable [DecidableEq K]

/-- The listed key is selected from one database's prefix and the deletion changes no other
database's keys. -/
theorem listed_cleanup_other_database {H : D → R → D} {d0 : D}
    (state : State Db K W R X) {database other : Db} (hne : other ≠ database)
    {T wonAt expected : Nat} (walk : ListedWalk (state database) wonAt)
    (hdel : walk.Deletable T expected) :
    ∃ entry : Entry Db K W R X, entry.database = database ∧
      Step H d0 (state database) entry.after ∧
      (entry.apply state other).keys = (state other).keys := by
  let entry : Entry Db K W R X := ⟨database, (state database).discardOrphan T⟩
  exact ⟨entry, rfl, Step.dropListed _ T wonAt expected walk hdel,
    congrArg Sys.keys (entry.apply_other state other hne)⟩

/-- Every entry is a legal step for its database at the point it is replayed. -/
inductive Run (H : D → R → D) (d0 : D) : State Db K W R X → List (Entry Db K W R X) → Prop
  | nil (state) : Run H d0 state []
  | cons {state entry rest} :
      Step H d0 (state entry.database) entry.after →
      Run H d0 (entry.apply state) rest → Run H d0 state (entry :: rest)

/-- A single database run records the resulting state after every local step. -/
inductive LocalRun (H : D → R → D) (d0 : D) : Sys K W R X → List (Sys K W R X) → Sys K W R X → Prop
  | nil (state) : LocalRun H d0 state [] state
  | cons {state next rest final} :
      Step H d0 state next → LocalRun H d0 next rest final →
      LocalRun H d0 state (next :: rest) final

theorem project_run {H : D → R → D} {d0 : D} {state : State Db K W R X}
    {entries : List (Entry Db K W R X)} (run : Run H d0 state entries) (database : Db) :
    LocalRun H d0 (state database) (projectTrace database entries) (replay state entries database) := by
  induction run with
  | nil => exact .nil _
  | @cons state entry rest action _ ih =>
      by_cases same : entry.database = database
      · subst database
        rw [Entry.apply_same] at ih
        simpa [projectTrace, replay] using LocalRun.cons action ih
      · simpa [projectTrace, replay, same, entry.apply_other state database (Ne.symm same)] using ih

theorem Run.take {H : D → R → D} {d0 : D} {state : State Db K W R X}
    {entries : List (Entry Db K W R X)} (run : Run H d0 state entries) (count : Nat) :
    Run H d0 state (entries.take count) := by
  induction count generalizing state entries with
  | zero => exact .nil _
  | succ count ih =>
      cases run with
      | nil => exact .nil _
      | cons action rest => exact .cons action (ih rest)

/-- Recovery projects the selected shared prefix in order. -/
theorem project_recovered {H : D → R → D} {d0 : D} {state : State Db K W R X}
    {entries : List (Entry Db K W R X)} (run : Run H d0 state entries) (count : Nat) (database : Db) :
    LocalRun H d0 (state database) (projectTrace database (entries.take count))
      (replay state (entries.take count) database) :=
  project_run (run.take count) database

theorem LocalRun.reachable {H : D → R → D} {d0 : D} {state final : Sys K W R X}
    {trace : List (Sys K W R X)} (run : LocalRun H d0 state trace final)
    (initial : Reachable H d0 state) : Reachable H d0 final := by
  induction run with
  | nil => exact initial
  | cons action _ ih => exact ih (initial.step action)

private def empty : Sys Nat Unit Nat Nat := Sys.init (fun _ => 0) (fun _ _ => 0)

private def invoked (request : Nat) : Sys Nat Unit Nat Nat :=
  { empty with inv := upd empty.inv request (some 0), now := 1 }

/-- The selected prefix includes the first database's invocation and discards the second. -/
example :
    ∃ entries : List (Entry Bool Nat Unit Nat Nat),
      Run Nat.add 0 (fun _ => empty) entries ∧
      (replay (fun _ => empty) (entries.take 1) false).inv 0 = some 0 ∧
      (replay (fun _ => empty) (entries.take 1) true).inv 0 = none ∧
      (replay (fun _ => empty) entries true).inv 1 = some 0 := by
  refine ⟨[⟨false, invoked 0⟩, ⟨true, invoked 1⟩], ?_, rfl, rfl, rfl⟩
  exact .cons (Step.invoke _ 0 rfl) (.cons (Step.invoke _ 1 rfl) (.nil _))

end Logkeeper.Streams
