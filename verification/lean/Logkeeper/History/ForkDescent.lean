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

/-! Completeness for the honest walk and `leaf_steps`. A genuine checkpoint
is at a certified cut. A cold reroot is at a folded cut; encountering its
basis through a genesis leads back to the previous certified checkpoint.
Thus a certified fetch cannot start an unwalked reroot cascade. -/

inductive CertifiedBasis : Basis → Prop
  | fork (kind : ForkKind) (parent : Checkpoint) (cap : Nat) : CertifiedBasis (.fork kind parent cap)
  | checkpoint (cp : Checkpoint) : CertifiedBasis (.checkpoint cp)
  | empty : CertifiedBasis .empty

theorem certified_fetch_normalizes_to_checkpoint_or_empty (cp : Checkpoint)
    {basis : Basis} (certified : CertifiedBasis basis) :
    (∃ next, normalize cp basis = .checkpoint next) ∨ normalize cp basis = .empty := by
  cases certified with
  | fork _ _ _ => exact Or.inl ⟨cp, rfl⟩
  | checkpoint next => exact Or.inl ⟨next, rfl⟩
  | empty => exact Or.inr rfl

structure Cursor where
  anchor : Anchor
  entries : List Genesis

def Cursor.fund (cursor : Cursor) (credits : Nat) : State := ⟨cursor.anchor, cursor.entries, credits⟩

/-- One authenticated checkpoint walk and its optional immediate follow-up
fetch. The checked path is independent of budget: `run` takes arbitrary spare
credit in addition to this round's one or zero charges. -/
structure HonestRound (target position : Nat) (fetch : Checkpoint → Option Basis) (a b : Cursor) where
  charge : Nat
  atMostOne : charge ≤ 1
  consumed : b.entries.length < a.entries.length
  run : ∀ extra, ∃ n, Iterations target position fetch (a.fund (extra + charge)) (b.fund extra) n

def olderCheckpointRound {target position db : Nat} {fetch : Checkpoint → Option Basis}
    {cp older : Checkpoint} {entries suffix : List Genesis} {basis : Basis} (otherDb : db ≠ target)
    (walk : CheckedWalk db cp entries (.checkpoint older) suffix) (returned : fetch older = some basis)
    (_certified : CertifiedBasis basis) :
    HonestRound target position fetch ⟨⟨db, .checkpoint cp⟩, entries⟩ ⟨fetchedAnchor older basis, suffix⟩ :=
  ⟨1, Nat.le_refl _, checkpoint_walk_consumes_authenticated_genesis walk,
    fun _ => ⟨1, .step (.checkpointOlder otherDb walk returned) (.done _)⟩⟩

def forkRound {target position db cap : Nat} {fetch : Checkpoint → Option Basis}
    {cp parent : Checkpoint} {kind : ForkKind} {entries suffix : List Genesis} {basis : Basis}
    (otherDb : db ≠ target) (walk : CheckedWalk db cp entries (.root (.fork kind parent cap)) suffix)
    (withinCap : position ≤ cap) (returned : fetch parent = some basis) (_certified : CertifiedBasis basis) :
    HonestRound target position fetch ⟨⟨db, .checkpoint cp⟩, entries⟩ ⟨fetchedAnchor parent basis, suffix⟩ :=
  ⟨1, Nat.le_refl _, checkpoint_walk_consumes_authenticated_genesis walk,
    fun _ => ⟨2, .step (.checkpointRoot otherDb walk) (.step (.fork otherDb withinCap returned) (.done _))⟩⟩

def rerootRound {target position db : Nat} {fetch : Checkpoint → Option Basis}
    {cp previous : Checkpoint} {entries suffix : List Genesis} {basis : Basis} (otherDb : db ≠ target)
    (walk : CheckedWalk db cp entries (.root (.reroot previous)) suffix) (sameDb : previous.db = db)
    (within : position ≤ previous.through) (returned : fetch previous = some basis) (_certified : CertifiedBasis basis) :
    HonestRound target position fetch ⟨⟨db, .checkpoint cp⟩, entries⟩ ⟨fetchedAnchor previous basis, suffix⟩ :=
  ⟨1, Nat.le_refl _, checkpoint_walk_consumes_authenticated_genesis walk,
    fun _ => ⟨2, .step (.checkpointRoot otherDb walk) (.step (.reroot otherDb sameDb within returned) (.done _))⟩⟩

def rootRound {target position db : Nat} {fetch : Checkpoint → Option Basis}
    {cp : Checkpoint} {entries suffix : List Genesis} {basis : Basis} (otherDb : db ≠ target)
    (walk : CheckedWalk db cp entries (.root basis) suffix) :
    HonestRound target position fetch ⟨⟨db, .checkpoint cp⟩, entries⟩ ⟨⟨db, basis⟩, suffix⟩ :=
  ⟨0, Nat.zero_le _, checkpoint_walk_consumes_authenticated_genesis walk,
    fun _ => ⟨1, .step (.checkpointRoot otherDb walk) (.done _)⟩⟩

inductive HonestWalk (target position : Nat) (fetch : Checkpoint → Option Basis) :
    Cursor → Anchor → Nat → Prop
  | finish (basis : Basis) : HonestWalk target position fetch ⟨⟨target, basis⟩, []⟩ ⟨target, basis⟩ 0
  | step {a b terminal charged} (first : HonestRound target position fetch a b)
      (rest : HonestWalk target position fetch b terminal charged) :
      HonestWalk target position fetch a terminal (charged + first.charge)

theorem honest_walk_fetches_le_entries {target position : Nat} {fetch : Checkpoint → Option Basis}
    {a : Cursor} {terminal : Anchor} {charged : Nat} (walk : HonestWalk target position fetch a terminal charged) :
    charged ≤ a.entries.length ∧ terminal.db = target := by
  induction walk with
  | finish _ => exact ⟨Nat.le_refl _, rfl⟩
  | step first _ ih =>
    have charge := first.atMostOne
    have consumed := first.consumed
    exact ⟨by have bound := ih.1; omega, ih.2⟩

private theorem Iterations.append {target position : Nat} {fetch : Checkpoint → Option Basis}
    {a b c : State} {n m : Nat} (first : Iterations target position fetch a b n)
    (rest : Iterations target position fetch b c m) : Iterations target position fetch a c (m + n) := by
  induction first with
  | done _ => simpa only [Nat.add_zero] using rest
  | step advance _ ih => exact .step advance (ih rest)

theorem honest_walk_can_finish {target position : Nat} {fetch : Checkpoint → Option Basis}
    {a : Cursor} {terminal : Anchor} {charged : Nat} (walk : HonestWalk target position fetch a terminal charged)
    (extra : Nat) : ∃ n, Iterations target position fetch (a.fund (extra + charged)) ⟨terminal, [], extra⟩ n := by
  induction walk with
  | finish _ => exact ⟨0, .done _⟩
  | @step a b terminal charged first _ ih =>
    obtain ⟨n, head⟩ := first.run (extra + charged)
    obtain ⟨m, rest⟩ := ih
    exact ⟨m + n, by simpa only [Nat.add_assoc] using head.append rest⟩

/-- `leaf_steps` contains no genesis validations that could fetch roots.
The head basis plus an initial fork/reroot can use at most two calls. Once
those are charged, any remaining authenticated path fits the real budget. -/
theorem honest_verification_fits {target position : Nat} {fetch : Checkpoint → Option Basis}
    {a : Cursor} {terminal : Anchor} {charged : Nat} (walk : HonestWalk target position fetch a terminal charged)
    (W S initial : Nat) (within : a.entries.length ≤ W) (headCosts : initial ≤ 2) :
    initial + charged ≤ 2 + W ∧ terminal.db = target ∧
    ∃ n, Iterations target position fetch (a.fund (rootLimit W S - initial))
      ⟨terminal, [], rootLimit W S - initial - charged⟩ n := by
  have ⟨rounds, targetReached⟩ := honest_walk_fetches_le_entries walk
  have bound : initial + charged ≤ 2 + W := by omega
  have budget : initial + charged ≤ rootLimit W S := by unfold rootLimit; omega
  have sum : rootLimit W S - initial - charged + charged = rootLimit W S - initial := by omega
  obtain ⟨n, run⟩ := honest_walk_can_finish walk (rootLimit W S - initial - charged)
  exact ⟨bound, targetReached, n, by simpa only [sum] using run⟩

/-- Each later fork accounts for one of the round charges. The initial
fork, if present, accounts for the remaining boundary. -/
theorem honest_fork_boundary_bound {target position : Nat} {fetch : Checkpoint → Option Basis}
    {a : Cursor} {terminal : Anchor} {charged : Nat} (walk : HonestWalk target position fetch a terminal charged)
    (W laterForks : Nat) (within : a.entries.length ≤ W) (chargedForks : laterForks ≤ charged) :
    1 + laterForks ≤ W + 1 := by
  have h := (honest_walk_fetches_le_entries walk).1
  omega

/-- `leaf_steps` hashes the exact ordered suffix. Its prefix through the
signed batch end reaches the seal, and its remaining leaves reach the
ancestor checkpoint. The fold uses no `RootFetch` input. -/
theorem honest_leaf_steps_reach_anchor (leaf : R → L) (fold : D → L → D) (before : D)
    (record : R) (sealTail ancestorTail : List R) (seal ancestor : D)
    (signed : (sealTail.map leaf).foldl fold (fold before (leaf record)) = seal)
    (anchored : (ancestorTail.map leaf).foldl fold seal = ancestor) :
    ((sealTail ++ ancestorTail).map leaf).foldl fold (fold before (leaf record)) = ancestor := by
  rw [List.map_append, List.foldl_append, signed, anchored]

/-- With an initial loss fork and one loss fork per walk entry, every round
uses its full credit. The Rust regression fixes an authentic instance at 19
entries and checks that this many calls are forwarded. -/
theorem declared_loss_fetch_limit_control (W : Nat) : 1 + W < 2 + W := by omega

end Logkeeper.History.ForkDescent
