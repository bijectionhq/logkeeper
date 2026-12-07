namespace Logkeeper.Feed.SourceTime

/-! POOLFEED-OWNER-SOURCE-TIME: a source watermark closes a numbered WAL prefix.

A projection of `Committer::{decide,source_cut}` in `keeper/src/store/commit.rs`
(the scope's `advance_high` as `Change::from_event` raises it for every
decided observation), of `SegmentStore::source_watermark` in
`keeper/src/store.rs`, and of `StreamWal::{stage,watermark,close_time,replay,
head,save_head}` in `keeper/src/store/source_wal.rs`.

The committer keeps, for one scope, its published offset, the offsets of the
batch being synced and of the batch being staged, and `advance_high`. The
source WAL of one stream keeps its head (numbered high water, the scope
offset its numbered prefix covers, the time floor), the durable copy of the
head, and the stored assignments `(offset, time)` of sequences `1..high` in
order. The outbox is the list of synced observations `(offset, acceptance
time)`; one outbox read after the head's offset returns every synced
observation up to the `through` offset it reports (a contiguous read), and
`through` never passes the outbox tail. `stage` writes the assignment pages
and then saves the head (POOLFEED-OWNER-SOURCE orders those writes); the
projection writes both at once.

Scope edges. Retention floors, gap reservation and page unlinking are
POOLFEED-OWNER-SOURCE and POOLFEED-OWNER-FLOORS; the cut's identity and scope
checks are POOLFEED-OWNER-SAMPLED-CUT; range bounds and markers are
LKVIEW-RANGE. -/

/-! ## The scope cut includes both WAL buffers -/

structure Queue where
  published : Nat
  syncing : List Nat
  staged : List Nat
  high : Nat
  deriving DecidableEq, Repr

/-- Every decided offset in either buffer is at or below `advance_high`. -/
def Covers (q : Queue) : Prop := ∀ o ∈ q.syncing ++ q.staged, o ≤ q.high

/-- `decide` stages one observation and raises `advance_high`. -/
def decideObs (q : Queue) (o : Nat) : Queue := { q with staged := q.staged ++ [o], high := max q.high o }

/-- The writer takes the staged batch to sync. -/
def startSync (q : Queue) : Queue := { q with syncing := q.syncing ++ q.staged, staged := [] }

/-- The synced batch is published. -/
def finishSync (q : Queue) (p : Nat) : Queue := { q with syncing := [], published := max q.published p }

/-- `Committer::source_cut`: `advance_high`, read under the queue lock only. -/
def sourceCut (q : Queue) : Nat := q.high

theorem decide_covers (q : Queue) (o : Nat) (c : Covers q) : Covers (decideObs q o) := by
  intro x hx
  show x ≤ max q.high o
  have hx' : x ∈ q.syncing ++ q.staged ∨ x = o := by
    have : x ∈ q.syncing ++ (q.staged ++ [o]) := hx
    rcases List.mem_append.mp this with a | b
    · exact Or.inl (List.mem_append_left _ a)
    · rcases List.mem_append.mp b with b1 | b2
      · exact Or.inl (List.mem_append_right _ b1)
      · exact Or.inr (List.mem_singleton.mp b2)
  rcases hx' with old | new
  · exact Nat.le_trans (c x old) (Nat.le_max_left _ _)
  · rw [new]
    exact Nat.le_max_right _ _

theorem startSync_covers (q : Queue) (c : Covers q) : Covers (startSync q) := by
  intro x hx
  have : x ∈ (q.syncing ++ q.staged) ++ [] := hx
  rw [List.append_nil] at this
  exact c x this

theorem finishSync_covers (q : Queue) (p : Nat) (c : Covers q) : Covers (finishSync q p) := by
  intro x hx
  have : x ∈ [] ++ q.staged := hx
  rw [List.nil_append] at this
  exact c x (List.mem_append_right _ this)

/-- Sampling a scope cut includes the staged observations in both WAL
buffers, even while a batch is syncing. -/
theorem cut_includes_both_buffers (q : Queue) (c : Covers q) :
    (∀ o ∈ q.syncing, o ≤ sourceCut q) ∧ (∀ o ∈ q.staged, o ≤ sourceCut q) :=
  ⟨fun o h => c o (List.mem_append_left _ h), fun o h => c o (List.mem_append_right _ h)⟩

/-! ## Numbering closes a prefix -/

structure Obs where
  offset : Nat
  acceptedAt : Int
  deriving DecidableEq, Repr

structure Head where
  high : Nat
  offset : Nat
  timeFloor : Int
  deriving DecidableEq, Repr

structure Wal where
  head : Head
  durable : Head
  assigned : List (Nat × Int)
  deriving DecidableEq, Repr

def pageOf (outbox : List Obs) (after through : Nat) : List Obs :=
  outbox.filter (fun e => decide (after < e.offset) && decide (e.offset ≤ through))

/-- `stage`: number every synced observation after the head's offset
through `through`, each at its acceptance time raised to the time floor,
then save the head. -/
def stage (w : Wal) (outbox : List Obs) (through : Nat) : Wal :=
  let page := pageOf outbox w.head.offset through
  let head' : Head := { w.head with high := w.head.high + page.length, offset := through }
  { head := head', durable := head',
    assigned := w.assigned ++ page.map (fun e => (e.offset, max e.acceptedAt w.head.timeFloor)) }

/-- Every synced observation at or below the head's offset is numbered. -/
def Numbered (w : Wal) (outbox : List Obs) : Prop :=
  ∀ e ∈ outbox, e.offset ≤ w.head.offset → e.offset ∈ w.assigned.map Prod.fst

theorem stage_numbered (w : Wal) (outbox : List Obs) (through : Nat) (n : Numbered w outbox)
    (forward : w.head.offset ≤ through) : Numbered (stage w outbox through) outbox := by
  intro e he le
  have le' : e.offset ≤ through := le
  show e.offset ∈ (w.assigned ++ (pageOf outbox w.head.offset through).map
    (fun e => (e.offset, max e.acceptedAt w.head.timeFloor))).map Prod.fst
  rw [List.map_append]
  by_cases old : e.offset ≤ w.head.offset
  · exact List.mem_append_left _ (n e he old)
  · apply List.mem_append_right
    have inPage : e ∈ pageOf outbox w.head.offset through := by
      unfold pageOf
      apply List.mem_filter.mpr
      refine ⟨he, ?_⟩
      simp only [Bool.and_eq_true, decide_eq_true_eq]
      exact ⟨Nat.lt_of_not_le old, le'⟩
    rw [List.map_map]
    exact List.mem_map.mpr ⟨e, inPage, rfl⟩

/-- `stage` only appends: every earlier assignment, time included, is kept,
so a replay of an earlier sequence returns the same evidence and time. -/
theorem stage_keeps_assignments (w : Wal) (outbox : List Obs) (through : Nat) :
    ∃ added, (stage w outbox through).assigned = w.assigned ++ added :=
  ⟨_, rfl⟩

/-- A new assignment is never below the time floor, whatever the acceptance
time (the wall clock may have rolled back). -/
theorem staged_at_or_above_floor (w : Wal) (outbox : List Obs) (through : Nat) {x : Nat × Int}
    (hx : x ∈ (stage w outbox through).assigned) (fresh : x ∉ w.assigned) : w.head.timeFloor ≤ x.2 := by
  have : x ∈ w.assigned ++ (pageOf outbox w.head.offset through).map
      (fun e => (e.offset, max e.acceptedAt w.head.timeFloor)) := hx
  rcases List.mem_append.mp this with old | new
  · exact absurd old fresh
  · obtain ⟨e, _, he⟩ := List.mem_map.mp new
    rw [← he]
    exact Int.le_max_right _ _

theorem stage_saves (w : Wal) (outbox : List Obs) (through : Nat) :
    (stage w outbox through).durable = (stage w outbox through).head := rfl

/-! ## The published time is durable and monotone -/

/-- `watermark` and `close_time`: certify only a covered cut; raise and save
the time floor before returning it. -/
def close (w : Wal) (cutOffset : Nat) (atUs : Int) : Option Int × Wal :=
  if w.head.offset < cutOffset then (none, w)
  else if w.head.timeFloor < atUs then
    (some atUs, { w with head := { w.head with timeFloor := atUs }, durable := { w.head with timeFloor := atUs } })
  else (some w.head.timeFloor, w)

/-- `head`: a reopen reads the durable head. -/
def reopen (w : Wal) : Wal := { w with head := w.durable }

/-- A watermark is returned only when the numbered prefix covers the cut's
offset; its time is at least the sampled time and the previous floor, and it
is the durable time floor when returned. -/
theorem close_publishes_durably {w w' : Wal} {cutOffset : Nat} {atUs t : Int} (synced : w.durable = w.head)
    (h : close w cutOffset atUs = (some t, w')) :
    cutOffset ≤ w.head.offset ∧ atUs ≤ t ∧ w.head.timeFloor ≤ t ∧ w'.durable.timeFloor = t ∧ w'.durable = w'.head ∧
      w'.assigned = w.assigned ∧ w'.head.offset = w.head.offset := by
  unfold close at h
  by_cases c : w.head.offset < cutOffset
  · rw [if_pos c] at h
    simp at h
  · rw [if_neg c] at h
    have cover : cutOffset ≤ w.head.offset := Nat.not_lt.mp c
    by_cases r : w.head.timeFloor < atUs
    · rw [if_pos r] at h
      simp only [Prod.mk.injEq, Option.some.injEq] at h
      obtain ⟨ht, hw⟩ := h
      subst ht
      subst hw
      exact ⟨cover, Int.le_refl _, Int.le_of_lt r, rfl, rfl, rfl, rfl⟩
    · rw [if_neg r] at h
      simp only [Prod.mk.injEq, Option.some.injEq] at h
      obtain ⟨ht, hw⟩ := h
      subst ht
      subst hw
      exact ⟨cover, Int.not_lt.mp r, Int.le_refl _, by rw [synced], synced, rfl, rfl⟩

/-- After a watermark, a reopen and a later numbering turn, every new
assignment carries at least the published time, even after a clock rollback;
the earlier assignments are unchanged. -/
theorem later_assignments_after_published {w w' : Wal} {cutOffset : Nat} {atUs t : Int} (synced : w.durable = w.head)
    (h : close w cutOffset atUs = (some t, w')) (outbox : List Obs) (through : Nat) {x : Nat × Int}
    (hx : x ∈ (stage (reopen w') outbox through).assigned) (fresh : x ∉ w'.assigned) : t ≤ x.2 := by
  obtain ⟨_, _, _, dur, _, _, _⟩ := close_publishes_durably synced h
  have := staged_at_or_above_floor (reopen w') outbox through hx fresh
  have floor : (reopen w').head.timeFloor = t := dur
  rw [floor] at this
  exact this

/-! ## No source I/O in Append admission or publication -/

inductive Lock where
  | queue
  | published
  | segmentFiles
  | sourceStripe
  | sourceFiles
  deriving DecidableEq, Repr

/-- `Committer::decide` (Append admission): the queue lock, then a wait for
its durable ticket. -/
def admitLocks : List Lock := [.queue]

/-- The WAL writer publishing a synced batch. -/
def publishLocks : List Lock := [.queue, .segmentFiles, .published]

/-- `Committer::source_cut`. -/
def cutLocks : List Lock := [.queue]

theorem cut_needs_no_source_io :
    Lock.sourceStripe ∉ admitLocks ++ publishLocks ++ cutLocks ∧ Lock.sourceFiles ∉ admitLocks ++ publishLocks ++ cutLocks := by
  decide

/-! ## Mutation controls -/

section Controls

def busy : Queue := ⟨5, [7], [9], 9⟩

/-- Sample only the published offset while a batch is syncing. -/
def sourceCutPublished (q : Queue) : Nat := q.published

theorem control_published_only :
    Covers busy ∧ sourceCut busy = 9 ∧ sourceCutPublished busy = 5 ∧ 7 ∈ busy.syncing ∧ ¬ (7 ≤ sourceCutPublished busy) := by
  refine ⟨?_, rfl, rfl, by decide, by decide⟩
  intro x hx
  have : x ∈ [7, 9] := hx
  show x ≤ 9
  simp at this
  rcases this with e | e <;> subst e <;> decide

def w0 : Wal := ⟨⟨0, 0, 100⟩, ⟨0, 0, 100⟩, []⟩
def outbox2 : List Obs := [⟨1, 10⟩, ⟨2, 50⟩]

/-- Close a partially numbered prefix: advance the covered offset past the
entries a bounded page numbered. -/
def stagePartial (w : Wal) (outbox : List Obs) (through limit : Nat) : Wal :=
  let page := (pageOf outbox w.head.offset through).take limit
  let head' : Head := { w.head with high := w.head.high + page.length, offset := through }
  { head := head', durable := head',
    assigned := w.assigned ++ page.map (fun e => (e.offset, max e.acceptedAt w.head.timeFloor)) }

theorem control_partial_prefix :
    (stagePartial w0 outbox2 2 1).head.offset = 2 ∧ 2 ∉ (stagePartial w0 outbox2 2 1).assigned.map Prod.fst ∧
      2 ∈ (stage w0 outbox2 2).assigned.map Prod.fst := by
  decide

/-- Skip the time-floor sync: return the raised time without saving it. -/
def closeNoSync (w : Wal) (cutOffset : Nat) (atUs : Int) : Option Int × Wal :=
  if w.head.offset < cutOffset then (none, w)
  else (some (max w.head.timeFloor atUs), { w with head := { w.head with timeFloor := max w.head.timeFloor atUs } })

def w2 : Wal := stage w0 [⟨1, 10⟩] 1

theorem control_skip_sync :
    (closeNoSync w2 1 300).1 = some 300 ∧
      (stage (reopen (closeNoSync w2 1 300).2) outbox2 2).assigned = [(1, 100), (2, 100)] ∧
      (close w2 1 300).1 = some 300 ∧
      (stage (reopen (close w2 1 300).2) outbox2 2).assigned = [(1, 100), (2, 300)] := by
  decide

/-- Stamp a new entry at its acceptance time, below the published time. -/
def stageRaw (w : Wal) (outbox : List Obs) (through : Nat) : Wal :=
  let page := pageOf outbox w.head.offset through
  let head' : Head := { w.head with high := w.head.high + page.length, offset := through }
  { head := head', durable := head', assigned := w.assigned ++ page.map (fun e => (e.offset, e.acceptedAt)) }

theorem control_below_published :
    (stageRaw w0 outbox2 2).assigned = [(1, 10), (2, 50)] ∧ (stage w0 outbox2 2).assigned = [(1, 100), (2, 100)] := by
  decide

/-- Recalculate an old entry's time on retry, from the current floor. -/
def replayRecalc (w : Wal) (outbox : List Obs) : List (Nat × Int) :=
  (pageOf outbox 0 w.head.offset).map (fun e => (e.offset, max e.acceptedAt w.head.timeFloor))

theorem control_recalculated_time :
    w2.assigned = [(1, 100)] ∧ replayRecalc (close w2 1 300).2 [⟨1, 10⟩] = [(1, 300)] := by
  decide

end Controls

end Logkeeper.Feed.SourceTime
