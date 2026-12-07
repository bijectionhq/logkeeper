import Logkeeper.Feed.OwnerReadiness

namespace Logkeeper.Feed.OwnerRead

/-! POOLFEED-OWNER-READ: owner-only pool feed wire.

A projection of
* `OwnerJournals::{page,position,authorize_read}` in
  `keeper/src/store/owner/incoming.rs`;
* `OwnerStream::{read_page,position,tail}` in `keeper/src/advances/owner.rs`;
* the client check `page_verifies` in `src/owner_feed.rs`, which
  `PoolFeed::{advances,advance_position}` (`src/log/advances.rs`) apply to
  every owner reply through `poll_advance_owners`;
* `WireReader::open` with `VERSION = 0xDF` in `proto/src/wire/decode.rs`.

A `FeedKeyRange` is a half-open key interval and `valid` is `lo ≤ hi`.
Evidence is reduced to the keeper that signed it and the scope it names:
`evidence.verifies(source.keeper, scope)` checks both. A journal is the one
`with_journal` opened for the requested stream, so its origin carries that
stream, this keeper as owner and its generation. Readiness reuses
`Feed/OwnerCertification.lean`: the current-view branch serves only when
`ViewWatermarks::complete` certifies every member, and a closing predecessor
only once it is closed. `floor` is `OwnerStream::floor(interval)` for the
requested interval. The non-local branch (translation from another owner's
checkpoint, `Feed/OwnerReplay.lean` and POOLFEED-OWNER-INDEX) is an opaque
`(entries, position)` pair: every page, whichever branch built it, takes its
`next` cursor from the origin. Terminal successor starts and the
`MAX_ADVANCES` cap are left to LKVIEW-RANGE and the wire bounds. -/

open Logkeeper.Feed.OwnerCertification (Watermarks)

structure Scope where
  cell : Nat
  pool : Nat
  deriving DecidableEq, Repr

structure Range where
  lo : Nat
  hi : Nat
  deriving DecidableEq, Repr

def Range.covers (r i : Range) : Bool := decide (r.lo ≤ i.lo) && decide (i.hi ≤ r.hi)

def Range.contains (r : Range) (k : Nat) : Bool := decide (r.lo ≤ k) && decide (k < r.hi)

/-- `AdvanceStream`: scope, birth view and key range. -/
structure Stream where
  scope : Scope
  birth : Nat
  range : Range
  deriving DecidableEq, Repr

/-- `OwnerCursor`. -/
structure Cursor where
  owner : Nat
  generation : Nat
  seq : Nat
  stream : Stream
  deriving DecidableEq, Repr

/-- An `OwnerAdvance`: owner position, feed key, source keeper, source
sequence and the signer and scope of its evidence. -/
structure Entry where
  seq : Nat
  key : Nat
  source : Nat
  srcSeq : Nat
  signer : Nat
  signedScope : Scope
  deriving DecidableEq, Repr

/-- `evidence.verifies(advance.source.keeper, scope)`. -/
def Entry.verifies (e : Entry) (scope : Scope) : Bool :=
  decide (e.signer = e.source) && decide (e.signedScope = scope)

structure Page where
  entries : List Entry
  next : Cursor
  successors : List Cursor
  deriving DecidableEq, Repr

/-! ## Authorization -/

inductive Refusal where
  | notInScope
  | malformed
  | unavailable
  deriving DecidableEq, Repr

/-- `authorize_read`: this keeper's cell, the caller's exact scope, and no
reserved pool. `reserved` is `PoolId::is_reserved`. -/
def authorizeRead (cell : Option Nat) (reserved : Nat → Bool) (caller : Scope) (stream : Stream) :
    Option Refusal :=
  if cell ≠ some stream.scope.cell ∨ caller ≠ stream.scope ∨ reserved stream.scope.pool = true then
    some .notInScope
  else if stream.range.lo ≤ stream.range.hi then none
  else some .malformed

/-- An authorized read binds the caller to the requested stream's scope, in
this keeper's cell, outside any reserved pool. -/
theorem authorized_binds_scope {cell : Option Nat} {reserved : Nat → Bool} {caller : Scope} {stream : Stream}
    (h : authorizeRead cell reserved caller stream = none) :
    caller = stream.scope ∧ cell = some stream.scope.cell ∧ reserved stream.scope.pool = false := by
  unfold authorizeRead at h
  by_cases bad : cell ≠ some stream.scope.cell ∨ caller ≠ stream.scope ∨ reserved stream.scope.pool = true
  · rw [if_pos bad] at h
    cases h
  · refine ⟨?_, ?_, ?_⟩
    · exact Classical.byContradiction fun ne => bad (Or.inr (Or.inl ne))
    · exact Classical.byContradiction fun ne => bad (Or.inl ne)
    · cases hr : reserved stream.scope.pool with
      | false => rfl
      | true => exact absurd (Or.inr (Or.inr hr)) bad

/-! ## The owner stream -/

structure Journal where
  writable : Bool
  /-- `access.closing.is_some()`: the requested view closes this stream. -/
  closing : Bool
  /-- `journal.state.closed().is_some()`. -/
  closed : Bool
  marks : Watermarks
  origin : Cursor
  high : Nat
  /-- Retained entries in owner order. -/
  entries : List Entry
  floor : Nat

/-- Whether `page` and `position` may serve: a writable journal that is a
closed predecessor, or whose current view is complete. -/
def serves (j : Journal) : Bool :=
  j.writable && (if j.closing then j.closed else (OwnerCertification.complete j.marks).isSome)

/-- `tail`: the exclusive high water of this owner and generation. -/
def tail (j : Journal) : Cursor := { j.origin with seq := j.high }

/-- The `next` position: the last returned entry, the input position of a
zero-limit probe, or the high water of an exhausted positive-limit page. -/
def nextSeq (entries : List Entry) (limit pos high : Nat) : Nat :=
  match entries.getLast? with
  | some e => e.seq
  | none => if limit = 0 then pos else high

def pageAt (j : Journal) (entries : List Entry) (limit pos : Nat) : Page :=
  ⟨entries, { j.origin with seq := nextSeq entries limit pos j.high }, []⟩

/-- `index.first(interval, from, limit)` over the retained entries. -/
def localEntries (j : Journal) (start : Nat) (interval : Range) (limit : Nat) : List Entry :=
  if limit = 0 then [] else (j.entries.filter (fun e => decide (start < e.seq) && interval.contains e.key)).take limit

inductive ReadResult where
  | busy
  | invalid
  | expired
  | page (p : Page)
  deriving DecidableEq, Repr

/-- The same-owner branch of `read_page`. -/
def readLocal (j : Journal) (start : Nat) (interval : Range) (limit : Nat) : ReadResult :=
  if j.high < start then .invalid
  else if start < j.floor then .expired
  else .page (pageAt j (localEntries j start interval limit) limit start)

def anyCursor (p : Cursor → Bool) : Option Cursor → Bool
  | some c => p c
  | none => false

def badShape (j : Journal) (cursor : Option Cursor) (interval : Range) : Bool :=
  !(j.origin.stream.range.covers interval) ||
    anyCursor (fun c => decide (c.stream.scope ≠ j.origin.stream.scope) || !(c.stream.range.covers j.origin.stream.range))
      cursor

def foreignStream (j : Journal) (cursor : Option Cursor) : Bool :=
  anyCursor (fun c => decide (c.stream ≠ j.origin.stream)) cursor

/-- `read_page` without a delivered vector. -/
def readPage (j : Journal) (cursor : Option Cursor) (interval : Range) (limit : Nat)
    (translated : List Entry × Nat) : ReadResult :=
  if badShape j cursor interval = true then .invalid
  else if foreignStream j cursor = true then .busy
  else if (cursor.getD j.origin).owner = j.origin.owner ∧ (cursor.getD j.origin).generation = j.origin.generation then
    readLocal j (cursor.getD j.origin).seq interval limit
  else .page (pageAt j translated.1 limit translated.2)

inductive Reply where
  | refused (r : Refusal)
  | expired
  | page (p : Page)
  | position (c : Cursor)
  deriving DecidableEq, Repr

/-- `OwnerJournals::page`. `ranked` is a view for the stream that ranks this
keeper among its owners. -/
def serverPage (cell : Option Nat) (reserved : Nat → Bool) (caller : Scope) (stream : Stream) (ranked : Bool)
    (j : Journal) (cursor : Option Cursor) (interval : Range) (limit : Nat) (translated : List Entry × Nat) :
    Reply :=
  match authorizeRead cell reserved caller stream with
  | some r => .refused r
  | none =>
    if (ranked && serves j) = true then
      match readPage j cursor interval limit translated with
      | .page p => .page p
      | .expired => .expired
      | .invalid => .refused .malformed
      | .busy => .refused .unavailable
    else .refused .unavailable

/-- `OwnerJournals::position`. -/
def serverPosition (cell : Option Nat) (reserved : Nat → Bool) (caller : Scope) (stream : Stream) (ranked : Bool)
    (j : Journal) : Reply :=
  match authorizeRead cell reserved caller stream with
  | some r => .refused r
  | none => if (ranked && serves j) = true then .position (tail j) else .refused .unavailable

/-! ## Scope binding -/

theorem page_binds_scope {cell : Option Nat} {reserved : Nat → Bool} {caller : Scope} {stream : Stream}
    {ranked : Bool} {j : Journal} {cursor : Option Cursor} {interval : Range} {limit : Nat}
    {translated : List Entry × Nat} {p : Page}
    (h : serverPage cell reserved caller stream ranked j cursor interval limit translated = .page p) :
    caller = stream.scope ∧ cell = some stream.scope.cell := by
  cases ha : authorizeRead cell reserved caller stream with
  | some r => simp [serverPage, ha] at h
  | none => exact ⟨(authorized_binds_scope ha).1, (authorized_binds_scope ha).2.1⟩

theorem position_binds_scope {cell : Option Nat} {reserved : Nat → Bool} {caller : Scope} {stream : Stream}
    {ranked : Bool} {j : Journal} {c : Cursor}
    (h : serverPosition cell reserved caller stream ranked j = .position c) :
    caller = stream.scope ∧ cell = some stream.scope.cell := by
  cases ha : authorizeRead cell reserved caller stream with
  | some r => simp [serverPosition, ha] at h
  | none => exact ⟨(authorized_binds_scope ha).1, (authorized_binds_scope ha).2.1⟩

/-! ## Readiness: pages and tail reads refuse together -/

theorem page_needs_serving {cell : Option Nat} {reserved : Nat → Bool} {caller : Scope} {stream : Stream}
    {ranked : Bool} {j : Journal} {cursor : Option Cursor} {interval : Range} {limit : Nat}
    {translated : List Entry × Nat} {p : Page}
    (h : serverPage cell reserved caller stream ranked j cursor interval limit translated = .page p) :
    serves j = true := by
  cases hs : serves j with
  | true => rfl
  | false =>
    cases ha : authorizeRead cell reserved caller stream with
    | some r => simp [serverPage, ha] at h
    | none => simp [serverPage, ha, hs] at h

theorem position_needs_serving {cell : Option Nat} {reserved : Nat → Bool} {caller : Scope} {stream : Stream}
    {ranked : Bool} {j : Journal} {c : Cursor}
    (h : serverPosition cell reserved caller stream ranked j = .position c) :
    serves j = true := by
  cases hs : serves j with
  | true => rfl
  | false =>
    cases ha : authorizeRead cell reserved caller stream with
    | some r => simp [serverPosition, ha] at h
    | none => simp [serverPosition, ha, hs] at h

/-- A journal that cannot serve refuses both a page and a tail read. -/
theorem not_serving_refuses_both {cell : Option Nat} {reserved : Nat → Bool} {caller : Scope} {stream : Stream}
    {ranked : Bool} {j : Journal} (idle : serves j = false) (cursor : Option Cursor) (interval : Range)
    (limit : Nat) (translated : List Entry × Nat) :
    (∀ p, serverPage cell reserved caller stream ranked j cursor interval limit translated ≠ .page p) ∧
      ∀ c, serverPosition cell reserved caller stream ranked j ≠ .position c := by
  refine ⟨fun p h => ?_, fun c h => ?_⟩
  · have served := page_needs_serving h
    rw [idle] at served
    cases served
  · have served := position_needs_serving h
    rw [idle] at served
    cases served

/-- A cold journal, with no member list bound to its watermark index, cannot
serve the current view. -/
theorem cold_journal_cannot_serve {j : Journal} (current : j.closing = false) (cold : j.marks.members = none) :
    serves j = false := by
  have uncertified : OwnerCertification.complete j.marks = none := by
    simp [OwnerCertification.complete, cold]
  simp [serves, current, uncertified]

theorem complete_none_of_busy {w : Watermarks} (h : OwnerReadiness.readCurrent w = .busy) :
    OwnerCertification.complete w = none := by
  cases hc : OwnerCertification.complete w with
  | none => rfl
  | some t => simp [OwnerReadiness.readCurrent, hc] at h

/-- A member still in backfill has no certified watermark, so the journal
refuses pages and tail reads alike until it can serve. -/
theorem backfilling_journal_cannot_serve {j : Journal} {b : OwnerCertification.Bound}
    {s : OwnerCertification.Source} (current : j.closing = false) (cls : OwnerCertification.Classified j.marks)
    (unique : (j.marks.matched.map Prod.snd).Nodup) (bound : j.marks.members = some b) (member : s ∈ b.members)
    (missing : ∀ mark ∈ j.marks.matched, mark.2 ≠ s) : serves j = false := by
  have uncertified :=
    complete_none_of_busy (OwnerReadiness.partial_backfill_is_busy cls unique bound member missing)
  simp [serves, current, uncertified]

/-- A closing predecessor serves only once it is closed. -/
theorem open_predecessor_cannot_serve {j : Journal} (closing : j.closing = true) (open_ : j.closed = false) :
    serves j = false := by
  simp [serves, closing, open_]

/-! ## A page binds the issuing owner, shard and position -/

theorem readLocal_next {j : Journal} {start : Nat} {interval : Range} {limit : Nat} {p : Page}
    (h : readLocal j start interval limit = .page p) : ∃ s, p.next = { j.origin with seq := s } := by
  unfold readLocal at h
  split at h
  · cases h
  · split at h
    · cases h
    · cases h
      exact ⟨_, rfl⟩

theorem readPage_next {j : Journal} {cursor : Option Cursor} {interval : Range} {limit : Nat}
    {translated : List Entry × Nat} {p : Page} (h : readPage j cursor interval limit translated = .page p) :
    ∃ s, p.next = { j.origin with seq := s } := by
  unfold readPage at h
  split at h
  · cases h
  · split at h
    · cases h
    · split at h
      · exact readLocal_next h
      · cases h
        exact ⟨_, rfl⟩

/-- Every served page names this keeper, this generation and the opened
stream in its cursor. -/
theorem page_binds_owner {cell : Option Nat} {reserved : Nat → Bool} {caller : Scope} {stream : Stream}
    {ranked : Bool} {j : Journal} {cursor : Option Cursor} {interval : Range} {limit : Nat}
    {translated : List Entry × Nat} {p : Page} (opened : j.origin.stream = stream)
    (h : serverPage cell reserved caller stream ranked j cursor interval limit translated = .page p) :
    p.next.owner = j.origin.owner ∧ p.next.generation = j.origin.generation ∧ p.next.stream = stream := by
  have read : readPage j cursor interval limit translated = .page p := by
    cases ha : authorizeRead cell reserved caller stream with
    | some r => simp [serverPage, ha] at h
    | none =>
      have hs := page_needs_serving h
      cases hr : ranked with
      | false => simp [serverPage, ha, hr] at h
      | true =>
        cases hread : readPage j cursor interval limit translated with
        | page q =>
          simp [serverPage, ha, hr, hs, hread] at h
          subst h
          rfl
        | busy => simp [serverPage, ha, hr, hs, hread] at h
        | invalid => simp [serverPage, ha, hr, hs, hread] at h
        | expired => simp [serverPage, ha, hr, hs, hread] at h
  obtain ⟨s, hn⟩ := readPage_next read
  rw [hn, ← opened]
  exact ⟨rfl, rfl, rfl⟩

/-- A cursor of another shard never selects entries of this one. -/
theorem page_cursor_same_shard {j : Journal} {c : Cursor} {interval : Range} {limit : Nat}
    {translated : List Entry × Nat} {p : Page} (h : readPage j (some c) interval limit translated = .page p) :
    c.stream = j.origin.stream := by
  cases same : decide (c.stream = j.origin.stream) with
  | true => exact of_decide_eq_true same
  | false =>
    have other := of_decide_eq_false same
    have foreign : foreignStream j (some c) = true := by simp [foreignStream, anyCursor, other]
    unfold readPage at h
    split at h
    · cases h
    · rw [if_pos foreign] at h
      cases h

/-- A same-owner zero-limit probe returns no entries and keeps its position. -/
theorem zero_limit_probe_keeps_position {j : Journal} {c : Cursor} {interval : Range}
    {translated : List Entry × Nat} {p : Page} (own : c.owner = j.origin.owner)
    (gen : c.generation = j.origin.generation) (h : readPage j (some c) interval 0 translated = .page p) :
    p.entries = [] ∧ p.next.seq = c.seq := by
  unfold readPage at h
  split at h
  · cases h
  · split at h
    · cases h
    · split at h
      · unfold readLocal at h
        split at h
        · cases h
        · split at h
          · cases h
          · cases h
            simp [pageAt, localEntries, nextSeq]
      · rename_i notOwn
        exact (notOwn ⟨own, gen⟩).elim

/-! ## Tail reads -/

/-- A tail read answers the exclusive high water of the issuing owner. -/
theorem position_is_tail {cell : Option Nat} {reserved : Nat → Bool} {caller : Scope} {stream : Stream}
    {ranked : Bool} {j : Journal} {c : Cursor}
    (h : serverPosition cell reserved caller stream ranked j = .position c) :
    c = tail j ∧ c.seq = j.high ∧ c.owner = j.origin.owner ∧ c.generation = j.origin.generation := by
  have hs := position_needs_serving h
  have done : c = tail j := by
    cases ha : authorizeRead cell reserved caller stream with
    | some r => simp [serverPosition, ha] at h
    | none =>
      cases hr : ranked with
      | false => simp [serverPosition, ha, hr] at h
      | true =>
        simp [serverPosition, ha, hr, hs] at h
        cases h
        rfl
  subst done
  exact ⟨rfl, rfl, rfl, rfl⟩

/-- The tail is the `next` cursor of an exhausted positive-limit page, so a
tail read and a page read agree on the high water. -/
theorem exhausted_page_ends_at_tail {j : Journal} {s : Nat} {interval : Range} {limit : Nat}
    (positive : limit ≠ 0) (within : s ≤ j.high) (retained : j.floor ≤ s)
    (empty : localEntries j s interval limit = []) :
    readLocal j s interval limit = .page ⟨[], tail j, []⟩ := by
  unfold readLocal
  rw [if_neg (Nat.not_lt.mpr within), if_neg (Nat.not_lt.mpr retained)]
  simp [pageAt, empty, nextSeq, tail, positive]

/-- A tail read never touches the retained entries or their evidence. -/
theorem position_ignores_entries (cell : Option Nat) (reserved : Nat → Bool) (caller : Scope) (stream : Stream)
    (ranked : Bool) (j : Journal) (entries : List Entry) :
    serverPosition cell reserved caller stream ranked { j with entries := entries } =
      serverPosition cell reserved caller stream ranked j := rfl

/-! ## The client check -/

/-- The entry loop of `page_verifies`: strictly increasing owner positions
above `last`, nonzero source sequences, keys in the interval, and evidence
signed by the source for the stream's scope. -/
def checkEntries (scope : Scope) (interval : Range) : Nat → List Entry → Option Nat
  | last, [] => some last
  | last, e :: rest =>
    if last < e.seq ∧ e.srcSeq ≠ 0 ∧ interval.contains e.key = true ∧ e.verifies scope = true then
      checkEntries scope interval e.seq rest
    else none

/-- `before`: the cursor's position when it names the same owner, stream and
generation as the page. -/
def sameOwner (page : Page) (owner : Nat) (stream : Stream) : Option Cursor → Option Nat
  | some c => if c.owner = owner ∧ c.stream = stream ∧ c.generation = page.next.generation then some c.seq else none
  | none => none

def probeMoved (limit next : Nat) : Option Nat → Bool
  | some s => decide (limit = 0) && decide (next ≠ s)
  | none => false

/-- `page_verifies` without the successor-start check. -/
def pageVerifies (page : Page) (owner : Nat) (stream : Stream) (interval : Range) (cursor : Option Cursor)
    (limit : Nat) : Bool :=
  decide (page.next.owner = owner) && decide (page.next.stream = stream) && decide (page.entries.length ≤ limit) &&
    !(probeMoved limit page.next.seq (sameOwner page owner stream cursor)) &&
    match checkEntries stream.scope interval ((sameOwner page owner stream cursor).getD 0) page.entries with
    | some last => decide (last ≤ page.next.seq) && (page.entries.isEmpty || decide (page.next.seq = last))
    | none => false

theorem checkEntries_spec {scope : Scope} {interval : Range} : ∀ (start : Nat) (es : List Entry) (last : Nat),
    checkEntries scope interval start es = some last →
      start ≤ last ∧ ∀ e ∈ es, start < e.seq ∧ e.seq ≤ last ∧ e.srcSeq ≠ 0 ∧ interval.contains e.key = true ∧
        e.verifies scope = true
  | start, [], last, h => by
    simp only [checkEntries, Option.some.injEq] at h
    subst h
    exact ⟨Nat.le_refl _, fun e m => by simp at m⟩
  | start, e :: rest, last, h => by
    simp only [checkEntries] at h
    split at h
    · rename_i ok
      obtain ⟨lt, nz, inside, ver⟩ := ok
      obtain ⟨le, each⟩ := checkEntries_spec e.seq rest last h
      refine ⟨Nat.le_trans (Nat.le_of_lt lt) le, ?_⟩
      intro x m
      rcases List.mem_cons.mp m with same | later
      · subst same
        exact ⟨lt, le, nz, inside, ver⟩
      · obtain ⟨xl, xle, xnz, xin, xver⟩ := each x later
        exact ⟨Nat.lt_trans lt xl, xle, xnz, xin, xver⟩
    · cases h

/-- A verified page names the polled owner and the queried stream, holds at
most `limit` entries, and every entry lies after a same-owner cursor, at or
below `next`, inside the interval, with a nonzero source sequence and
evidence the source signed for the stream's scope. -/
theorem verified_page_binds {page : Page} {owner : Nat} {stream : Stream} {interval : Range}
    {cursor : Option Cursor} {limit : Nat} (h : pageVerifies page owner stream interval cursor limit = true) :
    page.next.owner = owner ∧ page.next.stream = stream ∧ page.entries.length ≤ limit ∧
      ∀ e ∈ page.entries, (sameOwner page owner stream cursor).getD 0 < e.seq ∧ e.seq ≤ page.next.seq ∧
        e.srcSeq ≠ 0 ∧ interval.contains e.key = true ∧ e.verifies stream.scope = true := by
  simp only [pageVerifies, Bool.and_eq_true, decide_eq_true_eq] at h
  obtain ⟨⟨⟨⟨own, str⟩, len⟩, _⟩, rest⟩ := h
  refine ⟨own, str, len, ?_⟩
  cases hc : checkEntries stream.scope interval ((sameOwner page owner stream cursor).getD 0) page.entries with
  | none => simp [hc] at rest
  | some last =>
    simp only [hc, Bool.and_eq_true, decide_eq_true_eq] at rest
    obtain ⟨_, each⟩ := checkEntries_spec _ _ _ hc
    intro e m
    obtain ⟨lo, hi, nz, inside, ver⟩ := each e m
    exact ⟨lo, Nat.le_trans hi rest.1, nz, inside, ver⟩

/-- The client refuses a zero-limit probe that moved a same-owner cursor. -/
theorem verified_probe_keeps_position {page : Page} {owner : Nat} {stream : Stream} {interval : Range}
    {c : Cursor} (own : c.owner = owner) (str : c.stream = stream) (gen : c.generation = page.next.generation)
    (h : pageVerifies page owner stream interval (some c) 0 = true) : page.next.seq = c.seq := by
  have same : sameOwner page owner stream (some c) = some c.seq := by
    simp [sameOwner, own, str, gen]
  simp only [pageVerifies, Bool.and_eq_true, decide_eq_true_eq] at h
  obtain ⟨⟨_, probe⟩, _⟩ := h
  rw [same] at probe
  cases hm : decide (page.next.seq = c.seq) with
  | true => exact of_decide_eq_true hm
  | false =>
    have moved := of_decide_eq_false hm
    simp [probeMoved, moved] at probe

/-! ## Wire version -/

def VERSION : Nat := 0xDF

/-- `WireReader::open`: the first byte must equal the expected version. -/
def openWire (version : Nat) : List Nat → Option (List Nat)
  | b :: rest => if b = version then some rest else none
  | [] => none

def encodeRequest (body : List Nat) : List Nat := VERSION :: body

def decodeRequest (bytes : List Nat) : Option (List Nat) := openWire VERSION bytes

theorem decode_encode (body : List Nat) : decodeRequest (encodeRequest body) = some body := by
  simp [decodeRequest, encodeRequest, openWire]

/-- Any other leading byte is refused before the body is read. -/
theorem other_version_refused {b : Nat} (other : b ≠ VERSION) (rest : List Nat) :
    decodeRequest (b :: rest) = none := by
  simp [decodeRequest, openWire, other]

/-- The retired keeper-local wire version `0xE5` is refused. -/
theorem retired_version_refused (rest : List Nat) : decodeRequest (0xE5 :: rest) = none :=
  other_version_refused (by decide) rest

/-! ## Mutation controls -/

section Controls

def noReserved : Nat → Bool := fun _ => false

def scope0 : Scope := ⟨1, 7⟩
def range0 : Range := ⟨0, 100⟩
def stream0 : Stream := ⟨scope0, 1, range0⟩
/-- Another shard over the same keys, born at a later view. -/
def streamB : Stream := ⟨scope0, 2, range0⟩
def origin0 : Cursor := ⟨2, 5, 0, stream0⟩

def e1 : Entry := ⟨1, 10, 3, 1, 3, scope0⟩
def e2 : Entry := ⟨2, 20, 3, 2, 3, scope0⟩

def src3 : OwnerCertification.Source := ⟨3, 1, 0⟩
def ready0 : Watermarks := ⟨some ⟨0, [src3]⟩, [((4 : Int), src3)], [], []⟩
def backfilling0 : Watermarks := ⟨some ⟨0, [src3]⟩, [], [], []⟩

def j0 : Journal := ⟨true, false, false, ready0, origin0, 2, [e1, e2], 0⟩
def jBackfill : Journal := { j0 with marks := backfilling0 }

/-- Serve a foreign pool: compare only the cell. -/
def authorizeCellOnly (cell : Option Nat) (stream : Stream) : Option Refusal :=
  if cell ≠ some stream.scope.cell then some .notInScope else none

/-- Expose the tail without the readiness check. -/
def positionUnchecked (j : Journal) : Reply := .position (tail j)

/-- Omit the issuing owner from the returned cursor. -/
def pageNoOwner (j : Journal) (entries : List Entry) (limit pos : Nat) : Page :=
  ⟨entries, { j.origin with owner := 0, seq := nextSeq entries limit pos j.high }, []⟩

/-- Advance a zero-limit probe to the high water. -/
def nextSeqAdvancing (entries : List Entry) (_limit _pos high : Nat) : Nat :=
  match entries.getLast? with
  | some e => e.seq
  | none => high

/-- Read with a cursor from another shard. -/
def readPageAnyShard (j : Journal) (cursor : Option Cursor) (interval : Range) (limit : Nat) : ReadResult :=
  readLocal j (cursor.getD j.origin).seq interval limit

/-- Accept a retired keeper-local request. -/
def openLenient (bytes : List Nat) : Option (List Nat) :=
  match bytes with
  | b :: rest => if b = VERSION ∨ b = 0xE5 then some rest else none
  | [] => none

theorem control_foreign_pool :
    authorizeRead (some 1) noReserved ⟨1, 8⟩ stream0 = some .notInScope ∧
      authorizeCellOnly (some 1) stream0 = none := by
  decide

theorem control_tail_during_backfill :
    serverPosition (some 1) noReserved scope0 stream0 true jBackfill = .refused .unavailable ∧
      positionUnchecked jBackfill = .position ⟨2, 5, 2, stream0⟩ ∧
      serverPosition (some 1) noReserved scope0 stream0 true j0 = .position ⟨2, 5, 2, stream0⟩ := by
  decide

theorem control_omit_owner :
    serverPage (some 1) noReserved scope0 stream0 true j0 none range0 1 ([], 0) =
        .page ⟨[e1], ⟨2, 5, 1, stream0⟩, []⟩ ∧
      pageVerifies ⟨[e1], ⟨2, 5, 1, stream0⟩, []⟩ 2 stream0 range0 none 1 = true ∧
      pageVerifies (pageNoOwner j0 [e1] 1 0) 2 stream0 range0 none 1 = false := by
  decide

theorem control_advance_probe :
    readPage j0 (some ⟨2, 5, 1, stream0⟩) range0 0 ([], 0) = .page ⟨[], ⟨2, 5, 1, stream0⟩, []⟩ ∧
      nextSeqAdvancing [] 0 1 2 = 2 ∧
      pageVerifies ⟨[], ⟨2, 5, 2, stream0⟩, []⟩ 2 stream0 range0 (some ⟨2, 5, 1, stream0⟩) 0 = false := by
  decide

theorem control_other_shard :
    readPage j0 (some ⟨2, 5, 0, streamB⟩) range0 1 ([], 0) = .busy ∧
      readPageAnyShard j0 (some ⟨2, 5, 0, streamB⟩) range0 1 = .page ⟨[e1], ⟨2, 5, 1, stream0⟩, []⟩ := by
  decide

theorem control_retired_wire :
    decodeRequest [0xE5, 16] = none ∧ openLenient [0xE5, 16] = some [16] := by
  decide

end Controls

end Logkeeper.Feed.OwnerRead
