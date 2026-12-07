import Logkeeper.Feed.FirstLimit

namespace Logkeeper.Feed.OwnerIndex

/-! POOLFEED-OWNER-INDEX: owner order and checkpoint reconstruction.

A projection of `OwnerStream::{begin_backfill,ingest,mark,page,checkpoint,
translate,translate_vector,discard}` in `keeper/src/advances/owner.rs` and of
`Checkpoints::{note,record,replicate,at}` in
`keeper/src/advances/owner/checkpoints.rs`.

Sequence numbers are `Nat`: the `checked_add` refusals at `u64::MAX` only
narrow what is accepted. A `SourceIncarnation` is its keeper and incarnation.
The evidence, acceptance time and the watermark, range and signature checks of
`ingest` are folded into `body` and an abstract `valid` predicate; they run
after the order checks, as in the Rust.

Owner order (`Owner`): `entries` is the retained owner stream newest first,
`notes` the `Checkpoints::note` calls newest first, each at the owner
position it was made at (every note coincides with a new owner position:
`ingest`, `mark` and the gap position of `begin_backfill`). Proved:
* `ingest_new_position`: a fresh owner position is assigned only to the
  successor `srcHigh + 1` of the same incarnation, and is `high + 1`;
  `retry_keeps_position`: replaying a retained observation returns its
  original position and changes nothing; `accepted_is_never_renumbered`: an
  observation at or below the source high never gets a new position, even
  after retention discarded it.
* `step_inv`: `ingest`, `mark`, `begin_backfill` and retention preserve `Inv`:
  the stream is ordered by owner position and, within a source incarnation,
  by source sequence (`ordered_mono`); the backfill counter is the number of
  registered sources below their backfill high water; the newest note of
  every source at the owner high is its source high.
* `page_never_crosses_backfill`: `page` (which is Busy unless
  `pending_backfills == 0`) serves only when every registered source finished
  its backfill. `complete_spec`/`complete_none`: `complete_through` is the
  minimum watermark over the registered sources, and absent while any source
  has none.

Checkpoints (`Chain`): `record_inv`/`note_inv` keep every link valid for the
note log: a full link holds the exact prefix vector `upTo notes seq` (the
marks of `OwnerStream::checkpoint`, `full_marks_exact`, `mark_filter_iff`), a
delta holds the newest note of each source changed since its base
(`between`). `replicate_good` keeps a replicated chain decodable. `decode` walks
`previous` back to the full base and overlays each delta (`vector.extend`);
`replicate` only links a delta to the last link below it and never inserts
below a delta (`Feed/CheckpointRetention.lean`, `Immediate`), so the walk is
the list walk. `vectorAt_exact`: `Checkpoints::at` decodes the greatest link at
or below the cursor to exactly the source positions of its owner prefix.

Translation (`OwnerLog`): `translate_exact`: `translate_vector` seeks each
source at its first retained position above the delivered vector
(`seek_some`), takes the minimum `first`, merges each source's `limit` least
eligible positions with the `pop_last` loop (`FirstLimit.scanOld`) and returns
exactly the `limit` least positions after `first - 1` that are in the
interval and undelivered, with `first - 1` as the position, i.e. the page and
plain cursor of filtering the owner stream from there.
`translated_never_skips`: every undelivered position at or below the
returned cursor is on the page. `RangeIndex::first` is taken by its proved
contract (`FirstLimit.first_eq`, `RangeIndex.Index.candidates`): the `limit`
least in-interval positions of the source above `after`.

Controls: `gap_control`, `incarnation_control`, `renumber_control`,
`backfill_control`, `max_complete_control`, `above_cursor_control`,
`delta_drop_control`, `full_vector_control`, `greatest_seek_control`,
`unfiltered_cursor_control`. -/

/-! ## Maps and notes -/

/-- `map.insert(key, value)` on a total map. -/
def upd {σ α : Type} [DecidableEq σ] (f : σ → α) (s : σ) (v : α) : σ → α :=
  fun t => if t = s then v else f t

theorem upd_self {σ α : Type} [DecidableEq σ] (f : σ → α) (s : σ) (v : α) : upd f s v s = v := by
  simp [upd]

theorem upd_other {σ α : Type} [DecidableEq σ] (f : σ → α) {s t : σ} (v : α) (h : t ≠ s) :
    upd f s v t = f t := by
  simp [upd, h]

/-- One `Checkpoints::note(source, value)`, made at owner position `pos`. -/
structure Note (σ : Type) where
  pos : Nat
  source : σ
  value : Nat

section Notes

variable {σ : Type} [DecidableEq σ]

/-- The newest note of `s` whose position satisfies `p` (notes newest first). -/
def firstOf (p : Nat → Bool) (s : σ) : List (Note σ) → Option Nat
  | [] => none
  | n :: ns => if p n.pos && decide (n.source = s) then some n.value else firstOf p s ns

/-- Notes newest first, at strictly decreasing positions. -/
abbrev NotesOrdered (notes : List (Note σ)) : Prop := notes.Pairwise (fun a b => b.pos < a.pos)

/-- The source vector of the owner prefix through `b`. -/
def upTo (notes : List (Note σ)) (b : Nat) (s : σ) : Option Nat :=
  firstOf (fun p => decide (p ≤ b)) s notes

/-- The newest note of each source in the owner interval `(a, b]`. -/
def between (notes : List (Note σ)) (a b : Nat) (s : σ) : Option Nat :=
  firstOf (fun p => decide (a < p) && decide (p ≤ b)) s notes

theorem firstOf_cons_hit {p : Nat → Bool} {s : σ} {n : Note σ} {ns : List (Note σ)}
    (h : p n.pos = true) (hs : n.source = s) : firstOf p s (n :: ns) = some n.value := by
  have c : (p n.pos && decide (n.source = s)) = true := by rw [h, decide_eq_true hs, Bool.true_and]
  show (if (p n.pos && decide (n.source = s)) = true then some n.value else firstOf p s ns) = some n.value
  rw [if_pos c]

theorem firstOf_cons_miss {p : Nat → Bool} {s : σ} {n : Note σ} {ns : List (Note σ)}
    (h : (p n.pos && decide (n.source = s)) = false) : firstOf p s (n :: ns) = firstOf p s ns := by
  have c : ¬ (p n.pos && decide (n.source = s)) = true := by
    rw [h]
    exact Bool.false_ne_true
  show (if (p n.pos && decide (n.source = s)) = true then some n.value else firstOf p s ns) = firstOf p s ns
  rw [if_neg c]

theorem miss_of_false {p : Nat → Bool} {s : σ} {n : Note σ} (h : p n.pos = false) :
    (p n.pos && decide (n.source = s)) = false := by
  rw [h, Bool.false_and]

theorem miss_of_source {p : Nat → Bool} {s : σ} {n : Note σ} (h : ¬ n.source = s) :
    (p n.pos && decide (n.source = s)) = false := by
  rw [decide_eq_false h, Bool.and_false]

theorem firstOf_none {p : Nat → Bool} (s : σ) : ∀ {notes : List (Note σ)},
    (∀ n ∈ notes, p n.pos = false) → firstOf p s notes = none
  | [], _ => rfl
  | n :: ns, h => by
    have hn := h n (List.mem_cons.mpr (Or.inl rfl))
    rw [firstOf_cons_miss (miss_of_false hn)]
    exact firstOf_none s (fun m mem => h m (List.mem_cons.mpr (Or.inr mem)))

theorem firstOf_congr {p q : Nat → Bool} (s : σ) : ∀ {notes : List (Note σ)},
    (∀ n ∈ notes, p n.pos = q n.pos) → firstOf p s notes = firstOf q s notes
  | [], _ => rfl
  | n :: ns, h => by
    have hn := h n (List.mem_cons.mpr (Or.inl rfl))
    have rest := firstOf_congr s (notes := ns) (fun m mem => h m (List.mem_cons.mpr (Or.inr mem)))
    show (if (p n.pos && decide (n.source = s)) = true then some n.value else firstOf p s ns) =
      (if (q n.pos && decide (n.source = s)) = true then some n.value else firstOf q s ns)
    rw [hn, rest]

theorem upTo_push_hit {notes : List (Note σ)} {b pos : Nat} {x : σ} {v : Nat} (h : pos ≤ b) :
    upTo (⟨pos, x, v⟩ :: notes) b x = some v :=
  firstOf_cons_hit (p := fun p => decide (p ≤ b)) (n := ⟨pos, x, v⟩) (decide_eq_true h) rfl

theorem upTo_push_other {notes : List (Note σ)} {b pos : Nat} {x s : σ} {v : Nat} (h : x ≠ s) :
    upTo (⟨pos, x, v⟩ :: notes) b s = upTo notes b s :=
  firstOf_cons_miss (p := fun p => decide (p ≤ b)) (n := ⟨pos, x, v⟩)
    (by show (decide (pos ≤ b) && decide (x = s)) = false; rw [decide_eq_false h, Bool.and_false])

theorem upTo_push_above {notes : List (Note σ)} {b pos : Nat} {x : σ} {v : Nat} (h : b < pos) (s : σ) :
    upTo (⟨pos, x, v⟩ :: notes) b s = upTo notes b s :=
  firstOf_cons_miss (p := fun p => decide (p ≤ b)) (n := ⟨pos, x, v⟩)
    (by
      show (decide (pos ≤ b) && decide (x = s)) = false
      rw [decide_eq_false (show ¬ pos ≤ b by omega), Bool.false_and])

theorem upTo_shift {notes : List (Note σ)} {b b' : Nat} (bounded : ∀ n ∈ notes, n.pos ≤ b) (le : b ≤ b')
    (s : σ) : upTo notes b' s = upTo notes b s :=
  firstOf_congr s (fun n mem => by
    have := bounded n mem
    show decide (n.pos ≤ b') = decide (n.pos ≤ b)
    rw [decide_eq_true (show n.pos ≤ b' by omega), decide_eq_true this])

theorem between_push_hit {notes : List (Note σ)} {a b pos : Nat} {x : σ} {v : Nat} (h1 : a < pos)
    (h2 : pos ≤ b) : between (⟨pos, x, v⟩ :: notes) a b x = some v :=
  firstOf_cons_hit (p := fun p => decide (a < p) && decide (p ≤ b)) (n := ⟨pos, x, v⟩)
    (by
      show (decide (a < pos) && decide (pos ≤ b)) = true
      rw [decide_eq_true h1, decide_eq_true h2, Bool.true_and]) rfl

theorem between_push_other {notes : List (Note σ)} {a b pos : Nat} {x s : σ} {v : Nat} (h : x ≠ s) :
    between (⟨pos, x, v⟩ :: notes) a b s = between notes a b s :=
  firstOf_cons_miss (p := fun p => decide (a < p) && decide (p ≤ b)) (n := ⟨pos, x, v⟩)
    (by
      show (decide (a < pos) && decide (pos ≤ b) && decide (x = s)) = false
      rw [decide_eq_false h, Bool.and_false])

theorem between_push_above {notes : List (Note σ)} {a b pos : Nat} {x : σ} {v : Nat} (h : b < pos) (s : σ) :
    between (⟨pos, x, v⟩ :: notes) a b s = between notes a b s :=
  firstOf_cons_miss (p := fun p => decide (a < p) && decide (p ≤ b)) (n := ⟨pos, x, v⟩)
    (by
      show (decide (a < pos) && decide (pos ≤ b) && decide (x = s)) = false
      rw [decide_eq_false (show ¬ pos ≤ b by omega), Bool.and_false, Bool.false_and])

theorem between_shift {notes : List (Note σ)} {a b b' : Nat} (bounded : ∀ n ∈ notes, n.pos ≤ b)
    (le : b ≤ b') (s : σ) : between notes a b' s = between notes a b s :=
  firstOf_congr s (fun n mem => by
    have := bounded n mem
    show (decide (a < n.pos) && decide (n.pos ≤ b')) = (decide (a < n.pos) && decide (n.pos ≤ b))
    rw [decide_eq_true (show n.pos ≤ b' by omega), decide_eq_true this])

theorem between_empty (notes : List (Note σ)) (b : Nat) (s : σ) : between notes b b s = none :=
  firstOf_none s (fun n _ => by
    show (decide (b < n.pos) && decide (n.pos ≤ b)) = false
    by_cases h : b < n.pos
    · rw [decide_eq_false (show ¬ n.pos ≤ b by omega), Bool.and_false]
    · rw [decide_eq_false h, Bool.false_and])

/-- `match x with | some v => some v | none => y`. -/
def pick (x y : Option Nat) : Option Nat :=
  match x with
  | some v => some v
  | none => y

/-- Splitting a prefix at `a`: the newest note in `(a, b]`, else the newest at
or below `a`, is the newest at or below `b`. -/
theorem pick_split {pa pb pab : Nat → Bool} (s : σ)
    (hit : ∀ x, pb x = (pab x || pa x)) (disj : ∀ x, pab x = true → pa x = false)
    (down : ∀ x y, y < x → pa x = true → pa y = true) : ∀ {notes : List (Note σ)}, NotesOrdered notes →
    pick (firstOf pab s notes) (firstOf pa s notes) = firstOf pb s notes
  | [], _ => rfl
  | n :: ns, ord => by
    have ord' := List.pairwise_cons.mp ord
    have ih := pick_split s hit disj down ord'.2
    by_cases hs : n.source = s
    · cases hab : pab n.pos with
      | true =>
        have hb : pb n.pos = true := by rw [hit, hab, Bool.true_or]
        rw [firstOf_cons_hit hab hs, firstOf_cons_hit hb hs]
        rfl
      | false =>
        cases ha : pa n.pos with
        | true =>
          have hb : pb n.pos = true := by rw [hit, hab, ha, Bool.false_or]
          have none' : firstOf pab s ns = none := firstOf_none s (fun m mem => by
            have lower := down n.pos m.pos (ord'.1 m mem) ha
            cases e : pab m.pos with
            | false => rfl
            | true =>
              rw [disj m.pos e] at lower
              cases lower)
          rw [firstOf_cons_miss (miss_of_false hab), none', firstOf_cons_hit ha hs,
            firstOf_cons_hit hb hs]
          rfl
        | false =>
          have hb : pb n.pos = false := by rw [hit, hab, ha, Bool.false_or]
          rw [firstOf_cons_miss (miss_of_false hab), firstOf_cons_miss (miss_of_false ha),
            firstOf_cons_miss (miss_of_false hb)]
          exact ih
    · rw [firstOf_cons_miss (miss_of_source (p := pab) hs), firstOf_cons_miss (miss_of_source (p := pa) hs),
        firstOf_cons_miss (miss_of_source (p := pb) hs)]
      exact ih

theorem notes_push {notes : List (Note σ)} {high : Nat} (ord : NotesOrdered notes)
    (bounded : ∀ n ∈ notes, n.pos ≤ high) (x : σ) (v : Nat) :
    NotesOrdered (⟨high + 1, x, v⟩ :: notes) ∧
      ∀ n ∈ (⟨high + 1, x, v⟩ :: notes : List (Note σ)), n.pos ≤ high + 1 := by
  refine ⟨List.pairwise_cons.mpr ⟨fun n mem => ?_, ord⟩, fun n mem => ?_⟩
  · have := bounded n mem
    show n.pos < high + 1
    omega
  · rcases List.mem_cons.mp mem with e | old
    · rw [e]
      exact Nat.le_refl _
    · have := bounded n old
      omega

end Notes

/-! ## Owner order -/

structure Source where
  keeper : Nat
  incarnation : Nat
  deriving DecidableEq, Repr

/-- `SourceAdvance`; `body` stands for its evidence and acceptance time. -/
structure Advance where
  source : Source
  srcSeq : Nat
  body : Nat
  deriving DecidableEq, Repr

/-- `OwnerAdvance`. -/
structure Entry where
  seq : Nat
  advance : Advance
  deriving DecidableEq, Repr

inductive Reply where
  | ok (seq : Nat)
  | busy
  | invalid
  deriving DecidableEq, Repr

/-- The order state of one `OwnerStream`. `srcHigh`, `floor` and `through`
are a registered source's `high`, `backfill_floor` and `backfill_through`
(0 otherwise); `sealed` is a boundary marker for the owner's own stream. -/
structure Owner where
  high : Nat
  regs : List Source
  srcHigh : Source → Nat
  floor : Source → Nat
  through : Source → Nat
  sealed : Source → Bool
  pending : Nat
  entries : List Entry
  notes : List (Note Source)

def Owner.empty : Owner :=
  ⟨0, [], fun _ => 0, fun _ => 0, fun _ => 0, fun _ => false, 0, [], []⟩

/-- `Source::ready`. -/
def ready (o : Owner) (s : Source) : Bool := decide (o.through s ≤ o.srcHigh s)

def notReady (o : Owner) (s : Source) : Bool := decide (o.srcHigh s < o.through s)

/-- `source.positions.get(src_seq)` over the retained entries. -/
def lookup (s : Source) (n : Nat) : List Entry → Option Entry
  | [] => none
  | e :: es => if e.advance.source = s ∧ e.advance.srcSeq = n then some e else lookup s n es

/-- The accepting branch of `ingest`. -/
def accept (o : Owner) (a : Advance) : Owner :=
  { o with
    high := o.high + 1
    srcHigh := upd o.srcHigh a.source a.srcSeq
    pending := o.pending -
      (if (notReady o a.source && decide (o.through a.source ≤ a.srcSeq)) = true then 1 else 0)
    entries := ⟨o.high + 1, a⟩ :: o.entries
    notes := ⟨o.high + 1, a.source, a.srcSeq⟩ :: o.notes }

/-- `OwnerStream::ingest`. -/
def ingest (valid : Advance → Bool) (o : Owner) (a : Advance) : Reply × Owner :=
  if a.source ∈ o.regs then
    match lookup a.source a.srcSeq o.entries with
    | some e => (if e.advance = a then .ok e.seq else .invalid, o)
    | none =>
      if o.sealed a.source = true then (.invalid, o)
      else if o.srcHigh a.source + 1 = a.srcSeq then
        if valid a = true then (.ok (o.high + 1), accept o a) else (.invalid, o)
      else (.busy, o)
  else (.busy, o)

/-- The first-routing branch of `OwnerStream::mark` for the owner's own stream. -/
def marked (o : Owner) (s : Source) (n : Nat) : Owner :=
  { o with
    high := o.high + 1
    srcHigh := upd o.srcHigh s n
    sealed := upd o.sealed s true
    notes := ⟨o.high + 1, s, n⟩ :: o.notes }

def markOwn (o : Owner) (s : Source) (n : Nat) : Option Owner :=
  if s ∈ o.regs ∧ o.sealed s = false ∧ ready o s = true ∧ o.srcHigh s + 1 = n then some (marked o s n)
  else none

/-- `begin_backfill` for a known source that lost its prefix: a gap position. -/
def reregister (o : Owner) (s : Source) (fl th : Nat) : Owner :=
  { o with
    high := o.high + 1
    srcHigh := upd o.srcHigh s fl
    floor := upd o.floor s fl
    through := upd o.through s th
    pending := o.pending - (if notReady o s = true then 1 else 0) + (if decide (fl < th) = true then 1 else 0)
    notes := ⟨o.high + 1, s, fl⟩ :: o.notes }

/-- `begin_backfill` for a new source with an empty prefix. -/
def registerEmpty (o : Owner) (s : Source) (th : Nat) : Owner :=
  { o with
    regs := s :: o.regs
    srcHigh := upd o.srcHigh s 0
    floor := upd o.floor s 0
    through := upd o.through s th
    pending := o.pending + (if decide (0 < th) = true then 1 else 0) }

/-- `begin_backfill` for a new source whose retained prefix starts at `fl`. -/
def registerGap (o : Owner) (s : Source) (fl th : Nat) : Owner :=
  { o with
    high := o.high + 1
    regs := s :: o.regs
    srcHigh := upd o.srcHigh s fl
    floor := upd o.floor s fl
    through := upd o.through s th
    pending := o.pending + (if decide (fl < th) = true then 1 else 0)
    notes := ⟨o.high + 1, s, fl⟩ :: o.notes }

/-- `OwnerStream::begin_backfill`. -/
def beginBackfill (o : Owner) (s : Source) (fl th : Nat) : Bool × Owner :=
  if th < fl then (false, o)
  else if s ∈ o.regs then
    if fl ≤ o.srcHigh s then (decide (o.floor s = fl ∧ o.through s = th), o)
    else if o.sealed s = true then (false, o)
    else (true, reregister o s fl th)
  else if fl = 0 then (true, registerEmpty o s th)
  else (true, registerGap o s fl th)

/-- Retention (`OwnerStream::discard`) drops retained entries. -/
def discard (o : Owner) (keep : Entry → Bool) : Owner := { o with entries := o.entries.filter keep }

inductive Step : Owner → Owner → Prop
  | ingest (valid : Advance → Bool) (o : Owner) (a : Advance) : Step o (ingest valid o a).2
  | mark (o : Owner) (s : Source) (n : Nat) (o' : Owner) : markOwn o s n = some o' → Step o o'
  | backfill (o : Owner) (s : Source) (fl th : Nat) : Step o (beginBackfill o s fl th).2
  | retain (o : Owner) (keep : Entry → Bool) : Step o (discard o keep)

/-- Owner positions decrease along the list; within one source incarnation so
do source sequences. -/
abbrev Ordered (l : List Entry) : Prop :=
  l.Pairwise (fun a b => b.seq < a.seq ∧
    (a.advance.source = b.advance.source → b.advance.srcSeq < a.advance.srcSeq))

def count {σ : Type} (p : σ → Bool) : List σ → Nat
  | [] => 0
  | s :: ss => (if p s = true then 1 else 0) + count p ss

/-- A source's prefix vector entry: absent for an empty prefix. -/
def heldVec (h : Source → Nat) (s : Source) : Option Nat := if h s = 0 then none else some (h s)

structure Inv (o : Owner) : Prop where
  ordered : Ordered o.entries
  bounded : ∀ e ∈ o.entries, e.seq ≤ o.high ∧ e.advance.source ∈ o.regs ∧
    e.advance.srcSeq ≤ o.srcHigh e.advance.source
  nodup : o.regs.Nodup
  counted : o.pending = count (notReady o) o.regs
  notesOrdered : NotesOrdered o.notes
  notesBounded : ∀ n ∈ o.notes, n.pos ≤ o.high
  latest : ∀ s, upTo o.notes o.high s = heldVec o.srcHigh s
  unregistered : ∀ s, s ∉ o.regs → o.srcHigh s = 0

/-! ### List facts -/

theorem count_congr {σ : Type} {p q : σ → Bool} : ∀ {l : List σ}, (∀ s ∈ l, p s = q s) →
    count p l = count q l
  | [], _ => rfl
  | s :: ss, h => by
    have hs := h s (List.mem_cons.mpr (Or.inl rfl))
    have rest := count_congr (l := ss) (fun t mem => h t (List.mem_cons.mpr (Or.inr mem)))
    show (if p s = true then 1 else 0) + count p ss = (if q s = true then 1 else 0) + count q ss
    rw [hs, rest]

theorem count_update {σ : Type} {p q : σ → Bool} {x : σ} : ∀ {l : List σ}, l.Nodup → x ∈ l →
    (∀ s ∈ l, s ≠ x → p s = q s) →
    count q l + (if p x = true then 1 else 0) = count p l + (if q x = true then 1 else 0)
  | [], _, hx, _ => by simp at hx
  | y :: ys, nd, hx, same => by
    have nd' := List.nodup_cons.mp nd
    show (if q y = true then 1 else 0) + count q ys + (if p x = true then 1 else 0) =
      (if p y = true then 1 else 0) + count p ys + (if q x = true then 1 else 0)
    by_cases hy : x = y
    · subst hy
      have rest : count p ys = count q ys :=
        count_congr (fun s mem => same s (List.mem_cons.mpr (Or.inr mem))
          (fun e => nd'.1 (by rw [← e]; exact mem)))
      rw [rest]
      omega
    · have hx' : x ∈ ys := by
        rcases List.mem_cons.mp hx with e | m
        · exact absurd e hy
        · exact m
      have ih := count_update nd'.2 hx' (fun s mem ne => same s (List.mem_cons.mpr (Or.inr mem)) ne)
      have hpy := same y (List.mem_cons.mpr (Or.inl rfl)) (fun e => hy e.symm)
      rw [hpy]
      omega

theorem count_ge {σ : Type} {p : σ → Bool} {x : σ} : ∀ {l : List σ}, x ∈ l →
    (if p x = true then 1 else 0) ≤ count p l
  | [], h => by simp at h
  | y :: ys, h => by
    show _ ≤ (if p y = true then 1 else 0) + count p ys
    rcases List.mem_cons.mp h with e | m
    · subst e
      omega
    · have := count_ge (p := p) m
      omega

theorem count_zero {σ : Type} {p : σ → Bool} : ∀ {l : List σ}, count p l = 0 → ∀ s ∈ l, p s = false
  | [], _, _, hs => by simp at hs
  | y :: ys, h, s, hs => by
    have h' : (if p y = true then 1 else 0) + count p ys = 0 := h
    rcases List.mem_cons.mp hs with e | m
    · subst e
      cases hp : p s with
      | false => rfl
      | true =>
        rw [hp] at h'
        simp at h'
    · exact count_zero (by omega) s m

theorem lookup_some {s : Source} {n : Nat} : ∀ {l : List Entry} {e : Entry}, lookup s n l = some e →
    e ∈ l ∧ e.advance.source = s ∧ e.advance.srcSeq = n
  | [], _, h => by simp [lookup] at h
  | x :: xs, e, h => by
    by_cases c : x.advance.source = s ∧ x.advance.srcSeq = n
    · have step : lookup s n (x :: xs) = some x := if_pos c
      rw [step] at h
      cases h
      exact ⟨List.mem_cons.mpr (Or.inl rfl), c.1, c.2⟩
    · have step : lookup s n (x :: xs) = lookup s n xs := if_neg c
      rw [step] at h
      obtain ⟨m, hs, hn⟩ := lookup_some h
      exact ⟨List.mem_cons.mpr (Or.inr m), hs, hn⟩

theorem lookup_none {s : Source} {n : Nat} : ∀ {l : List Entry}, lookup s n l = none →
    ∀ e ∈ l, ¬ (e.advance.source = s ∧ e.advance.srcSeq = n)
  | [], _, _, he => by simp at he
  | x :: xs, h, e, he => by
    by_cases c : x.advance.source = s ∧ x.advance.srcSeq = n
    · have step : lookup s n (x :: xs) = some x := if_pos c
      rw [step] at h
      cases h
    · have step : lookup s n (x :: xs) = lookup s n xs := if_neg c
      rw [step] at h
      rcases List.mem_cons.mp he with rfl | m
      · exact c
      · exact lookup_none h e m

theorem unique_point {l : List Entry} (ord : Ordered l) {x y : Entry} (hx : x ∈ l) (hy : y ∈ l)
    (src : x.advance.source = y.advance.source) (sq : x.advance.srcSeq = y.advance.srcSeq) : x = y := by
  induction l with
  | nil => simp at hx
  | cons c cs ih =>
    have p := List.pairwise_cons.mp ord
    rcases List.mem_cons.mp hx with rfl | hx'
    · rcases List.mem_cons.mp hy with rfl | hy'
      · rfl
      · have r := (p.1 y hy').2 src
        exact absurd sq (by omega)
    · rcases List.mem_cons.mp hy with rfl | hy'
      · have r := (p.1 x hx').2 src.symm
        exact absurd sq (by omega)
      · exact ih p.2 hx' hy'

/-- Within one source incarnation, owner order is source order. -/
theorem ordered_mono {l : List Entry} (ord : Ordered l) {x y : Entry} (hx : x ∈ l) (hy : y ∈ l)
    (src : x.advance.source = y.advance.source) :
    x.advance.srcSeq < y.advance.srcSeq ↔ x.seq < y.seq := by
  induction l with
  | nil => simp at hx
  | cons c cs ih =>
    have p := List.pairwise_cons.mp ord
    rcases List.mem_cons.mp hx with rfl | hx'
    · rcases List.mem_cons.mp hy with rfl | hy'
      · exact ⟨fun h => absurd h (Nat.lt_irrefl _), fun h => absurd h (Nat.lt_irrefl _)⟩
      · have r := p.1 y hy'
        have r2 := r.2 src
        have r1 := r.1
        constructor <;> intro h <;> omega
    · rcases List.mem_cons.mp hy with rfl | hy'
      · have r := p.1 x hx'
        have r2 := r.2 src.symm
        have r1 := r.1
        constructor <;> intro _ <;> omega
      · exact ih p.2 hx' hy'

/-! ### Ingest -/

theorem ingest_new_position {valid : Advance → Bool} {o o' : Owner} {a : Advance} {s : Nat}
    (h : ingest valid o a = (.ok s, o')) (fresh : lookup a.source a.srcSeq o.entries = none) :
    a.source ∈ o.regs ∧ a.srcSeq = o.srcHigh a.source + 1 ∧ s = o.high + 1 ∧ o' = accept o a := by
  unfold ingest at h
  by_cases r : a.source ∈ o.regs
  · rw [if_pos r, fresh] at h
    dsimp only at h
    by_cases sl : o.sealed a.source = true
    · rw [if_pos sl] at h
      cases h
    · rw [if_neg sl] at h
      by_cases nx : o.srcHigh a.source + 1 = a.srcSeq
      · rw [if_pos nx] at h
        by_cases ok : valid a = true
        · rw [if_pos ok] at h
          cases h
          exact ⟨r, nx.symm, rfl, rfl⟩
        · rw [if_neg ok] at h
          cases h
      · rw [if_neg nx] at h
        cases h
  · rw [if_neg r] at h
    cases h

/-- Replaying a retained observation returns its original position. -/
theorem retry_keeps_position (valid : Advance → Bool) {o : Owner} (inv : Inv o) {e : Entry}
    (held : e ∈ o.entries) : ingest valid o e.advance = (.ok e.seq, o) := by
  have reg := (inv.bounded e held).2.1
  cases hl : lookup e.advance.source e.advance.srcSeq o.entries with
  | none => exact (lookup_none hl e held ⟨rfl, rfl⟩).elim
  | some e' =>
    obtain ⟨m, hs, hn⟩ := lookup_some hl
    have same : e' = e := unique_point inv.ordered m held hs hn
    unfold ingest
    rw [if_pos reg, hl]
    dsimp only
    rw [same, if_pos rfl]

/-- An observation at or below its source high never gets a new position. -/
theorem accepted_is_never_renumbered (valid : Advance → Bool) (o : Owner) {a : Advance}
    (seen : a.srcSeq ≤ o.srcHigh a.source) : (ingest valid o a).2 = o := by
  unfold ingest
  split
  · split
    · rfl
    · split
      · rfl
      · split
        · exfalso
          omega
        · rfl
  · rfl

theorem ingest_cases (valid : Advance → Bool) (o : Owner) (a : Advance) :
    (ingest valid o a).2 = o ∨
      (a.source ∈ o.regs ∧ o.srcHigh a.source + 1 = a.srcSeq ∧ (ingest valid o a).2 = accept o a) := by
  unfold ingest
  split
  · rename_i r
    split
    · exact Or.inl rfl
    · split
      · exact Or.inl rfl
      · split
        · rename_i nx
          split
          · exact Or.inr ⟨r, nx, rfl⟩
          · exact Or.inl rfl
        · exact Or.inl rfl
  · exact Or.inl rfl

/-! ### The invariant -/

theorem latest_note {notes : List (Note Source)} {high : Nat} {h : Source → Nat} (x : Source) {v : Nat}
    (nz : v ≠ 0) (bounded : ∀ n ∈ notes, n.pos ≤ high) (latest : ∀ s, upTo notes high s = heldVec h s) :
    ∀ s, upTo (⟨high + 1, x, v⟩ :: notes) (high + 1) s = heldVec (upd h x v) s := by
  intro s
  by_cases hs : x = s
  · subst hs
    rw [upTo_push_hit (Nat.le_refl _)]
    unfold heldVec
    rw [upd_self, if_neg nz]
  · have ne : s ≠ x := fun e => hs e.symm
    rw [upTo_push_other hs, upTo_shift bounded (Nat.le_add_right high 1), latest s]
    unfold heldVec
    rw [upd_other h v ne]

theorem empty_inv : Inv Owner.empty where
  ordered := List.Pairwise.nil
  bounded := fun _ h => by simp [Owner.empty] at h
  nodup := List.nodup_nil
  counted := rfl
  notesOrdered := List.Pairwise.nil
  notesBounded := fun _ h => by simp [Owner.empty] at h
  latest := fun _ => rfl
  unregistered := fun _ _ => rfl

theorem accept_inv {o : Owner} {a : Advance} (inv : Inv o) (reg : a.source ∈ o.regs)
    (succ : o.srcHigh a.source + 1 = a.srcSeq) : Inv (accept o a) where
  ordered := by
    show Ordered (⟨o.high + 1, a⟩ :: o.entries)
    refine List.pairwise_cons.mpr ⟨fun e mem => ?_, inv.ordered⟩
    have b := inv.bounded e mem
    have b1 := b.1
    have b3 := b.2.2
    refine ⟨by show e.seq < o.high + 1; omega, fun same => ?_⟩
    have same' : a.source = e.advance.source := same
    rw [← same'] at b3
    show e.advance.srcSeq < a.srcSeq
    omega
  bounded := by
    intro e mem
    have mem' : e ∈ (⟨o.high + 1, a⟩ : Entry) :: o.entries := mem
    show e.seq ≤ o.high + 1 ∧ e.advance.source ∈ o.regs ∧
      e.advance.srcSeq ≤ upd o.srcHigh a.source a.srcSeq e.advance.source
    rcases List.mem_cons.mp mem' with rfl | old
    · show o.high + 1 ≤ o.high + 1 ∧ a.source ∈ o.regs ∧ a.srcSeq ≤ upd o.srcHigh a.source a.srcSeq a.source
      rw [upd_self]
      exact ⟨Nat.le_refl _, reg, Nat.le_refl _⟩
    · have b := inv.bounded e old
      have b1 := b.1
      refine ⟨by omega, b.2.1, ?_⟩
      by_cases hs : e.advance.source = a.source
      · have b3 := b.2.2
        rw [hs] at b3 ⊢
        rw [upd_self]
        omega
      · rw [upd_other _ _ hs]
        exact b.2.2
  nodup := inv.nodup
  counted := by
    show o.pending - (if (notReady o a.source && decide (o.through a.source ≤ a.srcSeq)) = true then 1 else 0) =
      count (notReady (accept o a)) o.regs
    have key := count_update (p := notReady o) (q := notReady (accept o a)) inv.nodup reg
      (fun s _ ne => by
        show decide (o.srcHigh s < o.through s) = decide (upd o.srcHigh a.source a.srcSeq s < o.through s)
        rw [upd_other _ _ ne])
    have e2 : notReady (accept o a) a.source = decide (a.srcSeq < o.through a.source) := by
      show decide (upd o.srcHigh a.source a.srcSeq a.source < o.through a.source) = _
      rw [upd_self]
    rw [e2] at key
    rw [inv.counted]
    by_cases h1 : o.srcHigh a.source < o.through a.source
    · have p1 : notReady o a.source = true := decide_eq_true h1
      rw [p1] at key ⊢
      by_cases h2 : o.through a.source ≤ a.srcSeq
      · rw [decide_eq_false (show ¬ a.srcSeq < o.through a.source by omega)] at key
        rw [decide_eq_true h2]
        simp at key ⊢
        omega
      · rw [decide_eq_true (show a.srcSeq < o.through a.source by omega)] at key
        rw [decide_eq_false h2]
        simp at key ⊢
        omega
    · have p1 : notReady o a.source = false := decide_eq_false h1
      rw [p1] at key ⊢
      rw [decide_eq_false (show ¬ a.srcSeq < o.through a.source by omega)] at key
      simp at key ⊢
      omega
  notesOrdered := (notes_push inv.notesOrdered inv.notesBounded a.source a.srcSeq).1
  notesBounded := (notes_push inv.notesOrdered inv.notesBounded a.source a.srcSeq).2
  latest := latest_note a.source (by omega) inv.notesBounded inv.latest
  unregistered := fun s hs => by
    have ne : s ≠ a.source := fun e => hs (by rw [e]; exact reg)
    show upd o.srcHigh a.source a.srcSeq s = 0
    rw [upd_other _ _ ne]
    exact inv.unregistered s hs

theorem ingest_inv (valid : Advance → Bool) {o : Owner} (inv : Inv o) (a : Advance) :
    Inv (ingest valid o a).2 := by
  rcases ingest_cases valid o a with same | ⟨reg, succ, acc⟩
  · rw [same]
    exact inv
  · rw [acc]
    exact accept_inv inv reg succ

theorem marked_inv {o : Owner} {s : Source} {n : Nat} (inv : Inv o) (reg : s ∈ o.regs)
    (rdy : ready o s = true) (succ : o.srcHigh s + 1 = n) : Inv (marked o s n) where
  ordered := inv.ordered
  bounded := by
    intro e mem
    have b := inv.bounded e mem
    have b1 := b.1
    show e.seq ≤ o.high + 1 ∧ e.advance.source ∈ o.regs ∧ e.advance.srcSeq ≤ upd o.srcHigh s n e.advance.source
    refine ⟨by omega, b.2.1, ?_⟩
    by_cases hs : e.advance.source = s
    · have b3 := b.2.2
      rw [hs] at b3 ⊢
      rw [upd_self]
      omega
    · rw [upd_other _ _ hs]
      exact b.2.2
  nodup := inv.nodup
  counted := by
    show o.pending = count (notReady (marked o s n)) o.regs
    rw [inv.counted]
    have ready' : o.through s ≤ o.srcHigh s := of_decide_eq_true rdy
    refine count_congr (fun t _ => ?_)
    show decide (o.srcHigh t < o.through t) = decide (upd o.srcHigh s n t < o.through t)
    by_cases ht : t = s
    · rw [ht, upd_self, decide_eq_false (show ¬ o.srcHigh s < o.through s by omega),
        decide_eq_false (show ¬ n < o.through s by omega)]
    · rw [upd_other _ _ ht]
  notesOrdered := (notes_push inv.notesOrdered inv.notesBounded s n).1
  notesBounded := (notes_push inv.notesOrdered inv.notesBounded s n).2
  latest := latest_note s (by omega) inv.notesBounded inv.latest
  unregistered := fun t ht => by
    have ne : t ≠ s := fun e => ht (by rw [e]; exact reg)
    show upd o.srcHigh s n t = 0
    rw [upd_other _ _ ne]
    exact inv.unregistered t ht

theorem mark_inv {o o' : Owner} {s : Source} {n : Nat} (inv : Inv o) (h : markOwn o s n = some o') :
    Inv o' := by
  unfold markOwn at h
  by_cases c : s ∈ o.regs ∧ o.sealed s = false ∧ ready o s = true ∧ o.srcHigh s + 1 = n
  · rw [if_pos c] at h
    cases h
    exact marked_inv inv c.1 c.2.2.1 c.2.2.2
  · rw [if_neg c] at h
    cases h

theorem reregister_inv {o : Owner} {s : Source} {fl : Nat} (th : Nat) (inv : Inv o) (reg : s ∈ o.regs)
    (gt : o.srcHigh s < fl) : Inv (reregister o s fl th) where
  ordered := inv.ordered
  bounded := by
    intro e mem
    have b := inv.bounded e mem
    have b1 := b.1
    show e.seq ≤ o.high + 1 ∧ e.advance.source ∈ o.regs ∧ e.advance.srcSeq ≤ upd o.srcHigh s fl e.advance.source
    refine ⟨by omega, b.2.1, ?_⟩
    by_cases hs : e.advance.source = s
    · have b3 := b.2.2
      rw [hs] at b3 ⊢
      rw [upd_self]
      omega
    · rw [upd_other _ _ hs]
      exact b.2.2
  nodup := inv.nodup
  counted := by
    show o.pending - (if notReady o s = true then 1 else 0) + (if decide (fl < th) = true then 1 else 0) =
      count (notReady (reregister o s fl th)) o.regs
    have key := count_update (p := notReady o) (q := notReady (reregister o s fl th)) inv.nodup reg
      (fun t _ ne => by
        show decide (o.srcHigh t < o.through t) = decide (upd o.srcHigh s fl t < upd o.through s th t)
        rw [upd_other _ _ ne, upd_other _ _ ne])
    have e2 : notReady (reregister o s fl th) s = decide (fl < th) := by
      show decide (upd o.srcHigh s fl s < upd o.through s th s) = _
      rw [upd_self, upd_self]
    rw [e2] at key
    have ge := count_ge (p := notReady o) reg
    rw [inv.counted]
    omega
  notesOrdered := (notes_push inv.notesOrdered inv.notesBounded s fl).1
  notesBounded := (notes_push inv.notesOrdered inv.notesBounded s fl).2
  latest := latest_note s (by omega) inv.notesBounded inv.latest
  unregistered := fun t ht => by
    have ne : t ≠ s := fun e => ht (by rw [e]; exact reg)
    show upd o.srcHigh s fl t = 0
    rw [upd_other _ _ ne]
    exact inv.unregistered t ht

theorem registerEmpty_inv {o : Owner} {s : Source} (th : Nat) (inv : Inv o) (fresh : s ∉ o.regs) :
    Inv (registerEmpty o s th) where
  ordered := inv.ordered
  bounded := by
    intro e mem
    have b := inv.bounded e mem
    have ne : e.advance.source ≠ s := fun h => fresh (by rw [← h]; exact b.2.1)
    show e.seq ≤ o.high ∧ e.advance.source ∈ s :: o.regs ∧ e.advance.srcSeq ≤ upd o.srcHigh s 0 e.advance.source
    rw [upd_other _ _ ne]
    exact ⟨b.1, List.mem_cons.mpr (Or.inr b.2.1), b.2.2⟩
  nodup := List.nodup_cons.mpr ⟨fresh, inv.nodup⟩
  counted := by
    show o.pending + (if decide (0 < th) = true then 1 else 0) =
      (if notReady (registerEmpty o s th) s = true then 1 else 0) + count (notReady (registerEmpty o s th)) o.regs
    have e2 : notReady (registerEmpty o s th) s = decide (0 < th) := by
      show decide (upd o.srcHigh s 0 s < upd o.through s th s) = _
      rw [upd_self, upd_self]
    have same : count (notReady (registerEmpty o s th)) o.regs = count (notReady o) o.regs :=
      count_congr (fun t ht => by
        have ne : t ≠ s := fun e => fresh (by rw [← e]; exact ht)
        show decide (upd o.srcHigh s 0 t < upd o.through s th t) = decide (o.srcHigh t < o.through t)
        rw [upd_other _ _ ne, upd_other _ _ ne])
    rw [e2, same, inv.counted]
    omega
  notesOrdered := inv.notesOrdered
  notesBounded := inv.notesBounded
  latest := by
    intro t
    show upTo o.notes o.high t = heldVec (upd o.srcHigh s 0) t
    rw [inv.latest t]
    unfold heldVec
    by_cases ht : t = s
    · rw [ht, upd_self, inv.unregistered s fresh]
    · rw [upd_other _ _ ht]
  unregistered := fun t ht => by
    have ne : t ≠ s := fun e => ht (List.mem_cons.mpr (Or.inl e))
    have out : t ∉ o.regs := fun m => ht (List.mem_cons.mpr (Or.inr m))
    show upd o.srcHigh s 0 t = 0
    rw [upd_other _ _ ne]
    exact inv.unregistered t out

theorem registerGap_inv {o : Owner} {s : Source} {fl : Nat} (th : Nat) (inv : Inv o) (fresh : s ∉ o.regs)
    (nz : fl ≠ 0) : Inv (registerGap o s fl th) where
  ordered := inv.ordered
  bounded := by
    intro e mem
    have b := inv.bounded e mem
    have b1 := b.1
    have ne : e.advance.source ≠ s := fun h => fresh (by rw [← h]; exact b.2.1)
    show e.seq ≤ o.high + 1 ∧ e.advance.source ∈ s :: o.regs ∧ e.advance.srcSeq ≤ upd o.srcHigh s fl e.advance.source
    rw [upd_other _ _ ne]
    exact ⟨by omega, List.mem_cons.mpr (Or.inr b.2.1), b.2.2⟩
  nodup := List.nodup_cons.mpr ⟨fresh, inv.nodup⟩
  counted := by
    show o.pending + (if decide (fl < th) = true then 1 else 0) =
      (if notReady (registerGap o s fl th) s = true then 1 else 0) + count (notReady (registerGap o s fl th)) o.regs
    have e2 : notReady (registerGap o s fl th) s = decide (fl < th) := by
      show decide (upd o.srcHigh s fl s < upd o.through s th s) = _
      rw [upd_self, upd_self]
    have same : count (notReady (registerGap o s fl th)) o.regs = count (notReady o) o.regs :=
      count_congr (fun t ht => by
        have ne : t ≠ s := fun e => fresh (by rw [← e]; exact ht)
        show decide (upd o.srcHigh s fl t < upd o.through s th t) = decide (o.srcHigh t < o.through t)
        rw [upd_other _ _ ne, upd_other _ _ ne])
    rw [e2, same, inv.counted]
    omega
  notesOrdered := (notes_push inv.notesOrdered inv.notesBounded s fl).1
  notesBounded := (notes_push inv.notesOrdered inv.notesBounded s fl).2
  latest := latest_note s nz inv.notesBounded inv.latest
  unregistered := fun t ht => by
    have ne : t ≠ s := fun e => ht (List.mem_cons.mpr (Or.inl e))
    have out : t ∉ o.regs := fun m => ht (List.mem_cons.mpr (Or.inr m))
    show upd o.srcHigh s fl t = 0
    rw [upd_other _ _ ne]
    exact inv.unregistered t out

theorem backfill_inv {o : Owner} (inv : Inv o) (s : Source) (fl th : Nat) : Inv (beginBackfill o s fl th).2 := by
  unfold beginBackfill
  by_cases bad : th < fl
  · rw [if_pos bad]
    exact inv
  · rw [if_neg bad]
    by_cases r : s ∈ o.regs
    · rw [if_pos r]
      by_cases known : fl ≤ o.srcHigh s
      · rw [if_pos known]
        exact inv
      · rw [if_neg known]
        by_cases sl : o.sealed s = true
        · rw [if_pos sl]
          exact inv
        · rw [if_neg sl]
          exact reregister_inv th inv r (by omega)
    · rw [if_neg r]
      by_cases z : fl = 0
      · rw [if_pos z]
        exact registerEmpty_inv th inv r
      · rw [if_neg z]
        exact registerGap_inv th inv r z

theorem discard_inv {o : Owner} (inv : Inv o) (keep : Entry → Bool) : Inv (discard o keep) where
  ordered := List.Pairwise.sublist (List.filter_sublist ..) inv.ordered
  bounded := fun e mem => inv.bounded e (List.mem_filter.mp mem).1
  nodup := inv.nodup
  counted := inv.counted
  notesOrdered := inv.notesOrdered
  notesBounded := inv.notesBounded
  latest := inv.latest
  unregistered := inv.unregistered

theorem step_inv {o o' : Owner} (inv : Inv o) (h : Step o o') : Inv o' := by
  cases h with
  | ingest valid _ a => exact ingest_inv valid inv a
  | mark _ s n _ h => exact mark_inv inv h
  | backfill _ s fl th => exact backfill_inv inv s fl th
  | retain _ keep => exact discard_inv inv keep

/-! ### Reads -/

/-- `OwnerStream::page` is Busy unless `pending_backfills == 0`. -/
def pageGate (o : Owner) : Bool := decide (o.pending = 0)

theorem page_never_crosses_backfill {o : Owner} (inv : Inv o) (open_ : pageGate o = true) :
    ∀ s ∈ o.regs, ready o s = true := by
  intro s hs
  have idle : o.pending = 0 := of_decide_eq_true open_
  have z : count (notReady o) o.regs = 0 := by rw [← inv.counted]; exact idle
  have nr : notReady o s = false := count_zero z s hs
  have below : ¬ o.srcHigh s < o.through s := of_decide_eq_false nr
  exact decide_eq_true (by omega)

/-- Two `Option<i64>` watermarks in the order of the `BTreeSet` (`None` first). -/
def minTime : Option Int → Option Int → Option Int
  | some a, some b => some (if a ≤ b then a else b)
  | _, _ => none

/-- `watermarks.first().and_then(|(time, _)| time)` over the registered sources. -/
def complete : List (Option Int) → Option Int
  | [] => none
  | [w] => w
  | w :: v :: vs => minTime w (complete (v :: vs))

theorem complete_spec : ∀ {ws : List (Option Int)} {t : Int}, complete ws = some t →
    (∀ w ∈ ws, ∃ u, w = some u ∧ t ≤ u) ∧ some t ∈ ws
  | [], _, h => by simp [complete] at h
  | [w], t, h => by
    have h' : w = some t := h
    subst h'
    refine ⟨fun w' hw => ⟨t, ?_, Int.le_refl t⟩, List.mem_singleton.mpr rfl⟩
    simp at hw
    exact hw
  | w :: v :: vs, t, h => by
    have h' : minTime w (complete (v :: vs)) = some t := h
    cases w with
    | none =>
      cases hc : complete (v :: vs) with
      | none =>
        rw [hc] at h'
        cases h'
      | some b =>
        rw [hc] at h'
        cases h'
    | some a =>
      cases hc : complete (v :: vs) with
      | none =>
        rw [hc] at h'
        cases h'
      | some b =>
        rw [hc] at h'
        have ih := complete_spec hc
        have h2 : some (if a ≤ b then a else b) = some t := h'
        have e := Option.some.inj h2
        by_cases c : a ≤ b
        · rw [if_pos c] at e
          subst e
          refine ⟨fun w hw => ?_, List.mem_cons.mpr (Or.inl rfl)⟩
          rcases List.mem_cons.mp hw with e' | m
          · exact ⟨a, e', Int.le_refl a⟩
          · obtain ⟨u, hu, bu⟩ := ih.1 w m
            exact ⟨u, hu, by omega⟩
        · rw [if_neg c] at e
          subst e
          refine ⟨fun w hw => ?_, List.mem_cons.mpr (Or.inr ih.2)⟩
          rcases List.mem_cons.mp hw with e' | m
          · exact ⟨a, e', by omega⟩
          · exact ih.1 w m

theorem complete_none : ∀ {ws : List (Option Int)}, none ∈ ws → complete ws = none
  | [], h => by simp at h
  | [w], h => by
    have e : none = w := List.mem_singleton.mp h
    subst e
    rfl
  | w :: v :: vs, h => by
    show minTime w (complete (v :: vs)) = none
    rcases List.mem_cons.mp h with e | m
    · subst e
      cases complete (v :: vs) <;> rfl
    · rw [complete_none m]
      cases w <;> rfl

/-! ## Checkpoints -/

section Checkpoints

variable {σ : Type} [DecidableEq σ]

abbrev Vec (σ : Type) := σ → Option Nat

/-- `vector.extend(changes)`: a delta overrides its base. -/
def extend (v d : Vec σ) : Vec σ := fun s => pick (d s) (v s)

/-- `OwnerCheckpoint`: position, delta base and changes. -/
structure Link (σ : Type) where
  seq : Nat
  previous : Option Nat
  changes : Vec σ

/-- The decode loop of `Checkpoints::at`, links newest first. -/
def decode : List (Link σ) → Option (Vec σ)
  | [] => none
  | l :: rest =>
    match l.previous with
    | none => some l.changes
    | some _ => (decode rest).map (fun v => extend v l.changes)

/-- `links.range(..=cursor).next_back()` and what follows it. -/
def lookupAt (cursor : Nat) : List (Link σ) → List (Link σ)
  | [] => []
  | l :: rest => if cursor < l.seq then lookupAt cursor rest else l :: rest

/-- `Checkpoints::at` on one known history. -/
def vectorAt (links : List (Link σ)) (cursor : Nat) : Option (Vec σ) := decode (lookupAt cursor links)

/-- A full link holds the prefix vector; a delta the newest changes since its base. -/
abbrev Valid (notes : List (Note σ)) (l : Link σ) : Prop :=
  (l.previous = none ∧ l.changes = upTo notes l.seq) ∨
    ∃ p, l.previous = some p ∧ p < l.seq ∧ l.changes = between notes p l.seq

/-- Each delta's base is the next older link; the oldest link is full. -/
def Linked : List (Link σ) → Prop
  | [] => True
  | [l] => l.previous = none
  | l :: m :: rest => (l.previous = none ∨ l.previous = some m.seq) ∧ Linked (m :: rest)

structure Good (notes : List (Note σ)) (links : List (Link σ)) : Prop where
  sorted : links.Pairwise (fun a b => b.seq < a.seq)
  valid : ∀ l ∈ links, Valid notes l
  linked : Linked links

theorem decode_base (l : Link σ) (rest : List (Link σ)) (h : l.previous = none) :
    decode (l :: rest) = some l.changes := by
  simp [decode, h]

theorem decode_delta (l : Link σ) (rest : List (Link σ)) {p : Nat} (h : l.previous = some p) :
    decode (l :: rest) = (decode rest).map (fun v => extend v l.changes) := by
  simp [decode, h]

theorem extend_between {notes : List (Note σ)} (ord : NotesOrdered notes) {a b : Nat} (ab : a < b) :
    extend (upTo notes a) (between notes a b) = upTo notes b := by
  funext s
  exact pick_split (pa := fun p => decide (p ≤ a)) (pb := fun p => decide (p ≤ b))
    (pab := fun p => decide (a < p) && decide (p ≤ b)) s
    (fun x => by
      by_cases h1 : x ≤ a
      · have h2 : x ≤ b := by omega
        simp [h1, h2]
      · by_cases h2 : x ≤ b
        · have h3 : a < x := by omega
          simp [h1, h2, h3]
        · simp [h1, h2])
    (fun x h => by
      apply decide_eq_false
      intro hx
      simp at h
      omega)
    (fun x y hy h => by
      apply decide_eq_true
      have := of_decide_eq_true h
      omega)
    ord

theorem good_tail {notes : List (Note σ)} {l : Link σ} {rest : List (Link σ)} (g : Good notes (l :: rest)) :
    Good notes rest where
  sorted := (List.pairwise_cons.mp g.sorted).2
  valid := fun m mem => g.valid m (List.mem_cons.mpr (Or.inr mem))
  linked := by
    cases rest with
    | nil => exact True.intro
    | cons m ms =>
      have lk : (l.previous = none ∨ l.previous = some m.seq) ∧ Linked (m :: ms) := g.linked
      exact lk.2

/-- A chain decodes, from its newest link back to the full base, to the prefix
vector at that link. -/
theorem decode_good {notes : List (Note σ)} (ord : NotesOrdered notes) :
    ∀ (l : Link σ) (rest : List (Link σ)), Good notes (l :: rest) → decode (l :: rest) = some (upTo notes l.seq) := by
  intro l rest
  induction rest generalizing l with
  | nil =>
    intro g
    have prev : l.previous = none := g.linked
    rcases g.valid l (List.mem_cons.mpr (Or.inl rfl)) with ⟨_, ch⟩ | ⟨p, hp, _, _⟩
    · rw [decode_base l [] prev, ch]
    · rw [prev] at hp
      cases hp
  | cons m rest ih =>
    intro g
    have lk : (l.previous = none ∨ l.previous = some m.seq) ∧ Linked (m :: rest) := g.linked
    have gm : Good notes (m :: rest) := good_tail g
    rcases lk.1 with prev | prev
    · rcases g.valid l (List.mem_cons.mpr (Or.inl rfl)) with ⟨_, ch⟩ | ⟨p, hp, _, _⟩
      · rw [decode_base l _ prev, ch]
      · rw [prev] at hp
        cases hp
    · rcases g.valid l (List.mem_cons.mpr (Or.inl rfl)) with ⟨hp, _⟩ | ⟨p, hp, lt, ch⟩
      · rw [prev] at hp
        cases hp
      · rw [prev] at hp
        have pm : m.seq = p := Option.some.inj hp
        subst pm
        rw [decode_delta l _ prev, ih m gm, ch]
        show some (extend (upTo notes m.seq) (between notes m.seq l.seq)) = some (upTo notes l.seq)
        rw [extend_between ord lt]

/-- `Checkpoints::at` uses the greatest link at or below the cursor and
decodes it to exactly the source positions of that owner prefix. -/
theorem vectorAt_exact {notes : List (Note σ)} (ord : NotesOrdered notes) (cursor : Nat) :
    ∀ {links : List (Link σ)}, Good notes links → ∀ {l : Link σ} {rest : List (Link σ)},
      lookupAt cursor links = l :: rest →
      l ∈ links ∧ l.seq ≤ cursor ∧ (∀ m ∈ links, m.seq ≤ cursor → m.seq ≤ l.seq) ∧
        vectorAt links cursor = some (upTo notes l.seq)
  | [], _, _, _, h => by simp [lookupAt] at h
  | m :: ms, g, l, rest, h => by
    by_cases above : cursor < m.seq
    · have e : lookupAt cursor (m :: ms) = lookupAt cursor ms := if_pos above
      rw [e] at h
      obtain ⟨mem, le, top, vec⟩ := vectorAt_exact ord cursor (good_tail g) h
      refine ⟨List.mem_cons.mpr (Or.inr mem), le, fun k hk kle => ?_, ?_⟩
      · rcases List.mem_cons.mp hk with ek | hk'
        · rw [ek] at kle
          omega
        · exact top k hk' kle
      · show decode (lookupAt cursor (m :: ms)) = _
        rw [e]
        exact vec
    · have e : lookupAt cursor (m :: ms) = m :: ms := if_neg above
      rw [e] at h
      obtain ⟨rfl, rfl⟩ := List.cons.inj h
      refine ⟨List.mem_cons.mpr (Or.inl rfl), by omega, fun k hk _ => ?_, ?_⟩
      · rcases List.mem_cons.mp hk with ek | hk'
        · rw [ek]
          exact Nat.le_refl _
        · exact Nat.le_of_lt ((List.pairwise_cons.mp g.sorted).1 k hk')
      · show decode (lookupAt cursor (m :: ms)) = _
        rw [e]
        exact decode_good ord _ _ g

theorem valid_push {notes : List (Note σ)} {l : Link σ} {pos : Nat} {x : σ} {v : Nat}
    (h : Valid notes l) (above : l.seq < pos) : Valid (⟨pos, x, v⟩ :: notes) l := by
  rcases h with ⟨hp, hc⟩ | ⟨p, hp, lt, hc⟩
  · refine Or.inl ⟨hp, ?_⟩
    rw [hc]
    funext s
    exact (upTo_push_above above s).symm
  · refine Or.inr ⟨p, hp, lt, ?_⟩
    rw [hc]
    funext s
    exact (between_push_above above s).symm

/-- `Checkpoints`' local history: its links newest first, the `changed` map
and the delta depth of the newest link. -/
structure Chain (σ : Type) where
  links : List (Link σ)
  changed : Vec σ
  depth : Nat

def Chain.origin : Chain σ := ⟨[⟨0, none, fun _ => none⟩], fun _ => none, 0⟩

/-- `Checkpoints::note`. -/
def Chain.note (ch : Chain σ) (n : Note σ) : Chain σ :=
  { ch with changed := upd ch.changed n.source (some n.value) }

/-- `Checkpoints::record(seq, now, marks)`, with `DELTAS_PER_FULL = full`. -/
def Chain.record (ch : Chain σ) (full seq : Nat) (marks : Vec σ) : Chain σ :=
  match ch.links with
  | [] => ch
  | last :: _ =>
    if seq = last.seq then ch
    else if ch.depth = full then ⟨⟨seq, none, marks⟩ :: ch.links, fun _ => none, 0⟩
    else ⟨⟨seq, some last.seq, ch.changed⟩ :: ch.links, fun _ => none, ch.depth + 1⟩

structure ChainInv (notes : List (Note σ)) (high : Nat) (ch : Chain σ) : Prop where
  ordered : NotesOrdered notes
  bounded : ∀ n ∈ notes, n.pos ≤ high
  good : Good notes ch.links
  latest : ∃ last rest, ch.links = last :: rest ∧ last.seq ≤ high ∧ ch.changed = between notes last.seq high

theorem origin_inv : ChainInv ([] : List (Note σ)) 0 Chain.origin where
  ordered := List.Pairwise.nil
  bounded := fun _ h => by simp at h
  good := ⟨List.pairwise_singleton _ _, fun l mem => by
      have e : l = ⟨0, none, fun _ => none⟩ := List.mem_singleton.mp mem
      subst e
      exact Or.inl ⟨rfl, rfl⟩, rfl⟩
  latest := ⟨_, [], rfl, Nat.le_refl _, rfl⟩

theorem note_inv {notes : List (Note σ)} {high : Nat} {ch : Chain σ} (inv : ChainInv notes high ch)
    (x : σ) (v : Nat) : ChainInv (⟨high + 1, x, v⟩ :: notes) (high + 1) (ch.note ⟨high + 1, x, v⟩) := by
  obtain ⟨last, rest, hl, le, hc⟩ := inv.latest
  have below : ∀ m ∈ ch.links, m.seq ≤ high := by
    intro m mem
    rw [hl] at mem
    rcases List.mem_cons.mp mem with e | m'
    · rw [e]
      exact le
    · have s := inv.good.sorted
      rw [hl] at s
      have := (List.pairwise_cons.mp s).1 m m'
      omega
  have pushed := notes_push inv.ordered inv.bounded x v
  refine ⟨pushed.1, pushed.2, ⟨inv.good.sorted, fun l mem => valid_push (inv.good.valid l mem)
    (by have := below l mem; omega), inv.good.linked⟩, ⟨last, rest, hl, by omega, ?_⟩⟩
  funext s
  show upd ch.changed x (some v) s = between (⟨high + 1, x, v⟩ :: notes) last.seq (high + 1) s
  by_cases hs : x = s
  · subst hs
    have h1 : last.seq < high + 1 := by omega
    rw [upd_self, between_push_hit h1 (Nat.le_refl _)]
  · have ne : s ≠ x := fun e => hs e.symm
    rw [upd_other _ _ ne, between_push_other hs, between_shift inv.bounded (Nat.le_add_right high 1), hc]

theorem record_inv {notes : List (Note σ)} {high : Nat} {ch : Chain σ} (inv : ChainInv notes high ch)
    (full : Nat) {marks : Vec σ} (hmarks : marks = upTo notes high) :
    ChainInv notes high (ch.record full high marks) := by
  obtain ⟨last, rest, hl, le, hc⟩ := inv.latest
  have sorted : (last :: rest).Pairwise (fun a b => b.seq < a.seq) := by
    have s := inv.good.sorted
    rw [hl] at s
    exact s
  have valid : ∀ l ∈ last :: rest, Valid notes l := by
    rw [← hl]
    exact inv.good.valid
  have linked : Linked (last :: rest) := by
    rw [← hl]
    exact inv.good.linked
  unfold Chain.record
  rw [hl]
  dsimp only
  by_cases same : high = last.seq
  · rw [if_pos same]
    exact inv
  · rw [if_neg same]
    have lt : last.seq < high := by omega
    have older : ∀ m ∈ last :: rest, m.seq < high := by
      intro m mem
      rcases List.mem_cons.mp mem with e | m'
      · rw [e]
        exact lt
      · have := (List.pairwise_cons.mp sorted).1 m m'
        omega
    by_cases d : ch.depth = full
    · rw [if_pos d]
      refine ⟨inv.ordered, inv.bounded, ⟨List.pairwise_cons.mpr ⟨older, sorted⟩, ?_, ?_⟩,
        ⟨_, last :: rest, rfl, Nat.le_refl _, ?_⟩⟩
      · intro m mem
        rcases List.mem_cons.mp mem with e | old
        · rw [e]
          exact Or.inl ⟨rfl, hmarks⟩
        · exact valid m old
      · exact And.intro (Or.inl rfl) linked
      · funext s
        exact (between_empty notes high s).symm
    · rw [if_neg d]
      refine ⟨inv.ordered, inv.bounded, ⟨List.pairwise_cons.mpr ⟨older, sorted⟩, ?_, ?_⟩,
        ⟨_, last :: rest, rfl, Nat.le_refl _, ?_⟩⟩
      · intro m mem
        rcases List.mem_cons.mp mem with e | old
        · rw [e]
          exact Or.inr ⟨last.seq, rfl, lt, hc⟩
        · exact valid m old
      · exact And.intro (Or.inr rfl) linked
      · funext s
        exact (between_empty notes high s).symm

/-- `Checkpoints::replicate` of an unknown link: insert it at its position,
refusing a delta whose base is not the next older link and an insertion right
below a delta. -/
def insertLink (l : Link σ) : List (Link σ) → Option (List (Link σ))
  | [] => if l.previous = none then some [l] else none
  | m :: rest =>
    if m.seq < l.seq then
      if l.previous = none ∨ l.previous = some m.seq then some (l :: m :: rest) else none
    else if m.seq = l.seq then none
    else
      match insertLink l rest with
      | none => none
      | some r =>
        match r with
        | [] => none
        | k :: ks => if k.seq = l.seq ∧ m.previous ≠ none then none else some (m :: k :: ks)

theorem insertLink_head {l : Link σ} : ∀ {links r : List (Link σ)}, insertLink l links = some r →
    ∃ k ks, r = k :: ks ∧ (k = l ∨ (∃ m ∈ links, k = m)) ∧
      ∀ y ∈ r, y = l ∨ y ∈ links
  | [], r, h => by
    simp only [insertLink] at h
    by_cases c : l.previous = none
    · rw [if_pos c] at h
      cases h
      exact ⟨l, [], rfl, Or.inl rfl, fun y hy => Or.inl (List.mem_singleton.mp hy)⟩
    · rw [if_neg c] at h
      cases h
  | m :: rest, r, h => by
    simp only [insertLink] at h
    by_cases c1 : m.seq < l.seq
    · rw [if_pos c1] at h
      by_cases c2 : l.previous = none ∨ l.previous = some m.seq
      · rw [if_pos c2] at h
        cases h
        exact ⟨l, m :: rest, rfl, Or.inl rfl, fun y hy => by
          rcases List.mem_cons.mp hy with e | e
          · exact Or.inl e
          · exact Or.inr e⟩
      · rw [if_neg c2] at h
        cases h
    · rw [if_neg c1] at h
      by_cases c3 : m.seq = l.seq
      · rw [if_pos c3] at h
        cases h
      · rw [if_neg c3] at h
        cases hr : insertLink l rest with
        | none =>
          rw [hr] at h
          cases h
        | some r' =>
          rw [hr] at h
          dsimp only at h
          obtain ⟨k, ks, er, _, sub⟩ := insertLink_head hr
          rw [er] at h
          dsimp only at h
          by_cases c4 : k.seq = l.seq ∧ m.previous ≠ none
          · rw [if_pos c4] at h
            cases h
          · rw [if_neg c4] at h
            cases h
            refine ⟨m, k :: ks, rfl, Or.inr ⟨m, List.mem_cons.mpr (Or.inl rfl), rfl⟩, fun y hy => ?_⟩
            rcases List.mem_cons.mp hy with e | e
            · exact Or.inr (List.mem_cons.mpr (Or.inl e))
            · rw [← er] at e
              rcases sub y e with e' | e'
              · exact Or.inl e'
              · exact Or.inr (List.mem_cons.mpr (Or.inr e'))

/-- The link at the head of an insertion is the inserted one or the old head. -/
theorem insertLink_first {l : Link σ} : ∀ {links r : List (Link σ)}, insertLink l links = some r →
    ∀ {k : Link σ} {ks : List (Link σ)}, r = k :: ks →
      k = l ∨ (∃ rest, links = k :: rest ∧ l.seq < k.seq)
  | [], r, h, k, ks, e => by
    simp only [insertLink] at h
    by_cases c : l.previous = none
    · rw [if_pos c] at h
      cases h
      cases e
      exact Or.inl rfl
    · rw [if_neg c] at h
      cases h
  | m :: rest, r, h, k, ks, e => by
    simp only [insertLink] at h
    by_cases c1 : m.seq < l.seq
    · rw [if_pos c1] at h
      by_cases c2 : l.previous = none ∨ l.previous = some m.seq
      · rw [if_pos c2] at h
        cases h
        cases e
        exact Or.inl rfl
      · rw [if_neg c2] at h
        cases h
    · rw [if_neg c1] at h
      by_cases c3 : m.seq = l.seq
      · rw [if_pos c3] at h
        cases h
      · rw [if_neg c3] at h
        cases hr : insertLink l rest with
        | none =>
          rw [hr] at h
          cases h
        | some r' =>
          rw [hr] at h
          dsimp only at h
          cases r' with
          | nil => cases h
          | cons k' ks' =>
            dsimp only at h
            by_cases c4 : k'.seq = l.seq ∧ m.previous ≠ none
            · rw [if_pos c4] at h
              cases h
            · rw [if_neg c4] at h
              cases h
              cases e
              exact Or.inr ⟨rest, rfl, by omega⟩

/-- Replicating a link that is valid for its issuer's notes keeps the history decodable. -/
theorem replicate_good {notes : List (Note σ)} {l : Link σ} (vl : Valid notes l) :
    ∀ {links r : List (Link σ)}, Good notes links → insertLink l links = some r → Good notes r
  | [], r, _, h => by
    simp only [insertLink] at h
    by_cases c : l.previous = none
    · rw [if_pos c] at h
      cases h
      exact ⟨List.pairwise_singleton _ _, fun m mem => by
        rw [List.mem_singleton.mp mem]
        exact vl, c⟩
    · rw [if_neg c] at h
      cases h
  | m :: rest, r, g, h => by
    simp only [insertLink] at h
    by_cases c1 : m.seq < l.seq
    · rw [if_pos c1] at h
      by_cases c2 : l.previous = none ∨ l.previous = some m.seq
      · rw [if_pos c2] at h
        cases h
        refine ⟨List.pairwise_cons.mpr ⟨fun k mem => ?_, g.sorted⟩, fun k mem => ?_, And.intro c2 g.linked⟩
        · rcases List.mem_cons.mp mem with e | e
          · rw [e]
            exact c1
          · have := (List.pairwise_cons.mp g.sorted).1 k e
            omega
        · rcases List.mem_cons.mp mem with e | e
          · rw [e]
            exact vl
          · exact g.valid k e
      · rw [if_neg c2] at h
        cases h
    · rw [if_neg c1] at h
      by_cases c3 : m.seq = l.seq
      · rw [if_pos c3] at h
        cases h
      · rw [if_neg c3] at h
        have lm : l.seq < m.seq := by omega
        cases hr : insertLink l rest with
        | none =>
          rw [hr] at h
          cases h
        | some r' =>
          rw [hr] at h
          dsimp only at h
          have gr : Good notes r' := replicate_good vl (good_tail g) hr
          obtain ⟨k, ks, er, _, sub⟩ := insertLink_head hr
          rw [er] at h gr sub
          dsimp only at h
          by_cases c4 : k.seq = l.seq ∧ m.previous ≠ none
          · rw [if_pos c4] at h
            cases h
          · rw [if_neg c4] at h
            cases h
            have sortedM := List.pairwise_cons.mp g.sorted
            refine ⟨List.pairwise_cons.mpr ⟨fun y mem => ?_, gr.sorted⟩, fun y mem => ?_, ?_⟩
            · rcases sub y mem with e | e
              · rw [e]
                exact lm
              · exact sortedM.1 y e
            · rcases List.mem_cons.mp mem with e | e
              · rw [e]
                exact g.valid m (List.mem_cons.mpr (Or.inl rfl))
              · exact gr.valid y e
            · refine And.intro ?_ gr.linked
              rcases insertLink_first hr er with kl | ⟨rest', erest, _⟩
              · by_cases mp : m.previous = none
                · exact Or.inl mp
                · exact absurd (show k.seq = l.seq ∧ m.previous ≠ none from ⟨by rw [kl], mp⟩) c4
              · have lk : (m.previous = none ∨ m.previous = some k.seq) ∧ Linked (k :: rest') := by
                  have glk := g.linked
                  rw [erest] at glk
                  exact glk
                exact lk.1

end Checkpoints

/-- The full-vector marks of `OwnerStream::checkpoint` are the exact prefix
vector at the owner high. -/
theorem full_marks_exact {o : Owner} (inv : Inv o) (s : Source) :
    (if s ∈ o.regs ∧ o.srcHigh s ≠ 0 then some (o.srcHigh s) else none) = upTo o.notes o.high s := by
  rw [inv.latest s]
  unfold heldVec
  by_cases r : s ∈ o.regs
  · by_cases z : o.srcHigh s = 0
    · have c : ¬ (s ∈ o.regs ∧ o.srcHigh s ≠ 0) := fun h => h.2 z
      rw [if_neg c, if_pos z]
    · have c : s ∈ o.regs ∧ o.srcHigh s ≠ 0 := ⟨r, z⟩
      rw [if_pos c, if_neg z]
  · have c : ¬ (s ∈ o.regs ∧ o.srcHigh s ≠ 0) := fun h => r h.1
    rw [if_neg c, if_pos (inv.unregistered s r)]

/-- The Rust filter `high > backfill_floor || (backfill_floor != 0 &&
retired_floor >= backfill_floor)` selects exactly the sources with a nonempty
prefix, since `backfill_floor <= high` and `backfill_floor <= retired_floor`. -/
theorem mark_filter_iff {floor high retired : Nat} (fh : floor ≤ high) (fr : floor ≤ retired) :
    (floor < high ∨ (floor ≠ 0 ∧ floor ≤ retired)) ↔ high ≠ 0 := by
  constructor
  · intro h
    rcases h with h | ⟨h, _⟩ <;> omega
  · intro h
    by_cases e : floor < high
    · exact Or.inl e
    · exact Or.inr ⟨by omega, fr⟩

/-! ## Translation -/

section Merge

/-- The `limit` least of a sorted list: countable below `x`. -/
def countBelow (x : Nat) : List Nat → Nat
  | [] => 0
  | a :: as => (if a < x then 1 else 0) + countBelow x as

theorem countBelow_zero {x : Nat} : ∀ {A : List Nat}, (∀ a ∈ A, ¬ a < x) → countBelow x A = 0
  | [], _ => rfl
  | a :: as, h => by
    show (if a < x then 1 else 0) + countBelow x as = 0
    rw [if_neg (h a (List.mem_cons.mpr (Or.inl rfl))),
      countBelow_zero (fun b hb => h b (List.mem_cons.mpr (Or.inr hb)))]

theorem sublist_count {x : Nat} {l A : List Nat} (sub : l <+ A) :
    (∀ y ∈ l, y < x) → l.length ≤ countBelow x A := by
  induction sub with
  | slnil =>
    intro _
    exact Nat.le_refl 0
  | cons a _ ih =>
    intro below
    have := ih below
    show _ ≤ (if a < x then 1 else 0) + countBelow x _
    split <;> omega
  | cons₂ a _ ih =>
    intro below
    have h := ih (fun y hy => below y (List.mem_cons.mpr (Or.inr hy)))
    have ha := below a (List.mem_cons.mpr (Or.inl rfl))
    show _ + 1 ≤ (if a < x then 1 else 0) + countBelow x _
    rw [if_pos ha]
    omega

theorem sublist_of_sorted : ∀ {l A : List Nat}, l.Pairwise (· < ·) → A.Pairwise (· < ·) →
    (∀ y ∈ l, y ∈ A) → l <+ A
  | [], _, _, _, _ => List.nil_sublist _
  | y :: _, [], _, _, sub => absurd (sub y (List.mem_cons.mpr (Or.inl rfl))) (by simp)
  | y :: ys, a :: as, sl, sA, sub => by
    have sl' := List.pairwise_cons.mp sl
    have sA' := List.pairwise_cons.mp sA
    by_cases e : y = a
    · subst e
      refine List.Sublist.cons₂ y (sublist_of_sorted sl'.2 sA'.2 (fun z hz => ?_))
      rcases List.mem_cons.mp (sub z (List.mem_cons.mpr (Or.inr hz))) with e' | m
      · have := sl'.1 z hz
        exact absurd e' (by omega)
      · exact m
    · have yas : y ∈ as := by
        rcases List.mem_cons.mp (sub y (List.mem_cons.mpr (Or.inl rfl))) with e' | m
        · exact absurd e' e
        · exact m
      have ay := sA'.1 y yas
      refine List.Sublist.cons a (sublist_of_sorted sl sA'.2 (fun z hz => ?_))
      rcases List.mem_cons.mp (sub z hz) with e' | m
      · rcases List.mem_cons.mp hz with e'' | m'
        · exact absurd e'' (by omega)
        · have := sl'.1 z m'
          exact absurd e' (by omega)
      · exact m

/-- Two sorted lists agree on their `n` least elements when every element the
smaller one lacks has at least `n` of its elements below it. -/
theorem take_dominated (n : Nat) {A B : List Nat} : A.Pairwise (· < ·) → B.Pairwise (· < ·) →
    (∀ a ∈ A, a ∈ B) → (∀ x ∈ B, x ∉ A → n ≤ countBelow x A) → A.take n = B.take n := by
  induction B generalizing A n with
  | nil =>
    intro _ _ sub _
    cases A with
    | nil => rfl
    | cons a as => exact absurd (sub a (List.mem_cons.mpr (Or.inl rfl))) (by simp)
  | cons b bs ih =>
    intro sA sB sub dom
    have sB' := List.pairwise_cons.mp sB
    by_cases hb : b ∈ A
    · cases A with
      | nil => simp at hb
      | cons a as =>
        have sA' := List.pairwise_cons.mp sA
        have ab : a = b := by
          rcases List.mem_cons.mp (sub a (List.mem_cons.mpr (Or.inl rfl))) with e | m
          · exact e
          · rcases List.mem_cons.mp hb with e' | m'
            · exact e'.symm
            · have h1 := sB'.1 a m
              have h2 := sA'.1 b m'
              omega
        subst ab
        cases n with
        | zero => rfl
        | succ k =>
          have sub' : ∀ y ∈ as, y ∈ bs := by
            intro y hy
            rcases List.mem_cons.mp (sub y (List.mem_cons.mpr (Or.inr hy))) with e | m
            · have := sA'.1 y hy
              exact absurd e (by omega)
            · exact m
          have dom' : ∀ x ∈ bs, x ∉ as → k ≤ countBelow x as := by
            intro x hx notIn
            have ax := sB'.1 x hx
            have notA : x ∉ a :: as := by
              intro h
              rcases List.mem_cons.mp h with e | m
              · omega
              · exact notIn m
            have d := dom x (List.mem_cons.mpr (Or.inr hx)) notA
            have c : countBelow x (a :: as) = 1 + countBelow x as := by
              show (if a < x then 1 else 0) + countBelow x as = 1 + countBelow x as
              rw [if_pos ax]
            omega
          show a :: as.take k = a :: bs.take k
          rw [ih (A := as) (n := k) sA'.2 sB'.2 sub' dom']
    · have zero : countBelow b A = 0 := countBelow_zero (fun a ha => by
        rcases List.mem_cons.mp (sub a ha) with e | m
        · exact absurd (show b ∈ A by rw [← e]; exact ha) hb
        · have := sB'.1 a m
          omega)
      have d := dom b (List.mem_cons.mpr (Or.inl rfl)) hb
      have n0 : n = 0 := by omega
      subst n0
      rfl

theorem take_length_of_mem_drop : ∀ (n : Nat) (l : List Nat) {x : Nat}, x ∈ l.drop n → (l.take n).length = n
  | 0, _, _, _ => rfl
  | n + 1, [], _, h => by simp at h
  | n + 1, y :: ys, _, h => by
    show (y :: ys.take n).length = n + 1
    rw [List.length_cons, take_length_of_mem_drop n ys h]

/-- With fresh sorted input and `limit > 0`, `translate_vector`'s
pop-then-insert loop is `RangeIndex::first`'s loop. -/
theorem scanOld_eq_scan (limit : Nat) (pos : 0 < limit) : ∀ (ss acc : List Nat),
    acc.length ≤ limit → ss.Pairwise (· < ·) → (∀ s ∈ ss, s ∉ acc) →
    FirstLimit.scanOld limit acc ss = FirstLimit.scan limit acc ss
  | [], _, _, _, _ => rfl
  | s :: ss, acc, len, sorted, fresh => by
    have sorted' := List.pairwise_cons.mp sorted
    have sFresh : s ∉ acc := fresh s (List.mem_cons.mpr (Or.inl rfl))
    by_cases brk : acc.length = limit ∧ (FirstLimit.lastOf acc).any (fun last => decide (last ≤ s)) = true
    · rw [FirstLimit.scan_break brk]
      exact if_pos brk
    · rw [FirstLimit.scan_continue brk]
      have old : FirstLimit.scanOld limit acc (s :: ss) =
          FirstLimit.scanOld limit
            (FirstLimit.setInsert s (if acc.length = limit then acc.dropLast else acc)) ss :=
        if_neg brk
      rw [old]
      by_cases full : acc.length = limit
      · rw [if_pos full]
        obtain ⟨z, hz⟩ := FirstLimit.lastOf_some acc (by
          intro e
          rw [e, List.length_nil] at full
          omega)
        have sz : s < z := by
          have nb : ¬ (FirstLimit.lastOf acc).any (fun last => decide (last ≤ s)) = true :=
            fun h => brk ⟨full, h⟩
          rw [hz] at nb
          have red : (some z).any (fun last => decide (last ≤ s)) = decide (z ≤ s) := rfl
          rw [red] at nb
          exact Nat.lt_of_not_le (fun h => nb (decide_eq_true h))
        have shape := FirstLimit.lastOf_split acc z hz
        have stepEq : FirstLimit.step limit s acc = FirstLimit.ins s acc.dropLast := by
          unfold FirstLimit.step
          rw [if_neg sFresh]
          have over : limit < (FirstLimit.ins s acc).length := by
            rw [FirstLimit.length_ins]
            omega
          rw [if_pos over, shape, FirstLimit.ins_append_last s z sz, List.dropLast_concat,
            List.dropLast_concat]
        have dlFresh : s ∉ acc.dropLast := fun h =>
          sFresh (by rw [shape]; exact List.mem_append.mpr (Or.inl h))
        have setEq : FirstLimit.setInsert s acc.dropLast = FirstLimit.ins s acc.dropLast := if_neg dlFresh
        rw [setEq, stepEq]
        refine scanOld_eq_scan limit pos ss _ ?_ sorted'.2 ?_
        · rw [FirstLimit.length_ins, List.length_dropLast]
          omega
        · intro t ht hin
          rcases (FirstLimit.mem_ins s t acc.dropLast).mp hin with e | m
          · have := sorted'.1 t ht
            omega
          · exact fresh t (List.mem_cons.mpr (Or.inr ht))
              (by rw [shape]; exact List.mem_append.mpr (Or.inl m))
      · rw [if_neg full]
        have stepEq : FirstLimit.step limit s acc = FirstLimit.ins s acc := by
          unfold FirstLimit.step
          rw [if_neg sFresh]
          have notOver : ¬ limit < (FirstLimit.ins s acc).length := by
            rw [FirstLimit.length_ins]
            omega
          rw [if_neg notOver]
        have setEq : FirstLimit.setInsert s acc = FirstLimit.ins s acc := if_neg sFresh
        rw [setEq, stepEq]
        refine scanOld_eq_scan limit pos ss _ ?_ sorted'.2 ?_
        · rw [FirstLimit.length_ins]
          omega
        · intro t ht hin
          rcases (FirstLimit.mem_ins s t acc).mp hin with e | m
          · have := sorted'.1 t ht
            omega
          · exact fresh t (List.mem_cons.mpr (Or.inr ht)) m

/-- The pop-then-insert loop over pairwise disjoint sorted sources keeps the
`limit` least positions seen. -/
theorem foldOld_take (limit : Nat) (pos : 0 < limit) : ∀ (segs : List (List Nat)) (R : List Nat),
    R.Pairwise (· < ·) → (∀ seg ∈ segs, seg.Pairwise (· < ·)) → (∀ seg ∈ segs, ∀ x ∈ seg, x ∉ R) →
    segs.Pairwise (fun u w => ∀ x ∈ u, x ∉ w) →
    segs.foldl (FirstLimit.scanOld limit) (R.take limit) =
      (segs.flatten.foldl FirstLimit.rankStep R).take limit
  | [], _, _, _, _, _ => rfl
  | seg :: rest, R, sortedR, sortedSegs, fresh, disjoint => by
    have sortedSeg := sortedSegs seg (List.mem_cons.mpr (Or.inl rfl))
    have disj := List.pairwise_cons.mp disjoint
    show rest.foldl (FirstLimit.scanOld limit) (FirstLimit.scanOld limit (R.take limit) seg) =
      ((seg ++ rest.flatten).foldl FirstLimit.rankStep R).take limit
    have lenTake : (R.take limit).length ≤ limit := by
      rw [List.length_take]
      exact Nat.min_le_left _ _
    rw [scanOld_eq_scan limit pos seg (R.take limit) lenTake sortedSeg
        (fun s hs hin => fresh seg (List.mem_cons.mpr (Or.inl rfl)) s hs (List.mem_of_mem_take hin)),
      FirstLimit.scan_take limit seg R sortedR sortedSeg, List.foldl_append]
    exact foldOld_take limit pos rest (seg.foldl FirstLimit.rankStep R) (FirstLimit.fold_sorted seg R sortedR)
      (fun s mem => sortedSegs s (List.mem_cons.mpr (Or.inr mem)))
      (fun w wm x hx hin => by
        rcases (FirstLimit.fold_mem x seg R).mp hin with h | h
        · exact fresh w (List.mem_cons.mpr (Or.inr wm)) x hx h
        · exact disj.1 w wm x h hx)
      disj.2

theorem head_filter_least {p : Nat → Bool} : ∀ {l : List Nat}, l.Pairwise (· < ·) → ∀ {s : Nat},
    (l.filter p).head? = some s → s ∈ l ∧ p s = true ∧ ∀ x ∈ l, p x = true → s ≤ x
  | [], _, _, h => by simp at h
  | y :: ys, sorted, s, h => by
    have sorted' := List.pairwise_cons.mp sorted
    by_cases py : p y = true
    · have e : (y :: ys).filter p = y :: ys.filter p := by simp [List.filter_cons, py]
      rw [e] at h
      have h' : some y = some s := h
      have hy : y = s := Option.some.inj h'
      subst hy
      refine ⟨List.mem_cons.mpr (Or.inl rfl), py, fun x mem _ => ?_⟩
      rcases List.mem_cons.mp mem with ex | later
      · rw [ex]
        exact Nat.le_refl _
      · exact Nat.le_of_lt (sorted'.1 x later)
    · have e : (y :: ys).filter p = ys.filter p := by simp [List.filter_cons, py]
      rw [e] at h
      obtain ⟨mem, ps, least⟩ := head_filter_least sorted'.2 h
      refine ⟨List.mem_cons.mpr (Or.inr mem), ps, fun x hx px => ?_⟩
      rcases List.mem_cons.mp hx with ex | later
      · rw [ex] at px
        exact absurd px py
      · exact least x later px

end Merge

section Translate

variable {σ : Type} [DecidableEq σ]

/-- The retained positions of one owner generation, ascending, with the
source, source sequence and interval membership of each. -/
structure OwnerLog (σ : Type) where
  positions : List Nat
  source : Nat → σ
  srcSeq : Nat → Nat
  inside : Nat → Bool
  sources : List σ

/-- `positive`: owner positions start at 1. `mono` is `ordered_mono`. -/
structure OwnerLog.Ok (st : OwnerLog σ) : Prop where
  sorted : st.positions.Pairwise (· < ·)
  positive : ∀ x ∈ st.positions, 0 < x
  mono : ∀ x ∈ st.positions, ∀ y ∈ st.positions, st.source x = st.source y →
    (st.srcSeq x < st.srcSeq y ↔ x < y)
  registered : ∀ x ∈ st.positions, st.source x ∈ st.sources
  nodup : st.sources.Nodup

/-- In the interval and not yet delivered by the vector. -/
def OwnerLog.eligible (st : OwnerLog σ) (V : σ → Nat) (x : Nat) : Bool :=
  st.inside x && decide (V (st.source x) < st.srcSeq x)

/-- `state.positions.range((Excluded(delivered), Unbounded)).next()`. -/
def OwnerLog.seek (st : OwnerLog σ) (V : σ → Nat) (i : σ) : Option Nat :=
  (st.positions.filter (fun x => decide (st.source x = i) && decide (V i < st.srcSeq x))).head?

/-- The `starts` loop over `self.sources`. -/
def startsOf (seek : σ → Option Nat) : List σ → List (σ × Nat)
  | [] => []
  | i :: others =>
    match seek i with
    | none => startsOf seek others
    | some s => (i, s) :: startsOf seek others

def OwnerLog.starts (st : OwnerLog σ) (V : σ → Nat) : List (σ × Nat) := startsOf (st.seek V) st.sources

/-- `index.first(interval, after, limit)` on source `i`'s own index. -/
def OwnerLog.seg (st : OwnerLog σ) (limit after : Nat) (i : σ) : List Nat :=
  (st.positions.filter (fun x => decide (st.source x = i) && st.inside x && decide (after < x))).take limit

/-- `translate_vector`, with `choose` the reduction of the seek positions
(`min` in the Rust). -/
def OwnerLog.translateWith (choose : List Nat → Option Nat) (st : OwnerLog σ) (V : σ → Nat)
    (limit high : Nat) : List Nat × Nat :=
  match choose ((st.starts V).map Prod.snd) with
  | none => ([], high)
  | some f =>
    if limit = 0 then ([], f - 1)
    else (((st.starts V).map (fun p => st.seg limit (max f p.2 - 1) p.1)).foldl (FirstLimit.scanOld limit) [],
      f - 1)

def minOf : List Nat → Option Nat
  | [] => none
  | x :: xs => some ((minOf xs).elim x (fun m => if x ≤ m then x else m))

def OwnerLog.translate (st : OwnerLog σ) (V : σ → Nat) (limit high : Nat) : List Nat × Nat :=
  st.translateWith minOf V limit high

/-- Source `i`'s eligible positions. -/
def OwnerLog.own (st : OwnerLog σ) (V : σ → Nat) (i : σ) : List Nat :=
  st.positions.filter (fun x => decide (st.source x = i) && st.eligible V x)

/-- Filtering the owner stream after `f - 1`. -/
def OwnerLog.reference (st : OwnerLog σ) (V : σ → Nat) (f : Nat) : List Nat :=
  st.positions.filter (fun x => decide (f - 1 < x) && st.eligible V x)

/-- `read_page`'s cursor: the last entry, else the position for a zero limit
and the owner high otherwise. -/
def nextSeq (entries : List Nat) (limit pos high : Nat) : Nat :=
  (FirstLimit.lastOf entries).elim (if limit = 0 then pos else high) id

theorem minOf_none : ∀ {l : List Nat}, minOf l = none → l = []
  | [], _ => rfl
  | _ :: _, h => by simp [minOf] at h

theorem minOf_spec : ∀ {l : List Nat} {f : Nat}, minOf l = some f → f ∈ l ∧ ∀ x ∈ l, f ≤ x
  | [], _, h => by simp [minOf] at h
  | x :: xs, f, h => by
    have h' : (minOf xs).elim x (fun m => if x ≤ m then x else m) = f := Option.some.inj h
    cases hm : minOf xs with
    | none =>
      rw [hm] at h'
      have fx : x = f := h'
      subst fx
      have empty : xs = [] := minOf_none hm
      subst empty
      exact ⟨List.mem_cons.mpr (Or.inl rfl), fun y hy => by
        rcases List.mem_cons.mp hy with e | n
        · rw [e]
          exact Nat.le_refl _
        · simp at n⟩
    | some m =>
      rw [hm] at h'
      have ih := minOf_spec hm
      have fm : (if x ≤ m then x else m) = f := h'
      by_cases c : x ≤ m
      · rw [if_pos c] at fm
        subst fm
        exact ⟨List.mem_cons.mpr (Or.inl rfl), fun y hy => by
          rcases List.mem_cons.mp hy with e | n
          · rw [e]
            exact Nat.le_refl _
          · exact Nat.le_trans c (ih.2 y n)⟩
      · rw [if_neg c] at fm
        subst fm
        exact ⟨List.mem_cons.mpr (Or.inr ih.1), fun y hy => by
          rcases List.mem_cons.mp hy with e | n
          · rw [e]
            omega
          · exact ih.2 y n⟩

theorem startsOf_mem {seek : σ → Option Nat} {p : σ × Nat} : ∀ {l : List σ},
    p ∈ startsOf seek l → p.1 ∈ l ∧ seek p.1 = some p.2
  | [], h => by simp [startsOf] at h
  | i :: others, h => by
    cases hs : seek i with
    | none =>
      have e : startsOf seek (i :: others) = startsOf seek others := by simp [startsOf, hs]
      rw [e] at h
      have r := startsOf_mem h
      exact ⟨List.mem_cons.mpr (Or.inr r.1), r.2⟩
    | some s =>
      have e : startsOf seek (i :: others) = (i, s) :: startsOf seek others := by simp [startsOf, hs]
      rw [e] at h
      rcases List.mem_cons.mp h with ep | m
      · rw [ep]
        exact ⟨List.mem_cons.mpr (Or.inl rfl), hs⟩
      · have r := startsOf_mem m
        exact ⟨List.mem_cons.mpr (Or.inr r.1), r.2⟩

theorem startsOf_of {seek : σ → Option Nat} {i : σ} {s : Nat} (hs : seek i = some s) :
    ∀ {l : List σ}, i ∈ l → (i, s) ∈ startsOf seek l
  | [], h => by simp at h
  | j :: js, h => by
    cases hj : seek j with
    | none =>
      have e : startsOf seek (j :: js) = startsOf seek js := by simp [startsOf, hj]
      rw [e]
      rcases List.mem_cons.mp h with ej | m
      · rw [← ej, hs] at hj
        cases hj
      · exact startsOf_of hs m
    | some t =>
      have e : startsOf seek (j :: js) = (j, t) :: startsOf seek js := by simp [startsOf, hj]
      rw [e]
      rcases List.mem_cons.mp h with ej | m
      · rw [← ej, hs] at hj
        have ts : s = t := Option.some.inj hj
        rw [ej, ts]
        exact List.mem_cons.mpr (Or.inl rfl)
      · exact List.mem_cons.mpr (Or.inr (startsOf_of hs m))

theorem startsOf_distinct {seek : σ → Option Nat} : ∀ {l : List σ}, l.Nodup →
    (startsOf seek l).Pairwise (fun p q => p.1 ≠ q.1)
  | [], _ => by simp [startsOf]
  | i :: others, nd => by
    have nd' := List.nodup_cons.mp nd
    have ih := startsOf_distinct (seek := seek) nd'.2
    cases hs : seek i with
    | none =>
      have e : startsOf seek (i :: others) = startsOf seek others := by simp [startsOf, hs]
      rw [e]
      exact ih
    | some s =>
      have e : startsOf seek (i :: others) = (i, s) :: startsOf seek others := by simp [startsOf, hs]
      rw [e]
      refine List.pairwise_cons.mpr ⟨fun q mem eq => ?_, ih⟩
      have r := startsOf_mem mem
      have e2 : i = q.1 := eq
      exact nd'.1 (by rw [e2]; exact r.1)

theorem seek_some {st : OwnerLog σ} (ok : st.Ok) {V : σ → Nat} {i : σ} {s : Nat} (h : st.seek V i = some s) :
    s ∈ st.positions ∧ st.source s = i ∧ V i < st.srcSeq s ∧
      ∀ x ∈ st.positions, st.source x = i → V i < st.srcSeq x → s ≤ x := by
  obtain ⟨mem, ps, least⟩ := head_filter_least ok.sorted h
  have ps' : st.source s = i ∧ V i < st.srcSeq s := by simpa using ps
  exact ⟨mem, ps'.1, ps'.2, fun x hx hs hv => least x hx (by simp [hs, hv])⟩

theorem seek_none {st : OwnerLog σ} {V : σ → Nat} {i : σ} (h : st.seek V i = none) :
    ∀ x ∈ st.positions, st.source x = i → ¬ V i < st.srcSeq x := by
  intro x hx hs hv
  have mem : x ∈ st.positions.filter (fun x => decide (st.source x = i) && decide (V i < st.srcSeq x)) :=
    List.mem_filter.mpr ⟨hx, by simp [hs, hv]⟩
  have h' : (st.positions.filter (fun x => decide (st.source x = i) && decide (V i < st.srcSeq x))).head? = none := h
  cases e : st.positions.filter (fun x => decide (st.source x = i) && decide (V i < st.srcSeq x)) with
  | nil =>
    rw [e] at mem
    simp at mem
  | cons y ys =>
    rw [e] at h'
    simp at h'

/-- An eligible position's source has a seek position at or below it. -/
theorem eligible_has_start {st : OwnerLog σ} (ok : st.Ok) {V : σ → Nat} {x : Nat} (hx : x ∈ st.positions)
    (el : st.eligible V x = true) : ∃ s, (st.source x, s) ∈ st.starts V ∧ s ≤ x := by
  have hv : V (st.source x) < st.srcSeq x := by
    unfold OwnerLog.eligible at el
    simp at el
    exact el.2
  cases hs : st.seek V (st.source x) with
  | none => exact absurd hv (seek_none hs x hx rfl)
  | some s =>
    exact ⟨s, startsOf_of hs (ok.registered x hx), (seek_some ok hs).2.2.2 x hx rfl hv⟩

theorem eligible_above {st : OwnerLog σ} (ok : st.Ok) {V : σ → Nat} {f : Nat}
    (hf : minOf ((st.starts V).map Prod.snd) = some f) {x : Nat} (hx : x ∈ st.positions)
    (el : st.eligible V x = true) : f ≤ x := by
  obtain ⟨s, mem, sx⟩ := eligible_has_start ok hx el
  have fs := (minOf_spec hf).2 s (List.mem_map.mpr ⟨_, mem, rfl⟩)
  omega

/-- Seeking source `i` from its first undelivered position yields its own
eligible positions. -/
theorem seg_eq {st : OwnerLog σ} (ok : st.Ok) {V : σ → Nat} {i : σ} {s : Nat} (limit after : Nat)
    (hs : st.seek V i = some s) (ha : after + 1 = s) : st.seg limit after i = (st.own V i).take limit := by
  obtain ⟨smem, ssrc, sV, least⟩ := seek_some ok hs
  unfold OwnerLog.seg OwnerLog.own
  congr 1
  apply List.filter_congr
  intro x hx
  by_cases hx' : st.source x = i
  · have key : after < x ↔ V i < st.srcSeq x := by
      constructor
      · intro lt
        rcases Nat.lt_or_eq_of_le (show s ≤ x by omega) with lt' | eq
        · have := (ok.mono s smem x hx (by rw [ssrc, hx'])).mpr lt'
          omega
        · rw [← eq]
          exact sV
      · intro hv
        have := least x hx hx' hv
        omega
    simp [OwnerLog.eligible, hx', key]
  · simp [OwnerLog.eligible, hx']

theorem map_congr_mem {α β : Type} {f g : α → β} : ∀ {l : List α}, (∀ a ∈ l, f a = g a) → l.map f = l.map g
  | [], _ => rfl
  | a :: as, h => by
    show f a :: as.map f = g a :: as.map g
    rw [h a (List.mem_cons.mpr (Or.inl rfl)), map_congr_mem (fun b m => h b (List.mem_cons.mpr (Or.inr m)))]

def OwnerLog.ownSegs (st : OwnerLog σ) (V : σ → Nat) (limit : Nat) : List (List Nat) :=
  (st.starts V).map (fun p => (st.own V p.1).take limit)

/-- Merging the sources' first eligible positions is filtering the owner
stream. -/
theorem translate_page {st : OwnerLog σ} (ok : st.Ok) (V : σ → Nat) {f limit : Nat}
    (hf : minOf ((st.starts V).map Prod.snd) = some f) (pos : 0 < limit) :
    ((st.starts V).map (fun p => st.seg limit (max f p.2 - 1) p.1)).foldl (FirstLimit.scanOld limit) [] =
      (st.reference V f).take limit := by
  have least := (minOf_spec hf).2
  have segs : (st.starts V).map (fun p => st.seg limit (max f p.2 - 1) p.1) = st.ownSegs V limit :=
    map_congr_mem (fun p mem => by
      have hs := (startsOf_mem mem).2
      have fs := least p.2 (List.mem_map.mpr ⟨p, mem, rfl⟩)
      have spos := ok.positive p.2 (seek_some ok hs).1
      exact seg_eq ok limit (max f p.2 - 1) hs (by rw [Nat.max_eq_right fs]; omega))
  rw [segs]
  have sortedOwn : ∀ i, (st.own V i).Pairwise (· < ·) := fun i =>
    List.Pairwise.sublist (List.filter_sublist ..) ok.sorted
  have segSorted : ∀ seg ∈ st.ownSegs V limit, seg.Pairwise (· < ·) := by
    intro seg mem
    obtain ⟨p, _, e⟩ := List.mem_map.mp mem
    rw [← e]
    exact List.Pairwise.sublist (List.take_sublist ..) (sortedOwn p.1)
  have segDisjoint : (st.ownSegs V limit).Pairwise (fun u w => ∀ x ∈ u, x ∉ w) := by
    unfold OwnerLog.ownSegs
    rw [List.pairwise_map]
    refine (startsOf_distinct ok.nodup).imp ?_
    intro p q ne x hx hq
    have a := (List.mem_filter.mp (List.mem_of_mem_take hx)).2
    have b := (List.mem_filter.mp (List.mem_of_mem_take hq)).2
    simp at a b
    exact ne (a.1.symm.trans b.1)
  have fold := foldOld_take limit pos (st.ownSegs V limit) [] List.Pairwise.nil segSorted
    (fun _ _ _ _ h => by simp at h) segDisjoint
  rw [List.take_nil] at fold
  rw [fold]
  have inSegs : ∀ p ∈ st.starts V, ∀ y ∈ (st.own V p.1).take limit,
      y ∈ (st.ownSegs V limit).flatten.foldl FirstLimit.rankStep [] := fun p mem y hy =>
    (FirstLimit.ranking_mem y _).mpr (List.mem_flatten.mpr ⟨_, List.mem_map.mpr ⟨p, mem, rfl⟩, hy⟩)
  apply take_dominated
  · exact FirstLimit.ranking_sorted _
  · exact List.Pairwise.sublist (List.filter_sublist ..) ok.sorted
  · intro y hy
    obtain ⟨seg, segMem, ySeg⟩ := List.mem_flatten.mp ((FirstLimit.ranking_mem y _).mp hy)
    obtain ⟨p, _, e⟩ := List.mem_map.mp segMem
    rw [← e] at ySeg
    have yo := List.mem_filter.mp (List.mem_of_mem_take ySeg)
    have yo2 : st.source y = p.1 ∧ st.eligible V y = true := by simpa using yo.2
    have fy := eligible_above ok hf yo.1 yo2.2
    have yp := ok.positive y yo.1
    refine List.mem_filter.mpr ⟨yo.1, ?_⟩
    show (decide (f - 1 < y) && st.eligible V y) = true
    rw [yo2.2, Bool.and_true]
    exact decide_eq_true (by omega)
  · intro x hx notA
    obtain ⟨hxp, hxf⟩ := List.mem_filter.mp hx
    have el : st.eligible V x = true := by
      have := hxf
      simp at this
      exact this.2
    obtain ⟨s, mem, _⟩ := eligible_has_start ok hxp el
    have inOwn : x ∈ st.own V (st.source x) := List.mem_filter.mpr ⟨hxp, by simp [el]⟩
    have notTake : x ∉ (st.own V (st.source x)).take limit := fun h => notA (inSegs _ mem x h)
    have inDrop : x ∈ (st.own V (st.source x)).drop limit := by
      have whole : x ∈ (st.own V (st.source x)).take limit ++ (st.own V (st.source x)).drop limit := by
        rw [List.take_append_drop]
        exact inOwn
      rcases List.mem_append.mp whole with h | h
      · exact absurd h notTake
      · exact h
    have parts : ((st.own V (st.source x)).take limit ++ (st.own V (st.source x)).drop limit).Pairwise (· < ·) := by
      rw [List.take_append_drop]
      exact sortedOwn _
    have below : ∀ y ∈ (st.own V (st.source x)).take limit, y < x :=
      fun y hy => (List.pairwise_append.mp parts).2.2 y hy x inDrop
    have len := take_length_of_mem_drop limit (st.own V (st.source x)) inDrop
    have sub := sublist_of_sorted (List.Pairwise.sublist (List.take_sublist ..) (sortedOwn (st.source x)))
      (FirstLimit.ranking_sorted (st.ownSegs V limit).flatten) (fun y hy => inSegs _ mem y hy)
    have cnt := sublist_count sub below
    rw [len] at cnt
    exact cnt

/-- `translate_vector` returns the page and plain cursor of filtering the
owner stream after the minimum first-undelivered position. -/
theorem translate_exact {st : OwnerLog σ} (ok : st.Ok) (V : σ → Nat) (limit high : Nat) {f : Nat}
    (hf : minOf ((st.starts V).map Prod.snd) = some f) :
    st.translate V limit high = ((st.reference V f).take limit, f - 1) := by
  unfold OwnerLog.translate OwnerLog.translateWith
  split
  · rename_i heq
    rw [hf] at heq
    cases heq
  · rename_i f' heq
    rw [hf] at heq
    have e := Option.some.inj heq
    subst e
    by_cases z : limit = 0
    · rw [if_pos z]
      subst z
      rfl
    · rw [if_neg z, translate_page ok V hf (Nat.pos_of_ne_zero z)]

/-- With no source to seek, nothing is eligible and the page is empty at the high. -/
theorem translate_none {st : OwnerLog σ} (ok : st.Ok) (V : σ → Nat) (limit high : Nat)
    (hf : minOf ((st.starts V).map Prod.snd) = none) :
    st.translate V limit high = ([], high) ∧ ∀ x ∈ st.positions, st.eligible V x = false := by
  refine ⟨?_, fun x hx => ?_⟩
  · unfold OwnerLog.translate OwnerLog.translateWith
    split
    · rfl
    · rename_i f' heq
      rw [hf] at heq
      cases heq
  · cases el : st.eligible V x with
    | false => rfl
    | true =>
      obtain ⟨s, mem, _⟩ := eligible_has_start ok hx el
      have m : s ∈ (st.starts V).map Prod.snd := List.mem_map.mpr ⟨_, mem, rfl⟩
      rw [minOf_none hf] at m
      simp at m

theorem take_ne_nil {l : List Nat} {x n : Nat} (hx : x ∈ l) (pos : 0 < n) : l.take n ≠ [] := by
  cases l with
  | nil => simp at hx
  | cons y ys =>
    cases n with
    | zero => exact absurd pos (Nat.lt_irrefl 0)
    | succ k => simp

/-- No undelivered position at or below the returned cursor is left off the page. -/
theorem translated_never_skips {st : OwnerLog σ} (ok : st.Ok) (V : σ → Nat) {limit : Nat} (high : Nat)
    (pos : 0 < limit) {x : Nat} (hx : x ∈ st.positions) (el : st.eligible V x = true)
    (reached : x ≤ nextSeq (st.translate V limit high).1 limit (st.translate V limit high).2 high) :
    x ∈ (st.translate V limit high).1 := by
  cases hf : minOf ((st.starts V).map Prod.snd) with
  | none =>
    have := (translate_none ok V limit high hf).2 x hx
    rw [el] at this
    cases this
  | some f =>
    have ex := translate_exact ok V limit high hf
    rw [ex] at reached
    rw [ex]
    have reached' : x ≤ nextSeq ((st.reference V f).take limit) limit (f - 1) high := reached
    show x ∈ (st.reference V f).take limit
    have fy := eligible_above ok hf hx el
    have yp := ok.positive x hx
    have xB : x ∈ st.reference V f := by
      refine List.mem_filter.mpr ⟨hx, ?_⟩
      show (decide (f - 1 < x) && st.eligible V x) = true
      rw [el, Bool.and_true]
      exact decide_eq_true (by omega)
    cases hz : FirstLimit.lastOf ((st.reference V f).take limit) with
    | none =>
      have empty : (st.reference V f).take limit = [] := by
        cases e : (st.reference V f).take limit with
        | nil => rfl
        | cons y ys =>
          obtain ⟨z, hz'⟩ := FirstLimit.lastOf_some (y :: ys) (by simp)
          rw [← e, hz] at hz'
          cases hz'
      exact absurd empty (take_ne_nil xB pos)
    | some z =>
      have r : x ≤ z := by
        have e : nextSeq ((st.reference V f).take limit) limit (f - 1) high = z := by
          simp [nextSeq, hz]
        rw [e] at reached'
        exact reached'
      have zIn : z ∈ (st.reference V f).take limit := by
        rw [FirstLimit.lastOf_split _ z hz]
        exact List.mem_append.mpr (Or.inr (List.mem_singleton.mpr rfl))
      have whole : x ∈ (st.reference V f).take limit ++ (st.reference V f).drop limit := by
        rw [List.take_append_drop]
        exact xB
      rcases List.mem_append.mp whole with h | h
      · exact h
      · have parts : ((st.reference V f).take limit ++ (st.reference V f).drop limit).Pairwise (· < ·) := by
          rw [List.take_append_drop]
          exact List.Pairwise.sublist (List.filter_sublist ..) ok.sorted
        have := (List.pairwise_append.mp parts).2.2 z zIn x h
        exact absurd r (by omega)

end Translate

/-! ## Controls -/

section Controls

def xOld : Source := ⟨1, 0⟩
def xNew : Source := ⟨1, 1⟩

/-- `xOld` holds one entry at owner position 1; `xNew` is registered empty. -/
def owner1 : Owner :=
  { high := 1, regs := [xOld, xNew], srcHigh := fun s => if s = xOld then 1 else 0,
    floor := fun _ => 0, through := fun _ => 0, sealed := fun _ => false, pending := 0,
    entries := [⟨1, ⟨xOld, 1, 7⟩⟩], notes := [⟨1, xOld, 1⟩] }

/-- `ingest` accepting any later sequence. -/
def ingestGap (valid : Advance → Bool) (o : Owner) (a : Advance) : Reply × Owner :=
  if a.source ∈ o.regs ∧ lookup a.source a.srcSeq o.entries = none ∧ o.srcHigh a.source < a.srcSeq ∧
      valid a = true then (.ok (o.high + 1), accept o a)
  else ingest valid o a

/-- A gap: `xOld`'s third observation is accepted without its second. -/
theorem gap_control :
    (ingest (fun _ => true) owner1 ⟨xOld, 3, 0⟩).1 = .busy ∧
      (ingestGap (fun _ => true) owner1 ⟨xOld, 3, 0⟩).1 = .ok 2 := by
  decide

/-- Source state keyed by keeper: a new incarnation inherits the old high. -/
def ingestByKeeper (valid : Advance → Bool) (o : Owner) (a : Advance) : Reply × Owner :=
  ingest valid { o with srcHigh := fun s => o.srcHigh ⟨s.keeper, 0⟩ } a

/-- Combining incarnations accepts `xNew`'s second observation without its first. -/
theorem incarnation_control :
    (ingest (fun _ => true) owner1 ⟨xNew, 2, 0⟩).1 = .busy ∧
      (ingest (fun _ => true) owner1 ⟨xNew, 1, 0⟩).1 = .ok 2 ∧
      (ingestByKeeper (fun _ => true) owner1 ⟨xNew, 2, 0⟩).1 = .ok 2 := by
  decide

/-- A retry renumbered at the tail. -/
def ingestRenumber (valid : Advance → Bool) (o : Owner) (a : Advance) : Reply × Owner :=
  if (lookup a.source a.srcSeq o.entries).isSome then (.ok (o.high + 1), o) else ingest valid o a

theorem renumber_control :
    (ingest (fun _ => true) owner1 ⟨xOld, 1, 7⟩).1 = .ok 1 ∧
      (ingestRenumber (fun _ => true) owner1 ⟨xOld, 1, 7⟩).1 = .ok 2 := by
  decide

/-- A backfilling source: the gate is closed, so a page that ignores it would
serve across the unfinished backfill. -/
theorem backfill_control :
    Inv (beginBackfill Owner.empty xOld 1 3).2 ∧ ready (beginBackfill Owner.empty xOld 1 3).2 xOld = false ∧
      pageGate (beginBackfill Owner.empty xOld 1 3).2 = false :=
  ⟨backfill_inv empty_inv xOld 1 3, by decide, by decide⟩

def maxTime : Option Int → Option Int → Option Int
  | some a, some b => some (if a ≤ b then b else a)
  | _, _ => none

def completeMax : List (Option Int) → Option Int
  | [] => none
  | [w] => w
  | w :: v :: vs => maxTime w (completeMax (v :: vs))

/-- The maximum claims completeness through 5 while one source only promised 1. -/
theorem max_complete_control : complete [some 1, some 5] = some 1 ∧ completeMax [some 1, some 5] = some 5 := by
  decide

def notes2 : List (Note Nat) := [⟨2, 1, 4⟩, ⟨1, 1, 3⟩]

def chain2 : List (Link Nat) :=
  [⟨2, some 1, fun s => if s = 1 then some 4 else none⟩, ⟨1, some 0, fun s => if s = 1 then some 3 else none⟩,
    ⟨0, none, fun _ => none⟩]

/-- At cursor 1 the greatest checkpoint at or below decodes to 3; the one
above it claims position 4 was delivered. -/
theorem above_cursor_control :
    (vectorAt chain2 1).map (fun v => v 1) = some (some 3) ∧ upTo notes2 1 1 = some 3 ∧
      (decode chain2).map (fun v => v 1) = some (some 4) := by
  decide

def notes3 : List (Note Nat) := [⟨2, 2, 5⟩, ⟨1, 1, 3⟩]

/-- A delta that omits changed source 2 reconstructs no position for it. -/
theorem delta_drop_control :
    upTo notes3 2 2 = some 5 ∧
      (decode ([⟨2, some 0, fun s => if s = 1 then some 3 else none⟩, ⟨0, none, fun _ => none⟩] :
        List (Link Nat))).map (fun v => v 2) = some (none : Option Nat) := by
  decide

/-- Selecting full-vector marks by `high > floor` alone drops a source at its
gap position (`floor = high = retired = 3`) although its prefix is 3. -/
theorem full_vector_control :
    (decide (3 < 3) || (decide (3 ≠ 0) && decide (3 ≤ 3))) = true ∧ decide (3 < 3) = false := by
  decide

def maxOf : List Nat → Option Nat
  | [] => none
  | x :: xs => some ((maxOf xs).elim x (fun m => if m ≤ x then x else m))

/-- Source 0 is undelivered from position 1, source 1 from position 2. -/
def logA : OwnerLog Nat :=
  { positions := [1, 2], source := fun x => if x = 1 then 0 else 1, srcSeq := fun _ => 1,
    inside := fun _ => true, sources := [0, 1] }

/-- Seeking from the greatest first-undelivered position skips position 1. -/
theorem greatest_seek_control :
    logA.translate (fun _ => 0) 2 2 = ([1, 2], 0) ∧
      logA.translateWith maxOf (fun _ => 0) 2 2 = ([2], 1) := by
  decide

/-- Position 1 is outside the interval; 2 is source 1's delivered entry. -/
def logB : OwnerLog Nat :=
  { positions := [1, 2, 3, 4], source := fun x => if x = 2 then 1 else 0,
    srcSeq := fun x => if x = 1 then 1 else if x = 2 then 1 else if x = 3 then 2 else 3,
    inside := fun x => decide (x ≠ 1), sources := [0, 1] }

def deliveredB : Nat → Nat := fun i => if i = 1 then 1 else 0

/-- A cursor taken from the unfiltered page after `first - 1` (position 2)
is not the plain cursor of the translated page (position 3). -/
theorem unfiltered_cursor_control :
    logB.translate deliveredB 1 4 = ([3], 0) ∧ nextSeq [3] 1 0 4 = 3 ∧
      nextSeq ((logB.positions.filter (fun x => decide (0 < x) && logB.inside x)).take 1) 1 0 4 = 2 := by
  decide

end Controls

end Logkeeper.Feed.OwnerIndex
