import Logkeeper.Feed.Continuity

namespace Logkeeper.Feed.Retention

/-- Entries in the deque are consecutive: the first has sequence `floor + 1`.
Sequence exhaustion is outside the domain of `AdvanceFeed::record`. -/
structure Window (E : Type) where
  floor : Nat
  entries : List E

def Window.high (w : Window E) : Nat := w.floor + w.entries.length

def Window.trim (w : Window E) (limit : Nat) : Window E :=
  let remove := w.entries.length - limit
  ⟨w.floor + remove, w.entries.drop remove⟩

def Window.record (w : Window E) (limit : Nat) (entry : E) : Window E :=
  (Window.mk w.floor (w.entries ++ [entry])).trim limit

theorem eviction_preserves_suffix_and_high (w : Window E) (limit : Nat) :
    (w.trim limit).entries = w.entries.drop ((w.trim limit).floor - w.floor) ∧
    (w.trim limit).entries.length ≤ limit ∧ (w.trim limit).high = w.high := by
  simp only [Window.trim, Window.high, List.length_drop]
  refine ⟨?_, by omega, by omega⟩
  have h : w.floor + (w.entries.length - limit) - w.floor = w.entries.length - limit := by omega
  rw [h]

theorem published_advance_gets_one_sequence (w : Window E) (limit : Nat) (entry : E) :
    (w.record limit entry).high = w.high + 1 := by
  unfold Window.record
  rw [(eviction_preserves_suffix_and_high _ limit).2.2]
  simp [Window.high, Nat.add_assoc]

/-- The WAL carries exactly one evidence object for a live extending Append
or a commit-raising seal note. No evidence is synthesized during replay. -/
inductive Change (E : Type) where
  | append (entry : E)
  | note (entry : E)
  | other

def Change.entry : Change E → Option E
  | .append e | .note e => some e
  | .other => none

def replay (w : Window E) (limit : Nat) (changes : List (Change E)) : Window E :=
  changes.foldl (fun w event => (event.entry.map (w.record limit)).getD w) w

theorem replay_advance_once (w : Window E) (limit : Nat) (e : E) :
    (replay w limit [.append e]).high = w.high + 1 ∧
    (replay w limit [.note e]).high = w.high + 1 ∧
    replay w limit [.other] = w :=
  ⟨published_advance_gets_one_sequence w limit e, published_advance_gets_one_sequence w limit e, rfl⟩

theorem checkpoint_and_tail_equal_full_feed (w : Window E) (limit : Nat)
    (covered tail : List (Change E)) :
    replay (replay w limit covered) limit tail = replay w limit (covered ++ tail) := by
  simp [replay, List.foldl_append]

/-- A manifest serializes the floor and ordered suffix. The slot cut only
decides whether to apply the secondary slot update of a `Change::Advance`. -/
def replayFrame (w : Window E) (limit : Nat) (event : Change E) (slot : S)
    (applySlot : Bool) (slotUpdate : S → S) : Window E × S :=
  (replay w limit [event], if applySlot then slotUpdate slot else slot)

theorem early_slot_snapshot_does_not_skip_feed (w : Window E) (limit : Nat) (event : Change E)
    (slot : S) (slotUpdate : S → S) :
    (replayFrame w limit event slot false slotUpdate).1 =
      (replayFrame w limit event slot true slotUpdate).1 := rfl

private theorem record_without_eviction (w : Window E) (limit : Nat) (entry : E)
    (fits : w.entries.length + 1 ≤ limit) :
    w.record limit entry = ⟨w.floor, w.entries ++ [entry]⟩ := by
  have cap : (w.entries ++ [entry]).length ≤ limit := by simpa using fits
  simp only [Window.record, Window.trim, Nat.sub_eq_zero_of_le cap, List.drop_zero, Nat.add_zero]

/-- Loading the manifest starts with the saved floor and appends the saved
ordered entries. The saved count is already within the configured bound. -/
theorem load_manifest (floor limit : Nat) («prefix» suffix : List E)
    (fits : «prefix».length + suffix.length ≤ limit) :
    replay ⟨floor, «prefix»⟩ limit (suffix.map Change.append) = ⟨floor, «prefix» ++ suffix⟩ := by
  induction suffix generalizing «prefix» with
  | nil => simp [replay]
  | cons entry rest ih =>
    have cap : «prefix».length + 1 ≤ limit := by simp at fits; omega
    have length : («prefix» ++ [entry]).length + rest.length ≤ limit := by simp at fits ⊢; omega
    change replay ((Window.mk floor «prefix»).record limit entry) limit (rest.map Change.append) = _
    rw [record_without_eviction _ _ _ cap, ih _ length]
    simp [List.append_assoc]

structure Cursor where
  incarnation : Nat
  scope : Nat
  seq : Nat
  range : Interval

def Covers (parent child : Interval) : Prop :=
  parent.start ≤ child.start ∧ match parent.stop, child.stop with
  | none, _ => True
  | some stop, some childStop => childStop ≤ stop
  | some _, none => False

def ValidRange (range : Interval) : Prop :=
  match range.stop with | none => True | some stop => range.start < stop

def ValidCursor (cursor : Cursor) (incarnation scope floor high : Nat) (requested : Interval) : Prop :=
  floor ≤ cursor.seq ∧ cursor.seq ≤ high ∧ cursor.incarnation = incarnation ∧
    cursor.scope = scope ∧ ValidRange cursor.range ∧ Covers cursor.range requested

theorem child_inherits_contained_cursor {cursor : Cursor} {incarnation scope floor high : Nat}
    {child : Interval} (valid : ValidCursor cursor incarnation scope floor high cursor.range)
    (contained : Covers cursor.range child) : ValidCursor cursor incarnation scope floor high child :=
  ⟨valid.1, valid.2.1, valid.2.2.1, valid.2.2.2.1, valid.2.2.2.2.1, contained⟩

theorem cursor_expired {cursor : Cursor} {incarnation scope floor high : Nat} {requested : Interval}
    (stale : cursor.incarnation ≠ incarnation ∨ cursor.seq < floor ∨ high < cursor.seq) :
    ¬ ValidCursor cursor incarnation scope floor high requested := by
  intro valid
  rcases stale with old | below | above
  · exact old valid.2.2.1
  · exact (Nat.not_lt_of_ge valid.1) below
  · exact (Nat.not_lt_of_ge valid.2.1) above

/-- `first` in `interval_entries` keeps the smallest `limit` sequences from
the ordered interval indexes. In sequence order that is `take limit` of
the scope-and-range filter above the input cursor. -/
def matching (after : Nat) (inInterval : Nat → Bool) (seqs : List Nat) : List Nat :=
  seqs.filter (fun seq => decide (after < seq) && inInterval seq)

def nextSeq (after high limit : Nat) (entries : List Nat) : Nat :=
  entries.getLast?.getD (if limit = 0 then after else high)

private theorem omitted_after_last (l : List Nat) (limit after high : Nat)
    (sorted : l.Pairwise (· < ·)) (above : ∀ seq ∈ l, after < seq) :
    ∀ seq ∈ l.drop limit, nextSeq after high limit (l.take limit) < seq := by
  intro seq omitted
  by_cases empty : l.take limit = []
  · rcases List.take_eq_nil_iff.mp empty with zero | noEntries
    · subst limit
      exact above seq (List.mem_of_mem_drop omitted)
    · subst l
      simp at omitted
  · have ordered : ((l.take limit) ++ (l.drop limit)).Pairwise (· < ·) := by simpa using sorted
    have cross := (List.pairwise_append.mp ordered).2.2
    have last := cross _ (List.getLast_mem empty) seq omitted
    simpa [nextSeq, List.getLast?_eq_some_getLast empty] using last

theorem page_returns_first_entries_without_skipping (seqs : List Nat)
    (after high limit : Nat) (inInterval : Nat → Bool) (sorted : seqs.Pairwise (· < ·)) :
    let eligible := matching after inInterval seqs
    let entries := eligible.take limit
    ∀ seq ∈ eligible.drop limit, nextSeq after high limit entries < seq := by
  apply omitted_after_last
  · exact sorted.filter _
  · intro seq member
    have h := (List.mem_filter.mp member).2
    rw [Bool.and_eq_true] at h
    exact of_decide_eq_true h.1

/-- Controls: ignoring the floor admits cursor zero behind a retired entry;
returning the high-water mark after a full page consumes the omitted match;
skipping a covered slot's event also loses its independently published entry. -/
theorem ignoring_floor_control :
    ¬ ValidCursor ⟨1, 0, 0, ⟨0, none⟩⟩ 1 0 1 2 ⟨0, none⟩ :=
  cursor_expired (Or.inr (Or.inl (by decide)))

theorem using_high_after_full_page_control :
    2 ∈ ([1, 2] : List Nat).drop 1 ∧ nextSeq 0 2 1 ([1, 2].take 1) < 2 ∧ ¬ 2 < 2 := by decide

theorem skipping_covered_event_control :
    (replayFrame ⟨0, []⟩ 1 (.append 7) () false id).1.high ≠ (0 : Nat) := by decide

end Logkeeper.Feed.Retention
