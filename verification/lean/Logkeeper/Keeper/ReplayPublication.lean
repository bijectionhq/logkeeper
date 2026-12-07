import Std

/-!
W4d-replay-publication: `keeper/src/store/wal.rs` (`Wal::open_with_sync`,
`replay`) and `keeper/src/store.rs` (`SegmentStore::open_inner`).

Startup loads the checkpoint image and replays the WAL generations after its
cut into a private `Published`, which `open_inner` hands to
`Committer::start` only after `Wal::open` returns. A complete frame of the
active generation can survive an exit before its group sync, so `open` syncs a
non-empty active file before it returns and before it removes the
generations the checkpoint covers. A failed sync aborts the open: nothing is
published and no file is removed. A later open replays the same files, so it
publishes the same tail, once.
-/

namespace Logkeeper.Keeper.ReplayPublication

variable {E : Type}

/-- The keeper directory: the checkpoint image and its cut, the closed WAL
generations and the active generation with its complete frames, and whether
those frames are durable. -/
structure Disk (E : Type) where
  image : List E
  cut : Nat
  closed : List (Nat × List E)
  active : List E
  activeDurable : Bool

/-- The active frames are durable, or there are none. -/
def Durable (d : Disk E) : Prop := d.active = [] ∨ d.activeDurable = true

/-- `Checkpoint::load` then `replay` of every generation after the cut, the
active one last. -/
def replay (d : Disk E) : List E :=
  d.image ++ ((d.closed.filter fun g => d.cut < g.1).flatMap fun g => g.2) ++ d.active

/-- `Wal::open_with_sync` with the result of the active-tail sync. On success
the covered generations are removed and the private replay is returned for
publication. -/
def openWal (d : Disk E) (syncOk : Bool) : Except Unit (Disk E × List E) :=
  if d.active ≠ [] ∧ syncOk = false then .error ()
  else .ok ({ d with closed := d.closed.filter (fun g => d.cut < g.1),
                     activeDurable := d.activeDurable || decide (d.active ≠ []) }, replay d)

/-- `open_inner`: only a successful `Wal::open` reaches `Committer::start`. -/
def openStore (d : Disk E) (syncOk : Bool) : Option (List E) :=
  match openWal d syncOk with
  | .ok (_, published) => some published
  | .error () => none

theorem open_publishes_only_durable_tail {d d' : Disk E} {syncOk : Bool} {published : List E}
    (opened : openWal d syncOk = .ok (d', published)) :
    Durable d' ∧ d'.active = d.active ∧ published = replay d := by
  unfold openWal at opened
  split at opened
  next => cases opened
  next =>
    cases opened
    refine ⟨?_, rfl, rfl⟩
    by_cases empty : d.active = []
    · exact Or.inl empty
    · exact Or.inr (by simp [empty])

/-- A failed active-tail sync aborts the open: nothing is published. -/
theorem failed_sync_aborts {d : Disk E} (tail : d.active ≠ []) :
    openWal d false = .error () ∧ openStore d false = none := by
  have refuse : d.active ≠ [] ∧ false = false := ⟨tail, rfl⟩
  have opened : openWal d false = .error () := by
    unfold openWal
    rw [if_pos refuse]
  refine ⟨opened, ?_⟩
  unfold openStore
  simp only [opened]

/-- Covered generations are removed only by a successful open, and only those
at or below the checkpoint cut. -/
theorem prune_requires_success {d d' : Disk E} {syncOk : Bool} {published : List E}
    (opened : openWal d syncOk = .ok (d', published)) :
    d'.closed = d.closed.filter (fun g => d.cut < g.1) ∧ (d.active = [] ∨ syncOk = true) := by
  unfold openWal at opened
  split at opened
  next => cases opened
  next keep =>
    cases opened
    refine ⟨rfl, ?_⟩
    by_cases empty : d.active = []
    · exact Or.inl empty
    · cases syncOk with
      | true => exact Or.inr rfl
      | false => exact absurd ⟨empty, rfl⟩ keep

/-- The replay ends with the active tail, exactly once. -/
theorem replay_ends_with_tail (d : Disk E) : ∃ before, replay d = before ++ d.active :=
  ⟨d.image ++ ((d.closed.filter fun g => d.cut < g.1).flatMap fun g => g.2), rfl⟩

/-- A failed open changes no file, so the next successful open publishes the
same valid tail, once. -/
theorem retry_publishes_tail_once {d : Disk E} (tail : d.active ≠ []) :
    openStore d false = none ∧ openStore d true = some (replay d) := by
  refine ⟨(failed_sync_aborts tail).2, ?_⟩
  have accept : ¬ (d.active ≠ [] ∧ true = false) := by simp
  unfold openStore openWal
  simp only [if_neg accept]

/-! ## Control -/

/-- Mutation: open without the active-tail sync. -/
def openWithoutSync (d : Disk E) : Disk E × List E :=
  ({ d with closed := d.closed.filter (fun g => d.cut < g.1) }, replay d)

def unsyncedTail : Disk Nat := ⟨[], 0, [], [1], false⟩

/-- Without the sync, a written but unsynced frame is published from a file
that is not durable. The real open refuses it when the sync fails. -/
theorem replay_publication_control :
    (openWithoutSync unsyncedTail).2 = [1] ∧ ¬ Durable (openWithoutSync unsyncedTail).1 ∧
      openStore unsyncedTail false = none := by
  refine ⟨rfl, ?_, (failed_sync_aborts (d := unsyncedTail) (by simp [unsyncedTail])).2⟩
  intro durable
  rcases durable with empty | synced
  · simp [openWithoutSync, unsyncedTail] at empty
  · simp [openWithoutSync, unsyncedTail] at synced

end Logkeeper.Keeper.ReplayPublication
