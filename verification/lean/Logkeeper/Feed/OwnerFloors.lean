namespace Logkeeper.Feed.OwnerFloors

/-! POOLFEED-OWNER-FLOORS: indexed owner and source retention.

A projection of `OwnerStream::{ingest,mark,begin_backfill,watermark,read_page,
translate,translate_vector,floor,expired,prune,discard}` in
`keeper/src/advances/owner.rs`, of `OwnerRetention::{record,expire,
note_floor,reclaim}` in `keeper/src/advances/owner/retention.rs`, and of
`OwnerJournal::{page,prune}` in `keeper/src/store/owner.rs`.

One owner stream: its high water `high`, its retirement watermark
`retired` (`retired_floor`), and per source incarnation its high water,
retirement watermark, backfill floor and through, and whether it holds a
watermark. Retained entries carry their owner position, source, source
sequence and feed key; `lost` is a ghost record of every discarded entry.
`ownerFloor k` is the floor `RangeIndex::set_floor` holds for key `k` in the
owner index, `srcFloor a k` the one in source `a`'s index: the source index
holds owner positions but its floors are source sequences
(`source.index.set_floor(&key, advance.src_seq)`), and only the floors are
read from it here. `OwnerRetention`'s `ShardFloor { owner, sources }` is
written by the same `discard` loop with the same values as those two index
floors (`note_floor` next to the two `set_floor` calls, and
`read_image(Shard)` restores both from one record), so the projection keeps
one copy. Keys are drawn from a finite universe `K` (a `FeedKey` is at most
64 bytes); an interval is a predicate on keys. `RangeIndex::floor` is the
greatest key floor inside the interval (`keyMax`), exact by AUDIT3-S1
(`Logkeeper.Feed.RangeIndex`).

Steps. `ingest` and `mark` number `high + 1` and the source's `high + 1`.
`discard` removes the least retained position of its key: each per-key
retention queue is ascending (`record` pushes `high + 1`, `restore_entry`
refuses a non-increasing position), and both `record`'s byte loop and
`expire` pop its front. It sets the key's owner floor to that position and
the source's floor at the key to its source sequence. `reclaim` is the
`retired` branch of `expire`: only for a key with no retained entry and a
due deadline (`aged`, the same deadline arithmetic as AUDIT4-B6 and
POOLFEED-OWNER-OUTBOX), it folds the key's floors into the stream and source
retirement watermarks and only then resets them to 0. `backfill` is the gap
branch of `begin_backfill`; `register` a fresh source with floor 0;
`watermark` the accepted branch of `OwnerStream::watermark`. The initial
state is all zero; nothing but `backfill` changes an unregistered source's
backfill floor or high water.

Reads. `readLocal` is the local branch of `read_page`; its entries are the
first `limit` retained entries of the interval after the cursor in owner
order (`entries` stays ascending: `ingest` appends `high + 1` and `discard`
only removes; the `limit` least is `RangeIndex::first`, AUDIT3-S1-first-limit).
`translate` is `translate_vector` on an already decoded vector (checkpoint
selection and decoding are POOLFEED-OWNER-INDEX). Its loop returns Busy at
the first source below its backfill floor without a watermark and reports
expiry only after the loop, so Busy wins over expiry for every source. Each
source seeks from the owner position of its first retained successor
(`positions.range((Excluded(delivered), Unbounded))`), the least such
position starts the merge, and each source then reads its own index from
its seek position (`max(first, seq) - 1`, and `seq ≥ first`). `nextOf` is
the shared cursor rule of `read_page`.

Proved here:
* `discard_outside`, `discard_inside`: a live key raises the owner floor and
  the affected source's floor inside every interval holding the key, and no
  floor of an interval without it.
* `reclaim_contributes`, `Step.watermarks_monotone`, `Step.floor_monotone`,
  `Inv.covered`: an empty aged key folds its discarded positions into
  monotone watermarks before losing its floors; no step lowers an interval
  floor; every discarded entry stays covered.
* `local_empty_moves`, `translate_empty_moves`: a positive-limit empty page
  moves the cursor to the high water.
* `Step.high_monotone`, `Steps.never_restart`, `reclaim_keeps_sequences`,
  `ingest_fresh`: removing an empty key never restarts either sequence, and
  a later observation numbers above every assigned position, source
  sequence, floor and watermark.
* `seek_exact`, `translate_outside_expiry`, `translate_page_exact`: a lost
  observation outside the interval does not expire the translation, and
  the seek from the first retained successor serves exactly the retained
  entries above the vector.
* `local_expires`, `local_page_exact`, `translate_missing`: a missing
  eligible observation expires the cursor locally and in translation.
* `translate_busy`, `backfill_unready`, `unready_busy`: a cursor below a
  backfill floor of a source without a watermark is Busy, and a stream with
  an unfinished backfill answers Busy.

Scope edges. The reopen half of "removing or reopening an empty shard"
rests on POOLFEED-OWNER-COMPACT (`Feed/OwnerCompact.lean`): an image and its
replayed tail restore the high waters, exact live floors and retirement
watermarks, so the restored state is this one and every theorem continues
from it; a reclaimed key writes no shard record because its floors are 0.
`OwnerJournal::prune` persists `Record::Prune { now_us, keys }` after the
in-memory turn and replay re-runs the same deterministic `prune`; its
durability order is POOLFEED-OWNER-WAL's. Checkpoint expiry inside `prune`
is POOLFEED-OWNER-RETAIN. `page` reads `pending_backfills ≠ 0` as "some
registered source is not ready" (`ready`); the counter's agreement is
LKVIEW-READY's. Once a source holds a watermark (it is ready), a cursor
below its backfill floor expires instead of Busy: that is the explicit owner
floor of `a_lost_source_prefix_leaves_an_explicit_owner_floor_after_backfill`. -/

structure Entry where
  seq : Nat
  src : Nat
  sseq : Nat
  key : Nat
  deriving DecidableEq, Repr

structure Owner where
  high : Nat
  retired : Nat
  srcs : List Nat
  srcHigh : Nat → Nat
  srcRetired : Nat → Nat
  backfill : Nat → Nat
  through : Nat → Nat
  marked : Nat → Bool
  ownerFloor : Nat → Nat
  srcFloor : Nat → Nat → Nat
  entries : List Entry
  lost : List Entry

def upd (f : Nat → Nat) (k v : Nat) : Nat → Nat := fun j => if j = k then v else f j

theorem upd_apply (f : Nat → Nat) (k v j : Nat) : upd f k v j = if j = k then v else f j := rfl

theorem upd_self (f : Nat → Nat) (k v : Nat) : upd f k v k = v := by
  simp [upd]

theorem upd_ne {f : Nat → Nat} {k j : Nat} (v : Nat) (h : j ≠ k) : upd f k v j = f j := by
  simp [upd, h]

theorem upd_ge {f : Nat → Nat} {k v : Nat} (h : f k ≤ v) (a : Nat) : f a ≤ upd f k v a := by
  by_cases e : a = k
  · have u : upd f k v a = v := by rw [upd_apply, if_pos e]
    rw [u, e]
    exact h
  · exact Nat.le_of_eq (upd_ne v e).symm

theorem upd_succ_ge (f : Nat → Nat) (k a : Nat) : f a ≤ upd f k (f k + 1) a :=
  upd_ge (Nat.le_succ (f k)) a

theorem upd_le {f : Nat → Nat} {k v c : Nat} (hf : ∀ a, f a ≤ c) (hv : v ≤ c) (a : Nat) : upd f k v a ≤ c := by
  by_cases e : a = k
  · rw [e, upd_self]
    exact hv
  · rw [upd_ne _ e]
    exact hf a

/-! ## Steps -/

def ingestF (s : Owner) (src key : Nat) : Owner :=
  { s with high := s.high + 1, srcHigh := upd s.srcHigh src (s.srcHigh src + 1),
           entries := s.entries ++ [⟨s.high + 1, src, s.srcHigh src + 1, key⟩] }

def markF (s : Owner) (src : Nat) : Owner :=
  { s with high := s.high + 1, srcHigh := upd s.srcHigh src (s.srcHigh src + 1) }

def discardF (s : Owner) (e : Entry) : Owner :=
  { s with entries := s.entries.filter (fun x => decide (x.seq ≠ e.seq)), lost := e :: s.lost,
           ownerFloor := upd s.ownerFloor e.key e.seq,
           srcFloor := fun a => if a = e.src then upd (s.srcFloor a) e.key e.sseq else s.srcFloor a }

def reclaimF (s : Owner) (k : Nat) : Owner :=
  { s with retired := max s.retired (s.ownerFloor k),
           srcRetired := fun a => max (s.srcRetired a) (s.srcFloor a k),
           ownerFloor := upd s.ownerFloor k 0,
           srcFloor := fun a => upd (s.srcFloor a) k 0 }

def registerF (s : Owner) (src t : Nat) : Owner :=
  { s with srcs := s.srcs ++ [src], through := upd s.through src t,
           marked := fun a => if a = src then false else s.marked a }

def backfillF (s : Owner) (src f t : Nat) : Owner :=
  { s with high := s.high + 1, retired := s.high + 1,
           srcs := if src ∈ s.srcs then s.srcs else s.srcs ++ [src],
           srcHigh := upd s.srcHigh src f,
           srcRetired := upd s.srcRetired src (max (s.srcRetired src) f),
           backfill := upd s.backfill src f, through := upd s.through src t,
           marked := fun a => if a = src then false else s.marked a }

def watermarkF (s : Owner) (src : Nat) : Owner :=
  { s with marked := fun a => if a = src then true else s.marked a }

inductive Step (K : List Nat) (aged : Nat → Prop) : Owner → Owner → Prop
  | ingest (s : Owner) (src key : Nat) (reg : src ∈ s.srcs) (hk : key ∈ K) :
      Step K aged s (ingestF s src key)
  | mark (s : Owner) (src : Nat) (reg : src ∈ s.srcs) : Step K aged s (markF s src)
  | discard (s : Owner) (e : Entry) (he : e ∈ s.entries)
      (least : ∀ e' ∈ s.entries, e'.key = e.key → e.seq ≤ e'.seq) : Step K aged s (discardF s e)
  | reclaim (s : Owner) (k : Nat) (empty : ∀ e ∈ s.entries, e.key ≠ k) (due : aged k) :
      Step K aged s (reclaimF s k)
  | register (s : Owner) (src t : Nat) (fresh : src ∉ s.srcs) : Step K aged s (registerF s src t)
  | backfill (s : Owner) (src f t : Nat) (gap : s.srcHigh src < f) (le : f ≤ t) :
      Step K aged s (backfillF s src f t)
  | watermark (s : Owner) (src : Nat) (ready : s.through src ≤ s.srcHigh src) :
      Step K aged s (watermarkF s src)

inductive Steps (K : List Nat) (aged : Nat → Prop) : Owner → Owner → Prop
  | refl (s : Owner) : Steps K aged s s
  | tail {a b c : Owner} : Steps K aged a b → Step K aged b c → Steps K aged a c

def initial : Owner :=
  { high := 0, retired := 0, srcs := [], srcHigh := fun _ => 0, srcRetired := fun _ => 0,
    backfill := fun _ => 0, through := fun _ => 0, marked := fun _ => false,
    ownerFloor := fun _ => 0, srcFloor := fun _ _ => 0, entries := [], lost := [] }

/-! ## Invariant -/

def allOf (s : Owner) : List Entry := s.entries ++ s.lost

structure Inv (K : List Nat) (s : Owner) : Prop where
  bound : ∀ e ∈ allOf s, 0 < e.seq ∧ e.seq ≤ s.high ∧ e.sseq ≤ s.srcHigh e.src ∧ e.src ∈ s.srcs ∧ e.key ∈ K
  unique : ∀ e ∈ allOf s, ∀ e' ∈ allOf s, e.seq = e'.seq → e = e'
  ordered : ∀ e ∈ allOf s, ∀ e' ∈ allOf s, e.src = e'.src → e.seq < e'.seq → e.sseq < e'.sseq
  above : ∀ e ∈ s.entries, s.ownerFloor e.key < e.seq ∧ s.srcFloor e.src e.key < e.sseq
  covered : ∀ l ∈ s.lost, (l.seq ≤ s.ownerFloor l.key ∧ l.sseq ≤ s.srcFloor l.src l.key) ∨
    (l.seq ≤ s.retired ∧ l.sseq ≤ s.srcRetired l.src)
  floor_le : ∀ k, s.ownerFloor k ≤ s.high
  srcFloor_le : ∀ a k, s.srcFloor a k ≤ s.srcHigh a
  retired_le : s.retired ≤ s.high
  srcRetired_le : ∀ a, s.srcRetired a ≤ s.srcHigh a
  backfill_le : ∀ a, s.backfill a ≤ s.srcHigh a

theorem initial_inv (K : List Nat) : Inv K initial := by
  refine ⟨fun x hx => ?_, fun x hx _ _ _ => ?_, fun x hx _ _ _ _ => ?_, fun x hx => ?_, fun x hx => ?_,
    fun _ => Nat.le_refl _, fun _ _ => Nat.le_refl _, Nat.le_refl _, fun _ => Nat.le_refl _,
    fun _ => Nat.le_refl _⟩
  · change x ∈ ([] : List Entry) at hx
    cases hx
  · change x ∈ ([] : List Entry) at hx
    cases hx
  · change x ∈ ([] : List Entry) at hx
    cases hx
  · change x ∈ ([] : List Entry) at hx
    cases hx
  · change x ∈ ([] : List Entry) at hx
    cases hx

theorem mem_all_entries {s : Owner} {e : Entry} (h : e ∈ s.entries) : e ∈ allOf s :=
  List.mem_append_left _ h

theorem mem_all_ingest {s : Owner} {src key : Nat} {x : Entry} (h : x ∈ allOf (ingestF s src key)) :
    x ∈ allOf s ∨ x = ⟨s.high + 1, src, s.srcHigh src + 1, key⟩ := by
  have h' : x ∈ (s.entries ++ [(⟨s.high + 1, src, s.srcHigh src + 1, key⟩ : Entry)]) ++ s.lost := h
  rcases List.mem_append.mp h' with h1 | h1
  · rcases List.mem_append.mp h1 with h2 | h2
    · exact Or.inl (List.mem_append_left _ h2)
    · exact Or.inr (List.mem_singleton.mp h2)
  · exact Or.inl (List.mem_append_right _ h1)

theorem mem_all_discard {s : Owner} {e x : Entry} (he : e ∈ s.entries) (h : x ∈ allOf (discardF s e)) :
    x ∈ allOf s := by
  have h' : x ∈ s.entries.filter (fun y => decide (y.seq ≠ e.seq)) ++ e :: s.lost := h
  rcases List.mem_append.mp h' with h1 | h1
  · exact List.mem_append_left _ (List.mem_filter.mp h1).1
  · rcases List.mem_cons.mp h1 with h2 | h2
    · rw [h2]
      exact List.mem_append_left _ he
    · exact List.mem_append_right _ h2

theorem Inv.ingest {K : List Nat} {s : Owner} {src key : Nat} (h : Inv K s) (reg : src ∈ s.srcs) (hk : key ∈ K) :
    Inv K (ingestF s src key) := by
  have grow : ∀ a, s.srcHigh a ≤ (ingestF s src key).srcHigh a := fun a => upd_succ_ge s.srcHigh src a
  have top : (ingestF s src key).srcHigh src = s.srcHigh src + 1 := upd_self _ _ _
  refine ⟨fun x hx => ?_, fun x hx y hy e => ?_, fun x hx y hy e lt => ?_, fun x hx => ?_, h.covered,
    fun k => Nat.le_succ_of_le (h.floor_le k), fun a k => Nat.le_trans (h.srcFloor_le a k) (grow a),
    Nat.le_succ_of_le h.retired_le, fun a => Nat.le_trans (h.srcRetired_le a) (grow a),
    fun a => Nat.le_trans (h.backfill_le a) (grow a)⟩
  · rcases mem_all_ingest hx with old | new
    · obtain ⟨p, q, r, u, v⟩ := h.bound x old
      exact ⟨p, Nat.le_succ_of_le q, Nat.le_trans r (grow x.src), u, v⟩
    · subst new
      exact ⟨Nat.succ_pos _, Nat.le_refl _, Nat.le_of_eq top.symm, reg, hk⟩
  · rcases mem_all_ingest hx with ox | nx <;> rcases mem_all_ingest hy with oy | ny
    · exact h.unique x ox y oy e
    · subst ny
      exact absurd e (Nat.ne_of_lt (Nat.lt_succ_of_le (h.bound x ox).2.1))
    · subst nx
      exact absurd e.symm (Nat.ne_of_lt (Nat.lt_succ_of_le (h.bound y oy).2.1))
    · subst nx
      subst ny
      rfl
  · rcases mem_all_ingest hx with ox | nx <;> rcases mem_all_ingest hy with oy | ny
    · exact h.ordered x ox y oy e lt
    · subst ny
      have r := (h.bound x ox).2.2.1
      have es : x.src = src := e
      rw [es] at r
      exact Nat.lt_succ_of_le r
    · subst nx
      exact absurd lt (Nat.not_lt.mpr (Nat.le_succ_of_le (h.bound y oy).2.1))
    · subst nx
      subst ny
      exact absurd lt (Nat.lt_irrefl _)
  · have hx' : x ∈ s.entries ++ [(⟨s.high + 1, src, s.srcHigh src + 1, key⟩ : Entry)] := hx
    rcases List.mem_append.mp hx' with old | new
    · exact h.above x old
    · have new' : x = ⟨s.high + 1, src, s.srcHigh src + 1, key⟩ := List.mem_singleton.mp new
      subst new'
      exact ⟨Nat.lt_succ_of_le (h.floor_le key), Nat.lt_succ_of_le (h.srcFloor_le src key)⟩

theorem Inv.mark {K : List Nat} {s : Owner} (h : Inv K s) (src : Nat) : Inv K (markF s src) := by
  have grow : ∀ a, s.srcHigh a ≤ (markF s src).srcHigh a := fun a => upd_succ_ge s.srcHigh src a
  refine ⟨fun x hx => ?_, h.unique, h.ordered, h.above, h.covered, fun k => Nat.le_succ_of_le (h.floor_le k),
    fun a k => Nat.le_trans (h.srcFloor_le a k) (grow a), Nat.le_succ_of_le h.retired_le,
    fun a => Nat.le_trans (h.srcRetired_le a) (grow a), fun a => Nat.le_trans (h.backfill_le a) (grow a)⟩
  obtain ⟨p, q, r, u, v⟩ := h.bound x hx
  exact ⟨p, Nat.le_succ_of_le q, Nat.le_trans r (grow x.src), u, v⟩

/-- A discard raises the owner floor and the source floor at its key and
lowers no floor: the discarded entry was above both. -/
theorem discard_grows {K : List Nat} {s : Owner} {e : Entry} (h : Inv K s) (he : e ∈ s.entries) :
    (∀ k, s.ownerFloor k ≤ (discardF s e).ownerFloor k) ∧
      (∀ a k, s.srcFloor a k ≤ (discardF s e).srcFloor a k) := by
  have ab := h.above e he
  refine ⟨fun k => ?_, fun a k => ?_⟩
  · show s.ownerFloor k ≤ upd s.ownerFloor e.key e.seq k
    exact upd_ge (Nat.le_of_lt ab.1) k
  · show s.srcFloor a k ≤ (if a = e.src then upd (s.srcFloor a) e.key e.sseq else s.srcFloor a) k
    by_cases ha : a = e.src
    · rw [if_pos ha]
      have hf : s.srcFloor a e.key ≤ e.sseq := by
        rw [ha]
        exact Nat.le_of_lt ab.2
      exact upd_ge hf k
    · exact Nat.le_of_eq (by rw [if_neg ha])

theorem Inv.discard {K : List Nat} {s : Owner} {e : Entry} (h : Inv K s) (he : e ∈ s.entries)
    (least : ∀ e' ∈ s.entries, e'.key = e.key → e.seq ≤ e'.seq) : Inv K (discardF s e) := by
  have sub : ∀ x, x ∈ allOf (discardF s e) → x ∈ allOf s := fun x hx => mem_all_discard he hx
  have g := discard_grows h he
  have eall : e ∈ allOf s := mem_all_entries he
  obtain ⟨_, eh, esh, _, _⟩ := h.bound e eall
  refine ⟨fun x hx => h.bound x (sub x hx), fun x hx y hy => h.unique x (sub x hx) y (sub y hy),
    fun x hx y hy => h.ordered x (sub x hx) y (sub y hy), fun x hx => ?_, fun l hl => ?_,
    fun k => upd_le h.floor_le eh k, fun a k => ?_, h.retired_le, h.srcRetired_le, h.backfill_le⟩
  · have hx' : x ∈ s.entries.filter (fun y => decide (y.seq ≠ e.seq)) := hx
    obtain ⟨xin, xne⟩ := List.mem_filter.mp hx'
    have ne : x.seq ≠ e.seq := by simpa using xne
    have ab := h.above x xin
    constructor
    · show upd s.ownerFloor e.key e.seq x.key < x.seq
      by_cases hk : x.key = e.key
      · rw [hk, upd_self]
        exact Nat.lt_of_le_of_ne (least x xin hk) (Ne.symm ne)
      · rw [upd_ne _ hk]
        exact ab.1
    · show (if x.src = e.src then upd (s.srcFloor x.src) e.key e.sseq else s.srcFloor x.src) x.key < x.sseq
      by_cases hs : x.src = e.src
      · rw [if_pos hs]
        by_cases hk : x.key = e.key
        · rw [hk, upd_self]
          have lt : e.seq < x.seq := Nat.lt_of_le_of_ne (least x xin hk) (Ne.symm ne)
          exact h.ordered e eall x (mem_all_entries xin) hs.symm lt
        · rw [upd_ne _ hk]
          exact ab.2
      · rw [if_neg hs]
        exact ab.2
  · have hl' : l ∈ e :: s.lost := hl
    rcases List.mem_cons.mp hl' with le | old
    · rw [le]
      left
      constructor
      · show e.seq ≤ upd s.ownerFloor e.key e.seq e.key
        exact Nat.le_of_eq (upd_self _ _ _).symm
      · show e.sseq ≤ (if e.src = e.src then upd (s.srcFloor e.src) e.key e.sseq else s.srcFloor e.src) e.key
        rw [if_pos rfl]
        exact Nat.le_of_eq (upd_self _ _ _).symm
    · rcases h.covered l old with ⟨f1, f2⟩ | r
      · left
        exact ⟨Nat.le_trans f1 (g.1 l.key), Nat.le_trans f2 (g.2 l.src l.key)⟩
      · right
        exact r
  · show (if a = e.src then upd (s.srcFloor a) e.key e.sseq else s.srcFloor a) k ≤ s.srcHigh a
    by_cases ha : a = e.src
    · rw [if_pos ha]
      have hv : e.sseq ≤ s.srcHigh a := by
        rw [ha]
        exact esh
      exact upd_le (h.srcFloor_le a) hv k
    · rw [if_neg ha]
      exact h.srcFloor_le a k

theorem Inv.reclaim {K : List Nat} {s : Owner} {k : Nat} (h : Inv K s) (empty : ∀ e ∈ s.entries, e.key ≠ k) :
    Inv K (reclaimF s k) := by
  refine ⟨h.bound, h.unique, h.ordered, fun x hx => ?_, fun l hl => ?_,
    fun j => upd_le h.floor_le (Nat.zero_le _) j, fun a j => upd_le (h.srcFloor_le a) (Nat.zero_le _) j,
    Nat.max_le.mpr ⟨h.retired_le, h.floor_le k⟩,
    fun a => Nat.max_le.mpr ⟨h.srcRetired_le a, h.srcFloor_le a k⟩, h.backfill_le⟩
  · have ne := empty x hx
    have ab := h.above x hx
    constructor
    · show upd s.ownerFloor k 0 x.key < x.seq
      rw [upd_ne _ ne]
      exact ab.1
    · show upd (s.srcFloor x.src) k 0 x.key < x.sseq
      rw [upd_ne _ ne]
      exact ab.2
  · rcases h.covered l hl with ⟨f1, f2⟩ | ⟨r1, r2⟩
    · by_cases hk : l.key = k
      · right
        constructor
        · show l.seq ≤ max s.retired (s.ownerFloor k)
          rw [← hk]
          exact Nat.le_trans f1 (Nat.le_max_right _ _)
        · show l.sseq ≤ max (s.srcRetired l.src) (s.srcFloor l.src k)
          rw [← hk]
          exact Nat.le_trans f2 (Nat.le_max_right _ _)
      · left
        constructor
        · show l.seq ≤ upd s.ownerFloor k 0 l.key
          rw [upd_ne _ hk]
          exact f1
        · show l.sseq ≤ upd (s.srcFloor l.src) k 0 l.key
          rw [upd_ne _ hk]
          exact f2
    · right
      exact ⟨Nat.le_trans r1 (Nat.le_max_left _ _), Nat.le_trans r2 (Nat.le_max_left _ _)⟩

theorem Inv.register {K : List Nat} {s : Owner} (h : Inv K s) (src t : Nat) : Inv K (registerF s src t) := by
  refine ⟨fun x hx => ?_, h.unique, h.ordered, h.above, h.covered, h.floor_le, h.srcFloor_le, h.retired_le,
    h.srcRetired_le, h.backfill_le⟩
  obtain ⟨p, q, r, u, v⟩ := h.bound x hx
  exact ⟨p, q, r, List.mem_append_left _ u, v⟩

theorem srcs_backfill {s : Owner} {src f t a : Nat} (ha : a ∈ s.srcs) : a ∈ (backfillF s src f t).srcs := by
  show a ∈ (if src ∈ s.srcs then s.srcs else s.srcs ++ [src])
  by_cases hm : src ∈ s.srcs
  · rw [if_pos hm]
    exact ha
  · rw [if_neg hm]
    exact List.mem_append_left _ ha

theorem src_mem_backfill (s : Owner) (src f t : Nat) : src ∈ (backfillF s src f t).srcs := by
  show src ∈ (if src ∈ s.srcs then s.srcs else s.srcs ++ [src])
  by_cases hm : src ∈ s.srcs
  · rw [if_pos hm]
    exact hm
  · rw [if_neg hm]
    exact List.mem_append_right _ (List.mem_singleton.mpr rfl)

theorem Inv.backfill {K : List Nat} {s : Owner} {src f t : Nat} (h : Inv K s) (gap : s.srcHigh src < f) :
    Inv K (backfillF s src f t) := by
  have grow : ∀ a, s.srcHigh a ≤ (backfillF s src f t).srcHigh a :=
    fun a => upd_ge (f := s.srcHigh) (k := src) (Nat.le_of_lt gap) a
  refine ⟨fun x hx => ?_, h.unique, h.ordered, h.above, fun l hl => ?_, fun k => Nat.le_succ_of_le (h.floor_le k),
    fun a k => Nat.le_trans (h.srcFloor_le a k) (grow a), Nat.le_refl _, fun a => ?_, fun a => ?_⟩
  · obtain ⟨p, q, r, u, v⟩ := h.bound x hx
    exact ⟨p, Nat.le_succ_of_le q, Nat.le_trans r (grow x.src), srcs_backfill u, v⟩
  · rcases h.covered l hl with fl | ⟨r1, r2⟩
    · exact Or.inl fl
    · exact Or.inr ⟨Nat.le_trans r1 (Nat.le_succ_of_le h.retired_le),
        Nat.le_trans r2 (upd_ge (f := s.srcRetired) (k := src) (Nat.le_max_left _ _) l.src)⟩
  · show upd s.srcRetired src (max (s.srcRetired src) f) a ≤ upd s.srcHigh src f a
    by_cases e : a = src
    · rw [e, upd_self, upd_self]
      exact Nat.max_le.mpr ⟨Nat.le_of_lt (Nat.lt_of_le_of_lt (h.srcRetired_le src) gap), Nat.le_refl _⟩
    · rw [upd_ne _ e, upd_ne _ e]
      exact h.srcRetired_le a
  · show upd s.backfill src f a ≤ upd s.srcHigh src f a
    by_cases e : a = src
    · exact Nat.le_of_eq (by rw [e, upd_self, upd_self])
    · rw [upd_ne _ e, upd_ne _ e]
      exact h.backfill_le a

theorem Inv.watermark {K : List Nat} {s : Owner} (h : Inv K s) (src : Nat) : Inv K (watermarkF s src) :=
  ⟨h.bound, h.unique, h.ordered, h.above, h.covered, h.floor_le, h.srcFloor_le, h.retired_le,
    h.srcRetired_le, h.backfill_le⟩

theorem Inv.next {K : List Nat} {aged : Nat → Prop} {s s' : Owner} (h : Inv K s) (st : Step K aged s s') :
    Inv K s' := by
  cases st with
  | ingest _ src key reg hk => exact h.ingest reg hk
  | mark _ src _ => exact h.mark src
  | discard _ e he least => exact h.discard he least
  | reclaim _ k empty _ => exact h.reclaim empty
  | register _ src t _ => exact h.register src t
  | backfill _ src f t gap _ => exact h.backfill gap
  | watermark _ src _ => exact h.watermark src

theorem Steps.inv {K : List Nat} {aged : Nat → Prop} {s s' : Owner} (h : Inv K s) (r : Steps K aged s s') :
    Inv K s' := by
  induction r with
  | refl => exact h
  | tail _ st ih => exact ih.next st

/-! ## Interval floors -/

/-- `RangeIndex::floor`: the greatest key floor inside the interval. -/
def keyMax (I : Nat → Bool) (f : Nat → Nat) : List Nat → Nat
  | [] => 0
  | k :: K => if I k = true then max (f k) (keyMax I f K) else keyMax I f K

theorem le_keyMax {I : Nat → Bool} {f : Nat → Nat} :
    ∀ {K : List Nat} {k : Nat}, k ∈ K → I k = true → f k ≤ keyMax I f K
  | [], _, hk, _ => by cases hk
  | j :: K, k, hk, hI => by
    show f k ≤ (if I j = true then max (f j) (keyMax I f K) else keyMax I f K)
    rcases List.mem_cons.mp hk with e | hk'
    · subst e
      rw [if_pos hI]
      exact Nat.le_max_left _ _
    · have ih := le_keyMax (I := I) (f := f) hk' hI
      by_cases hj : I j = true
      · rw [if_pos hj]
        exact Nat.le_trans ih (Nat.le_max_right _ _)
      · rw [if_neg hj]
        exact ih

theorem keyMax_le {I : Nat → Bool} {f : Nat → Nat} {m : Nat} :
    ∀ {K : List Nat}, (∀ k ∈ K, I k = true → f k ≤ m) → keyMax I f K ≤ m
  | [], _ => Nat.zero_le _
  | j :: K, h => by
    show (if I j = true then max (f j) (keyMax I f K) else keyMax I f K) ≤ m
    have ih : keyMax I f K ≤ m :=
      keyMax_le (fun k hk hI => h k (List.mem_cons.mpr (Or.inr hk)) hI)
    by_cases hj : I j = true
    · rw [if_pos hj]
      exact Nat.max_le.mpr ⟨h j (List.mem_cons.mpr (Or.inl rfl)) hj, ih⟩
    · rw [if_neg hj]
      exact ih

theorem keyMax_congr {I : Nat → Bool} {f g : Nat → Nat} :
    ∀ {K : List Nat}, (∀ k ∈ K, I k = true → f k = g k) → keyMax I f K = keyMax I g K
  | [], _ => rfl
  | j :: K, h => by
    show (if I j = true then max (f j) (keyMax I f K) else keyMax I f K) =
      (if I j = true then max (g j) (keyMax I g K) else keyMax I g K)
    have ih : keyMax I f K = keyMax I g K :=
      keyMax_congr (fun k hk hI => h k (List.mem_cons.mpr (Or.inr hk)) hI)
    by_cases hj : I j = true
    · rw [if_pos hj, if_pos hj, h j (List.mem_cons.mpr (Or.inl rfl)) hj, ih]
    · rw [if_neg hj, if_neg hj, ih]

theorem keyMax_mono {I : Nat → Bool} {f g : Nat → Nat} {K : List Nat} (h : ∀ k, f k ≤ g k) :
    keyMax I f K ≤ keyMax I g K :=
  keyMax_le (fun k hk hI => Nat.le_trans (h k) (le_keyMax hk hI))

theorem max_mono {a b c d : Nat} (h1 : a ≤ c) (h2 : b ≤ d) : max a b ≤ max c d :=
  Nat.max_le.mpr ⟨Nat.le_trans h1 (Nat.le_max_left _ _), Nat.le_trans h2 (Nat.le_max_right _ _)⟩

/-- `OwnerStream::floor`. -/
def floorOf (K : List Nat) (s : Owner) (I : Nat → Bool) : Nat := max s.retired (keyMax I s.ownerFloor K)

/-- The bound `translate_vector` checks for source `a`. -/
def srcFloorOf (K : List Nat) (s : Owner) (I : Nat → Bool) (a : Nat) : Nat :=
  max (s.backfill a) (max (s.srcRetired a) (keyMax I (s.srcFloor a) K))

/-- A live key raises no floor of an interval that does not hold it, for the
stream or for any source. -/
theorem discard_outside {K : List Nat} {s : Owner} {e : Entry} {I : Nat → Bool} (out : I e.key = false) :
    floorOf K (discardF s e) I = floorOf K s I ∧ ∀ a, srcFloorOf K (discardF s e) I a = srcFloorOf K s I a := by
  have ne : ∀ k, I k = true → k ≠ e.key := by
    intro k hk eq
    rw [eq, out] at hk
    cases hk
  refine ⟨?_, fun a => ?_⟩
  · show max s.retired (keyMax I (upd s.ownerFloor e.key e.seq) K) = max s.retired (keyMax I s.ownerFloor K)
    have hc : keyMax I (upd s.ownerFloor e.key e.seq) K = keyMax I s.ownerFloor K :=
      keyMax_congr (fun k _ hk => upd_ne _ (ne k hk))
    rw [hc]
  · show max (s.backfill a) (max (s.srcRetired a)
        (keyMax I (if a = e.src then upd (s.srcFloor a) e.key e.sseq else s.srcFloor a) K)) =
      max (s.backfill a) (max (s.srcRetired a) (keyMax I (s.srcFloor a) K))
    by_cases ha : a = e.src
    · have hc : keyMax I (upd (s.srcFloor a) e.key e.sseq) K = keyMax I (s.srcFloor a) K :=
        keyMax_congr (fun k _ hk => upd_ne _ (ne k hk))
      rw [if_pos ha, hc]
    · rw [if_neg ha]

/-- Inside an interval that holds the key, the stream floor reaches the
discarded position and the source's floor its source sequence. -/
theorem discard_inside {K : List Nat} {s : Owner} {e : Entry} {I : Nat → Bool} (hk : e.key ∈ K)
    (inn : I e.key = true) :
    e.seq ≤ floorOf K (discardF s e) I ∧ e.sseq ≤ srcFloorOf K (discardF s e) I e.src := by
  constructor
  · show e.seq ≤ max s.retired (keyMax I (upd s.ownerFloor e.key e.seq) K)
    have h1 : upd s.ownerFloor e.key e.seq e.key ≤ keyMax I (upd s.ownerFloor e.key e.seq) K := le_keyMax hk inn
    rw [upd_self] at h1
    exact Nat.le_trans h1 (Nat.le_max_right _ _)
  · show e.sseq ≤ max (s.backfill e.src) (max (s.srcRetired e.src)
        (keyMax I (if e.src = e.src then upd (s.srcFloor e.src) e.key e.sseq else s.srcFloor e.src) K))
    rw [if_pos rfl]
    have h1 : upd (s.srcFloor e.src) e.key e.sseq e.key ≤ keyMax I (upd (s.srcFloor e.src) e.key e.sseq) K :=
      le_keyMax hk inn
    rw [upd_self] at h1
    exact Nat.le_trans h1 (Nat.le_trans (Nat.le_max_right _ _) (Nat.le_max_right _ _))

/-- Reclaiming a key lowers no interval floor: its floor moves into the
watermark before the key's own floor is reset. -/
theorem reclaim_mono {I : Nat → Bool} {f : Nat → Nat} {r k : Nat} {K : List Nat} :
    max r (keyMax I f K) ≤ max (max r (f k)) (keyMax I (upd f k 0) K) := by
  refine Nat.max_le.mpr ⟨Nat.le_trans (Nat.le_max_left r (f k)) (Nat.le_max_left _ _),
    keyMax_le (fun j hj hI => ?_)⟩
  by_cases e : j = k
  · rw [e]
    exact Nat.le_trans (Nat.le_max_right r (f k)) (Nat.le_max_left _ _)
  · have h1 := le_keyMax (f := upd f k 0) hj hI
    rw [upd_ne _ e] at h1
    exact Nat.le_trans h1 (Nat.le_max_right _ _)

/-- An empty aged key contributes its stream and source floors to the
retirement watermarks. -/
theorem reclaim_contributes (s : Owner) (k : Nat) :
    s.ownerFloor k ≤ (reclaimF s k).retired ∧ s.retired ≤ (reclaimF s k).retired ∧
      ∀ a, s.srcFloor a k ≤ (reclaimF s k).srcRetired a ∧ s.srcRetired a ≤ (reclaimF s k).srcRetired a :=
  ⟨Nat.le_max_right _ _, Nat.le_max_left _ _, fun _ => ⟨Nat.le_max_right _ _, Nat.le_max_left _ _⟩⟩

/-- A reclaim takes only an empty, aged key. -/
theorem Step.reclaim_requires {K : List Nat} {aged : Nat → Prop} {s : Owner} {k : Nat}
    (empty : ∀ e ∈ s.entries, e.key ≠ k) (due : aged k) : Step K aged s (reclaimF s k) :=
  .reclaim s k empty due

theorem Step.watermarks_monotone {K : List Nat} {aged : Nat → Prop} {s s' : Owner} (h : Inv K s)
    (st : Step K aged s s') : s.retired ≤ s'.retired ∧ ∀ a, s.srcRetired a ≤ s'.srcRetired a := by
  cases st with
  | ingest => exact ⟨Nat.le_refl _, fun _ => Nat.le_refl _⟩
  | mark => exact ⟨Nat.le_refl _, fun _ => Nat.le_refl _⟩
  | discard => exact ⟨Nat.le_refl _, fun _ => Nat.le_refl _⟩
  | reclaim _ k _ _ => exact ⟨(reclaim_contributes s k).2.1, fun a => ((reclaim_contributes s k).2.2 a).2⟩
  | register => exact ⟨Nat.le_refl _, fun _ => Nat.le_refl _⟩
  | backfill _ src f t _ _ =>
    exact ⟨Nat.le_succ_of_le h.retired_le, fun a => upd_ge (f := s.srcRetired) (k := src) (Nat.le_max_left _ _) a⟩
  | watermark => exact ⟨Nat.le_refl _, fun _ => Nat.le_refl _⟩

/-- No step lowers an interval's stream floor or any source's floor. -/
theorem Step.floor_monotone {K : List Nat} {aged : Nat → Prop} {s s' : Owner} (h : Inv K s)
    (st : Step K aged s s') (I : Nat → Bool) :
    floorOf K s I ≤ floorOf K s' I ∧ ∀ a, srcFloorOf K s I a ≤ srcFloorOf K s' I a := by
  cases st with
  | ingest => exact ⟨Nat.le_refl _, fun _ => Nat.le_refl _⟩
  | mark => exact ⟨Nat.le_refl _, fun _ => Nat.le_refl _⟩
  | discard _ e he _ =>
    have g := discard_grows h he
    refine ⟨?_, fun a => ?_⟩
    · show max s.retired (keyMax I s.ownerFloor K) ≤ max s.retired (keyMax I (discardF s e).ownerFloor K)
      exact max_mono (Nat.le_refl _) (keyMax_mono g.1)
    · show max (s.backfill a) (max (s.srcRetired a) (keyMax I (s.srcFloor a) K)) ≤
        max (s.backfill a) (max (s.srcRetired a) (keyMax I ((discardF s e).srcFloor a) K))
      exact max_mono (Nat.le_refl _) (max_mono (Nat.le_refl _) (keyMax_mono (g.2 a)))
  | reclaim _ k _ _ =>
    refine ⟨?_, fun a => ?_⟩
    · show max s.retired (keyMax I s.ownerFloor K) ≤
        max (max s.retired (s.ownerFloor k)) (keyMax I (upd s.ownerFloor k 0) K)
      exact reclaim_mono
    · show max (s.backfill a) (max (s.srcRetired a) (keyMax I (s.srcFloor a) K)) ≤
        max (s.backfill a) (max (max (s.srcRetired a) (s.srcFloor a k)) (keyMax I (upd (s.srcFloor a) k 0) K))
      exact max_mono (Nat.le_refl _) reclaim_mono
  | register => exact ⟨Nat.le_refl _, fun _ => Nat.le_refl _⟩
  | backfill _ src f t gap _ =>
    refine ⟨?_, fun a => ?_⟩
    · show max s.retired (keyMax I s.ownerFloor K) ≤ max (s.high + 1) (keyMax I s.ownerFloor K)
      exact max_mono (Nat.le_succ_of_le h.retired_le) (Nat.le_refl _)
    · show max (s.backfill a) (max (s.srcRetired a) (keyMax I (s.srcFloor a) K)) ≤
        max (upd s.backfill src f a) (max (upd s.srcRetired src (max (s.srcRetired src) f) a) (keyMax I (s.srcFloor a) K))
      exact max_mono (upd_ge (f := s.backfill) (k := src) (Nat.le_of_lt (Nat.lt_of_le_of_lt (h.backfill_le src) gap)) a)
        (max_mono (upd_ge (f := s.srcRetired) (k := src) (Nat.le_max_left _ _) a) (Nat.le_refl _))
  | watermark => exact ⟨Nat.le_refl _, fun _ => Nat.le_refl _⟩

/-- Every discarded entry is below its interval's stream floor and its
source's floor, in every interval that holds its key. -/
theorem floor_covers {K : List Nat} {s : Owner} {I : Nat → Bool} {l : Entry} (h : Inv K s) (hl : l ∈ s.lost)
    (inI : I l.key = true) : l.seq ≤ floorOf K s I ∧ l.sseq ≤ srcFloorOf K s I l.src := by
  have hk : l.key ∈ K := (h.bound l (List.mem_append_right _ hl)).2.2.2.2
  show l.seq ≤ max s.retired (keyMax I s.ownerFloor K) ∧
    l.sseq ≤ max (s.backfill l.src) (max (s.srcRetired l.src) (keyMax I (s.srcFloor l.src) K))
  rcases h.covered l hl with ⟨f1, f2⟩ | ⟨r1, r2⟩
  · exact ⟨Nat.le_trans f1 (Nat.le_trans (le_keyMax (f := s.ownerFloor) hk inI) (Nat.le_max_right _ _)),
      Nat.le_trans f2 (Nat.le_trans (le_keyMax (f := s.srcFloor l.src) hk inI)
        (Nat.le_trans (Nat.le_max_right _ _) (Nat.le_max_right _ _)))⟩
  · exact ⟨Nat.le_trans r1 (Nat.le_max_left _ _),
      Nat.le_trans r2 (Nat.le_trans (Nat.le_max_left _ _) (Nat.le_max_right _ _))⟩

/-! ## Sequences never restart -/

theorem Step.high_monotone {K : List Nat} {aged : Nat → Prop} {s s' : Owner} (st : Step K aged s s') :
    s.high ≤ s'.high ∧ ∀ a, s.srcHigh a ≤ s'.srcHigh a := by
  cases st with
  | ingest _ src _ _ _ => exact ⟨Nat.le_succ _, fun a => upd_succ_ge s.srcHigh src a⟩
  | mark _ src _ => exact ⟨Nat.le_succ _, fun a => upd_succ_ge s.srcHigh src a⟩
  | discard => exact ⟨Nat.le_refl _, fun _ => Nat.le_refl _⟩
  | reclaim => exact ⟨Nat.le_refl _, fun _ => Nat.le_refl _⟩
  | register => exact ⟨Nat.le_refl _, fun _ => Nat.le_refl _⟩
  | backfill _ src f t gap _ => exact ⟨Nat.le_succ _, fun a => upd_ge (f := s.srcHigh) (k := src) (Nat.le_of_lt gap) a⟩
  | watermark => exact ⟨Nat.le_refl _, fun _ => Nat.le_refl _⟩

theorem Steps.never_restart {K : List Nat} {aged : Nat → Prop} {s s' : Owner} (r : Steps K aged s s') :
    s.high ≤ s'.high ∧ ∀ a, s.srcHigh a ≤ s'.srcHigh a := by
  induction r with
  | refl => exact ⟨Nat.le_refl _, fun _ => Nat.le_refl _⟩
  | tail _ st ih =>
    have m := st.high_monotone
    exact ⟨Nat.le_trans ih.1 m.1, fun a => Nat.le_trans (ih.2 a) (m.2 a)⟩

/-- Discarding a source's final observation or reclaiming its empty key
leaves both high waters where they were. -/
theorem reclaim_keeps_sequences (s : Owner) (k : Nat) (e : Entry) :
    (reclaimF s k).high = s.high ∧ (reclaimF s k).srcHigh = s.srcHigh ∧
      (discardF s e).high = s.high ∧ (discardF s e).srcHigh = s.srcHigh :=
  ⟨rfl, rfl, rfl, rfl⟩

/-- The next observation numbers above every position and source sequence
ever assigned, every floor and every watermark, whatever was discarded or
reclaimed before. -/
theorem ingest_fresh {K : List Nat} {s : Owner} (h : Inv K s) (src : Nat) :
    (∀ e ∈ allOf s, e.seq < s.high + 1 ∧ (e.src = src → e.sseq < s.srcHigh src + 1)) ∧
      s.retired < s.high + 1 ∧ s.srcRetired src < s.srcHigh src + 1 ∧
      ∀ k, s.ownerFloor k < s.high + 1 ∧ s.srcFloor src k < s.srcHigh src + 1 := by
  refine ⟨fun e he => ⟨Nat.lt_succ_of_le (h.bound e he).2.1, fun hs => ?_⟩, Nat.lt_succ_of_le h.retired_le,
    Nat.lt_succ_of_le (h.srcRetired_le src),
    fun k => ⟨Nat.lt_succ_of_le (h.floor_le k), Nat.lt_succ_of_le (h.srcFloor_le src k)⟩⟩
  have r := (h.bound e he).2.2.1
  rw [hs] at r
  exact Nat.lt_succ_of_le r

theorem ingest_entry (s : Owner) (src key : Nat) :
    (ingestF s src key).entries = s.entries ++ [⟨s.high + 1, src, s.srcHigh src + 1, key⟩] := rfl

/-! ## Reads -/

inductive Reply where
  | busy
  | expired (floor : Nat)
  | page (entries : List Entry) (next : Nat)
  deriving DecidableEq, Repr

/-- `read_page`'s cursor: the last entry, the input position for a
zero-limit probe, and the high water otherwise. -/
def nextOf (es : List Entry) (pos limit high : Nat) : Nat :=
  match es.getLast? with
  | some e => e.seq
  | none => if limit = 0 then pos else high

theorem nextOf_empty {pos limit high : Nat} (hl : limit ≠ 0) : nextOf [] pos limit high = high := by
  show (if limit = 0 then pos else high) = high
  rw [if_neg hl]

def localEntries (s : Owner) (I : Nat → Bool) (c limit : Nat) : List Entry :=
  (s.entries.filter (fun e => I e.key && decide (c < e.seq))).take limit

/-- The local branch of `read_page`. -/
def readLocal (K : List Nat) (s : Owner) (I : Nat → Bool) (c limit : Nat) : Reply :=
  if c < floorOf K s I then .expired (floorOf K s I)
  else .page (localEntries s I c limit) (nextOf (localEntries s I c limit) c limit s.high)

def ready (s : Owner) : Bool := s.srcs.all (fun a => decide (s.through a ≤ s.srcHigh a))

/-- `page`: Busy while a backfill is unfinished. -/
def pageLocal (K : List Nat) (s : Owner) (I : Nat → Bool) (c limit : Nat) : Reply :=
  if ready s = true then readLocal K s I c limit else .busy

def minSeq : List Entry → Option Nat
  | [] => none
  | x :: xs =>
    match minSeq xs with
    | some m => some (min x.seq m)
    | none => some x.seq

def minOpt : List (Option Nat) → Option Nat
  | [] => none
  | none :: xs => minOpt xs
  | some x :: xs =>
    match minOpt xs with
    | some m => some (min x m)
    | none => some x

/-- `positions.range((Excluded(d), Unbounded)).next()`: the owner position
of source `a`'s first retained successor of `d`. -/
def startOf (s : Owner) (a d : Nat) : Option Nat :=
  minSeq (s.entries.filter (fun x => decide (x.src = a) && decide (d < x.sseq)))

def seekAt (s : Owner) (d : Nat) (e : Entry) : Bool :=
  match startOf s e.src d with
  | some st => decide (st ≤ e.seq)
  | none => false

def busySrc (s : Owner) (vec : Nat → Nat) (a : Nat) : Bool := decide (vec a < s.backfill a) && !(s.marked a)

def expSrc (K : List Nat) (s : Owner) (I : Nat → Bool) (vec : Nat → Nat) (a : Nat) : Bool :=
  decide (vec a < srcFloorOf K s I a)

def transEntries (s : Owner) (I : Nat → Bool) (vec : Nat → Nat) (limit : Nat) : List Entry :=
  (s.entries.filter (fun e => I e.key && seekAt s (vec e.src) e)).take limit

def posOf (s : Owner) (vec : Nat → Nat) : Nat :=
  match minOpt (s.srcs.map (fun a => startOf s a (vec a))) with
  | some m => m - 1
  | none => s.high

/-- `translate_vector`, with `read_page`'s cursor rule. -/
def translate (K : List Nat) (s : Owner) (I : Nat → Bool) (vec : Nat → Nat) (limit : Nat) : Reply :=
  if s.srcs.any (busySrc s vec) = true then .busy
  else if s.srcs.any (expSrc K s I vec) = true then .expired (floorOf K s I)
  else .page (transEntries s I vec limit) (nextOf (transEntries s I vec limit) (posOf s vec) limit s.high)

def pageTranslate (K : List Nat) (s : Owner) (I : Nat → Bool) (vec : Nat → Nat) (limit : Nat) : Reply :=
  if ready s = true then translate K s I vec limit else .busy

theorem readLocal_page {K : List Nat} {s : Owner} {I : Nat → Bool} {c limit : Nat} {es : List Entry} {n : Nat}
    (hp : readLocal K s I c limit = .page es n) :
    es = localEntries s I c limit ∧ n = nextOf (localEntries s I c limit) c limit s.high := by
  unfold readLocal at hp
  by_cases hc : c < floorOf K s I
  · rw [if_pos hc] at hp
    cases hp
  · rw [if_neg hc] at hp
    cases hp
    exact ⟨rfl, rfl⟩

theorem translate_page {K : List Nat} {s : Owner} {I : Nat → Bool} {vec : Nat → Nat} {limit : Nat}
    {es : List Entry} {n : Nat} (hp : translate K s I vec limit = .page es n) :
    es = transEntries s I vec limit ∧ n = nextOf (transEntries s I vec limit) (posOf s vec) limit s.high := by
  unfold translate at hp
  by_cases hb : s.srcs.any (busySrc s vec) = true
  · rw [if_pos hb] at hp
    cases hp
  · rw [if_neg hb] at hp
    by_cases hx : s.srcs.any (expSrc K s I vec) = true
    · rw [if_pos hx] at hp
      cases hp
    · rw [if_neg hx] at hp
      cases hp
      exact ⟨rfl, rfl⟩

/-- A positive-limit empty local page moves the cursor to the high water. -/
theorem local_empty_moves {K : List Nat} {s : Owner} {I : Nat → Bool} {c limit n : Nat}
    (hp : readLocal K s I c limit = .page [] n) (pos : limit ≠ 0) : n = s.high := by
  obtain ⟨e1, e2⟩ := readLocal_page hp
  rw [e2, ← e1, nextOf_empty pos]

/-- A positive-limit empty translated page moves the cursor to the high water. -/
theorem translate_empty_moves {K : List Nat} {s : Owner} {I : Nat → Bool} {vec : Nat → Nat} {limit n : Nat}
    (hp : translate K s I vec limit = .page [] n) (pos : limit ≠ 0) : n = s.high := by
  obtain ⟨e1, e2⟩ := translate_page hp
  rw [e2, ← e1, nextOf_empty pos]

/-- A missing eligible observation expires a local cursor. -/
theorem local_expires {K : List Nat} {s : Owner} {I : Nat → Bool} {l : Entry} {c limit : Nat} (h : Inv K s)
    (hl : l ∈ s.lost) (inI : I l.key = true) (below : c < l.seq) :
    readLocal K s I c limit = .expired (floorOf K s I) := by
  unfold readLocal
  rw [if_pos (Nat.lt_of_lt_of_le below (floor_covers h hl inI).1)]

/-- A served local page skips no assigned observation of its interval. -/
theorem local_page_exact {K : List Nat} {s : Owner} {I : Nat → Bool} {c limit : Nat} {es : List Entry} {n : Nat}
    (h : Inv K s) (hp : readLocal K s I c limit = .page es n) :
    ∀ e ∈ allOf s, I e.key = true → c < e.seq → e ∈ s.entries := by
  intro e he inI lt
  rcases List.mem_append.mp he with r | l
  · exact r
  · rw [local_expires h l inI lt] at hp
    cases hp

/-- A missing eligible observation expires a translation, unless a source
is still below an unwatermarked backfill floor (Busy). -/
theorem translate_missing {K : List Nat} {s : Owner} {I : Nat → Bool} {vec : Nat → Nat} {limit : Nat} {l : Entry}
    (h : Inv K s) (hl : l ∈ s.lost) (inI : I l.key = true) (after : vec l.src < l.sseq) :
    translate K s I vec limit = .busy ∨ translate K s I vec limit = .expired (floorOf K s I) := by
  have reg : l.src ∈ s.srcs := (h.bound l (List.mem_append_right _ hl)).2.2.2.1
  have hx : s.srcs.any (expSrc K s I vec) = true :=
    List.any_eq_true.mpr ⟨l.src, reg, decide_eq_true (Nat.lt_of_lt_of_le after (floor_covers h hl inI).2)⟩
  unfold translate
  by_cases hb : s.srcs.any (busySrc s vec) = true
  · left
    rw [if_pos hb]
  · right
    rw [if_neg hb, if_pos hx]

/-- A lost observation outside the interval changes no expiry decision of a
translation inside it. -/
theorem translate_outside_expiry {K : List Nat} {s : Owner} {e : Entry} {I : Nat → Bool} {vec : Nat → Nat}
    (out : I e.key = false) : s.srcs.any (expSrc K (discardF s e) I vec) = s.srcs.any (expSrc K s I vec) := by
  have hf : expSrc K (discardF s e) I vec = expSrc K s I vec := by
    funext a
    show decide (vec a < srcFloorOf K (discardF s e) I a) = decide (vec a < srcFloorOf K s I a)
    rw [(discard_outside (K := K) (s := s) out).2 a]
  rw [hf]

theorem minSeq_le : ∀ {l : List Entry} {x : Entry}, x ∈ l → ∃ m, minSeq l = some m ∧ m ≤ x.seq
  | [], _, hx => by cases hx
  | y :: ys, x, hx => by
    cases hm : minSeq ys with
    | none =>
      have e : minSeq (y :: ys) = some y.seq := by simp [minSeq, hm]
      rcases List.mem_cons.mp hx with h | h
      · refine ⟨y.seq, e, ?_⟩
        subst h
        exact Nat.le_refl _
      · obtain ⟨m, hm', _⟩ := minSeq_le h
        rw [hm] at hm'
        cases hm'
    | some m =>
      have e : minSeq (y :: ys) = some (min y.seq m) := by simp [minSeq, hm]
      refine ⟨min y.seq m, e, ?_⟩
      rcases List.mem_cons.mp hx with h | h
      · subst h
        exact Nat.min_le_left _ _
      · obtain ⟨m', hm', le⟩ := minSeq_le h
        rw [hm] at hm'
        cases hm'
        exact Nat.le_trans (Nat.min_le_right _ _) le

theorem minSeq_mem : ∀ {l : List Entry} {m : Nat}, minSeq l = some m → ∃ x ∈ l, x.seq = m
  | [], _, h => by simp [minSeq] at h
  | y :: ys, m, h => by
    cases hm : minSeq ys with
    | none =>
      have e : minSeq (y :: ys) = some y.seq := by simp [minSeq, hm]
      rw [e] at h
      cases h
      exact ⟨y, List.mem_cons.mpr (Or.inl rfl), rfl⟩
    | some m' =>
      have e : minSeq (y :: ys) = some (min y.seq m') := by simp [minSeq, hm]
      rw [e] at h
      cases h
      obtain ⟨x, hx, hxm⟩ := minSeq_mem hm
      by_cases c : y.seq ≤ m'
      · exact ⟨y, List.mem_cons.mpr (Or.inl rfl), (Nat.min_eq_left c).symm⟩
      · refine ⟨x, List.mem_cons.mpr (Or.inr hx), ?_⟩
        rw [Nat.min_eq_right (Nat.le_of_lt (Nat.not_le.mp c)), hxm]

/-- Seeking a source from its first retained successor of `d` selects
exactly its retained entries above `d`, whichever of its observations were
discarded. -/
theorem seek_exact {K : List Nat} {s : Owner} {d : Nat} {e : Entry} (h : Inv K s) (he : e ∈ s.entries) :
    seekAt s d e = decide (d < e.sseq) := by
  unfold seekAt
  by_cases lt : d < e.sseq
  · have hin : e ∈ s.entries.filter (fun x => decide (x.src = e.src) && decide (d < x.sseq)) :=
      List.mem_filter.mpr ⟨he, by simp [lt]⟩
    obtain ⟨m, hm, le⟩ := minSeq_le hin
    have hs : startOf s e.src d = some m := hm
    rw [hs]
    simp [le, lt]
  · cases hs : startOf s e.src d with
    | none => simp [lt]
    | some m =>
      have hs' : minSeq (s.entries.filter (fun x => decide (x.src = e.src) && decide (d < x.sseq))) = some m := hs
      obtain ⟨x, hx, hxm⟩ := minSeq_mem hs'
      have hxf := List.mem_filter.mp hx
      have c := hxf.2
      simp only [Bool.and_eq_true, decide_eq_true_eq] at c
      have nle : ¬ m ≤ e.seq := by
        intro le
        rw [← hxm] at le
        rcases Nat.lt_or_eq_of_le le with lt' | eq'
        · exact lt (Nat.lt_trans c.2 (h.ordered x (mem_all_entries hxf.1) e (mem_all_entries he) c.1 lt'))
        · have same := h.unique x (mem_all_entries hxf.1) e (mem_all_entries he) eq'
          rw [same] at c
          exact lt c.2
      simp [nle, lt]

theorem filter_congr' {p q : Entry → Bool} : ∀ {l : List Entry}, (∀ x ∈ l, p x = q x) → l.filter p = l.filter q
  | [], _ => rfl
  | x :: xs, h => by
    have hx : p x = q x := h x (List.mem_cons.mpr (Or.inl rfl))
    have ih : xs.filter p = xs.filter q := filter_congr' (fun y hy => h y (List.mem_cons.mpr (Or.inr hy)))
    simp only [List.filter_cons, hx, ih]

/-- A served translation misses no eligible observation of its interval,
and its entries are exactly the first retained entries of the interval
above the vector. -/
theorem translate_page_exact {K : List Nat} {s : Owner} {I : Nat → Bool} {vec : Nat → Nat} {limit : Nat}
    {es : List Entry} {n : Nat} (h : Inv K s) (hp : translate K s I vec limit = .page es n) :
    (∀ l ∈ s.lost, I l.key = true → l.sseq ≤ vec l.src) ∧
      es = (s.entries.filter (fun e => I e.key && decide (vec e.src < e.sseq))).take limit := by
  refine ⟨fun l hl inI => Nat.not_lt.mp (fun lt => ?_), ?_⟩
  · rcases translate_missing (limit := limit) h hl inI lt with e | e <;> rw [e] at hp <;> cases hp
  · obtain ⟨e1, _⟩ := translate_page hp
    rw [e1]
    have hc : s.entries.filter (fun e => I e.key && seekAt s (vec e.src) e) =
        s.entries.filter (fun e => I e.key && decide (vec e.src < e.sseq)) :=
      filter_congr' (fun e he => by
        show (I e.key && seekAt s (vec e.src) e) = (I e.key && decide (vec e.src < e.sseq))
        rw [seek_exact h he])
    show (s.entries.filter (fun e => I e.key && seekAt s (vec e.src) e)).take limit = _
    rw [hc]

/-- A cursor below the backfill floor of a source without a watermark is
Busy, before any expiry is considered. -/
theorem translate_busy {K : List Nat} {s : Owner} {I : Nat → Bool} {vec : Nat → Nat} {limit a : Nat}
    (ha : a ∈ s.srcs) (below : vec a < s.backfill a) (unmarked : s.marked a = false) :
    translate K s I vec limit = .busy := by
  have hb : s.srcs.any (busySrc s vec) = true :=
    List.any_eq_true.mpr ⟨a, ha, by simp [busySrc, below, unmarked]⟩
  unfold translate
  rw [if_pos hb]

/-- An unfinished backfill leaves the stream unready. -/
theorem backfill_unready {s : Owner} {src f t : Nat} (lt : f < t) : ready (backfillF s src f t) = false := by
  cases hr : ready (backfillF s src f t) with
  | false => rfl
  | true =>
    have hr' : (backfillF s src f t).srcs.all
        (fun a => decide ((backfillF s src f t).through a ≤ (backfillF s src f t).srcHigh a)) = true := hr
    have hall : decide ((backfillF s src f t).through src ≤ (backfillF s src f t).srcHigh src) = true :=
      List.all_eq_true.mp hr' src (src_mem_backfill s src f t)
    have e1 : (backfillF s src f t).through src = t := upd_self _ _ _
    have e2 : (backfillF s src f t).srcHigh src = f := upd_self _ _ _
    rw [e1, e2] at hall
    exact absurd (of_decide_eq_true hall) (Nat.not_le.mpr lt)

/-- While a source is unready, every read of the stream is Busy. -/
theorem unready_busy {K : List Nat} {s : Owner} {I : Nat → Bool} (hr : ready s = false) (c limit : Nat)
    (vec : Nat → Nat) : pageLocal K s I c limit = .busy ∧ pageTranslate K s I vec limit = .busy := by
  simp [pageLocal, pageTranslate, hr]

/-! ## Mutation controls -/

section Controls

def K2 : List Nat := [1, 2]
def I1 : Nat → Bool := fun k => decide (k = 1)
def I2 : Nat → Bool := fun k => decide (k = 2)
def s1 : Owner := registerF initial 0 0
def e1 : Entry := ⟨1, 0, 1, 1⟩
def e2 : Entry := ⟨2, 0, 2, 2⟩
def s3 : Owner := ingestF (ingestF s1 0 1) 0 2

/-- Apply a live key's floor across the stream. -/
def discardWide (s : Owner) (e : Entry) : Owner := { discardF s e with retired := max s.retired e.seq }

/-- The wide floor expires a cursor of an interval that lost nothing
(`discard_outside` fails). -/
theorem control_wide_floor :
    s3.entries = [e1, e2] ∧ readLocal K2 (discardF s3 e1) I2 0 1 = .page [e2] 2 ∧
      readLocal K2 (discardWide s3 e1) I2 0 1 = .expired 1 ∧
      floorOf K2 (discardF s3 e1) I2 = floorOf K2 s3 I2 ∧ floorOf K2 (discardWide s3 e1) I2 ≠ floorOf K2 s3 I2 := by
  decide

/-- Drop a reclaimed floor: reset the key's floors without raising the
watermarks. -/
def reclaimDrop (s : Owner) (k : Nat) : Owner := { reclaimF s k with retired := s.retired, srcRetired := s.srcRetired }

def s4 : Owner := discardF s3 e1

/-- Dropping the floor serves past the missing `e1` (`local_expires` fails). -/
theorem control_dropped_floor :
    e1 ∈ s4.lost ∧ readLocal K2 (reclaimF s4 1) I1 0 1 = .expired 1 ∧
      readLocal K2 (reclaimDrop s4 1) I1 0 1 = .page [] 2 := by
  decide

/-- Reset a source high water on deleting its final observation: recompute
it from the retained entries of the source. -/
def discardReset (s : Owner) (e : Entry) : Owner :=
  { discardF s e with srcHigh := upd s.srcHigh e.src
      ((s.entries.filter (fun x => decide (x.seq ≠ e.seq) && decide (x.src = e.src))).foldr
        (fun x m => max x.sseq m) 0) }

def t2 : Owner := ingestF s1 0 1

/-- The reset reuses the discarded source sequence 1 (`ingest_fresh` fails). -/
theorem control_reset_source_high :
    t2.entries = [e1] ∧ (ingestF (discardF t2 e1) 0 1).entries = [⟨2, 0, 2, 1⟩] ∧
      (ingestF (discardReset t2 e1) 0 1).entries = [⟨2, 0, 1, 1⟩] ∧ (discardReset t2 e1).lost = [e1] := by
  decide

/-- Leave the empty page's cursor at its input position. -/
def nextStay (es : List Entry) (pos : Nat) : Nat :=
  match es.getLast? with
  | some e => e.seq
  | none => pos

def readLocalStay (K : List Nat) (s : Owner) (I : Nat → Bool) (c limit : Nat) : Reply :=
  if c < floorOf K s I then .expired (floorOf K s I)
  else .page (localEntries s I c limit) (nextStay (localEntries s I c limit) c)

def u1 : Owner := ingestF s1 0 2
def u2 : Owner := reclaimF (discardF u1 ⟨1, 0, 1, 2⟩) 2

/-- An idle but polled interval keeps its cursor at 0, and once another
interval's key is reclaimed that cursor expires although its interval lost
nothing; the high-water cursor does not (`local_empty_moves` fails). -/
theorem control_cursor_stays :
    readLocal K2 u1 I1 0 1 = .page [] 1 ∧ readLocalStay K2 u1 I1 0 1 = .page [] 0 ∧
      readLocal K2 u2 I1 1 1 = .page [] 1 ∧ readLocal K2 u2 I1 0 1 = .expired 1 ∧
      u2.lost.all (fun l => !(I1 l.key)) = true := by
  decide

end Controls

end Logkeeper.Feed.OwnerFloors
