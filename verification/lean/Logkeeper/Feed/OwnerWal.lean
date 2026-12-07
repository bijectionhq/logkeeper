import Logkeeper.Feed.OwnerIndex

namespace Logkeeper.Feed.OwnerWal

/-! POOLFEED-OWNER-WAL: durable owner positions and checkpoint deltas.

A projection of `OwnerJournal::{open_with_sync,persist_with,writable,page}`
and `store/owner.rs::replay` (`keeper/src/store/owner.rs`), the header of
`store/owner/codec.rs` and the read paths of `OwnerJournals`
(`store/owner/incoming.rs`), over the owner state of
`Feed/OwnerIndex.lean`.

The journal (`Journal`) is generic in the owner state and the record type:
`disk` is the list of complete frames after the image, `synced` the length of
the prefix that a data sync covered, and `failed` the fence that `persist_with`
sets when a frame write or its sync fails. A torn frame is truncated by
`open_with_sync` and never replayed, so `disk` holds complete frames only.
Every mutation (`write`) runs the in-memory step first, then appends its
record and syncs; a mutation that changes no replayed state writes no record.
`replay` is `store/owner.rs::replay` on one decoded record; it returns `none`
when the record is refused (the journal then reports corruption).

Proved:
* `write_keeps`: a healthy journal stays healthy after an acknowledged
  mutation and is fenced after a failed one, provided each record replays to
  the live transition (`agree`) and an unrecorded mutation changes nothing
  (`quiet`). `read_reflects_synced`: every read (`page`, `position`,
  `replay_vector`, `replay_page`, all gated by `writable()`) returns the state
  replayed from the synced frames only; `acked_is_synced`: an acknowledged
  record lies in the synced prefix; `fenced_refuses`: a fenced journal neither
  writes nor reads.
* `open_binds`, `open_refuses_foreign`, `open_needs_sync`: opening an existing
  journal requires the current magic and this stream's and owner's header,
  keeps the stored generation, replays every complete frame, and syncs a
  nonempty tail before exposing it. `reopen_restores`: reopening a healthy
  journal restores its generation and its whole owner state, which includes
  source positions and times and the local and replicated checkpoint chains.
  `reopen_after_fence`: after a failed write, reopening exposes the synced
  state or that state with the one unsynced frame, and only after syncing it.
* `agree`/`quiet` for the recorded mutations of the order and checkpoint
  state: `accepted_replays`/`unrecorded_ingest_is_quiet` (`Record::Accepted`
  carries the owner position, and replay refuses a different one),
  `backfill_replays`/`unrecorded_backfill_is_quiet`,
  `watermark_replays`/`unrecorded_watermark_is_quiet`, and
  `checkpoint_replays`/`unrecorded_checkpoint_is_quiet`.
  `replayed_checkpoint_exact`: a replayed local checkpoint equals the record
  recomputed from its prefix, so it is valid for the note log and decodes to
  the exact prefix vector. `Record::Replica`, `Marker`, `Closed`,
  `CheckpointFloor` and `Prune` replay the same deterministic operation with
  the same recorded arguments.

Owner I/O and the segment WAL: `SegmentStore::step` dispatches every owner
request straight to `OwnerJournals`, which takes only its own mutexes and the
per-stream `owner.lock`; it never calls into `commit`. This clause is not
modelled in Lean. It is covered by the checked Rust control
`owner_io_completes_while_the_segment_wal_lock_is_held` in
`keeper/src/store/tests.rs` (13cbbfa6), no longer by inspection only: with the
commit queue and published state held (`Committer::hold_wal_locks`), owner
backfills, forwards, watermarks, a page read and the position complete within
the test timeout, so an owner path that took the segment WAL lock deadlocks
and fails the test.

Controls: `unsynced_read_control`, `renewed_generation_control`,
`foreign_header_control`, `unsynced_open_control`, `omitted_position_control`,
`omitted_delta_control`. -/

/-! ## The journal -/

section Journal

variable {State Rec : Type}

/-- Replay every frame from the image, refusing at the first refused record. -/
def replayAll (replay : State → Rec → Option State) : State → List Rec → Option State
  | s, [] => some s
  | s, r :: rs =>
    match replay s r with
    | none => none
    | some s' => replayAll replay s' rs

theorem replayAll_append (replay : State → Rec → Option State) (r : Rec) :
    ∀ (xs : List Rec) (s s1 : State), replayAll replay s xs = some s1 →
      replayAll replay s (xs ++ [r]) = replay s1 r
  | [], s, s1, h => by
    have e : s = s1 := Option.some.inj h
    subst e
    change replayAll replay s [r] = replay s r
    cases hr : replay s r with
    | none => simp [replayAll, hr]
    | some x => simp [replayAll, hr]
  | x :: xs, s, s1, h => by
    change replayAll replay s (x :: (xs ++ [r])) = replay s1 r
    cases hx : replay s x with
    | none => simp [replayAll, hx] at h
    | some s' =>
      have h' : replayAll replay s' xs = some s1 := by simpa [replayAll, hx] using h
      simp only [replayAll, hx]
      exact replayAll_append replay r xs s' s1 h'

theorem take_self {α : Type} : ∀ (l : List α), l.take l.length = l
  | [] => rfl
  | x :: xs => by
    show x :: xs.take xs.length = x :: xs
    rw [take_self xs]

theorem take_append_self {α : Type} (l : List α) (r : List α) : (l ++ r).take l.length = l := by
  induction l with
  | nil => rfl
  | cons x xs ih =>
    show x :: (xs ++ r).take xs.length = x :: xs
    rw [ih]

theorem drop_self {α : Type} : ∀ (l : List α), l.drop l.length = []
  | [] => rfl
  | _ :: xs => drop_self xs

theorem drop_append_self {α : Type} (l : List α) (r : List α) : (l ++ r).drop l.length = r := by
  induction l with
  | nil => rfl
  | cons x xs ih => exact ih

structure Journal (State Rec : Type) where
  generation : Nat
  image : State
  disk : List Rec
  synced : Nat
  state : State
  failed : Bool

/-- An open journal whose state is the replay of its frames, all synced. -/
abbrev Healthy (replay : State → Rec → Option State) (j : Journal State Rec) : Prop :=
  j.failed = false ∧ j.synced = j.disk.length ∧ replayAll replay j.image j.disk = some j.state

/-- A journal fenced by a failed write: the synced prefix replays to a state,
and at most the one unsynced frame follows it. -/
abbrev Fenced (replay : State → Rec → Option State) (j : Journal State Rec) : Prop :=
  j.failed = true ∧ j.synced ≤ j.disk.length ∧
    ∃ s0, replayAll replay j.image (j.disk.take j.synced) = some s0 ∧
      (j.disk.drop j.synced = [] ∨ ∃ r s1, j.disk.drop j.synced = [r] ∧ replay s0 r = some s1)

inductive Outcome where
  | acked
  | refused
  deriving DecidableEq, Repr

/-- `writable()`, the in-memory step to `next` with its `record`, then
`persist_with`: the frame (complete unless `torn`) and the data sync. -/
def Journal.write (j : Journal State Rec) (next : State) (record : Option Rec) (sync torn : Bool) :
    Outcome × Journal State Rec :=
  if j.failed = true then (.refused, j)
  else
    match record with
    | none => (.acked, { j with state := next })
    | some r =>
      if sync = true then (.acked, { j with disk := j.disk ++ [r], synced := j.synced + 1, state := next })
      else (.refused, { j with disk := if torn = true then j.disk else j.disk ++ [r], state := next, failed := true })

/-- Every read path checks `writable()` first. -/
def Journal.read (j : Journal State Rec) : Option State := if j.failed = true then none else some j.state

theorem write_keeps (replay : State → Rec → Option State) {j : Journal State Rec} (healthy : Healthy replay j)
    {next : State} {record : Option Rec} (sync torn : Bool)
    (quiet : record = none → next = j.state) (agree : ∀ r, record = some r → replay j.state r = some next) :
    ((j.write next record sync torn).1 = .acked → Healthy replay (j.write next record sync torn).2) ∧
      ((j.write next record sync torn).1 = .refused → Fenced replay (j.write next record sync torn).2) := by
  obtain ⟨ok, len, rep⟩ := healthy
  have nf : ¬ (j.failed = true) := by
    rw [ok]
    exact Bool.false_ne_true
  unfold Journal.write
  rw [if_neg nf]
  cases record with
  | none =>
    have e := quiet rfl
    dsimp only
    refine ⟨fun _ => ⟨ok, len, ?_⟩, fun h => by cases h⟩
    show replayAll replay j.image j.disk = some next
    rw [e]
    exact rep
  | some r =>
    have step := agree r rfl
    dsimp only
    by_cases s : sync = true
    · rw [if_pos s]
      refine ⟨fun _ => ⟨ok, ?_, ?_⟩, fun h => by cases h⟩
      · show j.synced + 1 = (j.disk ++ [r]).length
        simp [len]
      · show replayAll replay j.image (j.disk ++ [r]) = some next
        rw [replayAll_append replay r j.disk j.image j.state rep]
        exact step
    · rw [if_neg s]
      refine ⟨fun h => by cases h, fun _ => ⟨rfl, ?_, j.state, ?_, ?_⟩⟩
      · show j.synced ≤ (if torn = true then j.disk else j.disk ++ [r]).length
        by_cases t : torn = true
        · rw [if_pos t, len]
          exact Nat.le_refl _
        · rw [if_neg t, List.length_append, len]
          exact Nat.le_add_right _ _
      · show replayAll replay j.image ((if torn = true then j.disk else j.disk ++ [r]).take j.synced) = some j.state
        by_cases t : torn = true
        · rw [if_pos t, len, take_self]
          exact rep
        · rw [if_neg t, len, take_append_self]
          exact rep
      · show (if torn = true then j.disk else j.disk ++ [r]).drop j.synced = [] ∨
          ∃ r' s1, (if torn = true then j.disk else j.disk ++ [r]).drop j.synced = [r'] ∧ replay j.state r' = some s1
        by_cases t : torn = true
        · rw [if_pos t, len]
          exact Or.inl (drop_self _)
        · rw [if_neg t, len, drop_append_self]
          exact Or.inr ⟨r, next, rfl, step⟩

/-- A fenced journal refuses every write and leaves its disk alone. -/
theorem fenced_refuses (replay : State → Rec → Option State) {j : Journal State Rec} (fenced : Fenced replay j)
    (next : State) (record : Option Rec) (sync torn : Bool) :
    j.write next record sync torn = (.refused, j) ∧ j.read = none := by
  have f := fenced.1
  constructor
  · unfold Journal.write
    rw [if_pos f]
  · unfold Journal.read
    rw [if_pos f]

/-- A read returns the state replayed from the synced frames only. -/
theorem read_reflects_synced (replay : State → Rec → Option State) {j : Journal State Rec}
    (sound : Healthy replay j ∨ Fenced replay j) {s : State} (h : j.read = some s) :
    replayAll replay j.image (j.disk.take j.synced) = some s := by
  rcases sound with ⟨ok, len, rep⟩ | fenced
  · have nf : ¬ (j.failed = true) := by
      rw [ok]
      exact Bool.false_ne_true
    unfold Journal.read at h
    rw [if_neg nf] at h
    have e : j.state = s := Option.some.inj h
    rw [len, take_self, ← e]
    exact rep
  · unfold Journal.read at h
    rw [if_pos fenced.1] at h
    cases h

/-- An acknowledged record lies in the synced prefix. -/
theorem acked_is_synced (replay : State → Rec → Option State) {j : Journal State Rec} (healthy : Healthy replay j)
    {next : State} {r : Rec} {sync torn : Bool} (h : (j.write next (some r) sync torn).1 = .acked) :
    (j.write next (some r) sync torn).2.disk.take (j.write next (some r) sync torn).2.synced = j.disk ++ [r] := by
  have ok := healthy.1
  have len := healthy.2.1
  have nf : ¬ (j.failed = true) := by
    rw [ok]
    exact Bool.false_ne_true
  revert h
  unfold Journal.write
  rw [if_neg nf]
  dsimp only
  by_cases s : sync = true
  · rw [if_pos s]
    intro _
    show (j.disk ++ [r]).take (j.synced + 1) = j.disk ++ [r]
    have l2 : j.synced + 1 = (j.disk ++ [r]).length := by simp [len]
    rw [l2, take_self]
  · rw [if_neg s]
    intro h
    cases h

/-- What `open_with_sync` finds: the magic, the header frame (owner and
stream), the stored generation, the image and the complete frames after it,
and whether a torn frame was truncated. -/
structure Disk (State Rec : Type) where
  magic : Nat
  header : Nat
  generation : Nat
  image : State
  frames : List Rec
  torn : Bool

/-- `OwnerJournal::open_with_sync`: a missing file gets a fresh generation and
image; an existing one must carry `magic` and `header`, replays every frame,
and syncs a nonempty tail before the journal is returned. -/
def openJournal (replay : State → Rec → Option State) (magic header : Nat) (fresh : Nat → State)
    (newGeneration : Nat) (sync : Bool) : Option (Disk State Rec) → Option (Journal State Rec)
  | none => some ⟨newGeneration, fresh newGeneration, [], 0, fresh newGeneration, false⟩
  | some d =>
    if d.magic = magic ∧ d.header = header then
      match replayAll replay d.image d.frames with
      | none => none
      | some s =>
        if (d.frames ≠ [] ∨ d.torn = true) ∧ sync = false then none
        else some ⟨d.generation, d.image, d.frames, d.frames.length, s, false⟩
    else none

theorem open_binds (replay : State → Rec → Option State) {magic header : Nat} {fresh : Nat → State}
    {newGeneration : Nat} {sync : Bool} {d : Disk State Rec} {j : Journal State Rec}
    (h : openJournal replay magic header fresh newGeneration sync (some d) = some j) :
    d.magic = magic ∧ d.header = header ∧ j.generation = d.generation ∧ j.image = d.image ∧ j.disk = d.frames ∧
      Healthy replay j := by
  unfold openJournal at h
  by_cases c : d.magic = magic ∧ d.header = header
  · rw [if_pos c] at h
    cases hr : replayAll replay d.image d.frames with
    | none =>
      rw [hr] at h
      cases h
    | some s =>
      rw [hr] at h
      dsimp only at h
      by_cases u : (d.frames ≠ [] ∨ d.torn = true) ∧ sync = false
      · rw [if_pos u] at h
        cases h
      · rw [if_neg u] at h
        cases h
        exact ⟨c.1, c.2, rfl, rfl, rfl, rfl, rfl, hr⟩
  · rw [if_neg c] at h
    cases h

theorem open_refuses_foreign (replay : State → Rec → Option State) {magic header : Nat} (fresh : Nat → State)
    (newGeneration : Nat) (sync : Bool) {d : Disk State Rec} (foreign : d.magic ≠ magic ∨ d.header ≠ header) :
    openJournal replay magic header fresh newGeneration sync (some d) = none := by
  unfold openJournal
  have c : ¬ (d.magic = magic ∧ d.header = header) := fun h => by
    rcases foreign with f | f
    · exact f h.1
    · exact f h.2
  rw [if_neg c]

theorem open_needs_sync (replay : State → Rec → Option State) {magic header : Nat} (fresh : Nat → State)
    (newGeneration : Nat) {d : Disk State Rec} (tail : d.frames ≠ [] ∨ d.torn = true) :
    openJournal replay magic header fresh newGeneration false (some d) = none := by
  unfold openJournal
  by_cases c : d.magic = magic ∧ d.header = header
  · rw [if_pos c]
    cases replayAll replay d.image d.frames with
    | none => rfl
    | some s =>
      dsimp only
      have u : (d.frames ≠ [] ∨ d.torn = true) ∧ false = false := ⟨tail, rfl⟩
      rw [if_pos u]
  · rw [if_neg c]

/-- The file a journal leaves behind. -/
def Journal.toDisk (j : Journal State Rec) (magic header : Nat) : Disk State Rec :=
  ⟨magic, header, j.generation, j.image, j.disk, false⟩

/-- Reopening a healthy journal restores its generation and its whole state. -/
theorem reopen_restores (replay : State → Rec → Option State) {j j' : Journal State Rec}
    (healthy : Healthy replay j) {magic header : Nat} {fresh : Nat → State} {newGeneration : Nat} {sync : Bool}
    (h : openJournal replay magic header fresh newGeneration sync (some (j.toDisk magic header)) = some j') :
    j'.generation = j.generation ∧ j'.state = j.state ∧ j'.disk = j.disk ∧ Healthy replay j' := by
  obtain ⟨_, _, gen, img, disk, healthy'⟩ := open_binds replay h
  have rep2 : replayAll replay j.image j.disk = some j'.state := by
    have := healthy'.2.2
    rw [disk, img] at this
    exact this
  have rep : replayAll replay j.image j.disk = some j.state := healthy.2.2
  rw [rep] at rep2
  exact ⟨gen, (Option.some.inj rep2).symm, disk, healthy'⟩

/-- After a failed write, reopening exposes the synced state or that state with
the one unsynced frame, healthy, and with the same generation. -/
theorem reopen_after_fence (replay : State → Rec → Option State) {j j' : Journal State Rec}
    (fenced : Fenced replay j) {magic header : Nat} {fresh : Nat → State} {newGeneration : Nat} {sync : Bool}
    (h : openJournal replay magic header fresh newGeneration sync (some (j.toDisk magic header)) = some j') :
    j'.generation = j.generation ∧ Healthy replay j' ∧
      ∃ s0, replayAll replay j.image (j.disk.take j.synced) = some s0 ∧
        (j'.state = s0 ∨ ∃ r, replay s0 r = some j'.state) := by
  obtain ⟨_, _, gen, img, disk, healthy'⟩ := open_binds replay h
  obtain ⟨_, _, s0, rep0, rest⟩ := fenced
  refine ⟨gen, healthy', s0, rep0, ?_⟩
  have rep2 : replayAll replay j.image j.disk = some j'.state := by
    have := healthy'.2.2
    rw [disk, img] at this
    exact this
  have split : j.disk = j.disk.take j.synced ++ j.disk.drop j.synced := (List.take_append_drop _ _).symm
  rcases rest with none' | ⟨r, s1, one, _⟩
  · rw [none', List.append_nil] at split
    rw [split, rep0] at rep2
    exact Or.inl (Option.some.inj rep2).symm
  · rw [one] at split
    rw [split, replayAll_append replay r _ j.image s0 rep0] at rep2
    exact Or.inr ⟨r, rep2⟩

end Journal

/-! ## Recorded owner mutations -/

section Records

open Logkeeper.Feed.OwnerIndex

/-- `ingest` is either the acceptance of the next owner position or changes
nothing and returns no position above the high. -/
theorem ingest_shape (valid : Advance → Bool) {o : Owner} (inv : Inv o) (a : Advance) :
    ingest valid o a = (.ok (o.high + 1), accept o a) ∨
      ((ingest valid o a).2 = o ∧ ∀ s, (ingest valid o a).1 = .ok s → s ≤ o.high) := by
  unfold ingest
  by_cases r : a.source ∈ o.regs
  · rw [if_pos r]
    cases hl : lookup a.source a.srcSeq o.entries with
    | some e =>
      dsimp only
      refine Or.inr ⟨rfl, fun s h => ?_⟩
      have bound := (inv.bounded e (lookup_some hl).1).1
      by_cases same : e.advance = a
      · rw [if_pos same] at h
        cases h
        exact bound
      · rw [if_neg same] at h
        cases h
    | none =>
      dsimp only
      by_cases sl : o.sealed a.source = true
      · rw [if_pos sl]
        exact Or.inr ⟨rfl, fun s h => by cases h⟩
      · rw [if_neg sl]
        by_cases nx : o.srcHigh a.source + 1 = a.srcSeq
        · rw [if_pos nx]
          by_cases ok : valid a = true
          · rw [if_pos ok]
            exact Or.inl rfl
          · rw [if_neg ok]
            exact Or.inr ⟨rfl, fun s h => by cases h⟩
        · rw [if_neg nx]
          exact Or.inr ⟨rfl, fun s h => by cases h⟩
  · rw [if_neg r]
    exact Or.inr ⟨rfl, fun s h => by cases h⟩

/-- `ingest` persists `Record::Accepted { seq, advance }` when it returns a
position above the previous high. -/
def acceptedRecord (valid : Advance → Bool) (o : Owner) (a : Advance) : Option (Nat × Advance) :=
  match (ingest valid o a).1 with
  | .ok seq => if o.high < seq then some (seq, a) else none
  | _ => none

/-- Replay of `Record::Accepted`: the recorded position must be the next one
and `ingest` must assign it. -/
def replayAccepted (valid : Advance → Bool) (o : Owner) (r : Nat × Advance) : Option Owner :=
  if o.high + 1 = r.1 ∧ (ingest valid o r.2).1 = .ok r.1 then some (ingest valid o r.2).2 else none

theorem accepted_replays (valid : Advance → Bool) {o : Owner} (inv : Inv o) {a : Advance} {r : Nat × Advance}
    (h : acceptedRecord valid o a = some r) :
    r = (o.high + 1, a) ∧ replayAccepted valid o r = some (ingest valid o a).2 := by
  unfold acceptedRecord at h
  rcases ingest_shape valid inv a with e | ⟨_, small⟩
  · rw [e] at h
    dsimp only at h
    rw [if_pos (show o.high < o.high + 1 by omega)] at h
    cases h
    refine ⟨rfl, ?_⟩
    unfold replayAccepted
    dsimp only
    rw [e] <;> exact if_pos ⟨rfl, rfl⟩
  · cases hr : (ingest valid o a).1 with
    | ok s =>
      rw [hr] at h
      dsimp only at h
      have hle := small s hr
      rw [if_neg (Nat.not_lt.mpr hle)] at h
      cases h
    | busy =>
      rw [hr] at h
      cases h
    | invalid =>
      rw [hr] at h
      cases h

theorem unrecorded_ingest_is_quiet (valid : Advance → Bool) {o : Owner} (inv : Inv o) (a : Advance)
    (h : acceptedRecord valid o a = none) : (ingest valid o a).2 = o := by
  rcases ingest_shape valid inv a with e | ⟨same, _⟩
  · unfold acceptedRecord at h
    rw [e] at h
    dsimp only at h
    rw [if_pos (show o.high < o.high + 1 by omega)] at h
    cases h
  · exact same

/-- `begin_backfill` persists `Record::Backfill` when admitted for a source
that is new or whose high is below the floor. -/
def backfillRecorded (o : Owner) (s : Source) (fl th : Nat) : Bool :=
  (beginBackfill o s fl th).1 && (decide (s ∉ o.regs) || decide (o.srcHigh s < fl))

/-- Replay of `Record::Backfill` requires `begin_backfill` to accept it again. -/
def replayBackfill (o : Owner) (s : Source) (fl th : Nat) : Option Owner :=
  if (beginBackfill o s fl th).1 = true then some (beginBackfill o s fl th).2 else none

theorem backfill_replays {o : Owner} {s : Source} {fl th : Nat} (h : backfillRecorded o s fl th = true) :
    replayBackfill o s fl th = some (beginBackfill o s fl th).2 := by
  have admitted : (beginBackfill o s fl th).1 = true := by
    unfold backfillRecorded at h
    cases hb : (beginBackfill o s fl th).1 with
    | false =>
      rw [hb] at h
      cases h
    | true => rfl
  unfold replayBackfill
  rw [if_pos admitted]

theorem unrecorded_backfill_is_quiet (o : Owner) (s : Source) (fl th : Nat)
    (h : backfillRecorded o s fl th = false) : ∃ b, beginBackfill o s fl th = (b, o) := by
  unfold backfillRecorded at h
  unfold beginBackfill at h ⊢
  by_cases bad : th < fl
  · rw [if_pos bad]
    exact ⟨_, rfl⟩
  · rw [if_neg bad] at h ⊢
    by_cases r : s ∈ o.regs
    · rw [if_pos r] at h ⊢
      by_cases known : fl ≤ o.srcHigh s
      · rw [if_pos known]
        exact ⟨_, rfl⟩
      · rw [if_neg known] at h ⊢
        by_cases sl : o.sealed s = true
        · rw [if_pos sl]
          exact ⟨_, rfl⟩
        · rw [if_neg sl] at h
          have lt : o.srcHigh s < fl := by omega
          simp [lt] at h
    · rw [if_neg r] at h
      by_cases z : fl = 0
      · rw [if_pos z] at h
        simp [r] at h
      · rw [if_neg z] at h
        simp [r] at h

/-- One source's `(view, watermark)`. -/
structure Mark where
  view : Nat
  time : Option Int
  deriving DecidableEq, Repr

/-- The order of Rust's `(u64, i64)` tuples. -/
def lexLt (a b : Nat × Int) : Prop := a.1 < b.1 ∨ (a.1 = b.1 ∧ a.2 < b.2)

instance (a b : Nat × Int) : Decidable (lexLt a b) :=
  inferInstanceAs (Decidable (a.1 < b.1 ∨ (a.1 = b.1 ∧ a.2 < b.2)))

/-- `OwnerStream::watermark` on one source; `admissible` is `ready`,
`through == high` and `view != 0`. -/
def watermark (m : Mark) (admissible : Bool) (view : Nat) (t : Int) : Bool × Mark :=
  if admissible = false ∨ view < m.view then (false, m)
  else
    match m.time with
    | none => (true, ⟨view, some t⟩)
    | some before =>
      if view = m.view ∧ t ≤ before then (true, m)
      else if t < before then (false, m)
      else (true, ⟨view, some t⟩)

/-- `OwnerJournal::watermark` persists when admitted and newer than
`watermark_status`. -/
def watermarkRecorded (m : Mark) (admissible : Bool) (view : Nat) (t : Int) : Bool :=
  (watermark m admissible view t).1 &&
    (match m.time with
      | none => true
      | some before => decide (lexLt (m.view, before) (view, t)))

/-- Replay of `Record::Watermark` requires the watermark to be admitted again. -/
def replayWatermark (m : Mark) (admissible : Bool) (view : Nat) (t : Int) : Option Mark :=
  if (watermark m admissible view t).1 = true then some (watermark m admissible view t).2 else none

theorem watermark_replays {m : Mark} {admissible : Bool} {view : Nat} {t : Int}
    (h : watermarkRecorded m admissible view t = true) :
    replayWatermark m admissible view t = some (watermark m admissible view t).2 := by
  have admitted : (watermark m admissible view t).1 = true := by
    unfold watermarkRecorded at h
    cases hb : (watermark m admissible view t).1 with
    | false =>
      rw [hb] at h
      cases h
    | true => rfl
  unfold replayWatermark
  rw [if_pos admitted]

theorem unrecorded_watermark_is_quiet (m : Mark) (admissible : Bool) (view : Nat) (t : Int)
    (h : watermarkRecorded m admissible view t = false) : ∃ b, watermark m admissible view t = (b, m) := by
  by_cases c : admissible = false ∨ view < m.view
  · refine ⟨false, ?_⟩
    unfold watermark
    rw [if_pos c]
  · have vge : ¬ view < m.view := fun hv => c (Or.inr hv)
    cases hm : m.time with
    | none =>
      have w : watermark m admissible view t = (true, ⟨view, some t⟩) := by
        unfold watermark
        rw [if_neg c, hm] <;> rfl
      unfold watermarkRecorded at h
      rw [w, hm] at h
      cases h
    | some before =>
      by_cases d : view = m.view ∧ t ≤ before
      · refine ⟨true, ?_⟩
        unfold watermark
        rw [if_neg c, hm]
        dsimp only
        rw [if_pos d]
      · by_cases e : t < before
        · refine ⟨false, ?_⟩
          unfold watermark
          rw [if_neg c, hm]
          dsimp only
          rw [if_neg d, if_pos e]
        · exfalso
          have w : watermark m admissible view t = (true, ⟨view, some t⟩) := by
            unfold watermark
            rw [if_neg c, hm]
            dsimp only
            rw [if_neg d, if_neg e]
          have dd : view = m.view → ¬ t ≤ before := fun hv ht => d ⟨hv, ht⟩
          have newer : lexLt (m.view, before) (view, t) := by
            by_cases vv : view = m.view
            · have := dd vv
              exact Or.inr ⟨vv.symm, by show before < t; omega⟩
            · exact Or.inl (by show m.view < view; omega)
          unfold watermarkRecorded at h
          rw [w, hm] at h
          dsimp only at h
          rw [decide_eq_true newer] at h
          cases h

variable {σ : Type} [DecidableEq σ]

/-- `OwnerJournal::checkpoint` persists the returned checkpoint when its
position is above the previous local checkpoint. -/
def checkpointRecord (ch : Chain σ) (full high : Nat) (marks : Vec σ) : Option (Link σ) :=
  match ch.links, (ch.record full high marks).links with
  | last :: _, l :: _ => if last.seq < l.seq then some l else none
  | _, _ => none

/-- Replay of `Record::Checkpoint`: the position is above the last local
checkpoint and `checkpoint(at_us)` recomputes exactly the recorded one. -/
abbrev ReplaysCheckpoint (ch : Chain σ) (full high : Nat) (marks : Vec σ) (l : Link σ) (ch' : Chain σ) : Prop :=
  ch' = ch.record full high marks ∧ ch'.links.head? = some l ∧ ∃ last rest, ch.links = last :: rest ∧ last.seq < l.seq

theorem checkpoint_replays {ch : Chain σ} {full high : Nat} {marks : Vec σ} {l : Link σ}
    (h : checkpointRecord ch full high marks = some l) :
    ReplaysCheckpoint ch full high marks l (ch.record full high marks) := by
  unfold checkpointRecord at h
  cases hc : ch.links with
  | nil =>
    rw [hc] at h
    cases h
  | cons last rest =>
    rw [hc] at h
    cases hn : (ch.record full high marks).links with
    | nil =>
      rw [hn] at h
      cases h
    | cons k ks =>
      rw [hn] at h
      dsimp only at h
      by_cases lt : last.seq < k.seq
      · rw [if_pos lt] at h
        cases h
        exact ⟨rfl, by rw [hn] <;> rfl, last, rest, hc, lt⟩
      · rw [if_neg lt] at h
        cases h

theorem unrecorded_checkpoint_is_quiet {notes : List (Note σ)} {high : Nat} {ch : Chain σ}
    (inv : ChainInv notes high ch) (full : Nat) (marks : Vec σ)
    (h : checkpointRecord ch full high marks = none) : ch.record full high marks = ch := by
  obtain ⟨last, rest, hl, le, _⟩ := inv.latest
  by_cases same : high = last.seq
  · unfold Chain.record
    rw [hl]
    dsimp only
    rw [if_pos same]
  · exfalso
    have lt : last.seq < high := by omega
    have shape : (ch.record full high marks).links.head?.map Link.seq = some high := by
      unfold Chain.record
      rw [hl]
      dsimp only
      rw [if_neg same]
      by_cases d : ch.depth = full
      · rw [if_pos d] <;> rfl
      · rw [if_neg d] <;> rfl
    unfold checkpointRecord at h
    rw [hl] at h
    cases hn : (ch.record full high marks).links with
    | nil =>
      rw [hn] at shape
      cases shape
    | cons k ks =>
      rw [hn] at h shape
      have ks' : k.seq = high := Option.some.inj shape
      dsimp only at h
      have klt : last.seq < k.seq := by
        rw [ks']
        exact lt
      rw [if_pos klt] at h
      cases h

/-- A replayed local checkpoint is the one recomputed from its recorded
prefix: valid for the note log, and decoding to the exact prefix vector. -/
theorem replayed_checkpoint_exact {notes : List (Note σ)} {high : Nat} {ch ch' : Chain σ}
    (inv : ChainInv notes high ch) {full : Nat} {marks : Vec σ} (hmarks : marks = upTo notes high)
    {l : Link σ} (h : ReplaysCheckpoint ch full high marks l ch') :
    Valid notes l ∧ decode ch'.links = some (upTo notes l.seq) := by
  obtain ⟨e, head, _⟩ := h
  have inv' : ChainInv notes high ch' := by
    rw [e]
    exact record_inv inv full hmarks
  cases hc : ch'.links with
  | nil =>
    rw [hc] at head
    cases head
  | cons k ks =>
    rw [hc] at head
    have kl : k = l := Option.some.inj head
    subst kl
    have good := inv'.good
    rw [hc] at good
    exact ⟨good.valid k (List.mem_cons.mpr (Or.inl rfl)), decode_good inv'.ordered k ks good⟩

end Records

/-! ## Controls -/

section Controls

/-- A toy journal: the state is a sum and each record adds itself. -/
def addReplay (s r : Nat) : Option Nat := some (s + r)

def healthy0 : Journal Nat Nat := ⟨7, 0, [], 0, 0, false⟩

/-- A read that ignores the fence returns 5 after a failed sync, while the
synced frames replay to 0. -/
def readIgnoringFence (j : Journal Nat Nat) : Option Nat := some j.state

theorem unsynced_read_control :
    (healthy0.write 5 (some 5) false true).1 = .refused ∧
      readIgnoringFence (healthy0.write 5 (some 5) false true).2 = some 5 ∧
      (healthy0.write 5 (some 5) false true).2.read = none ∧
      replayAll addReplay (healthy0.write 5 (some 5) false true).2.image
        ((healthy0.write 5 (some 5) false true).2.disk.take (healthy0.write 5 (some 5) false true).2.synced) =
        some 0 := by
  decide

def disk7 : Disk Nat Nat := ⟨1, 2, 7, 0, [5], false⟩

/-- Opening that always draws a new generation. -/
def openRenewing (replay : Nat → Nat → Option Nat) (magic header : Nat) (newGeneration : Nat) (sync : Bool)
    (d : Option (Disk Nat Nat)) : Option (Journal Nat Nat) :=
  (openJournal replay magic header id newGeneration sync d).map (fun j => { j with generation := newGeneration })

theorem renewed_generation_control :
    (openJournal addReplay 1 2 id 9 true (some disk7)).map Journal.generation = some 7 ∧
      (openRenewing addReplay 1 2 9 true (some disk7)).map Journal.generation = some 9 := by
  decide

/-- Opening that checks the magic only. -/
def openMagicOnly (replay : Nat → Nat → Option Nat) (magic : Nat) (sync : Bool) (d : Disk Nat Nat) :
    Option (Journal Nat Nat) :=
  openJournal replay magic d.header id 0 sync (some d)

theorem foreign_header_control :
    (openJournal addReplay 1 3 id 9 true (some disk7)).isSome = false ∧
      (openMagicOnly addReplay 1 true disk7).isSome = true := by
  decide

/-- Opening without syncing the replayed tail exposes it. -/
theorem unsynced_open_control :
    (openJournal addReplay 1 2 id 9 false (some disk7)).isSome = false ∧
      (openJournal addReplay 1 2 id 9 true (some disk7)).map Journal.state = some 5 := by
  decide

open Logkeeper.Feed.OwnerIndex

/-- A registered empty source. -/
def owner0 : Owner := (beginBackfill Owner.empty xOld 0 0).2

/-- `Record::Accepted` replay without its position check. -/
def replayAcceptedLoose (valid : Advance → Bool) (o : Owner) (r : Nat × Advance) : Option Owner :=
  match (ingest valid o r.2).1 with
  | .ok _ => some (ingest valid o r.2).2
  | _ => none

/-- An observation acknowledged at position 5 replays to position 1 when the
record omits the position; the checked replay refuses it. -/
theorem omitted_position_control :
    (replayAccepted (fun _ => true) owner0 (5, ⟨xOld, 1, 0⟩)).isNone = true ∧
      (replayAcceptedLoose (fun _ => true) owner0 (5, ⟨xOld, 1, 0⟩)).map Owner.high = some 1 := by
  decide

/-- Comparing only a checkpoint's position and base accepts a delta that
omits changed source 2, which then decodes no position for it. -/
def deltaFull : Link Nat := ⟨2, some 0, fun s => if s = 1 then some 3 else if s = 2 then some 5 else none⟩

def deltaDropped : Link Nat := ⟨2, some 0, fun s => if s = 1 then some 3 else none⟩

def baseLink : Link Nat := ⟨0, none, fun _ => none⟩

theorem omitted_delta_control :
    deltaFull.seq = deltaDropped.seq ∧ deltaFull.previous = deltaDropped.previous ∧
      (decode [deltaFull, baseLink]).map (fun v => v 2) = some (some 5) ∧
      (decode [deltaDropped, baseLink]).map (fun v => v 2) = some (none : Option Nat) := by
  decide

end Controls

end Logkeeper.Feed.OwnerWal
