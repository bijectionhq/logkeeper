import Std

/-!
`store/{commit,checkpoint,wal,change,format}.rs`: the checkpoint captures the
published prefix at a closed generation. Model each decoded frame by its slot
update and retirement-floor contribution. File sync makes complete contents
durable; directory sync makes the published names durable. The active file can
retain further complete frames beyond the last acknowledged ticket.
-/

namespace Logkeeper.Keeper.Checkpoint

structure Change (Slot : Type) where
  id : Nat
  update : Option Slot → Option Slot
  retiredThrough : Nat

def replaySlot (id : Nat) (old : Option Slot) (frames : List (Change Slot)) : Option Slot :=
  frames.foldl (fun slot f => if f.id = id then f.update slot else slot) old

def replayFloor (old : Nat) (frames : List (Change Slot)) : Nat :=
  frames.foldl (fun floor f => max floor f.retiredThrough) old

theorem replaySlot_append (id : Nat) (old : Option Slot) (a b : List (Change Slot)) :
    replaySlot id old (a ++ b) = replaySlot id (replaySlot id old a) b := by
  simp [replaySlot, List.foldl_append]

theorem replayFloor_append (old : Nat) (a b : List (Change Slot)) :
    replayFloor old (a ++ b) = replayFloor (replayFloor old a) b := by
  simp [replayFloor, List.foldl_append]

theorem untouched_slot (id : Nat) (old : Option Slot) (frames : List (Change Slot))
    (clean : ∀ f ∈ frames, f.id ≠ id) : replaySlot id old frames = old := by
  induction frames with
  | nil => rfl
  | cons f rest ih =>
    have h := clean f (by simp)
    have hr : ∀ g ∈ rest, g.id ≠ id := fun g hg => clean g (by simp [hg])
    simpa [replaySlot, h] using ih hr

/-- `image` marks the slot renames visible on reboot, including deletion markers.
Only a slot with an image can skip its own updates through the proposed cut.
The retirement floor is global and sees the whole uncovered WAL either way. -/
def oldCutSlot (image : Nat → Bool) (id : Nat) (old : Option Slot)
    (covered tail : List (Change Slot)) : Option Slot :=
  if image id then replaySlot id (replaySlot id old covered) tail
  else replaySlot id old (covered ++ tail)

theorem partial_slot_publication (image : Nat → Bool) (id : Nat) (old : Option Slot)
    (covered tail : List (Change Slot)) :
    oldCutSlot image id old covered tail = replaySlot id old (covered ++ tail) := by
  by_cases h : image id = true <;> simp [oldCutSlot, h, replaySlot_append]

/-- A durable cut needs an image for every dirty ID. Clean IDs retain the
previous image. An image whose value is `none` is a deletion marker and can
be unlinked once the cut is durable, since a missing image then means absent. -/
def newCutSlot (dirty : Nat → Bool) (id : Nat) (old : Option Slot)
    (covered tail : List (Change Slot)) : Option Slot :=
  replaySlot id (if dirty id then replaySlot id old covered else old) tail

theorem durable_cut_publication (dirty : Nat → Bool) (id : Nat) (old : Option Slot)
    (covered tail : List (Change Slot)) (marks : ∀ f ∈ covered, dirty f.id = true) :
    newCutSlot dirty id old covered tail = replaySlot id old (covered ++ tail) := by
  rw [replaySlot_append]
  by_cases h : dirty id = true
  · simp [newCutSlot, h]
  · have clean : ∀ f ∈ covered, f.id ≠ id := by
      intro f hf he
      exact h (by simpa only [he] using marks f hf)
    simp [newCutSlot, h, untouched_slot id old covered clean]

inductive CrashPoint where
  | slotRenames | cutRenameOldName | cutRenameNewName | coveredUnlinks

/-- At the cut rename before directory sync, either name may survive. In both
cases all slot images are already durable. The WAL can be pruned only in the
last case, where both the new images and the new cut are durable. -/
def keepsOldCut : CrashPoint → Bool
  | .slotRenames | .cutRenameOldName => true
  | .cutRenameNewName | .coveredUnlinks => false

def recoverSlot (point : CrashPoint) (image dirty : Nat → Bool) (id : Nat)
    (old : Option Slot) (covered tail : List (Change Slot)) : Option Slot :=
  if keepsOldCut point then oldCutSlot image id old covered tail
  else newCutSlot dirty id old covered tail

def recoverFloor (point : CrashPoint) (old : Nat) (covered tail : List (Change Slot)) : Nat :=
  if keepsOldCut point then replayFloor old (covered ++ tail)
  else replayFloor (replayFloor old covered) tail

/-- After a successful scan, all acknowledged frames are included, followed by
the complete surviving unacknowledged frames. There is no replay of a torn frame.
At every checkpoint crash point each slot and the floor equal this same prefix. -/
theorem checkpoint_recovers_acknowledged_prefix (point : CrashPoint)
    (image dirty : Nat → Bool) (old : Nat → Option Slot) (floor : Nat)
    (covered acknowledged surviving : List (Change Slot))
    (marks : ∀ f ∈ covered, dirty f.id = true) :
    let tail := acknowledged ++ surviving
    (∀ id, recoverSlot point image dirty id (old id) covered tail =
      replaySlot id (old id) (covered ++ tail)) ∧
    recoverFloor point floor covered tail = replayFloor floor (covered ++ tail) := by
  constructor
  · intro id
    cases point with
    | slotRenames | cutRenameOldName => exact partial_slot_publication image id _ covered _
    | cutRenameNewName | coveredUnlinks => exact durable_cut_publication dirty id _ covered _ marks
  · cases point <;> simp [recoverFloor, keepsOldCut, replayFloor_append]

/-! The scanner model distinguishes a torn header/body from a complete frame
with an invalid checksum or payload. Only the former at the active tail can
end replay successfully. `scan` numbers the uncovered files consecutively. -/

inductive TailStatus where
  | complete | torn | corrupt

def validTail (active : Bool) : TailStatus → Bool
  | .complete => true
  | .torn => active
  | .corrupt => false

def scan (next : Nat) : List (Nat × TailStatus) → Bool
  | [] => false
  | [(generation, status)] => generation == next && validTail true status
  | (generation, status) :: file :: rest =>
      generation == next && validTail false status && scan (next + 1) (file :: rest)

theorem replay_refuses_corrupt_frame (next : Nat) (rest : List (Nat × TailStatus)) :
    scan next ((next, .corrupt) :: rest) = false := by
  cases rest <;> simp [scan, validTail]

theorem replay_refuses_gap (next generation : Nat) (status : TailStatus)
    (rest : List (Nat × TailStatus)) (gap : generation ≠ next) :
    scan next ((generation, status) :: rest) = false := by
  cases rest <;> simp [scan, gap]

/-- Negative control for the unlink order: if generation 1 is unlinked before
the cut is durable, reboot can still see cut 0 with generation 2 at the front. -/
theorem early_unlink_loses_uncovered_generation : scan 1 [(2, .complete)] = false := rfl

end Logkeeper.Keeper.Checkpoint
