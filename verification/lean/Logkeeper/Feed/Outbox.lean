/-!
POOLFEED-OWNER-OUTBOX: durable source replay and exact acceptance times.

A projection of `AdvanceShard::{new,push,evict,deadline}` in
`keeper/src/advances/shard.rs`, `advance_checkpoint::read_index` in
`keeper/src/store/advance_checkpoint.rs`, the group commit `flush` in
`keeper/src/store/commit.rs`, `Change::{from_event,apply}` in
`keeper/src/store/change.rs`, `AdvanceFeed::select_outbox` and
`OutboxSelection::load` in `keeper/src/advances/outbox.rs`, and
`SegmentStore::advance_outbox` in `keeper/src/store/commit.rs`.

Times are `i64` microseconds from a wall clock that may roll back, so they
are integers with no order between pushes. A shard is its floor, `last_at`
and index of `(sequence, accepted_at_us, retained_at_us)`; the charge and
payloads are left out.

* Acceptance times: `push` records the observation's own time as
  `accepted` (`push_exact`) and the running maximum as `retained`; eviction
  only drops a prefix (`evict_keeps`), so no surviving entry's time changes.
  Every shard reachable by `new`, `push` and `evict` passes the checks
  `read_index` applies to a checkpoint image (`Valid`: ascending sequences
  above the floor, `accepted <= retained`, each retention time the maximum
  of the previous one and its own acceptance time, the last one `last_at`),
  so a published image reloads with the same entries (`new_valid`,
  `push_valid`, `evict_valid`). Retention times never decrease along the
  index, so the front entry's retention time bounds every other's
  (`chain_head_le`): `deadline` evicts in retention order. The outbox serves
  `accepted` (`served`), which differs from the retention time after a clock
  rollback (`rollback_control`).
* Durability: `flush` publishes a batch only after its WAL write and sync
  succeed and latches a failure (`flush_published`: the published log is
  the durable log), so every published observation is in the WAL. A
  `Change::Advance` frame carries the sequence `from_event` assigned and the
  `at_us` of its acceptance; replay applies the same frames
  (`replay_reproduces`) and records exactly those sequences and acceptance
  times (`replay_stamps`). The incarnation survives reopen by
  `Feed.Restart.restart_keeps_generation`; which frames replay skips is
  `Feed.ReplayCover`, and retention differences after reopen are
  `Feed.Restart.window_reopen_behind_live`. Publishing before the sync
  exposes a batch the WAL may lose (`early_publish_control`).
* Pages: `select_outbox` refuses a cursor of another source or stream
  (`refuses_foreign`), binds every returned position to the requesting
  source, the current incarnation and the requested stream
  (`selection_bound`), answers a cursor below the interval floor, above the
  scope high water or of another incarnation with a gap at that floor
  (`outside_gap`), and otherwise resumes after the last returned entry, at
  the high water for an empty positive-limit page and in place for a
  zero-limit page (`resume_entries`, `resume_empty_positive`,
  `resume_zero`). The floor is `Feed.RangeIndex.scopeFloor` (the retirement
  watermark raised by the in-interval live floors, isolated from other
  intervals by `scopeFloor_isolated`); the high water never decreases
  (`Feed.Reclamation.Step.high_monotone`). Without the source and stream
  check a foreign cursor gets a page (`foreign_cursor_control`).
* Loading: payloads load after the published-state read lock is released
  and the outbox never takes the write (publication) lock
  (`loads_after_release`, `never_writes`; `lock_control`), and a failed load
  returns an error instead of a page, so no resume position is published
  (`load_error_no_position`).
-/

namespace Logkeeper.Feed.Outbox

/-! ## Acceptance and retention times -/

/-- `AdvanceMeta` without the charge. -/
structure Meta where
  seq : Nat
  accepted : Int
  retained : Int
  deriving DecidableEq, Repr

/-- The floor, `last_at` and index of an `AdvanceShard`. -/
structure Shard where
  floor : Nat
  lastAt : Int
  index : List Meta
  deriving DecidableEq, Repr

/-- `AdvanceShard::new(at_us)`. -/
def Shard.new (t : Int) : Shard := ⟨0, t, []⟩

/-- `AdvanceShard::push`: `last_at` becomes the running maximum and the entry
keeps its own acceptance time. -/
def Shard.push (sh : Shard) (seq : Nat) (t : Int) : Shard :=
  ⟨sh.floor, max sh.lastAt t, sh.index ++ [⟨seq, t, max sh.lastAt t⟩]⟩

/-- The last sequence of an index above floor `p`. -/
def lastSeq : Nat → List Meta → Nat
  | p, [] => p
  | _, m :: ms => lastSeq m.seq ms

/-- `AdvanceShard::high`. -/
def Shard.high (sh : Shard) : Nat := lastSeq sh.floor sh.index

/-- `AdvanceShard::evict` pops `n` entries from the front; the floor becomes
the last popped sequence. -/
def Shard.evict (sh : Shard) (n : Nat) : Shard :=
  ⟨lastSeq sh.floor (sh.index.take n), sh.lastAt, sh.index.drop n⟩

/-- `read_index`: every sequence exceeds the previous one, from the floor. -/
def Ascending : Nat → List Meta → Prop
  | _, [] => True
  | p, m :: ms => p < m.seq ∧ Ascending m.seq ms

/-- `read_index`: the retention time is the maximum of the previous one and
the entry's acceptance time. -/
def PrevOk : Option Int → Meta → Prop
  | none, _ => True
  | some r, m => m.retained = max r m.accepted

/-- `read_index`'s per-record time checks. -/
def Chain : Option Int → List Meta → Prop
  | _, [] => True
  | q, m :: ms => m.accepted ≤ m.retained ∧ PrevOk q m ∧ Chain (some m.retained) ms

/-- The last retention time of an index, after `q`. -/
def lastRet : Option Int → List Meta → Option Int
  | q, [] => q
  | _, m :: ms => lastRet (some m.retained) ms

/-- The checks `read_index` applies to a checkpoint image of the shard. -/
structure Shard.Valid (sh : Shard) : Prop where
  asc : Ascending sh.floor sh.index
  chain : Chain none sh.index
  last : ∀ r, lastRet none sh.index = some r → r = sh.lastAt

theorem ascending_cons {p : Nat} {m : Meta} {ms : List Meta} :
    Ascending p (m :: ms) ↔ p < m.seq ∧ Ascending m.seq ms := Iff.rfl

theorem chain_cons {q : Option Int} {m : Meta} {ms : List Meta} :
    Chain q (m :: ms) ↔ m.accepted ≤ m.retained ∧ PrevOk q m ∧ Chain (some m.retained) ms := Iff.rfl

theorem lastRet_snoc : ∀ (q : Option Int) (l : List Meta) (m : Meta),
    lastRet q (l ++ [m]) = some m.retained
  | _, [], _ => rfl
  | _, x :: xs, m => lastRet_snoc (some x.retained) xs m

theorem lastRet_append : ∀ (q : Option Int) (l1 l2 : List Meta),
    lastRet q (l1 ++ l2) = lastRet (lastRet q l1) l2
  | _, [], _ => rfl
  | _, x :: xs, l2 => lastRet_append (some x.retained) xs l2

theorem lastRet_cons_indep (q q' : Option Int) (m : Meta) (ms : List Meta) :
    lastRet q (m :: ms) = lastRet q' (m :: ms) := rfl

theorem ascending_snoc : ∀ (p : Nat) (l : List Meta) (m : Meta), Ascending p l →
    lastSeq p l < m.seq → Ascending p (l ++ [m])
  | _, [], _, _, lt => ascending_cons.mpr ⟨lt, trivial⟩
  | _, x :: xs, m, h, lt =>
    ascending_cons.mpr ⟨(ascending_cons.mp h).1, ascending_snoc x.seq xs m (ascending_cons.mp h).2 lt⟩

theorem chain_snoc : ∀ (q : Option Int) (l : List Meta) (m : Meta), Chain q l →
    m.accepted ≤ m.retained → PrevOk (lastRet q l) m → Chain q (l ++ [m])
  | _, [], _, _, le, ok => chain_cons.mpr ⟨le, ok, trivial⟩
  | _, x :: xs, m, h, le, ok =>
    chain_cons.mpr ⟨(chain_cons.mp h).1, (chain_cons.mp h).2.1,
      chain_snoc (some x.retained) xs m (chain_cons.mp h).2.2 le ok⟩

theorem ascending_drop : ∀ (n p : Nat) (l : List Meta), Ascending p l →
    Ascending (lastSeq p (l.take n)) (l.drop n)
  | 0, _, _, h => h
  | _ + 1, _, [], _ => trivial
  | n + 1, _, x :: xs, h => ascending_drop n x.seq xs (ascending_cons.mp h).2

theorem chain_weaken : ∀ (q : Option Int) (l : List Meta), Chain q l → Chain none l
  | _, [], _ => trivial
  | _, _ :: _, h => chain_cons.mpr ⟨(chain_cons.mp h).1, trivial, (chain_cons.mp h).2.2⟩

theorem chain_drop : ∀ (n : Nat) (q : Option Int) (l : List Meta), Chain q l → Chain none (l.drop n)
  | 0, q, l, h => chain_weaken q l h
  | _ + 1, _, [], _ => trivial
  | n + 1, _, x :: xs, h => chain_drop n (some x.retained) xs (chain_cons.mp h).2.2

theorem new_valid (t : Int) : (Shard.new t).Valid where
  asc := trivial
  chain := trivial
  last := fun r e => by
    have e2 : (none : Option Int) = some r := e
    cases e2

/-- `record_at` pushes only a sequence above the shard's high water. -/
theorem push_valid {sh : Shard} (h : sh.Valid) {seq : Nat} (fresh : sh.high < seq) (t : Int) :
    (sh.push seq t).Valid where
  asc := ascending_snoc sh.floor sh.index (⟨seq, t, max sh.lastAt t⟩ : Meta) h.asc fresh
  chain := by
    refine chain_snoc none sh.index (⟨seq, t, max sh.lastAt t⟩ : Meta) h.chain
      (Int.le_max_right ..) ?_
    cases e : lastRet none sh.index with
    | none => exact trivial
    | some r =>
      have same : r = sh.lastAt := h.last r e
      subst same
      exact rfl
  last := by
    intro r e
    have e' : lastRet none (sh.index ++ [(⟨seq, t, max sh.lastAt t⟩ : Meta)]) = some r := e
    rw [lastRet_snoc] at e'
    exact (Option.some.inj e').symm

theorem evict_valid {sh : Shard} (h : sh.Valid) (n : Nat) : (sh.evict n).Valid where
  asc := ascending_drop n sh.floor sh.index h.asc
  chain := chain_drop n none sh.index h.chain
  last := by
    intro r e
    have e' : lastRet none (sh.index.drop n) = some r := e
    cases hd : sh.index.drop n with
    | nil =>
      rw [hd] at e'
      have e2 : (none : Option Int) = some r := e'
      cases e2
    | cons m ms =>
      have parts := lastRet_append none (sh.index.take n) (sh.index.drop n)
      rw [List.take_append_drop, hd] at parts
      rw [hd] at e'
      apply h.last r
      rw [parts]
      exact (lastRet_cons_indep _ none m ms).trans e'

/-- The pushed entry keeps its own acceptance time, even below `last_at`. -/
theorem push_exact (sh : Shard) (seq : Nat) (t : Int) :
    (sh.push seq t).index = sh.index ++ [⟨seq, t, max sh.lastAt t⟩] := rfl

theorem push_keeps {sh : Shard} {m : Meta} (mem : m ∈ sh.index) (seq : Nat) (t : Int) :
    m ∈ (sh.push seq t).index :=
  List.mem_append.mpr (Or.inl mem)

/-- Eviction keeps every surviving entry, times included. -/
theorem evict_keeps {sh : Shard} {n : Nat} {m : Meta} (mem : m ∈ (sh.evict n).index) :
    m ∈ sh.index :=
  List.mem_of_mem_drop mem

/-- Retention times never decrease along the index: the front entry's bounds
every later one, so `deadline` (the front's retention time plus
`RETENTION_US`) evicts in retention order. -/
theorem chain_head_le : ∀ (q : Option Int) (m : Meta) (l : List Meta), Chain q (m :: l) →
    ∀ x ∈ l, m.retained ≤ x.retained
  | _, _, [], _, _, mem => by simp at mem
  | _, m, y :: ys, h, x, mem => by
    have tail := (chain_cons.mp h).2.2
    have hy : y.retained = max m.retained y.accepted := (chain_cons.mp tail).2.1
    have my : m.retained ≤ y.retained := by
      rw [hy]
      exact Int.le_max_left ..
    rcases List.mem_cons.mp mem with e | rest
    · rw [e]
      exact my
    · exact Int.le_trans my (chain_head_le (some m.retained) y ys tail x rest)

/-- `OutboxAdvance::accepted_at_us` is the entry's acceptance time. -/
def served (m : Meta) : Int := m.accepted

/-- Control: serving the retention time instead. -/
def servedRetention (m : Meta) : Int := m.retained

/-- After a clock rollback from 10 to 5, the second entry was accepted at 5
but retained from 10. -/
theorem rollback_control :
    (((Shard.new 0).push 1 10).push 2 5).index.map served = [10, 5] ∧
      (((Shard.new 0).push 1 10).push 2 5).index.map servedRetention = [10, 10] := by
  decide

/-! ## Publication after sync and replay -/

/-- The durable and published frames and the failure latch of the group commit. -/
structure Wal (F : Type) where
  durable : List F
  published : List F
  failed : Bool

/-- `flush`: write and sync the batch, then apply it to the published state;
a failed write or sync latches and publishes nothing. -/
def flush {F : Type} (w : Wal F) (batch : List F) (synced : Bool) : Wal F :=
  if w.failed = true then w
  else if synced = true then ⟨w.durable ++ batch, w.published ++ batch, false⟩
  else ⟨w.durable, w.published, true⟩

theorem flush_published {F : Type} {w : Wal F} (h : w.published = w.durable) (batch : List F)
    (synced : Bool) : (flush w batch synced).published = (flush w batch synced).durable := by
  unfold flush
  by_cases hf : w.failed = true
  · rw [if_pos hf]
    exact h
  · rw [if_neg hf]
    by_cases hs : synced = true
    · rw [if_pos hs]
      show w.published ++ batch = w.durable ++ batch
      rw [h]
    · rw [if_neg hs]
      exact h

/-- Control: publish the batch before the sync completes. -/
def flushEarly {F : Type} (w : Wal F) (batch : List F) (synced : Bool) : Wal F :=
  if synced = true then ⟨w.durable ++ batch, w.published ++ batch, w.failed⟩
  else ⟨w.durable, w.published ++ batch, true⟩

/-- A failed sync publishes nothing; publishing early exposes a frame the WAL
does not hold. -/
theorem early_publish_control :
    (flush (⟨[], [], false⟩ : Wal Nat) [1] false).published = [] ∧
      (flushEarly (⟨[], [], false⟩ : Wal Nat) [1] false).published = [1] ∧
      (flushEarly (⟨[], [], false⟩ : Wal Nat) [1] false).durable = [] := by
  decide

/-- One shard's `Change::Advance` frame: the sequence `from_event` assigned
and the acceptance time `at_us`. -/
structure Frame where
  seq : Nat
  t : Int

/-- `record_at(sequence, ..., at_us)` on the frame's shard. -/
def applyFrame (sh : Shard) (f : Frame) : Shard := sh.push f.seq f.t

def replay (sh : Shard) (fs : List Frame) : Shard := fs.foldl applyFrame sh

/-- Reopen replays exactly the frames the live keeper published. -/
theorem replay_reproduces {w : Wal Frame} (h : w.published = w.durable) (sh : Shard) :
    replay sh w.durable = replay sh w.published := by
  rw [h]

def stamp (m : Meta) : Nat × Int := (m.seq, m.accepted)

def frameStamp (f : Frame) : Nat × Int := (f.seq, f.t)

/-- Replay records each frame's own sequence and acceptance time. -/
theorem replay_stamps (fs : List Frame) : ∀ sh : Shard,
    (replay sh fs).index.map stamp = sh.index.map stamp ++ fs.map frameStamp := by
  induction fs with
  | nil =>
    intro sh
    show sh.index.map stamp = sh.index.map stamp ++ []
    rw [List.append_nil]
  | cons f fs ih =>
    intro sh
    show (replay (applyFrame sh f) fs).index.map stamp = sh.index.map stamp ++ (f :: fs).map frameStamp
    rw [ih]
    show (sh.index ++ [(⟨f.seq, f.t, max sh.lastAt f.t⟩ : Meta)]).map stamp ++ fs.map frameStamp =
      sh.index.map stamp ++ (f :: fs).map frameStamp
    rw [List.map_append, List.append_assoc]
    rfl

/-! ## Pages -/

/-- `OutboxPosition`. -/
structure Pos (Src Str : Type) where
  source : Src
  incarnation : Nat
  stream : Str
  offset : Nat
  deriving DecidableEq, Repr

/-- `Selection`: the selected sequences and the resume position, or a gap. -/
inductive Sel (Src Str : Type) where
  | page (entries : List Nat) (resume : Pos Src Str)
  | gap (floor : Pos Src Str)
  deriving DecidableEq, Repr

def Sel.pos {Src Str : Type} : Sel Src Str → Pos Src Str
  | .page _ r => r
  | .gap f => f

section Select

variable {Src Str : Type} [DecidableEq Src] [DecidableEq Str]

/-- The cursor names another stream or source. -/
def foreign (source : Src) (stream : Str) : Option (Pos Src Str) → Bool
  | none => false
  | some p => decide (p.stream ≠ stream ∨ p.source ≠ source)

/-- The cursor names another incarnation. -/
def stale (gen : Nat) : Option (Pos Src Str) → Bool
  | none => false
  | some p => decide (p.incarnation ≠ gen)

def offsetOf (after : Option (Pos Src Str)) : Nat := (after.map Pos.offset).getD 0

/-- `entries.last().map_or(if limit == 0 { offset } else { high }, ..)`. -/
def resumeAt (limit high o : Nat) (entries : List Nat) : Nat :=
  entries.getLast?.getD (if limit = 0 then o else high)

/-- `AdvanceFeed::select_outbox`; `none` is the `InvalidInput` error, `valid`
is `stream.valid()`, `floor` the interval floor `ScopeFeed::floor` and `pick o`
the sequences `ScopeFeed::select` returns after offset `o` for this limit. -/
def selectOutbox (gen : Nat) (source : Src) (stream : Str) (valid : Bool)
    (after : Option (Pos Src Str)) (limit floor high : Nat) (pick : Nat → List Nat) :
    Option (Sel Src Str) :=
  if valid = false ∨ foreign source stream after = true then none
  else if offsetOf after < floor ∨ high < offsetOf after ∨ stale gen after = true then
    some (.gap ⟨source, gen, stream, floor⟩)
  else
    some (.page (pick (offsetOf after))
      ⟨source, gen, stream, resumeAt limit high (offsetOf after) (pick (offsetOf after))⟩)

theorem refuses_foreign {gen : Nat} {source : Src} {stream : Str} {valid : Bool} {p : Pos Src Str}
    {after : Option (Pos Src Str)} (hp : after = some p) (h : p.stream ≠ stream ∨ p.source ≠ source)
    (limit floor high : Nat) (pick : Nat → List Nat) :
    selectOutbox gen source stream valid after limit floor high pick = none := by
  have hf : foreign source stream after = true := by
    rw [hp]
    exact decide_eq_true h
  unfold selectOutbox
  exact if_pos (Or.inr hf)

/-- Every returned position names the requesting source, the current
incarnation and the requested stream, and a cursor is answered only for its
own source and stream. -/
theorem selection_bound {gen : Nat} {source : Src} {stream : Str} {valid : Bool}
    {after : Option (Pos Src Str)} {limit floor high : Nat} {pick : Nat → List Nat} {s : Sel Src Str}
    (h : selectOutbox gen source stream valid after limit floor high pick = some s) :
    s.pos.source = source ∧ s.pos.incarnation = gen ∧ s.pos.stream = stream ∧
      ∀ p, after = some p → p.source = source ∧ p.stream = stream := by
  unfold selectOutbox at h
  by_cases c1 : valid = false ∨ foreign source stream after = true
  · rw [if_pos c1] at h
    cases h
  · rw [if_neg c1] at h
    have own : ∀ p, after = some p → p.source = source ∧ p.stream = stream := by
      intro p hp
      have nd : ¬ (p.stream ≠ stream ∨ p.source ≠ source) := fun hx =>
        c1 (Or.inr (by rw [hp]; exact decide_eq_true hx))
      exact ⟨Decidable.byContradiction (fun ne => nd (Or.inr ne)),
        Decidable.byContradiction (fun ne => nd (Or.inl ne))⟩
    by_cases c2 : offsetOf after < floor ∨ high < offsetOf after ∨ stale gen after = true
    · rw [if_pos c2] at h
      obtain rfl := Option.some.inj h
      exact ⟨rfl, rfl, rfl, own⟩
    · rw [if_neg c2] at h
      obtain rfl := Option.some.inj h
      exact ⟨rfl, rfl, rfl, own⟩

/-- A cursor below the interval floor, above the scope high water or of
another incarnation gets a gap at the floor. -/
theorem outside_gap {gen : Nat} {source : Src} {stream : Str} {valid : Bool}
    {after : Option (Pos Src Str)} {limit floor high : Nat} {pick : Nat → List Nat}
    (ok : ¬ (valid = false ∨ foreign source stream after = true))
    (out : offsetOf after < floor ∨ high < offsetOf after ∨ stale gen after = true) :
    selectOutbox gen source stream valid after limit floor high pick =
      some (.gap ⟨source, gen, stream, floor⟩) := by
  unfold selectOutbox
  rw [if_neg ok, if_pos out]

/-- Inside the retained prefix the page resumes at `resumeAt`. -/
theorem inside_page {gen : Nat} {source : Src} {stream : Str} {valid : Bool}
    {after : Option (Pos Src Str)} {limit floor high : Nat} {pick : Nat → List Nat}
    (ok : ¬ (valid = false ∨ foreign source stream after = true))
    (inside : ¬ (offsetOf after < floor ∨ high < offsetOf after ∨ stale gen after = true)) :
    selectOutbox gen source stream valid after limit floor high pick =
      some (.page (pick (offsetOf after))
        ⟨source, gen, stream, resumeAt limit high (offsetOf after) (pick (offsetOf after))⟩) := by
  unfold selectOutbox
  rw [if_neg ok, if_neg inside]

end Select

theorem resume_entries {limit high o x : Nat} {entries : List Nat} (h : entries.getLast? = some x) :
    resumeAt limit high o entries = x :=
  congrArg (fun v : Option Nat => v.getD (if limit = 0 then o else high)) h

/-- A positive-limit empty page advances to the published scope high water. -/
theorem resume_empty_positive {limit : Nat} (h : limit ≠ 0) (high o : Nat) :
    resumeAt limit high o [] = high :=
  show (if limit = 0 then o else high) = high from if_neg h

/-- A zero-limit page keeps its position (`ScopeFeed::select` and, since
ed7c9d5e, `RangeIndex::first` return nothing for it). -/
theorem resume_zero (high o : Nat) : resumeAt 0 high o [] = o := rfl

/-- Control: `select_outbox` without the source and stream check. -/
def selectNoCheck (gen : Nat) (source : Nat) (stream : Nat) (valid : Bool)
    (after : Option (Pos Nat Nat)) (limit floor high : Nat) (pick : Nat → List Nat) :
    Option (Sel Nat Nat) :=
  if valid = false then none
  else if offsetOf after < floor ∨ high < offsetOf after ∨ stale gen after = true then
    some (.gap ⟨source, gen, stream, floor⟩)
  else
    some (.page (pick (offsetOf after))
      ⟨source, gen, stream, resumeAt limit high (offsetOf after) (pick (offsetOf after))⟩)

/-- A cursor of stream 9 reused on stream 7 is refused; without the check it
gets a page of stream 7 resumed from stream 9's offset. -/
theorem foreign_cursor_control :
    selectOutbox 0 (1 : Nat) (7 : Nat) true (some ⟨1, 0, 9, 0⟩ : Option (Pos Nat Nat)) 1 0 5
        (fun _ => []) = none ∧
      selectNoCheck 0 1 7 true (some ⟨1, 0, 9, 0⟩) 1 0 5 (fun _ => []) =
        some (.page [] ⟨1, 0, 7, 5⟩) := by
  decide

/-! ## Loading -/

/-- `OutboxSelection::load` over the selected sequences: `collect` stops at
the first error; `none` is an I/O error. -/
def loadAll {α : Type} (load : Nat → Option α) : List Nat → Option (List α)
  | [] => some []
  | s :: ss => (load s).bind (fun a => (loadAll load ss).map (a :: ·))

/-- `OutboxRead`. -/
inductive Read (α Src Str : Type) where
  | page (entries : List α) (resume : Pos Src Str)
  | gap (floor : Pos Src Str)

def loadSel {α Src Str : Type} (load : Nat → Option α) : Sel Src Str → Option (Read α Src Str)
  | .gap f => some (.gap f)
  | .page es r => (loadAll load es).map (fun xs => .page xs r)

theorem loadAll_none {α : Type} (load : Nat → Option α) {s : Nat} (broken : load s = none) :
    ∀ es : List Nat, s ∈ es → loadAll load es = none
  | [], mem => by simp at mem
  | x :: xs, mem => by
    show (load x).bind (fun a => (loadAll load xs).map (a :: ·)) = none
    cases hx : load x with
    | none => rfl
    | some a =>
      rcases List.mem_cons.mp mem with e | rest
      · rw [← e, broken] at hx
        cases hx
      · show (loadAll load xs).map (a :: ·) = none
        exact congrArg (Option.map (a :: ·)) (loadAll_none load broken xs rest)

/-- A failed payload load returns an error, never a page with a resume position. -/
theorem load_error_no_position {α Src Str : Type} (load : Nat → Option α) {es : List Nat}
    {s : Nat} (mem : s ∈ es) (broken : load s = none) (r : Pos Src Str) :
    loadSel load (.page es r) = none :=
  congrArg (Option.map (fun xs => Read.page xs r)) (loadAll_none load broken es mem)

/-! ## Locks -/

inductive Step where
  | readPublished
  | select
  | release
  | load
  | writePublished
  deriving DecidableEq, Repr

/-- Whether a payload load happens while a published-state lock is held. -/
def loadsUnderLock : Bool → List Step → Bool
  | _, [] => false
  | _, .readPublished :: rest => loadsUnderLock true rest
  | _, .writePublished :: rest => loadsUnderLock true rest
  | _, .release :: rest => loadsUnderLock false rest
  | held, .load :: rest => held || loadsUnderLock held rest
  | held, .select :: rest => loadsUnderLock held rest

/-- `SegmentStore::advance_outbox`: select under `published.read()`, drop the
guard at the end of the block, then `selected.load()`. -/
def outboxSteps : List Step := [.readPublished, .select, .release, .load]

theorem loads_after_release : loadsUnderLock false outboxSteps = false := by decide

/-- The outbox never takes the lock `flush` publishes under. -/
theorem never_writes : Step.writePublished ∉ outboxSteps := by decide

/-- Control: loading inside the guarded block. -/
theorem lock_control :
    loadsUnderLock false [.readPublished, .select, .load, .release] = true := by decide

end Logkeeper.Feed.Outbox
