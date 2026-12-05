import Std

/-!
Fork descent in `history/src/proof/{anchor,verify,codec}.rs`.

The model keeps the identity, position and cursor checks. Segment IDs stand
for authenticated header digests, and fetch results stand for successful
`Checkpoint::verify` results. A failed check exits. Time spent in the caller's
root fetcher, hashing fetched bytes, and processing the separate head input
is outside the bound on work on the supplied proof.
-/

namespace Logkeeper.History.ForkDescent

def maxProofItems : Nat := 2^20

def rootLimit (walk steps : Nat) : Nat := 2 + 2 * walk + steps

/-- `fetch_add` counts attempts, even if the source would have returned `None`.
Only attempts below the limit are forwarded. -/
def fetchAttempt (limit attempts : Nat) : Nat × Bool :=
  (attempts + 1, decide (attempts < limit))

def forwarded (limit attempts : Nat) : Nat := min limit attempts

theorem forwarded_count (limit attempts : Nat) :
    forwarded limit (fetchAttempt limit attempts).1 =
      forwarded limit attempts + (if (fetchAttempt limit attempts).2 then 1 else 0) := by
  by_cases available : attempts < limit
  · have a : attempts ≤ limit := by omega
    have b : attempts + 1 ≤ limit := by omega
    simp [fetchAttempt, forwarded, available, Nat.min_eq_right a, Nat.min_eq_right b]
  · have a : limit ≤ attempts := by omega
    have b : limit ≤ attempts + 1 := by omega
    simp [fetchAttempt, forwarded, available, Nat.min_eq_left a, Nat.min_eq_left b]

theorem fetches_bounded (walk steps attempts : Nat) :
    forwarded (rootLimit walk steps) attempts ≤ 2 + 2 * walk + steps :=
  Nat.min_le_left _ _

theorem excess_attempt_refused (limit attempts : Nat) (over : limit ≤ attempts) :
    (fetchAttempt limit attempts).2 = false ∧ limit < (fetchAttempt limit attempts).1 := by
  exact ⟨by simp [fetchAttempt, Nat.not_lt_of_ge over], by simp only [fetchAttempt]; omega⟩

/-- An excess attempt returns `None`, which exits the current checkpoint
check. The counter through the first excess attempt fits even 32-bit `usize`. -/
theorem budget_counter_fits (walk steps : Nat) (hw : walk ≤ maxProofItems) (hs : steps ≤ maxProofItems) :
    rootLimit walk steps + 1 < 2^32 := by
  change walk ≤ 1048576 at hw
  change steps ≤ 1048576 at hs
  change 2 + 2 * walk + steps + 1 < 4294967296
  omega

structure Checkpoint where
  db : Nat
  segment : Nat
  through : Nat

inductive ForkKind where
  | ordinary | declaredLoss

inductive Basis where
  | fork (kind : ForkKind) (parent : Checkpoint) (cap : Nat)
  | reroot (previous : Checkpoint)
  | checkpoint (cp : Checkpoint)
  | empty

structure Anchor where
  db : Nat
  basis : Basis

/-- `verify_checkpoint_anchor` recovers direct fork metadata only from the
authenticated predecessor walk. A fetched fork of either kind restarts at
the checkpoint header that authenticated the fetch. -/
def normalize (cp : Checkpoint) : Basis → Basis
  | .fork _ _ _ => .checkpoint cp
  | basis => basis

def fetchedAnchor (cp : Checkpoint) (basis : Basis) : Anchor := ⟨cp.db, normalize cp basis⟩

def Basis.isFork : Basis → Bool
  | .fork _ _ _ => true
  | _ => false

theorem fetched_anchor_cannot_supply_fork (cp : Checkpoint) (basis : Basis) :
    (fetchedAnchor cp basis).basis.isFork = false := by cases basis <;> rfl

inductive Predecessor where
  | segment (id base : Nat) (validFence : Bool)
  | root (basis : Basis)
  | checkpoint (older : Checkpoint)
  | empty

structure Genesis where
  db : Nat
  id : Nat
  base : Nat
  predecessor : Predecessor

inductive WalkEnd where
  | root (basis : Basis)
  | checkpoint (older : Checkpoint)

/-- The inner loop starts with an authenticated `current`. Each next segment
must match the bound ID, base and database and pass the fence check. The
returned suffix remains available for the enclosing fork descent. -/
inductive CheckedPredecessors (db : Nat) : Genesis → List Genesis → WalkEnd → List Genesis → Prop
  | root {current entries basis} (h : current.predecessor = .root basis) :
      CheckedPredecessors db current entries (.root basis) entries
  | checkpoint {current entries older} (h : current.predecessor = .checkpoint older)
      (sameDb : older.db = db) :
      CheckedPredecessors db current entries (.checkpoint older) entries
  | segment {current next rest finish suffix}
      (h : current.predecessor = .segment next.id next.base true) (sameDb : next.db = db)
      (walk : CheckedPredecessors db next rest finish suffix) :
      CheckedPredecessors db current (next :: rest) finish suffix

theorem predecessors_consume_only_available {db : Nat} {current : Genesis} {entries suffix : List Genesis}
    {finish : WalkEnd} (h : CheckedPredecessors db current entries finish suffix) :
    suffix.length ≤ entries.length := by
  induction h with
  | root | checkpoint => exact Nat.le_refl _
  | segment _ _ _ ih => exact Nat.le_trans ih (Nat.le_succ _)

/-- `walk_checkpoint_predecessors` first checks the genesis against the
checkpoint's header and database, even if it is already at a root. -/
inductive CheckedWalk (db : Nat) (cp : Checkpoint) : List Genesis → WalkEnd → List Genesis → Prop
  | start {first tail finish suffix} (sameDb : first.db = db) (sameId : first.id = cp.segment)
      (walk : CheckedPredecessors db first tail finish suffix) :
      CheckedWalk db cp (first :: tail) finish suffix

theorem checkpoint_walk_consumes_authenticated_genesis {db : Nat} {cp : Checkpoint}
    {entries suffix : List Genesis} {finish : WalkEnd} (walk : CheckedWalk db cp entries finish suffix) :
    suffix.length < entries.length := by
  cases walk with
  | start _ _ predecessors => exact Nat.lt_succ_of_le (predecessors_consume_only_available predecessors)

structure State where
  anchor : Anchor
  entries : List Genesis
  credits : Nat

/-- Successful iterations of the outer loop. The other paths exit on a
matching database, a failed check, a failed fetch, or exhausted credits.
The checkpoint case covers both a plain checkpoint and a loss anchored at
its durable checkpoint. -/
inductive Advance (target position : Nat) (fetch : Checkpoint → Option Basis) : State → State → Prop
  | fork {db entries credits kind parent cap basis} (otherDb : db ≠ target)
      (withinCap : position ≤ cap) (returned : fetch parent = some basis) :
      Advance target position fetch ⟨⟨db, .fork kind parent cap⟩, entries, credits + 1⟩
        ⟨fetchedAnchor parent basis, entries, credits⟩
  | reroot {db entries credits previous basis} (otherDb : db ≠ target)
      (sameDb : previous.db = db) (within : position ≤ previous.through)
      (returned : fetch previous = some basis) :
      Advance target position fetch ⟨⟨db, .reroot previous⟩, entries, credits + 1⟩
        ⟨fetchedAnchor previous basis, entries, credits⟩
  | checkpointRoot {db entries suffix credits cp basis} (otherDb : db ≠ target)
      (walk : CheckedWalk db cp entries (.root basis) suffix) :
      Advance target position fetch ⟨⟨db, .checkpoint cp⟩, entries, credits⟩
        ⟨⟨db, basis⟩, suffix, credits⟩
  | checkpointOlder {db entries suffix credits cp older basis} (otherDb : db ≠ target)
      (walk : CheckedWalk db cp entries (.checkpoint older) suffix)
      (returned : fetch older = some basis) :
      Advance target position fetch ⟨⟨db, .checkpoint cp⟩, entries, credits + 1⟩
        ⟨fetchedAnchor older basis, suffix, credits⟩

theorem later_fork_requires_walk_progress {target position : Nat} {fetch : Checkpoint → Option Basis}
    {s next : State} (h : Advance target position fetch s next) (forkReady : next.anchor.basis.isFork = true) :
    next.entries.length < s.entries.length := by
  cases h with
  | fork _ _ _ => rw [fetched_anchor_cannot_supply_fork] at forkReady; cases forkReady
  | reroot _ _ _ _ => rw [fetched_anchor_cannot_supply_fork] at forkReady; cases forkReady
  | checkpointRoot _ walk => exact checkpoint_walk_consumes_authenticated_genesis walk
  | checkpointOlder _ walk _ => exact checkpoint_walk_consumes_authenticated_genesis walk

def State.rank (s : State) : Nat := s.entries.length + s.credits

theorem descent_decreases {target position : Nat} {fetch : Checkpoint → Option Basis}
    {s next : State} (h : Advance target position fetch s next) : next.rank < s.rank := by
  cases h with
  | fork _ _ _ => dsimp [State.rank]; omega
  | reroot _ _ _ _ => dsimp [State.rank]; omega
  | checkpointRoot _ walk =>
    have consumed := checkpoint_walk_consumes_authenticated_genesis walk
    dsimp [State.rank]
    omega
  | checkpointOlder _ walk _ =>
    have consumed := checkpoint_walk_consumes_authenticated_genesis walk
    dsimp [State.rank]
    omega

theorem descent_terminates (target position : Nat) (fetch : Checkpoint → Option Basis) :
    WellFounded (fun next s : State => Advance target position fetch s next) :=
  Subrelation.wf (fun h => descent_decreases h) (measure State.rank).wf

inductive Iterations (target position : Nat) (fetch : Checkpoint → Option Basis) :
    State → State → Nat → Prop
  | done (s : State) : Iterations target position fetch s s 0
  | step {s next final n} (advance : Advance target position fetch s next)
      (rest : Iterations target position fetch next final n) :
      Iterations target position fetch s final (n + 1)

theorem descent_iteration_bound {target position : Nat} {fetch : Checkpoint → Option Basis}
    {s final : State} {n : Nat} (run : Iterations target position fetch s final n) :
    n + final.rank ≤ s.rank := by
  induction run with
  | done _ => simp
  | step progress _ ih => have h := descent_decreases progress; omega

/-- Each encoded list item occupies at least one byte, even before its
payload. The entry and step loops consume their lists in order. -/
def itemBytes (payloads : List Nat) : Nat := (payloads.map (· + 1)).sum

theorem count_le_item_bytes (payloads : List Nat) : payloads.length ≤ itemBytes payloads := by
  induction payloads with
  | nil => simp [itemBytes]
  | cons n rest ih =>
    simp only [itemBytes, List.map_cons, List.sum_cons, List.length_cons] at ih ⊢
    omega

/-- Count the initial walk twice (selection and fence validation), the
descent's genesis visits and fetch iterations, and the final chain steps.
`walk_segments` and `walk_checkpoint_predecessors` authenticate each consumed
genesis once, and `walk_steps` can also inspect the preceding chain step's
genesis. The size of an item covers the hashing or copying at each of its
visits. There is only one loop exit on success or error. -/
theorem traversal_and_fetches_linear (walk steps : List Nat) :
    2 * walk.length + walk.length + rootLimit walk.length steps.length + steps.length ≤
      2 + 5 * (itemBytes walk + itemBytes steps) := by
  have hw := count_le_item_bytes walk
  have hs := count_le_item_bytes steps
  unfold rootLimit
  omega

/-- Mutating the fetch normalization leaves a direct ordinary or loss fork
available after a step that leaves the walk unchanged. -/
theorem missing_normalization_control (cp parent : Checkpoint) (kind : ForkKind) (cap : Nat)
    (entries : List Genesis) :
    let before : State := ⟨⟨cp.db, .fork kind parent cap⟩, entries, 1⟩
    let mutated : State := ⟨⟨parent.db, .fork kind parent cap⟩, entries, 0⟩
    mutated.anchor.basis.isFork = true ∧ ¬ mutated.entries.length < before.entries.length :=
  ⟨rfl, Nat.lt_irrefl _⟩

theorem forwarding_at_limit_control (limit : Nat) :
    (fetchAttempt limit limit).2 = false ∧ forwarded limit limit + 1 > limit := by
  simp [fetchAttempt, forwarded]

end Logkeeper.History.ForkDescent
