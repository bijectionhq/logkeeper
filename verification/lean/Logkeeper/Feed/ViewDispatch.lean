import Logkeeper.Feed.IdleWatermark

namespace Logkeeper.Feed.ViewDispatch

/-! LKVIEW-DISPATCH: WAL and checkpoint delivery follow the signed view.

A projection of the acceptor and owner dispatch queues and of the routing
loop in `server/src/forwarding.rs`:

* `AdvanceFeed::record_at` (`keeper/src/advances.rs`) inserts a shard key into
  the coalescing set `dispatch`. It runs from `Change::apply`, which `flush`
  (`keeper/src/store/commit.rs`) calls only after `wal.write` and `wal.sync`
  both succeeded. `AdvanceFeed::restore_shard` re-queues a recovered key from
  its checkpoint index alone; the evidence payloads stay behind a lazy loader.
* `OwnerJournals::with_journal` and `maintain`
  (`keeper/src/store/owner/incoming.rs`) push a stream into
  `CheckpointDispatch` only after the journal operation returned `Ok` and the
  durable `last_checkpoint` moved forward.
* `Route::start` ranks the owners of the stream built from the active view's
  range bounds and birth over that view's members. Every member acceptor with
  `forward_source` starts one `source_lane` per ranked owner, owner or not; a
  ranked owner starts one `checkpoint_lane` per other ranked owner.
* A dispatch tick takes at most `BATCH` keys from each of its four queues and
  spawns lanes; the commit path's durable ticket, which acknowledges Append,
  never reads a forwarding result.

Each lane runs as its own task, so the per-owner independence of
`Feed/IdleWatermark.lean` applies to every lane started here. -/

/-! ## Coalescing queues -/

section Queue

variable {K : Type}

/-- `BTreeSet::insert` in `record_at` and `CheckpointDispatch::push`: a key
that is already pending is not queued again. -/
def push [DecidableEq K] (q : List K) (k : K) : List K := if k ∈ q then q else q ++ [k]

theorem mem_push [DecidableEq K] {q : List K} {j k : K} : k ∈ push q j ↔ k ∈ q ∨ k = j := by
  unfold push
  by_cases pending : j ∈ q
  · rw [if_pos pending]
    constructor
    · exact Or.inl
    · intro m
      rcases m with m | same
      · exact m
      · rw [same]; exact pending
  · rw [if_neg pending]
    exact List.mem_append.trans (or_congr Iff.rfl List.mem_singleton)

/-- A pending key coalesces: queueing it again changes nothing. -/
theorem push_pending [DecidableEq K] {q : List K} {k : K} (pending : k ∈ q) : push q k = q := by
  unfold push
  exact if_pos pending

theorem push_coalesces [DecidableEq K] (q : List K) (k : K) : push (push q k) k = push q k :=
  push_pending (mem_push.mpr (Or.inr rfl))

/-- Queue a list of keys in order. -/
def queueAll [DecidableEq K] (q : List K) : List K → List K
  | [] => q
  | k :: ks => queueAll (push q k) ks

theorem mem_queueAll [DecidableEq K] {k : K} (ks : List K) : ∀ (q : List K), k ∈ queueAll q ks ↔ k ∈ q ∨ k ∈ ks := by
  induction ks with
  | nil => intro q; simp [queueAll]
  | cons j ks ih =>
    intro q
    simp only [queueAll]
    rw [ih (push q j), mem_push, List.mem_cons]
    exact or_assoc

/-- `flush`: the batch's advance changes reach `record_at`, and so the
dispatch queue, only when `wal.write` and `wal.sync` both succeeded. -/
def flush [DecidableEq K] (synced : Bool) (q batch : List K) : List K := if synced = true then queueAll q batch else q

/-- Each acceptor queues only its own synced WAL evidence: a key that was
not pending before the flush is queued only by a synced batch that holds it. -/
theorem queued_only_after_sync [DecidableEq K] {synced : Bool} {q batch : List K} {k : K}
    (m : k ∈ flush synced q batch) (fresh : k ∉ q) : synced = true ∧ k ∈ batch := by
  unfold flush at m
  by_cases s : synced = true
  · rw [if_pos s, mem_queueAll] at m
    exact ⟨s, m.resolve_left fresh⟩
  · rw [if_neg s] at m
    exact absurd m fresh

theorem failed_sync_queues_nothing [DecidableEq K] (q batch : List K) : flush false q batch = q := by
  simp [flush]

theorem synced_evidence_is_queued [DecidableEq K] {q batch : List K} {k : K} (m : k ∈ batch) : k ∈ flush true q batch := by
  unfold flush
  rw [if_pos (rfl : true = true), mem_queueAll]
  exact Or.inr m

/-- A dispatch take: at most `limit` keys leave, and none is lost. -/
def takeKeys (limit : Nat) (q : List K) : List K × List K := (q.take limit, q.drop limit)

theorem take_bounded (limit : Nat) (q : List K) : (takeKeys limit q).1.length ≤ limit := by
  simp only [takeKeys, List.length_take]
  omega

theorem take_keeps_the_rest (limit : Nat) (q : List K) : (takeKeys limit q).1 ++ (takeKeys limit q).2 = q := by
  simp [takeKeys]

/-! ### Reopen from checkpoint metadata -/

/-- One recovered advance-shard checkpoint: its key, its index of retained
sequences, and the lazy loader for the evidence payloads. -/
structure ShardImage (K : Type) where
  key : K
  index : List Nat
  load : Unit → Option (List Nat)

/-- What `restore_shard` reads: the key and the index. -/
def header (s : ShardImage K) : K × List Nat := (s.key, s.index)

def recovered (headers : List (K × List Nat)) : List K :=
  (headers.filter (fun h => !h.2.isEmpty)).map Prod.fst

/-- `restore_shard` over every recovered checkpoint. -/
def reopen [DecidableEq K] (images : List (ShardImage K)) : List K := queueAll [] (recovered (images.map header))

/-- Reopen never forces a payload: two recoveries with the same headers
queue the same keys, whatever their loaders return. -/
theorem reopen_reads_only_headers [DecidableEq K] (images images' : List (ShardImage K))
    (same : images.map header = images'.map header) : reopen images = reopen images' := by
  unfold reopen
  rw [same]

/-- Every recovered key with retained evidence is queued again. -/
theorem recovered_key_is_queued [DecidableEq K] {images : List (ShardImage K)} {s : ShardImage K}
    (m : s ∈ images) (retained : s.index ≠ []) : s.key ∈ reopen images := by
  unfold reopen
  rw [mem_queueAll]
  refine Or.inr ?_
  have keep : (!(header s).2.isEmpty) = true := by
    show (!s.index.isEmpty) = true
    cases e : s.index with
    | nil => exact absurd e retained
    | cons head rest => rfl
  unfold recovered
  exact List.mem_map.mpr ⟨header s, List.mem_filter.mpr ⟨List.mem_map.mpr ⟨s, m, rfl⟩, keep⟩, rfl⟩

/-! ### Owner checkpoints -/

/-- `with_journal`/`maintain`: push the stream after an `Ok` operation that
moved the durable `last_checkpoint` forward. -/
def withJournal [DecidableEq K] (q : List K) (s : K) (ok : Bool) (before after : Nat) : List K :=
  if ok = true ∧ before < after then push q s else q

/-- A stream is queued for checkpoint replication only after its synced
journal recorded a newer local checkpoint. -/
theorem checkpoint_queued_only_when_durable [DecidableEq K] {q : List K} {s : K} {ok : Bool} {before after : Nat}
    (m : s ∈ withJournal q s ok before after) (fresh : s ∉ q) : ok = true ∧ before < after := by
  unfold withJournal at m
  by_cases c : ok = true ∧ before < after
  · exact c
  · rw [if_neg c] at m
    exact absurd m fresh

end Queue

/-! ## Routes follow the active view -/

structure ViewRange where
  start : Nat
  stop : Option Nat
  birth : Nat

/-- `AdvanceStream`: scope, interval and birth. -/
structure FeedStream where
  scope : Nat
  start : Nat
  stop : Option Nat
  birth : Nat
deriving DecidableEq

def ViewRange.stream (scope : Nat) (r : ViewRange) : FeedStream := ⟨scope, r.start, r.stop, r.birth⟩

structure Route where
  stream : FeedStream
  owners : List Nat

/-- `Route::start` for one range of the active view: `rank` is
`AdvanceStream::owners`, the rendezvous ranking. -/
def startRoute (rank : FeedStream → List Nat → List Nat) (scope : Nat) (members : List Nat) (r : ViewRange) : Route :=
  ⟨r.stream scope, rank (r.stream scope) members⟩

/-- A route carries the active view's range birth and ranks its owners over
the active view's members. -/
theorem route_uses_the_active_view (rank : FeedStream → List Nat → List Nat) (scope : Nat) (members : List Nat)
    (r : ViewRange) :
    (startRoute rank scope members r).stream.birth = r.birth ∧
      (startRoute rank scope members r).owners = rank (r.stream scope) members :=
  ⟨rfl, rfl⟩

/-- The active route at a range start. -/
def byStart (start : Nat) : List FeedStream → Option FeedStream
  | [] => none
  | r :: rs => if r.start = start then some r else byStart start rs

/-- `take_checkpoint_dispatch` routing: the active route at the stream's
start only when its full identity matches, else a closed predecessor route
keyed by the exact stream. -/
def checkpointRoute (active closed : List FeedStream) (s : FeedStream) : Option FeedStream :=
  match byStart s.start active with
  | some r => if r = s then some r else if s ∈ closed then some s else none
  | none => if s ∈ closed then some s else none

/-- Checkpoint work is never driven on a route with another identity, such
as a new range that reuses a retired range's bounds with a new birth. -/
theorem checkpoint_route_is_exact {active closed : List FeedStream} {s r : FeedStream}
    (found : checkpointRoute active closed s = some r) : r = s := by
  cases hb : byStart s.start active with
  | none =>
    simp only [checkpointRoute, hb] at found
    by_cases c : s ∈ closed
    · rw [if_pos c] at found
      cases found
      rfl
    · rw [if_neg c] at found
      cases found
  | some a =>
    simp only [checkpointRoute, hb] at found
    by_cases e : a = s
    · rw [if_pos e] at found
      cases found
      exact e
    · rw [if_neg e] at found
      by_cases c : s ∈ closed
      · rw [if_pos c] at found
        cases found
        rfl
      · rw [if_neg c] at found
        cases found

/-! ## Lanes started by `Route::start` -/

inductive Lane where
  | source (owner : Nat)
  | checkpoint (owner : Nat)
deriving DecidableEq

def Lane.target : Lane → Nat
  | .source o => o
  | .checkpoint o => o

/-- The lanes spawned for each ranked owner, in ranking order. -/
def lanesFor (sourceOn ownerHere : Bool) (here : Nat) : List Nat → List Lane
  | [] => []
  | o :: os =>
    (if sourceOn = true then [Lane.source o] else []) ++
      ((if ownerHere = true ∧ o ≠ here then [Lane.checkpoint o] else []) ++ lanesFor sourceOn ownerHere here os)

theorem source_lane_to_every_owner {sourceOn ownerHere : Bool} {here o : Nat} (forwarding : sourceOn = true) :
    ∀ {owners : List Nat}, o ∈ owners → Lane.source o ∈ lanesFor sourceOn ownerHere here owners := by
  intro owners
  induction owners with
  | nil => intro m; simp at m
  | cons p ps ih =>
    intro m
    simp only [lanesFor]
    rcases List.mem_cons.mp m with same | later
    · rw [← same]
      have hit : Lane.source o ∈ (if sourceOn = true then [Lane.source o] else []) := by
        rw [if_pos forwarding]
        exact List.mem_singleton.mpr rfl
      exact List.mem_append.mpr (Or.inl hit)
    · exact List.mem_append.mpr (Or.inr (List.mem_append.mpr (Or.inr (ih later))))

theorem checkpoint_lane_to_every_peer {sourceOn ownerHere : Bool} {here o : Nat}
    (owning : ownerHere = true) (peer : o ≠ here) :
    ∀ {owners : List Nat}, o ∈ owners → Lane.checkpoint o ∈ lanesFor sourceOn ownerHere here owners := by
  intro owners
  induction owners with
  | nil => intro m; simp at m
  | cons p ps ih =>
    intro m
    simp only [lanesFor]
    rcases List.mem_cons.mp m with same | later
    · rw [← same]
      have hit : Lane.checkpoint o ∈ (if ownerHere = true ∧ o ≠ here then [Lane.checkpoint o] else []) := by
        rw [if_pos ⟨owning, peer⟩]
        exact List.mem_singleton.mpr rfl
      exact List.mem_append.mpr (Or.inr (List.mem_append.mpr (Or.inl hit)))
    · exact List.mem_append.mpr (Or.inr (List.mem_append.mpr (Or.inr (ih later))))

/-- Every lane targets a ranked owner of the route. -/
theorem lanes_target_ranked_owners {sourceOn ownerHere : Bool} {here : Nat} :
    ∀ {owners : List Nat} {l : Lane}, l ∈ lanesFor sourceOn ownerHere here owners → l.target ∈ owners := by
  intro owners
  induction owners with
  | nil => intro l m; simp [lanesFor] at m
  | cons p ps ih =>
    intro l m
    simp only [lanesFor] at m
    rcases List.mem_append.mp m with src | rest
    · by_cases c : sourceOn = true
      · rw [if_pos c] at src
        rw [List.mem_singleton.mp src]
        exact List.mem_cons.mpr (Or.inl rfl)
      · rw [if_neg c] at src
        simp at src
    · rcases List.mem_append.mp rest with chk | later
      · by_cases c : ownerHere = true ∧ p ≠ here
        · rw [if_pos c] at chk
          rw [List.mem_singleton.mp chk]
          exact List.mem_cons.mpr (Or.inl rfl)
        · rw [if_neg c] at chk
          simp at chk
      · exact List.mem_cons.mpr (Or.inr (ih later))

/-- Only a ranked owner replicates checkpoints, and never to itself. -/
theorem checkpoint_lane_needs_ownership {sourceOn ownerHere : Bool} {here o : Nat} :
    ∀ {owners : List Nat}, Lane.checkpoint o ∈ lanesFor sourceOn ownerHere here owners →
      ownerHere = true ∧ o ≠ here := by
  intro owners
  induction owners with
  | nil => intro m; simp [lanesFor] at m
  | cons p ps ih =>
    intro m
    simp only [lanesFor] at m
    rcases List.mem_append.mp m with src | rest
    · by_cases c : sourceOn = true
      · rw [if_pos c] at src
        have e := List.mem_singleton.mp src
        cases e
      · rw [if_neg c] at src
        simp at src
    · rcases List.mem_append.mp rest with chk | later
      · by_cases c : ownerHere = true ∧ p ≠ here
        · rw [if_pos c] at chk
          rw [Lane.checkpoint.inj (List.mem_singleton.mp chk)]
          exact c
        · rw [if_neg c] at chk
          simp at chk
      · exact ih later

/-- `Route::start`: `forward_source && members.contains(&local)` starts the
source lanes, `is_owner` the checkpoint lanes. -/
def routeLanes (members owners : List Nat) (here : Nat) (forwardSource : Bool) : List Lane :=
  lanesFor (forwardSource && decide (here ∈ members)) (decide (here ∈ owners)) here owners

/-- Every member acceptor, owner or not, delivers its WAL to every ranked
owner on a lane of its own. -/
theorem every_acceptor_delivers_to_every_owner {members owners : List Nat} {here o : Nat}
    (member : here ∈ members) (ranked : o ∈ owners) :
    Lane.source o ∈ routeLanes members owners here true :=
  source_lane_to_every_owner (by simp [member]) ranked

/-- A ranked owner replicates its synced checkpoints to each other ranked
owner on a lane of its own. -/
theorem owner_replicates_to_each_peer {members owners : List Nat} {here o : Nat} {forwardSource : Bool}
    (owning : here ∈ owners) (ranked : o ∈ owners) (peer : o ≠ here) :
    Lane.checkpoint o ∈ routeLanes members owners here forwardSource :=
  checkpoint_lane_to_every_peer (decide_eq_true owning) peer ranked

/-- Each ranked owner's source lane makes its first attempt under the route's
epoch whatever every other owner answers (`Feed/IdleWatermark.lean`). -/
theorem stalled_owner_cannot_hold_another {C : Type} {owners : List Nat} {epoch : Nat}
    {samples : Nat → Nat → Option C} {delivered : Nat → Nat → Bool} {fuel owner : Nat}
    (ranked : owner ∈ owners) {cut : C} (sampled : samples owner 0 = some cut) :
    ∃ lane ∈ IdleWatermark.routeLanes owners epoch samples delivered (fuel + 1),
      lane.head? = some ⟨owner, epoch, cut⟩ :=
  IdleWatermark.each_owner_attempts_independently (fuel := fuel) ranked sampled

/-! ## Append never waits on forwarding -/

inductive Event where
  /-- `flush` made the batch through this ticket durable. -/
  | synced (ticket : Nat)
  /-- A dispatch tick took up to this many keys. -/
  | tick (limit : Nat)
  /-- A forwarding lane got an owner's answer. -/
  | reply (owner : Nat) (ok : Bool)

structure Commit (K : Type) where
  durable : Nat
  queue : List K

def step {K : Type} (c : Commit K) : Event → Commit K
  | .synced t => { c with durable := max c.durable t }
  | .tick n => { c with queue := c.queue.drop n }
  | .reply _ _ => c

/-- The synced tickets of a trace. -/
def tickets : List Event → List Nat
  | [] => []
  | .synced t :: es => t :: tickets es
  | .tick _ :: es => tickets es
  | .reply _ _ :: es => tickets es

/-- The durable ticket that acknowledges Append is a function of the synced
batches alone: dispatch ticks and forwarding replies never move it. -/
theorem durable_follows_tickets {K : Type} : ∀ (trace : List Event) (c : Commit K),
    (trace.foldl step c).durable = (tickets trace).foldl max c.durable := by
  intro trace
  induction trace with
  | nil => intro c; rfl
  | cons e es ih =>
    intro c
    cases e with
    | synced t => exact ih (step c (.synced t))
    | tick n => exact ih (step c (.tick n))
    | reply o ok => exact ih (step c (.reply o ok))

/-- No forwarding request can delay an Append acknowledgement: traces with
the same synced batches acknowledge the same tickets. -/
theorem append_ack_ignores_forwarding {K : Type} {trace trace' : List Event} (c : Commit K)
    (same : tickets trace = tickets trace') :
    (trace.foldl step c).durable = (trace'.foldl step c).durable := by
  rw [durable_follows_tickets, durable_follows_tickets, same]

/-! ## Bounded scheduling turns -/

/-- The pending lengths of the tick's four queues: advance dispatch, range
activity, due rate work and checkpoint dispatch. -/
structure Pending where
  advance : Nat
  activity : Nat
  rate : Nat
  checkpoint : Nat

/-- Keys one dispatch tick takes, `BATCH` at most from each queue. -/
def tickWork (batch : Nat) (p : Pending) : Nat :=
  min batch p.advance + min batch p.activity + min batch p.rate + min batch p.checkpoint

theorem tick_is_bounded (batch : Nat) (p : Pending) : tickWork batch p ≤ 4 * batch := by
  unfold tickWork
  omega

theorem idle_tick_takes_nothing (batch : Nat) : tickWork batch ⟨0, 0, 0, 0⟩ = 0 := by
  simp [tickWork]

/-! ## Mutation controls -/

section Controls

/-- Queue before sync. -/
def eagerFlush (q batch : List Nat) : List Nat := queueAll q batch

/-- Queue a pending key again instead of coalescing it. -/
def pushDup (q : List Nat) (k : Nat) : List Nat := q ++ [k]

/-- Ignore a recovered key unless its evidence payload loads. -/
def reopenLoading (images : List (ShardImage Nat)) : List Nat :=
  queueAll [] ((images.filter (fun s => (s.load ()).isSome)).map ShardImage.key)

/-- Start source lanes only on a ranked owner. -/
def ownerOnlyLanes (owners : List Nat) (here : Nat) : List Lane :=
  lanesFor (decide (here ∈ owners)) (decide (here ∈ owners)) here owners

/-- Route checkpoint work by range bounds alone, reusing a retired identity. -/
def looseRoute (active : List FeedStream) (s : FeedStream) : Option FeedStream :=
  byStart s.start active

/-- Require an owner's forwarding reply before acknowledging Append. -/
def waitingAck (trace : List Event) (ticket : Nat) : Bool :=
  decide (ticket ≤ (tickets trace).foldl max 0) &&
    trace.any (fun e => match e with
      | .reply _ ok => ok
      | _ => false)

def ackNow (trace : List Event) (ticket : Nat) : Bool :=
  decide (ticket ≤ (tickets trace).foldl max 0)

/-- Drain every pending key in one tick. -/
def drainingTick (p : Pending) : Nat := p.advance + p.activity + p.rate + p.checkpoint

theorem control_queue_before_sync :
    flush false ([] : List Nat) [1] = [] ∧ eagerFlush [] [1] = [1] := by
  decide

theorem control_coalesce :
    queueAll ([] : List Nat) [1, 1] = [1] ∧ pushDup (pushDup [] 1) 1 = [1, 1] := by
  decide

theorem control_recovered_key :
    reopen ([⟨1, [5], fun _ => none⟩] : List (ShardImage Nat)) = [1] ∧
      reopenLoading [⟨1, [5], fun _ => none⟩] = [] := by
  decide

theorem control_non_owner_acceptor :
    routeLanes [1, 2, 9] [1, 2] 9 true = [Lane.source 1, Lane.source 2] ∧ ownerOnlyLanes [1, 2] 9 = [] := by
  decide

theorem control_retired_identity :
    checkpointRoute [⟨0, 0, none, 2⟩] [] ⟨0, 0, none, 1⟩ = none ∧
      looseRoute [⟨0, 0, none, 2⟩] ⟨0, 0, none, 1⟩ = some ⟨0, 0, none, 2⟩ := by
  decide

theorem control_append_waits :
    ackNow [.synced 1, .reply 2 false] 1 = true ∧ waitingAck [.synced 1, .reply 2 false] 1 = false := by
  decide

theorem control_unbounded_tick :
    tickWork 2 ⟨5, 0, 0, 0⟩ = 2 ∧ drainingTick ⟨5, 0, 0, 0⟩ = 5 := by
  decide

/-- The stalled-owner mutant is `IdleWatermark.sequentialLanes`: with owner 1
stalled, owner 2 is never driven. -/
theorem control_stalled_owner :
    (IdleWatermark.sequentialLanes 3 (fun _ i => some i) (fun owner _ => decide (owner = 2)) 2 [1, 2]).map
      IdleWatermark.Send.owner = [1, 1] := by
  decide

end Controls

end Logkeeper.Feed.ViewDispatch
