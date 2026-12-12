import Logkeeper.Feed.SourceTime

namespace Logkeeper.Feed.SourceWal

/-! POOLFEED-OWNER-SOURCE: source sequence assignment survives retries and retention.

A projection of `StreamWal::{read,stage,replay,advance_floor,reclaim,head,
save_head,write_assignments,assignment,load,save}` in
`keeper/src/store/source_wal.rs`, reached through `SegmentStore::
source_advances` in `keeper/src/store.rs`, and of the Append path of
`keeper/src/store/commit.rs`.

One stream WAL of one source incarnation is its durable head (numbered high
water, retention floor and the scope offset it covers, the scope offset its
numbered prefix covers, the time floor) and its durable assignment slots, one
per source sequence. Every write is one atomic `publish` (`save`), so a crash
leaves the disk after some prefix of the writes of an operation, and every
operation starts from the durable head (`head`). The projection therefore
keeps only the disk and two ghosts: `num`, the assignment committed for each
sequence (`none` for a reserved retention position), and `returned`, the
greatest sequence any reply has named. The page layout is kept where it
matters: sequence `s` lives in page `(s - 1) / P` (`PAGE = 128`; every
theorem holds for any page size).

Steps.
* `ahead` is the page writes of a numbering turn cut short before its head
  rename: any assignments written above the head (`write_assignments` reads
  and rewrites a page from the head's slot on, so slots at or below the head
  in that page are kept; slots at or below the floor are never read).
* `commit` is a whole `stage` turn: the selected observations after the
  head's offset, in ascending offset order (POOLFEED-OWNER-OUTBOX's
  selection), each stamped at least at the time floor, written at
  `high + 1, high + 2, …` (`zipSeq`), then the head saved with the new high
  water and the covered offset `through`, then the reply. An empty page only
  moves the covered offset.
* `gap` is the unassigned branch of `advance_floor`: retention passed
  observations the head never numbered, so a fresh position `high + 1`
  becomes the floor. `search` is the assigned branch: the binary search
  finds the last numbered sequence at or below the retention offset; each
  iteration shrinks `last - first`, so fuel `high - floor` runs it to its end.
* `unlink` is one page removal of `reclaim`, allowed only below the durable
  floor's page: `read` and `prepare_backfill` run `advance_floor`, which saves
  the head on any change and fails the turn on a failed save, before
  `reclaim`.

Proved here:
* `stage_numbers`, `zipSeq_cover`, `one_sequence_each`: a turn assigns its
  observations `high + 1, …` in WAL order, and no observation ever holds two
  sequences.
* `Inv.live`, `returned_covered`, `commit_returned`: every returned sequence is
  at or below the saved head and its durable slot holds its assignment.
* `Step.num_stable`, `Steps.num_stable`, `replay_exact`, `ahead_keeps_numbering`,
  `commit_overwrites_ahead`: replay returns the committed numbering, also
  after pages were written ahead of the head.
* `Step.floor_monotone`, `gap_blocks_old_tail`, `Inv.retained`: the floor only
  rises; an unassigned loss reserves a position the old tail sits below; every
  sequence above the floor is still in the outbox.
* `Inv.unlink`: a page is removed only below the durable floor and no live slot
  goes with it.
* `commit_within_published`: a saved head and its pages reference only the
  published segment WAL prefix.
* `append_independent`: Append admission and publication take no source WAL
  stripe and touch no source file, and the source WAL path takes neither the
  admission queue nor the segment files.

Scope edges. The outbox contract (ascending, published, synced observations
and the `through` bound) is POOLFEED-OWNER-OUTBOX's; the time floor and
watermarks are POOLFEED-OWNER-SOURCE-TIME's; the route bounds and split
markers are LKVIEW-RANGE's; the lease check `check` is LKVIEW-APPLY-FENCE's.
`replay` also compares each re-read observation's offset with its assignment
and refuses a moved outbox (`outbox_moved`), so its evidence is the numbered
observation's; the projection keeps the numbering it compares against. A
stream WAL file names its stream digest and incarnation and `load` refuses a
body bound to another (`load_binds`). -/

structure Assign where
  offset : Nat
  time : Int
  deriving DecidableEq, Repr

structure Obs where
  offset : Nat
  acc : Int
  deriving DecidableEq, Repr

structure Head where
  high : Nat
  floor : Nat
  floorOffset : Nat
  offset : Nat
  timeFloor : Int
  deriving DecidableEq, Repr

structure Disk where
  head : Head
  slots : Nat → Option Assign

structure Sys where
  disk : Disk
  num : Nat → Option Assign
  returned : Nat

def put (f : Nat → Option Assign) (k : Nat) (v : Option Assign) : Nat → Option Assign :=
  fun j => if j = k then v else f j

/-- `write_assignments` from `after + 1` on. -/
def writeSlots (f : Nat → Option Assign) : Nat → List Assign → Nat → Option Assign
  | _, [] => f
  | after, a :: as => writeSlots (put f (after + 1) (some a)) (after + 1) as

/-- The sequences `stage` gives a page: `after + 1, after + 2, …`. -/
def zipSeq : Nat → List Assign → List (Nat × Assign)
  | _, [] => []
  | after, a :: as => (after + 1, a) :: zipSeq (after + 1) as

/-- `stage` stamps each observation at its acceptance time raised to the time floor. -/
def assignOf (tf : Int) (o : Obs) : Assign := ⟨o.offset, max o.acc tf⟩

def stageAs (h : Head) (obs : List Obs) : List Assign := obs.map (assignOf h.timeFloor)

theorem writeSlots_below : ∀ (as : List Assign) (f : Nat → Option Assign) (after s : Nat),
    s ≤ after → writeSlots f after as s = f s
  | [], _, _, _, _ => rfl
  | a :: as, f, after, s, h => by
    show writeSlots (put f (after + 1) (some a)) (after + 1) as s = f s
    rw [writeSlots_below as _ (after + 1) s (Nat.le_succ_of_le h)]
    show (if s = after + 1 then some a else f s) = f s
    rw [if_neg (by omega)]

theorem writeSlots_above : ∀ (as : List Assign) (f : Nat → Option Assign) (after s : Nat),
    after + as.length < s → writeSlots f after as s = f s
  | [], _, _, _, _ => rfl
  | a :: as, f, after, s, h => by
    have h' : after + 1 + as.length < s := by
      have h0 : after + (as.length + 1) < s := h
      omega
    show writeSlots (put f (after + 1) (some a)) (after + 1) as s = f s
    rw [writeSlots_above as _ (after + 1) s h']
    show (if s = after + 1 then some a else f s) = f s
    rw [if_neg (by omega)]

theorem writeSlots_zip : ∀ (as : List Assign) (f : Nat → Option Assign) (after : Nat) (p : Nat × Assign),
    p ∈ zipSeq after as → writeSlots f after as p.1 = some p.2
  | [], _, _, p, h => by
    change p ∈ ([] : List (Nat × Assign)) at h
    cases h
  | a :: as, f, after, p, h => by
    have h' : p ∈ (after + 1, a) :: zipSeq (after + 1) as := h
    show writeSlots (put f (after + 1) (some a)) (after + 1) as p.1 = some p.2
    rcases List.mem_cons.mp h' with e | e
    · subst e
      rw [writeSlots_below as _ (after + 1) (after + 1) (Nat.le_refl _)]
      show (if after + 1 = after + 1 then some a else f (after + 1)) = some a
      rw [if_pos rfl]
    · exact writeSlots_zip as (put f (after + 1) (some a)) (after + 1) p e

theorem zipSeq_range : ∀ (as : List Assign) (after : Nat) (p : Nat × Assign),
    p ∈ zipSeq after as → after < p.1 ∧ p.1 ≤ after + as.length
  | [], _, p, h => by
    change p ∈ ([] : List (Nat × Assign)) at h
    cases h
  | a :: as, after, p, h => by
    have h' : p ∈ (after + 1, a) :: zipSeq (after + 1) as := h
    show after < p.1 ∧ p.1 ≤ after + (as.length + 1)
    rcases List.mem_cons.mp h' with e | e
    · subst e
      show after < after + 1 ∧ after + 1 ≤ after + (as.length + 1)
      omega
    · have r := zipSeq_range as (after + 1) p e
      omega

theorem zipSeq_cover : ∀ (as : List Assign) (after s : Nat), after < s → s ≤ after + as.length →
    ∃ a, (s, a) ∈ zipSeq after as
  | [], after, s, h1, h2 => by
    have h0 : s ≤ after := h2
    exact absurd h1 (by omega)
  | a :: as, after, s, h1, h2 => by
    have h2' : s ≤ after + (as.length + 1) := h2
    by_cases e : s = after + 1
    · refine ⟨a, ?_⟩
      show (s, a) ∈ (after + 1, a) :: zipSeq (after + 1) as
      rw [e]
      exact List.mem_cons.mpr (Or.inl rfl)
    · obtain ⟨b, hb⟩ := zipSeq_cover as (after + 1) s (by omega) (by omega)
      exact ⟨b, List.mem_cons.mpr (Or.inr hb)⟩

/-! ## Steps -/

/-- Pages written ahead of the head; the head rename has not happened. -/
def aheadF (x : Sys) (as : List Assign) : Sys :=
  { x with disk := { x.disk with slots := writeSlots x.disk.slots x.disk.head.high as } }

/-- A whole numbering turn: pages, then the head, then the reply. -/
def commitWith (x : Sys) (as : List Assign) (through : Nat) : Sys :=
  { disk := { head := { x.disk.head with high := x.disk.head.high + as.length, offset := through },
              slots := writeSlots x.disk.slots x.disk.head.high as },
    num := writeSlots x.num x.disk.head.high as,
    returned := x.disk.head.high + as.length }

def commitF (x : Sys) (obs : List Obs) (through : Nat) : Sys := commitWith x (stageAs x.disk.head obs) through

/-- The unassigned branch of `advance_floor`. -/
def gapF (x : Sys) (raw : Nat) : Sys :=
  { disk := { head := { x.disk.head with high := x.disk.head.high + 1, floor := x.disk.head.high + 1,
                                          offset := raw, floorOffset := raw },
              slots := x.disk.slots },
    num := fun s => if s = x.disk.head.high + 1 then none else x.num s,
    returned := x.returned }

/-- `self.assignment(s)?.offset`. -/
def offOf (f : Nat → Option Assign) (s : Nat) : Nat :=
  match f s with
  | some a => a.offset
  | none => 0

/-- The binary search of `advance_floor`, with `middle = first + ⌈(last - first) / 2⌉`. -/
def search (off : Nat → Nat) (raw : Nat) : Nat → Nat → Nat → Nat
  | 0, first, _ => first
  | fuel + 1, first, last =>
    if first < last then
      if off (first + (last - first + 1) / 2) ≤ raw then search off raw fuel (first + (last - first + 1) / 2) last
      else search off raw fuel first (first + (last - first + 1) / 2 - 1)
    else first

/-- The assigned branch of `advance_floor`. -/
def searchF (x : Sys) (raw : Nat) : Sys :=
  { x with disk := { x.disk with head := { x.disk.head with
      floor := search (offOf x.disk.slots) raw (x.disk.head.high - x.disk.head.floor) x.disk.head.floor x.disk.head.high,
      floorOffset := raw } } }

/-- One page removal of `reclaim`. -/
def unlinkF (P : Nat) (x : Sys) (p : Nat) : Sys :=
  { x with disk := { x.disk with slots := fun s => if (s - 1) / P = p then none else x.disk.slots s } }

inductive Step (P : Nat) : Sys → Sys → Prop
  | ahead (x : Sys) (as : List Assign) : Step P x (aheadF x as)
  | commit (x : Sys) (obs : List Obs) (through : Nat)
      (fresh : ∀ p ∈ zipSeq x.disk.head.high (stageAs x.disk.head obs),
        x.disk.head.offset < p.2.offset ∧ p.2.offset ≤ through)
      (ascending : ∀ p ∈ zipSeq x.disk.head.high (stageAs x.disk.head obs),
        ∀ q ∈ zipSeq x.disk.head.high (stageAs x.disk.head obs), p.1 < q.1 → p.2.offset < q.2.offset)
      (forward : x.disk.head.offset ≤ through) : Step P x (commitF x obs through)
  | gap (x : Sys) (raw : Nat) (lost : x.disk.head.offset < raw) (newer : x.disk.head.floorOffset < raw) :
      Step P x (gapF x raw)
  | search (x : Sys) (raw : Nat) (newer : x.disk.head.floorOffset < raw) (within : raw ≤ x.disk.head.offset) :
      Step P x (searchF x raw)
  | unlink (x : Sys) (p : Nat) (covered : p < x.disk.head.floor / P) : Step P x (unlinkF P x p)

inductive Steps (P : Nat) : Sys → Sys → Prop
  | refl (x : Sys) : Steps P x x
  | tail {a b c : Sys} : Steps P a b → Step P b c → Steps P a c

/-! ## Invariant -/

structure Inv (x : Sys) : Prop where
  floor_le : x.disk.head.floor ≤ x.disk.head.high
  offsets_le : x.disk.head.floorOffset ≤ x.disk.head.offset
  beyond : ∀ s, x.disk.head.high < s → x.num s = none
  live : ∀ s, x.disk.head.floor < s → s ≤ x.disk.head.high → x.disk.slots s = x.num s ∧ x.num s ≠ none
  ascending : ∀ s t a b, s < t → x.num s = some a → x.num t = some b → a.offset < b.offset
  below : ∀ s a, x.num s = some a → a.offset ≤ x.disk.head.offset
  retained : ∀ s a, x.disk.head.floor < s → x.num s = some a → x.disk.head.floorOffset < a.offset
  returned_le : x.returned ≤ x.disk.head.high

/-- A fresh stream WAL: `head` with no file. -/
def fresh (after : Nat) (tf : Int) : Sys :=
  { disk := { head := ⟨0, 0, after, after, tf⟩, slots := fun _ => none }, num := fun _ => none, returned := 0 }

theorem fresh_inv (after : Nat) (tf : Int) : Inv (fresh after tf) := by
  refine ⟨Nat.le_refl _, Nat.le_refl _, fun _ _ => rfl, fun s h1 h2 => ?_, fun _ _ _ _ _ ha _ => ?_,
    fun _ _ ha => ?_, fun _ _ _ ha => ?_, Nat.le_refl _⟩
  · have h1' : 0 < s := h1
    have h2' : s ≤ 0 := h2
    exact absurd h1' (by omega)
  · cases ha
  · cases ha
  · cases ha

theorem Inv.le_high {x : Sys} (h : Inv x) {s : Nat} {a : Assign} (ha : x.num s = some a) : s ≤ x.disk.head.high :=
  Nat.not_lt.mp (fun lt => by
    rw [h.beyond s lt] at ha
    cases ha)

theorem Inv.ahead {x : Sys} (h : Inv x) (as : List Assign) : Inv (aheadF x as) := by
  refine ⟨h.floor_le, h.offsets_le, h.beyond, fun s h1 h2 => ?_, h.ascending, h.below, h.retained, h.returned_le⟩
  have e : (aheadF x as).disk.slots s = x.disk.slots s := writeSlots_below as x.disk.slots x.disk.head.high s h2
  rw [e]
  exact h.live s h1 h2

theorem Inv.commitWith {x : Sys} {as : List Assign} {through : Nat} (h : Inv x)
    (fresh : ∀ p ∈ zipSeq x.disk.head.high as, x.disk.head.offset < p.2.offset ∧ p.2.offset ≤ through)
    (asc : ∀ p ∈ zipSeq x.disk.head.high as, ∀ q ∈ zipSeq x.disk.head.high as, p.1 < q.1 → p.2.offset < q.2.offset)
    (forward : x.disk.head.offset ≤ through) : Inv (Logkeeper.Feed.SourceWal.commitWith x as through) := by
  have old : ∀ s, s ≤ x.disk.head.high → (Logkeeper.Feed.SourceWal.commitWith x as through).num s = x.num s :=
    fun s hs => writeSlots_below as x.num x.disk.head.high s hs
  have oldSlot : ∀ s, s ≤ x.disk.head.high → (Logkeeper.Feed.SourceWal.commitWith x as through).disk.slots s = x.disk.slots s :=
    fun s hs => writeSlots_below as x.disk.slots x.disk.head.high s hs
  have new : ∀ s b, x.disk.head.high < s → (Logkeeper.Feed.SourceWal.commitWith x as through).num s = some b →
      (s, b) ∈ zipSeq x.disk.head.high as := by
    intro s b hs hb
    by_cases top : s ≤ x.disk.head.high + as.length
    · obtain ⟨c, hc⟩ := zipSeq_cover as x.disk.head.high s hs top
      have e : (Logkeeper.Feed.SourceWal.commitWith x as through).num s = some c := writeSlots_zip as x.num x.disk.head.high (s, c) hc
      rw [e] at hb
      cases hb
      exact hc
    · have e : (Logkeeper.Feed.SourceWal.commitWith x as through).num s = x.num s :=
        writeSlots_above as x.num x.disk.head.high s (Nat.not_le.mp top)
      rw [e, h.beyond s hs] at hb
      cases hb
  refine ⟨Nat.le_trans h.floor_le (Nat.le_add_right _ _), Nat.le_trans h.offsets_le forward,
    fun s hs => ?_, fun s h1 h2 => ?_, fun s t a b st ha hb => ?_, fun s a ha => ?_, fun s a hs ha => ?_,
    Nat.le_refl _⟩
  · have hs' : x.disk.head.high + as.length < s := hs
    have e : (Logkeeper.Feed.SourceWal.commitWith x as through).num s = x.num s := writeSlots_above as x.num x.disk.head.high s hs'
    rw [e]
    exact h.beyond s (by omega)
  · have h1' : x.disk.head.floor < s := h1
    have h2' : s ≤ x.disk.head.high + as.length := h2
    by_cases low : s ≤ x.disk.head.high
    · rw [oldSlot s low, old s low]
      exact h.live s h1' low
    · obtain ⟨c, hc⟩ := zipSeq_cover as x.disk.head.high s (Nat.not_le.mp low) h2'
      have e1 : (Logkeeper.Feed.SourceWal.commitWith x as through).disk.slots s = some c :=
        writeSlots_zip as x.disk.slots x.disk.head.high (s, c) hc
      have e2 : (Logkeeper.Feed.SourceWal.commitWith x as through).num s = some c := writeSlots_zip as x.num x.disk.head.high (s, c) hc
      rw [e1, e2]
      exact ⟨rfl, Option.some_ne_none c⟩
  · by_cases tl : t ≤ x.disk.head.high
    · rw [old s (by omega)] at ha
      rw [old t tl] at hb
      exact h.ascending s t a b st ha hb
    · have tn := new t b (Nat.not_le.mp tl) hb
      by_cases sl : s ≤ x.disk.head.high
      · rw [old s sl] at ha
        exact Nat.lt_of_le_of_lt (h.below s a ha) (fresh _ tn).1
      · have sn := new s a (Nat.not_le.mp sl) ha
        exact asc _ sn _ tn st
  · show a.offset ≤ through
    by_cases sl : s ≤ x.disk.head.high
    · rw [old s sl] at ha
      exact Nat.le_trans (h.below s a ha) forward
    · exact (fresh _ (new s a (Nat.not_le.mp sl) ha)).2
  · have hs' : x.disk.head.floor < s := hs
    show x.disk.head.floorOffset < a.offset
    by_cases sl : s ≤ x.disk.head.high
    · rw [old s sl] at ha
      exact h.retained s a hs' ha
    · exact Nat.lt_of_le_of_lt h.offsets_le (fresh _ (new s a (Nat.not_le.mp sl) ha)).1

theorem Inv.gap {x : Sys} {raw : Nat} (h : Inv x) (lost : x.disk.head.offset < raw) : Inv (gapF x raw) := by
  have numOld : ∀ s, s ≠ x.disk.head.high + 1 → (gapF x raw).num s = x.num s := by
    intro s hs
    show (if s = x.disk.head.high + 1 then none else x.num s) = x.num s
    rw [if_neg hs]
  have back : ∀ s a, (gapF x raw).num s = some a → x.num s = some a := by
    intro s a ha
    by_cases e : s = x.disk.head.high + 1
    · have hn : (gapF x raw).num s = none := by
        show (if s = x.disk.head.high + 1 then none else x.num s) = none
        rw [if_pos e]
      rw [hn] at ha
      cases ha
    · rw [numOld s e] at ha
      exact ha
  refine ⟨Nat.le_refl _, Nat.le_refl _, fun s hs => ?_, fun s h1 h2 => ?_,
    fun s t a b st ha hb => h.ascending s t a b st (back s a ha) (back t b hb), fun s a ha => ?_,
    fun s a hs ha => ?_, Nat.le_succ_of_le h.returned_le⟩
  · have hs' : x.disk.head.high + 1 < s := hs
    rw [numOld s (by omega)]
    exact h.beyond s (by omega)
  · have h1' : x.disk.head.high + 1 < s := h1
    have h2' : s ≤ x.disk.head.high + 1 := h2
    exact absurd h2' (by omega)
  · show a.offset ≤ raw
    exact Nat.le_trans (h.below s a (back s a ha)) (Nat.le_of_lt lost)
  · have hs' : x.disk.head.high + 1 < s := hs
    have hx := back s a ha
    rw [h.beyond s (by omega)] at hx
    cases hx

/-! ## The binary search -/

theorem search_spec (off : Nat → Nat) (raw : Nat) :
    ∀ (fuel first last : Nat), last - first ≤ fuel → first ≤ last →
      (∀ a b, first < a → a ≤ b → b ≤ last → off a ≤ off b) →
      first ≤ search off raw fuel first last ∧ search off raw fuel first last ≤ last ∧
        (search off raw fuel first last = first ∨ off (search off raw fuel first last) ≤ raw) ∧
        ∀ s, search off raw fuel first last < s → s ≤ last → raw < off s
  | 0, first, last, hf, hle, _ => by
    have e : search off raw 0 first last = first := rfl
    rw [e]
    refine ⟨Nat.le_refl _, hle, Or.inl rfl, fun s h1 h2 => absurd h2 (by omega)⟩
  | fuel + 1, first, last, hf, hle, mono => by
    by_cases lt : first < last
    · have hm1 : first < first + (last - first + 1) / 2 := by omega
      have hm2 : first + (last - first + 1) / 2 ≤ last := by omega
      by_cases c : off (first + (last - first + 1) / 2) ≤ raw
      · have e : search off raw (fuel + 1) first last =
            search off raw fuel (first + (last - first + 1) / 2) last := by
          simp only [search, if_pos lt, if_pos c]
        rw [e]
        obtain ⟨r1, r2, r3, r4⟩ := search_spec off raw fuel (first + (last - first + 1) / 2) last
          (by omega) hm2 (fun a b ha hab hb => mono a b (by omega) hab hb)
        refine ⟨by omega, r2, Or.inr ?_, r4⟩
        rcases r3 with r3 | r3
        · rw [r3]
          exact c
        · exact r3
      · have e : search off raw (fuel + 1) first last =
            search off raw fuel first (first + (last - first + 1) / 2 - 1) := by
          simp only [search, if_pos lt, if_neg c]
        rw [e]
        obtain ⟨r1, r2, r3, r4⟩ := search_spec off raw fuel first (first + (last - first + 1) / 2 - 1)
          (by omega) (by omega) (fun a b ha hab hb => mono a b ha hab (by omega))
        refine ⟨r1, by omega, r3, fun s h1 h2 => ?_⟩
        by_cases sm : s ≤ first + (last - first + 1) / 2 - 1
        · exact r4 s h1 sm
        · have step : off (first + (last - first + 1) / 2) ≤ off s := mono _ s hm1 (by omega) h2
          exact Nat.lt_of_lt_of_le (Nat.not_le.mp c) step
    · have e : search off raw (fuel + 1) first last = first := by
        simp only [search, if_neg lt]
      rw [e]
      exact ⟨Nat.le_refl _, hle, Or.inl rfl, fun s h1 h2 => absurd h2 (by omega)⟩

theorem Inv.off_mono {x : Sys} (h : Inv x) : ∀ a b, x.disk.head.floor < a → a ≤ b → b ≤ x.disk.head.high →
    offOf x.disk.slots a ≤ offOf x.disk.slots b := by
  intro a b ha hab hb
  obtain ⟨ea, na⟩ := h.live a ha (Nat.le_trans hab hb)
  obtain ⟨eb, nb⟩ := h.live b (Nat.lt_of_lt_of_le ha hab) hb
  cases hxa : x.num a with
  | none => exact absurd hxa na
  | some va =>
    cases hxb : x.num b with
    | none => exact absurd hxb nb
    | some vb =>
      have oa : offOf x.disk.slots a = va.offset := by simp [offOf, ea, hxa]
      have ob : offOf x.disk.slots b = vb.offset := by simp [offOf, eb, hxb]
      rw [oa, ob]
      rcases Nat.lt_or_eq_of_le hab with lt | eq
      · exact Nat.le_of_lt (h.ascending a b va vb lt hxa hxb)
      · subst eq
        rw [hxa] at hxb
        cases hxb
        exact Nat.le_refl _

theorem Inv.search {x : Sys} {raw : Nat} (h : Inv x) (within : raw ≤ x.disk.head.offset) : Inv (searchF x raw) := by
  obtain ⟨r1, r2, _, r4⟩ := search_spec (offOf x.disk.slots) raw (x.disk.head.high - x.disk.head.floor)
    x.disk.head.floor x.disk.head.high (Nat.le_refl _) h.floor_le h.off_mono
  refine ⟨r2, within, h.beyond, fun s h1 h2 => h.live s (Nat.lt_of_le_of_lt r1 h1) h2, h.ascending, h.below,
    fun s a hs ha => ?_, h.returned_le⟩
  have sh := h.le_high ha
  have c := r4 s hs sh
  have ls := (h.live s (Nat.lt_of_le_of_lt r1 hs) sh).1
  have o : offOf x.disk.slots s = a.offset := by
    change x.num s = some a at ha
    simp [offOf, ls, ha]
  show raw < a.offset
  rw [← o]
  exact c

theorem Inv.unlink {P : Nat} {x : Sys} {p : Nat} (h : Inv x) (covered : p < x.disk.head.floor / P) :
    Inv (unlinkF P x p) := by
  refine ⟨h.floor_le, h.offsets_le, h.beyond, fun s h1 h2 => ?_, h.ascending, h.below, h.retained, h.returned_le⟩
  have h1' : x.disk.head.floor < s := h1
  have pg : x.disk.head.floor / P ≤ (s - 1) / P := Nat.div_le_div_right (by omega)
  have ne : ¬ (s - 1) / P = p := by omega
  show (if (s - 1) / P = p then none else x.disk.slots s) = x.num s ∧ x.num s ≠ none
  rw [if_neg ne]
  exact h.live s h1' h2

theorem Inv.next {P : Nat} {x y : Sys} (h : Inv x) (st : Step P x y) : Inv y := by
  cases st with
  | ahead as => exact h.ahead as
  | commit obs through fresh ascending forward => exact h.commitWith fresh ascending forward
  | gap raw lost _ => exact h.gap lost
  | search raw _ within => exact h.search within
  | unlink p covered => exact h.unlink covered

theorem Steps.inv {P : Nat} {x y : Sys} (h : Inv x) (r : Steps P x y) : Inv y := by
  induction r with
  | refl => exact h
  | tail _ st ih => exact ih.next st

/-! ## Numbering -/

/-- A turn numbers its observations `high + 1, high + 2, …` in WAL order:
each pair of `zipSeq` is both the durable slot and the committed assignment. -/
theorem stage_numbers (x : Sys) (obs : List Obs) (through : Nat) :
    stageAs x.disk.head obs = obs.map (assignOf x.disk.head.timeFloor) ∧
      ∀ p ∈ zipSeq x.disk.head.high (stageAs x.disk.head obs),
        (commitF x obs through).num p.1 = some p.2 ∧ (commitF x obs through).disk.slots p.1 = some p.2 :=
  ⟨rfl, fun p hp => ⟨writeSlots_zip _ x.num _ p hp, writeSlots_zip _ x.disk.slots _ p hp⟩⟩

/-- No observation ever holds two sequences. -/
theorem one_sequence_each {x : Sys} (h : Inv x) {s t : Nat} {a b : Assign}
    (ha : x.num s = some a) (hb : x.num t = some b) (same : a.offset = b.offset) : s = t := by
  rcases Nat.lt_trichotomy s t with lt | eq | gt
  · exact absurd same (Nat.ne_of_lt (h.ascending s t a b lt ha hb))
  · exact eq
  · exact absurd same.symm (Nat.ne_of_lt (h.ascending t s b a gt hb ha))

/-- The reply of a turn names exactly the saved head. -/
theorem commit_returned (x : Sys) (obs : List Obs) (through : Nat) :
    (commitF x obs through).returned = (commitF x obs through).disk.head.high := rfl

/-- Every returned sequence above the floor is covered by the saved head and
its durable slot. -/
theorem returned_covered {x : Sys} (h : Inv x) {s : Nat} (hs : s ≤ x.returned) (above : x.disk.head.floor < s) :
    s ≤ x.disk.head.high ∧ x.disk.slots s = x.num s ∧ x.num s ≠ none :=
  ⟨Nat.le_trans hs h.returned_le, h.live s above (Nat.le_trans hs h.returned_le)⟩

theorem Step.high_monotone {P : Nat} {x y : Sys} (st : Step P x y) : x.disk.head.high ≤ y.disk.head.high := by
  cases st with
  | ahead => exact Nat.le_refl _
  | commit => exact Nat.le_add_right _ _
  | gap => exact Nat.le_succ _
  | search => exact Nat.le_refl _
  | unlink => exact Nat.le_refl _

/-- No step changes a committed assignment. -/
theorem Step.num_stable {P : Nat} {x y : Sys} (h : Inv x) (st : Step P x y) :
    ∀ s, s ≤ x.disk.head.high → y.num s = x.num s := by
  intro s hs
  cases st with
  | ahead => rfl
  | commit obs through _ _ _ => exact writeSlots_below _ x.num _ s hs
  | gap raw _ _ =>
    show (if s = x.disk.head.high + 1 then none else x.num s) = x.num s
    rw [if_neg (by omega)]
  | search => rfl
  | unlink => rfl

theorem Steps.num_stable {P : Nat} {x y : Sys} (h : Inv x) (r : Steps P x y) :
    x.disk.head.high ≤ y.disk.head.high ∧ ∀ s, s ≤ x.disk.head.high → y.num s = x.num s := by
  induction r with
  | refl => exact ⟨Nat.le_refl _, fun _ _ => rfl⟩
  | tail r0 st ih =>
    have hb := Steps.inv h r0
    refine ⟨Nat.le_trans ih.1 st.high_monotone, fun s hs => ?_⟩
    rw [st.num_stable hb s (Nat.le_trans hs ih.1)]
    exact ih.2 s hs

/-- `replay`: the durable slots of `after + 1 … last`. -/
def replay (d : Disk) (after last : Nat) : List (Nat × Option Assign) :=
  (List.range (last - after)).map (fun i => (after + 1 + i, d.slots (after + 1 + i)))

/-- A replay inside the numbered prefix returns the committed numbering. -/
theorem replay_exact {x : Sys} (h : Inv x) {after last : Nat} (from_floor : x.disk.head.floor ≤ after)
    (to_head : last ≤ x.disk.head.high) :
    ∀ p ∈ replay x.disk after last, after < p.1 ∧ p.1 ≤ last ∧ p.2 = x.num p.1 ∧ p.2 ≠ none := by
  intro p hp
  obtain ⟨i, hi, e⟩ := List.mem_map.mp hp
  have lt := List.mem_range.mp hi
  rw [← e]
  have l := h.live (after + 1 + i) (by omega) (by omega)
  exact ⟨by omega, by omega, l.1, by rw [l.1]; exact l.2⟩

/-- Pages written ahead of the head change no committed assignment or durable
slot at or below the head. -/
theorem ahead_keeps_numbering (x : Sys) (as : List Assign) :
    (aheadF x as).disk.head = x.disk.head ∧ (aheadF x as).num = x.num ∧
      ∀ s, s ≤ x.disk.head.high → (aheadF x as).disk.slots s = x.disk.slots s :=
  ⟨rfl, rfl, fun s hs => writeSlots_below as x.disk.slots _ s hs⟩

/-- A retried turn after pages written ahead commits its own assignments,
whatever those pages held. -/
theorem commit_overwrites_ahead (x : Sys) (stale : List Assign) (obs : List Obs) (through : Nat) :
    ∀ p ∈ zipSeq x.disk.head.high (stageAs x.disk.head obs),
      (commitF (aheadF x stale) obs through).disk.slots p.1 = some p.2 ∧
        (commitF (aheadF x stale) obs through).num p.1 = some p.2 :=
  fun p hp => ⟨writeSlots_zip _ _ _ p hp, writeSlots_zip _ x.num _ p hp⟩

/-! ## Retention -/

theorem Step.floor_monotone {P : Nat} {x y : Sys} (h : Inv x) (st : Step P x y) :
    x.disk.head.floor ≤ y.disk.head.floor ∧ x.disk.head.floorOffset ≤ y.disk.head.floorOffset := by
  cases st with
  | ahead => exact ⟨Nat.le_refl _, Nat.le_refl _⟩
  | commit => exact ⟨Nat.le_refl _, Nat.le_refl _⟩
  | gap raw _ newer => exact ⟨Nat.le_succ_of_le h.floor_le, Nat.le_of_lt newer⟩
  | search raw newer _ =>
    exact ⟨(search_spec (offOf x.disk.slots) raw (x.disk.head.high - x.disk.head.floor) x.disk.head.floor
      x.disk.head.high (Nat.le_refl _) h.floor_le h.off_mono).1, Nat.le_of_lt newer⟩
  | unlink => exact ⟨Nat.le_refl _, Nat.le_refl _⟩

/-- `read` answers Gap below the floor. -/
def readGap (h : Head) (cursor : Nat) : Bool := decide (cursor < h.floor) || decide (h.high < cursor)

/-- An unassigned retention loss reserves a position: the old tail is below
the new floor, so a retried read at the old tail answers Gap, and the next
assignment numbers above the reserved position. -/
theorem gap_blocks_old_tail (x : Sys) (raw : Nat) :
    readGap (gapF x raw).disk.head x.disk.head.high = true ∧
      (gapF x raw).disk.head.high = x.disk.head.high + 1 ∧ (gapF x raw).num (x.disk.head.high + 1) = none := by
  refine ⟨?_, rfl, ?_⟩
  · show (decide (x.disk.head.high < x.disk.head.high + 1) || decide (x.disk.head.high + 1 < x.disk.head.high)) = true
    simp
  · show (if x.disk.head.high + 1 = x.disk.head.high + 1 then none else x.num (x.disk.head.high + 1)) = none
    rw [if_pos rfl]

/-! ## Publication waits for the segment WAL -/

/-- With the outbox read bounded by the published prefix, a saved head and
every new assignment reference only published observations. -/
theorem commit_within_published {x : Sys} {obs : List Obs} {through published : Nat}
    (fresh : ∀ p ∈ zipSeq x.disk.head.high (stageAs x.disk.head obs),
      x.disk.head.offset < p.2.offset ∧ p.2.offset ≤ through)
    (bounded : through ≤ published) :
    (commitF x obs through).disk.head.offset ≤ published ∧
      ∀ p ∈ zipSeq x.disk.head.high (stageAs x.disk.head obs), p.2.offset ≤ published :=
  ⟨bounded, fun p hp => Nat.le_trans (fresh p hp).2 bounded⟩

/-! ## Stream and incarnation binding -/

/-- `load`: a body bound to another stream digest or incarnation is refused. -/
def load (binding : Nat) (file : Option (Nat × Head)) : Option (Option Head) :=
  match file with
  | none => some none
  | some (b, head) => if b = binding then some (some head) else none

theorem load_binds {binding b : Nat} {head : Head} (other : b ≠ binding) : load binding (some (b, head)) = none := by
  simp [load, other]

/-! ## Append is independent of the source WAL -/

/-- `with_stream` holds its stripe and the source files; the outbox selection
reads the published state under its read lock and loads payloads after
releasing it (POOLFEED-OWNER-OUTBOX `loads_after_release`). -/
def sourceLocks : List Logkeeper.Feed.SourceTime.Lock := [.sourceStripe, .sourceFiles, .published]

theorem append_independent :
    Logkeeper.Feed.SourceTime.Lock.sourceStripe ∉
        Logkeeper.Feed.SourceTime.admitLocks ++ Logkeeper.Feed.SourceTime.publishLocks ∧
      Logkeeper.Feed.SourceTime.Lock.sourceFiles ∉
        Logkeeper.Feed.SourceTime.admitLocks ++ Logkeeper.Feed.SourceTime.publishLocks ∧
      Logkeeper.Feed.SourceTime.Lock.queue ∉ sourceLocks ∧
      Logkeeper.Feed.SourceTime.Lock.segmentFiles ∉ sourceLocks := by
  decide

/-! ## Mutation controls -/

section Controls

def x0 : Sys := fresh 0 0
def o1 : Obs := ⟨5, 10⟩
def o2 : Obs := ⟨9, 20⟩
def x1 : Sys := commitF x0 [o1] 5

/-- Use the scope-wide offset as the stream sequence. -/
def seqsByOffset (obs : List Obs) : List Nat := obs.map Obs.offset

theorem control_scope_offset :
    seqsByOffset [o1, o2] = [5, 9] ∧ (zipSeq x0.disk.head.high (stageAs x0.disk.head [o1, o2])).map Prod.fst = [1, 2] := by
  decide

/-- Reuse a sequence after reopen: rebuild the high water from the floor
instead of the saved head. -/
def reopenReset (x : Sys) : Sys :=
  { x with disk := { x.disk with head := { x.disk.head with high := x.disk.head.floor } } }

theorem control_reuse_after_reopen :
    x1.returned = 1 ∧ x1.num 1 = some ⟨5, 10⟩ ∧ (commitF (reopenReset x1) [o2] 9).num 1 = some ⟨9, 20⟩ := by
  decide

/-- Publish a head before its pages, and crash in between. -/
def headFirst (x : Sys) (obs : List Obs) (through : Nat) : Sys :=
  { x with disk := { x.disk with head := (commitF x obs through).disk.head }, num := (commitF x obs through).num }

theorem control_head_first :
    (headFirst x0 [o1] 5).disk.head.floor < 1 ∧ 1 ≤ (headFirst x0 [o1] 5).disk.head.high ∧
      (headFirst x0 [o1] 5).disk.slots 1 = none ∧ (headFirst x0 [o1] 5).num 1 = some ⟨5, 10⟩ := by
  decide

/-- Unlink a page before persisting its floor, and crash before the head
save: with one sequence per page, page 0 goes while the durable floor is 0. -/
def x2 : Sys := commitF x1 [o2] 9

theorem control_unlink_early :
    (searchF x2 5).disk.head.floor = 1 ∧ x2.disk.head.floor = 0 ∧ 0 < (searchF x2 5).disk.head.floor / 1 ∧
      ¬ (0 < x2.disk.head.floor / 1) ∧ (unlinkF 1 x2 0).disk.slots 1 = none ∧ x2.num 1 = some ⟨5, 10⟩ := by
  decide

/-- Advance past an unassigned retention loss without reserving a position. -/
def gapNoReserve (x : Sys) (raw : Nat) : Sys :=
  { x with disk := { x.disk with head := { x.disk.head with offset := raw, floorOffset := raw } } }

theorem control_no_gap_position :
    readGap (gapNoReserve x1 7).disk.head x1.disk.head.high = false ∧
      readGap (gapF x1 7).disk.head x1.disk.head.high = true := by
  decide

/-- Make Append acquire the source WAL stripe. -/
def admitLocksStriped : List Logkeeper.Feed.SourceTime.Lock := [.queue, .sourceStripe]

theorem control_append_stripe : Logkeeper.Feed.SourceTime.Lock.sourceStripe ∈ admitLocksStriped := by
  decide

end Controls

end Logkeeper.Feed.SourceWal
