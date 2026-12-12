/-!
AUDIT3-S1: `keeper/src/advances/index.rs` (`RangeIndex::{insert, remove,
set_floor, floor, first}`, `Prefix::{insert, remove, set_floor, reclaim,
visit}`) and the interval floor of `ScopeFeed::floor` in
`keeper/src/advances.rs`.

The index is a byte trie over feed keys. A `Prefix` node holds the floor set
for its exact key (`floor`), the greatest floor below it (`max_floor`), the
sequences whose key is exactly its path (`exact`) and all sequences below it
(`sequences`). `visit(start, end)` hands its callback one `(set, max)` pair per
whole subtree or exact key inside the interval `[start, end)`.

The model addresses a node by its path from the root (`Trie`). A byte is a
`Nat` below 256, and a key is a list of bytes; `LexLt` is the derived `Ord`
of `FeedKey` (byte-lexicographic). The two `BTreeSet<u64>` fields are modeled
by membership. The content of the index is ghost state: `F` gives the floor set
for each key (0 when none) and `K` gives the key of each indexed sequence
(`RangeIndex::keys`).

Proved here:
* `visit_visits`: under the trie invariant `Sound`, the visited pairs cover
  exactly the sequences whose key lies in the interval, every in-interval floor
  is bounded by a visited maximum, and every visited maximum is attained inside
  the interval.
* `Index.floor_spec`: `RangeIndex::floor` is the greatest floor of a key in the
  interval (0 when none); `Index.floor_isolated`: floors outside the interval
  cannot change it. `Index.candidates`: `first` draws from exactly the
  in-interval sequences. `Index.visit_disjoint` (AUDIT3-S1-visit-disjoint): the
  visited sets are pairwise disjoint (`Visits.disjoint`); controls
  `held_insert_control` and `ancestor_overlap_control`.
* `visit_fuel`: the depth bound of the model never binds; `visit_never_panics`:
  `children.range(first..=last)` always gets `first <= last` for a valid
  `FeedKeyRange` (`start < end`).
* `Index.{empty,insert,remove,setFloor}_inv`: `insert`, `remove` and
  `set_floor` (with its bottom-up `max_floor` recomputation and the reclaiming
  of empty children) preserve `Sound`.
-/

namespace Logkeeper.Feed.RangeIndex

/-! ## Keys and intervals -/

/-- Byte-lexicographic order: the derived `Ord` of `FeedKey(Bytes)`. -/
def LexLt : List Nat → List Nat → Prop
  | [], [] => False
  | [], _ :: _ => True
  | _ :: _, [] => False
  | a :: as, b :: bs => a < b ∨ (a = b ∧ LexLt as bs)

@[simp] theorem lexLt_nil_right (k : List Nat) : ¬ LexLt k [] := by
  cases k <;> simp [LexLt]

@[simp] theorem lexLt_nil_cons (b : Nat) (bs : List Nat) : LexLt [] (b :: bs) := by
  simp [LexLt]

@[simp] theorem lexLt_cons_cons (a b : Nat) (as bs : List Nat) :
    LexLt (a :: as) (b :: bs) ↔ a < b ∨ (a = b ∧ LexLt as bs) := by
  simp [LexLt]

/-- The exclusive upper bound; `None` is unbounded. -/
def Below : Option (List Nat) → List Nat → Prop
  | none, _ => True
  | some e, k => LexLt k e

/-- `FeedKeyRange::contains`, for the suffix `k` below the current node. -/
def InRange (start : List Nat) (stop : Option (List Nat)) (k : List Nat) : Prop :=
  ¬ LexLt k start ∧ Below stop k

/-- `start.strip_prefix(&[byte]).unwrap_or_default()`. -/
def stripStart : List Nat → Nat → List Nat
  | [], _ => []
  | s :: rest, b => if s = b then rest else []

/-- `end.and_then(|end| end.strip_prefix(&[byte]))`. -/
def stripStop : Option (List Nat) → Nat → Option (List Nat)
  | none, _ => none
  | some [], _ => none
  | some (e :: rest), b => if e = b then some rest else none

/-- `start.first().copied().unwrap_or(u8::MIN)`. -/
def lowByte : List Nat → Nat
  | [] => 0
  | s :: _ => s

/-- `end.map_or(u8::MAX, |end| end[0])`. The empty `end` returned earlier. -/
def highByte : Option (List Nat) → Nat
  | none => 255
  | some [] => 0
  | some (e :: _) => e

theorem not_inRange_empty_stop (start k : List Nat) : ¬ InRange start (some []) k := by
  simp [InRange, Below]

theorem inRange_all (k : List Nat) : InRange [] none k := by
  simp [InRange, Below]

/-- The node's own key `[]` is inside exactly when `start` is exhausted. -/
theorem inRange_nil {start : List Nat} {stop : Option (List Nat)} (h : stop ≠ some []) :
    InRange start stop [] ↔ start = [] := by
  cases start with
  | cons s ss => simp [InRange]
  | nil =>
    cases stop with
    | none => simp [InRange, Below]
    | some e =>
      cases e with
      | nil => exact (h rfl).elim
      | cons e es => simp [InRange, Below]

theorem not_lexLt_cons_start (b : Nat) (k start : List Nat) :
    ¬ LexLt (b :: k) start ↔ lowByte start ≤ b ∧ ¬ LexLt k (stripStart start b) := by
  cases start with
  | nil => simp [lowByte, stripStart]
  | cons s ss =>
    by_cases h : s = b
    · subst h
      simp [lowByte, stripStart]
    · have h' : ¬ b = s := fun e => h e.symm
      simp [lowByte, stripStart, h, h'] <;> omega

theorem below_cons {stop : Option (List Nat)} (h : stop ≠ some []) {b : Nat}
    (hb : stop = none → b < 256) (k : List Nat) :
    Below stop (b :: k) ↔ b ≤ highByte stop ∧ Below (stripStop stop b) k := by
  cases stop with
  | none =>
    have hb' := hb rfl
    simp [Below, highByte, stripStop] <;> omega
  | some e =>
    cases e with
    | nil => exact (h rfl).elim
    | cons e es =>
      by_cases x : e = b
      · subst x
        simp [Below, highByte, stripStop]
      · have x' : ¬ b = e := fun y => x y.symm
        simp [Below, highByte, stripStop, x, x']
        constructor
        · intro y; omega
        · intro y; omega

/-- A key `b :: k` below the node is inside exactly when its byte is inside
`first..=last` and its suffix is inside the stripped interval of the child. -/
theorem inRange_cons {start : List Nat} {stop : Option (List Nat)} (h : stop ≠ some [])
    {b : Nat} (hb : stop = none → b < 256) (k : List Nat) :
    InRange start stop (b :: k) ↔
      (lowByte start ≤ b ∧ b ≤ highByte stop) ∧
        InRange (stripStart start b) (stripStop stop b) k := by
  unfold InRange
  rw [not_lexLt_cons_start, below_cons h hb]
  constructor
  · rintro ⟨⟨h1, h2⟩, h3, h4⟩
    exact ⟨⟨h1, h3⟩, h2, h4⟩
  · rintro ⟨⟨h1, h3⟩, h2, h4⟩
    exact ⟨⟨h1, h2⟩, h3, h4⟩

theorem byte_of_high {stop : Option (List Nat)} {b : Nat} (hi : b ≤ highByte stop) :
    stop = none → b < 256 := by
  rintro rfl
  simp only [highByte] at hi
  omega

/-! ## Paths -/

/-- `q` is `r` or lies below it. -/
abbrev Under (r q : List Nat) : Prop := ∃ k, q = r ++ k

theorem Under.refl (p : List Nat) : Under p p := ⟨[], (List.append_nil p).symm⟩

theorem Under.of_snoc {p q : List Nat} {b : Nat} (h : Under (p ++ [b]) q) : Under p q := by
  obtain ⟨k, rfl⟩ := h
  exact ⟨b :: k, by simp⟩

theorem under_cases {p q : List Nat} (h : Under p q) : q = p ∨ ∃ c j, q = p ++ c :: j := by
  obtain ⟨k, rfl⟩ := h
  cases k with
  | nil => exact Or.inl (List.append_nil p)
  | cons c j => exact Or.inr ⟨c, j, rfl⟩

theorem under_snoc_iff {p j : List Nat} {b c : Nat} : Under (p ++ [b]) (p ++ c :: j) ↔ c = b := by
  constructor
  · rintro ⟨k, hk⟩
    simp at hk
    exact hk.1
  · intro h
    subst h
    exact ⟨j, by simp⟩

theorem app_cons (p : List Nat) (b : Nat) (k : List Nat) : p ++ [b] ++ k = p ++ b :: k := by
  simp

theorem snoc_ne (p : List Nat) (c : Nat) (j : List Nat) : p ++ c :: j ≠ p := by
  intro h
  have := congrArg List.length h
  simp at this <;> omega

theorem desc_ne (p : List Nat) (c : Nat) (j k : List Nat) : p ≠ p ++ c :: j ++ k := by
  intro h
  have := congrArg List.length h
  simp at this <;> omega

theorem not_under_snoc_self {p : List Nat} {b : Nat} : ¬ Under (p ++ [b]) p := by
  rintro ⟨k, hk⟩
  have := congrArg List.length hk
  simp at this <;> omega

/-- A key below sibling `b` is not below sibling `c`. -/
theorem sib_ne {p r j k : List Nat} {b c : Nat} (hcb : c ≠ b) : p ++ b :: r ≠ p ++ c :: j ++ k := by
  intro h
  simp at h
  exact hcb h.1.symm

/-! ## The trie -/

/-- One `Prefix`. `onKey` is the `exact` set, `sequences` the subtree set. -/
structure Node where
  floor : Nat
  maxFloor : Nat
  onKey : Nat → Prop
  sequences : Nat → Prop

/-- `Prefix::default()`. -/
def Node.empty : Node := ⟨0, 0, fun _ => False, fun _ => False⟩

/-- The `Prefix` nodes addressed by path: `t p` is the node reached through
the bytes of `p`. -/
abbrev Trie := List Nat → Option Node

/-- Every key's bytes are bytes. -/
structure Bytes (F : List Nat → Nat) (K : Nat → Option (List Nat)) : Prop where
  floor : ∀ k, F k ≠ 0 → ∀ x ∈ k, x < 256
  key : ∀ s k, K s = some k → ∀ x ∈ k, x < 256

/-- A present node at `p` describes the content below `p`. -/
structure NodeSound (F : List Nat → Nat) (K : Nat → Option (List Nat)) (p : List Nat) (n : Node) :
    Prop where
  floor : n.floor = F p
  le_max : ∀ k, F (p ++ k) ≤ n.maxFloor
  max_attained : n.maxFloor = 0 ∨ ∃ k, F (p ++ k) = n.maxFloor
  here : ∀ s, n.onKey s ↔ K s = some p
  below : ∀ s, n.sequences s ↔ ∃ k, K s = some (p ++ k)

/-- An absent node at `p` has nothing below it. -/
structure Vacant (F : List Nat → Nat) (K : Nat → Option (List Nat)) (p : List Nat) : Prop where
  no_floor : ∀ k, F (p ++ k) = 0
  no_key : ∀ s k, K s ≠ some (p ++ k)

def Good (t : Trie) (F : List Nat → Nat) (K : Nat → Option (List Nat)) (q : List Nat) : Prop :=
  match t q with
  | some n => NodeSound F K q n
  | none => Vacant F K q

/-- The trie invariant. -/
abbrev Sound (t : Trie) (F : List Nat → Nat) (K : Nat → Option (List Nat)) : Prop :=
  ∀ q, Good t F K q

section Good
variable {t t' : Trie} {F F' : List Nat → Nat} {K K' : Nat → Option (List Nat)} {q : List Nat}
  {n : Node}

theorem Good.mk_present (h : t q = some n) (ns : NodeSound F K q n) : Good t F K q := by
  simp only [Good, h]
  exact ns

theorem Good.mk_vacant (h : t q = none) (z : Vacant F K q) : Good t F K q := by
  simp only [Good, h]
  exact z

theorem Good.present (g : Good t F K q) (h : t q = some n) : NodeSound F K q n := by
  simp only [Good, h] at g
  exact g

theorem Good.vacant (g : Good t F K q) (h : t q = none) : Vacant F K q := by
  simp only [Good, h] at g
  exact g

theorem Sound.present (hs : Sound t F K) (h : t q = some n) : NodeSound F K q n :=
  (hs q).present h

theorem Sound.vacant (hs : Sound t F K) (h : t q = none) : Vacant F K q :=
  (hs q).vacant h

/-- `F'`, `K'` agree with `F`, `K` below `q`. -/
structure Same (F F' : List Nat → Nat) (K K' : Nat → Option (List Nat)) (q : List Nat) : Prop where
  floor : ∀ k, F' (q ++ k) = F (q ++ k)
  keys : ∀ s k, K' s = some (q ++ k) ↔ K s = some (q ++ k)

theorem NodeSound.transport (ns : NodeSound F K q n) (h : Same F F' K K' q) :
    NodeSound F' K' q n where
  floor := by
    have e := h.floor []
    simp only [List.append_nil] at e
    rw [ns.floor, e]
  le_max k := by
    rw [h.floor k]
    exact ns.le_max k
  max_attained := by
    rcases ns.max_attained with e | ⟨k, e⟩
    · exact Or.inl e
    · exact Or.inr ⟨k, by rw [h.floor k]; exact e⟩
  here s := by
    have e := h.keys s []
    simp only [List.append_nil] at e
    rw [ns.here s, e]
  below s := by
    rw [ns.below s]
    exact ⟨fun ⟨k, hk⟩ => ⟨k, (h.keys s k).mpr hk⟩, fun ⟨k, hk⟩ => ⟨k, (h.keys s k).mp hk⟩⟩

theorem Vacant.transport (z : Vacant F K q) (h : Same F F' K K' q) : Vacant F' K' q where
  no_floor k := by
    rw [h.floor k]
    exact z.no_floor k
  no_key s k e := z.no_key s k ((h.keys s k).mp e)

theorem Good.transport (g : Good t F K q) (ht : t' q = t q) (h : Same F F' K K' q) :
    Good t' F' K' q := by
  cases e : t q with
  | none => exact Good.mk_vacant (ht.trans e) ((g.vacant e).transport h)
  | some n => exact Good.mk_present (ht.trans e) ((g.present e).transport h)

theorem Good.congr (g : Good t F K q) (ht : t' q = t q) : Good t' F K q :=
  g.transport ht ⟨fun _ => rfl, fun _ _ => Iff.rfl⟩

end Good

theorem Vacant.empty {F : List Nat → Nat} {K : Nat → Option (List Nat)} {q : List Nat}
    (z : Vacant F K q) : NodeSound F K q Node.empty where
  floor := by
    have e := z.no_floor []
    simp only [List.append_nil] at e
    exact e.symm
  le_max k := Nat.le_of_eq (z.no_floor k)
  max_attained := Or.inl rfl
  here s := ⟨fun h => False.elim h,
    fun e => absurd (by rw [List.append_nil]; exact e) (z.no_key s [])⟩
  below s := ⟨fun h => False.elim h, fun ⟨k, e⟩ => absurd e (z.no_key s k)⟩

theorem Vacant.extend {F : List Nat → Nat} {K : Nat → Option (List Nat)} {r q : List Nat}
    (z : Vacant F K r) (h : Under r q) : Vacant F K q := by
  obtain ⟨j, rfl⟩ := h
  exact { no_floor := fun k => by rw [List.append_assoc]; exact z.no_floor _
          no_key := fun s k e => z.no_key s (j ++ k) (by rw [← List.append_assoc]; exact e) }

/-! ## `Prefix::visit` -/

/-- `[lo, lo + n)` in ascending order. -/
def upto (lo : Nat) : Nat → List Nat
  | 0 => []
  | n + 1 => lo :: upto (lo + 1) n

theorem mem_upto {b lo n : Nat} : b ∈ upto lo n ↔ lo ≤ b ∧ b < lo + n := by
  induction n generalizing lo with
  | zero => simp [upto] <;> omega
  | succ n ih =>
    simp only [upto, List.mem_cons, ih]
    constructor
    · intro h; omega
    · intro h; omega

/-- `self.children.range(first..=last)`: the present children, by byte. -/
def children (t : Trie) (p : List Nat) (lo hi : Nat) : List Nat :=
  (upto lo (hi + 1 - lo)).filter (fun b => (t (p ++ [b])).isSome)

theorem mem_children {t : Trie} {p : List Nat} {lo hi b : Nat} :
    b ∈ children t p lo hi ↔ (lo ≤ b ∧ b ≤ hi) ∧ (t (p ++ [b])).isSome = true := by
  unfold children
  rw [List.mem_filter, mem_upto]
  constructor
  · rintro ⟨⟨h1, h2⟩, h3⟩
    exact ⟨⟨h1, by omega⟩, h3⟩
  · rintro ⟨⟨h1, h2⟩, h3⟩
    exact ⟨⟨h1, by omega⟩, h3⟩

/-- `Prefix::visit` at the node `p`: the list of `(set, max)` arguments of the
callback, in call order. `fuel` bounds the depth; `visit_fuel` shows that any
`fuel > span start stop` gives the unbounded recursion's result. -/
def visit (t : Trie) : Nat → List Nat → List Nat → Option (List Nat) → List ((Nat → Prop) × Nat)
  | 0, _, _, _ => []
  | fuel + 1, p, start, stop =>
    match t p with
    | none => []
    | some n =>
      if stop = some [] then []
      else if start = [] ∧ stop = none then [(n.sequences, n.maxFloor)]
      else (if start = [] then [(n.onKey, n.floor)] else []) ++
        (children t p (lowByte start) (highByte stop)).flatMap
          (fun b => visit t fuel (p ++ [b]) (stripStart start b) (stripStop stop b))

theorem visit_none {t : Trie} {fuel : Nat} {p start : List Nat} {stop : Option (List Nat)}
    (h : t p = none) : visit t (fuel + 1) p start stop = [] := by
  simp only [visit, h]

theorem visit_some {t : Trie} {fuel : Nat} {p start : List Nat} {stop : Option (List Nat)}
    {n : Node} (h : t p = some n) :
    visit t (fuel + 1) p start stop =
      if stop = some [] then []
      else if start = [] ∧ stop = none then [(n.sequences, n.maxFloor)]
      else (if start = [] then [(n.onKey, n.floor)] else []) ++
        (children t p (lowByte start) (highByte stop)).flatMap
          (fun b => visit t fuel (p ++ [b]) (stripStart start b) (stripStop stop b)) := by
  simp only [visit, h]

def stopLen : Option (List Nat) → Nat
  | none => 0
  | some e => e.length

/-- Every recursive call shortens `start` or `end`. -/
def span (start : List Nat) (stop : Option (List Nat)) : Nat := start.length + stopLen stop

theorem span_strip {start : List Nat} {stop : Option (List Nat)} (h1 : stop ≠ some [])
    (h2 : ¬ (start = [] ∧ stop = none)) (b : Nat) :
    span (stripStart start b) (stripStop stop b) < span start stop := by
  unfold span
  cases start with
  | nil =>
    cases stop with
    | none => exact (h2 ⟨rfl, rfl⟩).elim
    | some l =>
      cases l with
      | nil => exact (h1 rfl).elim
      | cons e es =>
        by_cases x : e = b
        · simp [stripStart, stripStop, stopLen, x] <;> omega
        · simp [stripStart, stripStop, stopLen, x] <;> omega
  | cons s ss =>
    have hs : (stripStart (s :: ss) b).length ≤ ss.length := by
      by_cases x : s = b <;> simp [stripStart, x]
    have ht : stopLen (stripStop stop b) ≤ stopLen stop := by
      cases stop with
      | none => simp [stripStop, stopLen]
      | some l =>
        cases l with
        | nil => simp [stripStop, stopLen]
        | cons e es => by_cases x : e = b <;> simp [stripStop, stopLen, x]
    simp only [List.length_cons]
    omega

theorem visit_fuel (t : Trie) : ∀ fuel fuel' p start stop, span start stop < fuel →
    span start stop < fuel' → visit t fuel p start stop = visit t fuel' p start stop := by
  intro fuel
  induction fuel with
  | zero => intro _ _ _ _ h; exact absurd h (Nat.not_lt_zero _)
  | succ fuel ih =>
    intro fuel' p start stop h h'
    cases fuel' with
    | zero => exact absurd h' (Nat.not_lt_zero _)
    | succ fuel' =>
      cases hp : t p with
      | none => rw [visit_none hp, visit_none hp]
      | some n =>
        rw [visit_some hp, visit_some hp]
        by_cases h1 : stop = some []
        · rw [if_pos h1, if_pos h1]
        · rw [if_neg h1, if_neg h1]
          by_cases h2 : start = [] ∧ stop = none
          · rw [if_pos h2, if_pos h2]
          · rw [if_neg h2, if_neg h2]
            have e : (fun b => visit t fuel (p ++ [b]) (stripStart start b) (stripStop stop b)) =
                (fun b => visit t fuel' (p ++ [b]) (stripStart start b) (stripStop stop b)) := by
              funext b
              exact ih fuel' _ _ _
                (Nat.lt_of_lt_of_le (span_strip h1 h2 b) (Nat.le_of_lt_succ h))
                (Nat.lt_of_lt_of_le (span_strip h1 h2 b) (Nat.le_of_lt_succ h'))
            rw [e]

theorem upto_sorted : ∀ (n lo : Nat), (upto lo n).Pairwise (· < ·)
  | 0, _ => List.Pairwise.nil
  | n + 1, lo => List.pairwise_cons.mpr
      ⟨fun _ hb => Nat.lt_of_succ_le (mem_upto.mp hb).1, upto_sorted n (lo + 1)⟩

/-- `BTreeMap::range` yields each present child once, by ascending byte. -/
theorem children_sorted (t : Trie) (p : List Nat) (lo hi : Nat) :
    (children t p lo hi).Pairwise (· < ·) := by
  unfold children
  exact List.Pairwise.sublist (List.filter_sublist ..) (upto_sorted _ _)

/-- The callbacks of distinct children never relate their sets when no two
children are related. -/
theorem pairwise_flatMap_of {β : Type} {R : β → β → Prop} (f : Nat → List β) :
    ∀ l : List Nat, l.Pairwise (· < ·) → (∀ a ∈ l, (f a).Pairwise R) →
      (∀ a b, a < b → ∀ x ∈ f a, ∀ y ∈ f b, R x y) → (l.flatMap f).Pairwise R
  | [], _, _, _ => by simp
  | a :: l, hl, hf, cross => by
    have e : (a :: l).flatMap f = f a ++ l.flatMap f := by simp
    have hl' := List.pairwise_cons.mp hl
    rw [e, List.pairwise_append]
    refine ⟨hf a (List.mem_cons.mpr (Or.inl rfl)),
      pairwise_flatMap_of f l hl'.2 (fun b hb => hf b (List.mem_cons.mpr (Or.inr hb))) cross, ?_⟩
    intro x hx y hy
    obtain ⟨b, hb, hy⟩ := List.mem_flatMap.mp hy
    exact cross a b (hl'.1 b hb) x hx y hy

/-- What `visit` hands its callback at `p`, against the content below `p`. -/
structure Visits (F : List Nat → Nat) (K : Nat → Option (List Nat)) (p start : List Nat)
    (stop : Option (List Nat)) (V : List ((Nat → Prop) × Nat)) : Prop where
  seqs : ∀ s, (∃ v ∈ V, v.1 s) ↔ ∃ k, K s = some (p ++ k) ∧ InRange start stop k
  bounded : ∀ k, InRange start stop k → F (p ++ k) = 0 ∨ ∃ v ∈ V, F (p ++ k) ≤ v.2
  attained : ∀ v ∈ V, v.2 = 0 ∨ ∃ k, InRange start stop k ∧ F (p ++ k) = v.2
  /-- No sequence is in two handed-over sets: each sequence has one key
  (`RangeIndex::insert` refuses a held sequence), and the sets are an exact key
  and the subtrees of distinct children. -/
  disjoint : V.Pairwise (fun v w => ∀ s, v.1 s → ¬ w.1 s)

/-- The walk invariant: each call at `p` with the stripped interval visits
exactly the keys below `p` inside it. -/
theorem visit_visits {t : Trie} {F : List Nat → Nat} {K : Nat → Option (List Nat)}
    (hs : Sound t F K) (hb : Bytes F K) :
    ∀ fuel p start stop, span start stop < fuel →
      Visits F K p start stop (visit t fuel p start stop) := by
  intro fuel
  induction fuel with
  | zero => intro _ _ _ h; exact absurd h (Nat.not_lt_zero _)
  | succ fuel ih =>
    intro p start stop hspan
    cases hp : t p with
    | none =>
      rw [visit_none hp]
      have z := hs.vacant hp
      refine ⟨fun s => ⟨?_, ?_⟩, fun k _ => Or.inl (z.no_floor k), ?_, List.Pairwise.nil⟩
      · rintro ⟨v, hv, _⟩
        simp at hv
      · rintro ⟨k, hk, _⟩
        exact absurd hk (z.no_key s k)
      · intro v hv
        simp at hv
    | some n =>
      have ns := hs.present hp
      rw [visit_some hp]
      by_cases h1 : stop = some []
      · rw [if_pos h1]
        refine ⟨fun s => ⟨?_, ?_⟩, ?_, ?_, List.Pairwise.nil⟩
        · rintro ⟨v, hv, _⟩
          simp at hv
        · rintro ⟨k, _, hr⟩
          rw [h1] at hr
          exact absurd hr (not_inRange_empty_stop _ _)
        · intro k hr
          rw [h1] at hr
          exact absurd hr (not_inRange_empty_stop _ _)
        · intro v hv
          simp at hv
      · rw [if_neg h1]
        by_cases h2 : start = [] ∧ stop = none
        · rw [if_pos h2]
          obtain ⟨rfl, rfl⟩ := h2
          refine ⟨fun s => ⟨?_, ?_⟩, fun k _ => Or.inr ⟨_, List.mem_singleton.mpr rfl, ns.le_max k⟩, ?_,
            List.pairwise_cons.mpr ⟨fun _ mem => by simp at mem, List.Pairwise.nil⟩⟩
          · rintro ⟨v, hv, hsv⟩
            rw [List.mem_singleton] at hv
            subst hv
            obtain ⟨k, hk⟩ := (ns.below s).mp hsv
            exact ⟨k, hk, inRange_all k⟩
          · rintro ⟨k, hk, _⟩
            exact ⟨_, List.mem_singleton.mpr rfl, (ns.below s).mpr ⟨k, hk⟩⟩
          · intro v hv
            rw [List.mem_singleton] at hv
            subst hv
            rcases ns.max_attained with e | ⟨k, e⟩
            · exact Or.inl e
            · exact Or.inr ⟨k, inRange_all k, e⟩
        · rw [if_neg h2]
          have child : ∀ b, Visits F K (p ++ [b]) (stripStart start b) (stripStop stop b)
              (visit t fuel (p ++ [b]) (stripStart start b) (stripStop stop b)) := fun b =>
            ih _ _ _ (Nat.lt_of_lt_of_le (span_strip h1 h2 b) (Nat.le_of_lt_succ hspan))
          have memH : ∀ v, v ∈ (if start = [] then [(n.onKey, n.floor)] else []) ↔
              start = [] ∧ v = (n.onKey, n.floor) := by
            intro v
            by_cases h : start = [] <;> simp [h]
          refine ⟨fun s => ⟨?_, ?_⟩, ?_, ?_, ?_⟩
          · rintro ⟨v, hv, hsv⟩
            rcases List.mem_append.mp hv with hv | hv
            · obtain ⟨hst, rfl⟩ := (memH v).mp hv
              refine ⟨[], ?_, (inRange_nil h1).mpr hst⟩
              rw [List.append_nil]
              exact (ns.here s).mp hsv
            · obtain ⟨b, hbc, hv⟩ := List.mem_flatMap.mp hv
              obtain ⟨⟨lo, hi⟩, _⟩ := mem_children.mp hbc
              obtain ⟨k, hk, hr⟩ := ((child b).seqs s).mp ⟨v, hv, hsv⟩
              refine ⟨b :: k, by rw [← app_cons]; exact hk, ?_⟩
              exact (inRange_cons h1 (byte_of_high hi) k).mpr ⟨⟨lo, hi⟩, hr⟩
          · rintro ⟨k, hk, hr⟩
            cases k with
            | nil =>
              have hst := (inRange_nil h1).mp hr
              refine ⟨(n.onKey, n.floor),
                List.mem_append.mpr (Or.inl ((memH _).mpr ⟨hst, rfl⟩)), ?_⟩
              rw [List.append_nil] at hk
              exact (ns.here s).mpr hk
            | cons b k =>
              have hb256 : b < 256 := hb.key s _ hk b (by simp)
              obtain ⟨⟨lo, hi⟩, hr'⟩ := (inRange_cons h1 (fun _ => hb256) k).mp hr
              cases hc : t (p ++ [b]) with
              | none =>
                exact absurd (by rw [app_cons]; exact hk) ((hs.vacant hc).no_key s k)
              | some c =>
                have hbc : b ∈ children t p (lowByte start) (highByte stop) :=
                  mem_children.mpr ⟨⟨lo, hi⟩, by simp [hc]⟩
                obtain ⟨v, hv, hsv⟩ :=
                  ((child b).seqs s).mpr ⟨k, by rw [app_cons]; exact hk, hr'⟩
                exact ⟨v, List.mem_append.mpr (Or.inr (List.mem_flatMap.mpr ⟨b, hbc, hv⟩)), hsv⟩
          · intro k hr
            cases k with
            | nil =>
              refine Or.inr ⟨(n.onKey, n.floor),
                List.mem_append.mpr (Or.inl ((memH _).mpr ⟨(inRange_nil h1).mp hr, rfl⟩)), ?_⟩
              simp [ns.floor]
            | cons b k =>
              by_cases hz : F (p ++ b :: k) = 0
              · exact Or.inl hz
              · have hb256 : b < 256 := hb.floor _ hz b (by simp)
                obtain ⟨⟨lo, hi⟩, hr'⟩ := (inRange_cons h1 (fun _ => hb256) k).mp hr
                cases hc : t (p ++ [b]) with
                | none =>
                  exact Or.inl (by rw [← app_cons]; exact (hs.vacant hc).no_floor k)
                | some c =>
                  have hbc : b ∈ children t p (lowByte start) (highByte stop) :=
                    mem_children.mpr ⟨⟨lo, hi⟩, by simp [hc]⟩
                  rcases (child b).bounded k hr' with h0 | ⟨v, hv, hle⟩
                  · exact Or.inl (by rw [← app_cons]; exact h0)
                  · exact Or.inr ⟨v,
                      List.mem_append.mpr (Or.inr (List.mem_flatMap.mpr ⟨b, hbc, hv⟩)),
                      by rw [← app_cons]; exact hle⟩
          · intro v hv
            rcases List.mem_append.mp hv with hv | hv
            · obtain ⟨hst, rfl⟩ := (memH v).mp hv
              exact Or.inr ⟨[], (inRange_nil h1).mpr hst, by simp [ns.floor]⟩
            · obtain ⟨b, hbc, hv⟩ := List.mem_flatMap.mp hv
              obtain ⟨⟨lo, hi⟩, _⟩ := mem_children.mp hbc
              rcases (child b).attained v hv with h0 | ⟨k, hr, hf⟩
              · exact Or.inl h0
              · exact Or.inr ⟨b :: k, (inRange_cons h1 (byte_of_high hi) k).mpr ⟨⟨lo, hi⟩, hr⟩,
                  by rw [← app_cons]; exact hf⟩
          · rw [List.pairwise_append]
            refine ⟨?_, ?_, ?_⟩
            · by_cases h : start = []
              · rw [if_pos h]
                exact List.pairwise_cons.mpr ⟨fun _ mem => by simp at mem, List.Pairwise.nil⟩
              · rw [if_neg h]
                exact List.Pairwise.nil
            · refine pairwise_flatMap_of _ _ (children_sorted t p _ _) (fun b _ => (child b).disjoint) ?_
              intro b c hbc x hx y hy s hxs hys
              obtain ⟨k, hk, _⟩ := ((child b).seqs s).mp ⟨x, hx, hxs⟩
              obtain ⟨j, hj, _⟩ := ((child c).seqs s).mp ⟨y, hy, hys⟩
              rw [app_cons] at hk
              rw [app_cons] at hj
              have e : b :: k = c :: j := List.append_cancel_left (Option.some.inj (hk.symm.trans hj))
              injection e with hb _
              exact Nat.ne_of_lt hbc hb
            · intro x hx y hy s hxs hys
              obtain ⟨_, rfl⟩ := (memH x).mp hx
              obtain ⟨b, _, hy⟩ := List.mem_flatMap.mp hy
              obtain ⟨k, hk, _⟩ := ((child b).seqs s).mp ⟨y, hy, hys⟩
              have hp' := (ns.here s).mp hxs
              rw [app_cons] at hk
              exact snoc_ne p b k (Option.some.inj (hk.symm.trans hp'))

/-! ## `children.range(first..=last)` never panics -/

/-- `BTreeMap::range` panics when its start exceeds its end. -/
def panics (t : Trie) : Nat → List Nat → List Nat → Option (List Nat) → Prop
  | 0, _, _, _ => False
  | fuel + 1, p, start, stop =>
    match t p with
    | none => False
    | some _ => stop ≠ some [] ∧ ¬ (start = [] ∧ stop = none) ∧
        (highByte stop < lowByte start ∨
          ∃ b ∈ children t p (lowByte start) (highByte stop),
            panics t fuel (p ++ [b]) (stripStart start b) (stripStop stop b))

/-- What the walk keeps of `FeedKeyRange::valid` (`start < end`). -/
abbrev RangeOk (start : List Nat) (stop : Option (List Nat)) : Prop :=
  ∀ e, stop = some e → start ≠ [] → e ≠ [] → LexLt start e

theorem rangeOk_of_valid {start : List Nat} {stop : Option (List Nat)}
    (h : ∀ e, stop = some e → LexLt start e) : RangeOk start stop :=
  fun e he _ _ => h e he

theorem rangeOk_le {start : List Nat} {stop : Option (List Nat)} (h : RangeOk start stop)
    (hs : ∀ x ∈ start, x < 256) (h1 : stop ≠ some []) : lowByte start ≤ highByte stop := by
  cases start with
  | nil => exact Nat.zero_le _
  | cons s ss =>
    have hs' : s < 256 := hs s (List.mem_cons.mpr (Or.inl rfl))
    cases stop with
    | none =>
      simp only [lowByte, highByte]
      omega
    | some e =>
      cases e with
      | nil => exact (h1 rfl).elim
      | cons e0 es =>
        have hl := (lexLt_cons_cons s e0 ss es).mp (h (e0 :: es) rfl (by simp) (by simp))
        simp only [lowByte, highByte]
        rcases hl with hl | ⟨hl, _⟩ <;> omega

theorem rangeOk_strip {start : List Nat} {stop : Option (List Nat)} (h : RangeOk start stop)
    (b : Nat) : RangeOk (stripStart start b) (stripStop stop b) := by
  intro e he hs _
  cases start with
  | nil => exact (hs (by simp [stripStart])).elim
  | cons s ss =>
    cases stop with
    | none => simp [stripStop] at he
    | some f =>
      cases f with
      | nil => simp [stripStop] at he
      | cons f0 fs =>
        by_cases hsb : s = b
        · by_cases hfb : f0 = b
          · have e1 : stripStart (s :: ss) b = ss := by simp [stripStart, hsb]
            have e2 : stripStop (some (f0 :: fs)) b = some fs := by simp [stripStop, hfb]
            rw [e1]
            rw [e2] at he
            have hl := (lexLt_cons_cons s f0 ss fs).mp (h (f0 :: fs) rfl (by simp) (by simp))
            rw [← Option.some.inj he]
            rcases hl with hl | ⟨_, hl⟩
            · omega
            · exact hl
          · have e2 : stripStop (some (f0 :: fs)) b = none := by simp [stripStop, hfb]
            rw [e2] at he
            cases he
        · have e1 : stripStart (s :: ss) b = [] := by simp [stripStart, hsb]
          exact (hs e1).elim

theorem bytes_stripStart {start : List Nat} (h : ∀ x ∈ start, x < 256) (b : Nat) :
    ∀ x ∈ stripStart start b, x < 256 := by
  intro x hx
  cases start with
  | nil => simp [stripStart] at hx
  | cons s ss =>
    by_cases hsb : s = b
    · have e1 : stripStart (s :: ss) b = ss := by simp [stripStart, hsb]
      rw [e1] at hx
      exact h x (List.mem_cons.mpr (Or.inr hx))
    · have e1 : stripStart (s :: ss) b = [] := by simp [stripStart, hsb]
      rw [e1] at hx
      simp at hx

theorem visit_never_panics (t : Trie) : ∀ fuel p start stop, RangeOk start stop →
    (∀ x ∈ start, x < 256) → ¬ panics t fuel p start stop := by
  intro fuel
  induction fuel with
  | zero => intro _ _ _ _ _ h; simp [panics] at h
  | succ fuel ih =>
    intro p start stop hr hb h
    cases hp : t p with
    | none => simp [panics, hp] at h
    | some n =>
      simp only [panics, hp] at h
      obtain ⟨h1, _, h3⟩ := h
      rcases h3 with h3 | ⟨b, _, h3⟩
      · have := rangeOk_le hr hb h1
        omega
      · exact ih _ _ _ (rangeOk_strip hr b) (bytes_stripStart hb b) h3

/-! ## Maxima -/

def foldMax {α : Type} (g : α → Nat) (init : Nat) (l : List α) : Nat :=
  l.foldl (fun m x => max m (g x)) init

theorem foldMax_spec {α : Type} (g : α → Nat) (l : List α) : ∀ init : Nat,
    init ≤ foldMax g init l ∧ (∀ x ∈ l, g x ≤ foldMax g init l) ∧
      (foldMax g init l = init ∨ ∃ x ∈ l, foldMax g init l = g x) := by
  induction l with
  | nil => intro init; exact ⟨Nat.le_refl _, fun x hx => by simp at hx, Or.inl rfl⟩
  | cons y ys ih =>
    intro init
    have e : foldMax g init (y :: ys) = foldMax g (max init (g y)) ys := rfl
    rw [e]
    obtain ⟨h1, h2, h3⟩ := ih (max init (g y))
    refine ⟨Nat.le_trans (Nat.le_max_left _ _) h1, ?_, ?_⟩
    · intro x hx
      rcases List.mem_cons.mp hx with rfl | hx
      · exact Nat.le_trans (Nat.le_max_right _ _) h1
      · exact h2 x hx
    · rcases h3 with h | ⟨x, hx, h⟩
      · rw [h]
        rcases Nat.le_total init (g y) with hle | hle
        · exact Or.inr ⟨y, List.mem_cons.mpr (Or.inl rfl), Nat.max_eq_right hle⟩
        · exact Or.inl (Nat.max_eq_left hle)
      · exact Or.inr ⟨x, List.mem_cons.mpr (Or.inr hx), h⟩

/-- A characterization of the maximum pins one value. -/
theorem sup_unique {P : List Nat → Prop} {G : List Nat → Nat} {v w : Nat}
    (hv : (∀ k, P k → G k ≤ v) ∧ (v = 0 ∨ ∃ k, P k ∧ G k = v))
    (hw : (∀ k, P k → G k ≤ w) ∧ (w = 0 ∨ ∃ k, P k ∧ G k = w)) : v = w := by
  have h1 : v ≤ w := by
    rcases hv.2 with h | ⟨k, hk, e⟩
    · omega
    · rw [← e]; exact hw.1 k hk
  have h2 : w ≤ v := by
    rcases hw.2 with h | ⟨k, hk, e⟩
    · omega
    · rw [← e]; exact hv.1 k hk
  omega

/-! ## Mutations -/

/-- `entry(byte).or_default()`: the node at `p`, or a fresh default. -/
def nodeAt (t : Trie) (p : List Nat) : Node := (t p).getD Node.empty

def putAt (t : Trie) (p : List Nat) (n : Node) : Trie := fun q => if q = p then some n else t q

theorem putAt_self {t : Trie} {p : List Nat} {n : Node} : putAt t p n p = some n := by
  simp [putAt]

theorem putAt_ne {t : Trie} {p q : List Nat} {n : Node} (h : q ≠ p) : putAt t p n q = t q := by
  simp [putAt, h]

open Classical in
/-- `children.remove(&byte)` drops the child and everything below it. -/
noncomputable def dropBelow (t : Trie) (r : List Nat) : Trie :=
  fun q => if Under r q then none else t q

def Node.isEmpty (c : Node) : Prop := (∀ s, ¬ c.sequences s) ∧ c.maxFloor = 0

open Classical in
/-- `Prefix::reclaim(byte)`. The child exists at every call site. -/
noncomputable def reclaim (t : Trie) (p : List Nat) (b : Nat) : Trie :=
  match t (p ++ [b]) with
  | some c => if c.isEmpty then dropBelow t (p ++ [b]) else t
  | none => t

def Node.addSeq (n : Node) (seq : Nat) : Node :=
  ⟨n.floor, n.maxFloor, n.onKey, fun s => s = seq ∨ n.sequences s⟩

def Node.addOnKey (n : Node) (seq : Nat) : Node :=
  ⟨n.floor, n.maxFloor, fun s => s = seq ∨ n.onKey s, n.sequences⟩

def Node.delSeq (n : Node) (seq : Nat) : Node :=
  ⟨n.floor, n.maxFloor, n.onKey, fun s => s ≠ seq ∧ n.sequences s⟩

def Node.delOnKey (n : Node) (seq : Nat) : Node :=
  ⟨n.floor, n.maxFloor, fun s => s ≠ seq ∧ n.onKey s, n.sequences⟩

def Node.withFloor (n : Node) (f : Nat) : Node := ⟨f, n.maxFloor, n.onKey, n.sequences⟩

def Node.withMax (n : Node) (m : Nat) : Node := ⟨n.floor, m, n.onKey, n.sequences⟩

def childVal (t : Trie) (p : List Nat) (b : Nat) : Nat :=
  match t (p ++ [b]) with
  | some c => c.maxFloor
  | none => 0

/-- `children.values().map(|c| c.max_floor).fold(self.floor, u64::max)`; an
absent byte adds 0, which leaves the maximum unchanged. -/
@[irreducible] def childMax (t : Trie) (p : List Nat) (floor : Nat) : Nat :=
  foldMax (childVal t p) floor (List.range 256)

def recompute (t : Trie) (p : List Nat) (n : Node) : Trie :=
  putAt t p (n.withMax (childMax t p n.floor))

/-- `Prefix::insert`. The node's own `sequences.insert` touches only `p` and
commutes with the descent, so the model applies it after. -/
def insertAt (seq : Nat) (t : Trie) : List Nat → List Nat → Trie
  | p, [] => putAt t p (((nodeAt t p).addSeq seq).addOnKey seq)
  | p, b :: rest =>
    let t2 := insertAt seq t (p ++ [b]) rest
    putAt t2 p ((nodeAt t2 p).addSeq seq)

/-- `Prefix::remove`: the child's removal, `reclaim(byte)`, and the node's own
`sequences.remove` (which commutes with both). -/
noncomputable def removeAt (seq : Nat) (t : Trie) : List Nat → List Nat → Trie
  | p, [] => putAt t p (((nodeAt t p).delSeq seq).delOnKey seq)
  | p, b :: rest =>
    let t3 := reclaim (removeAt seq t (p ++ [b]) rest) p b
    putAt t3 p ((nodeAt t3 p).delSeq seq)

/-- `Prefix::set_floor`: descend, `reclaim(byte)`, then recompute `max_floor`. -/
noncomputable def setFloorAt (f : Nat) (t : Trie) : List Nat → List Nat → Trie
  | p, [] => recompute t p ((nodeAt t p).withFloor f)
  | p, b :: rest =>
    let t3 := reclaim (setFloorAt f t (p ++ [b]) rest) p b
    recompute t3 p (nodeAt t3 p)

def upd (K : Nat → Option (List Nat)) (seq : Nat) (v : Option (List Nat)) :
    Nat → Option (List Nat) :=
  fun s => if s = seq then v else K s

def updF (F : List Nat → Nat) (key : List Nat) (f : Nat) : List Nat → Nat :=
  fun k => if k = key then f else F k

section Mutations
open Classical
variable {t : Trie} {F F' : List Nat → Nat} {K K' : Nat → Option (List Nat)}

theorem upd_self {seq : Nat} {v : Option (List Nat)} : upd K seq v seq = v := by
  simp [upd]

theorem upd_ne {s seq : Nat} {v : Option (List Nat)} (h : s ≠ seq) : upd K seq v s = K s := by
  simp [upd, h]

theorem updF_self {key : List Nat} {f : Nat} : updF F key f key = f := by
  simp [updF]

theorem updF_ne {k key : List Nat} {f : Nat} (h : k ≠ key) : updF F key f k = F k := by
  simp [updF, h]

/-- Updating one sequence's key leaves the content below `q` alone when
neither its old nor its new key is below `q`. -/
theorem upd_off {seq : Nat} {v : Option (List Nat)} {q : List Nat}
    (hold : ∀ k, K seq ≠ some (q ++ k)) (hnew : ∀ k, v ≠ some (q ++ k)) (s : Nat) (k : List Nat) :
    upd K seq v s = some (q ++ k) ↔ K s = some (q ++ k) := by
  by_cases h : s = seq
  · rw [h, upd_self]
    exact ⟨fun e => (hnew k e).elim, fun e => (hold k e).elim⟩
  · rw [upd_ne h]

theorem Sound.atNode (hs : Sound t F K) (p : List Nat) : NodeSound F K p (nodeAt t p) := by
  unfold nodeAt
  cases e : t p with
  | none => exact (hs.vacant e).empty
  | some n => exact hs.present e

theorem NodeSound.vacant_of_empty {r : List Nat} {c : Node} (ns : NodeSound F K r c)
    (he : c.isEmpty) : Vacant F K r := by
  obtain ⟨h1, h2⟩ := he
  exact { no_floor := fun k => by have := ns.le_max k; rw [h2] at this; omega
          no_key := fun s k e => h1 s ((ns.below s).mpr ⟨k, e⟩) }

/-- The last step at `p` writes `p` only. -/
theorem base_good {p : List Nat} {n' : Node} (hs : Sound t F K)
    (same : ∀ c j, Same F F' K K' (p ++ c :: j)) (node : NodeSound F' K' p n') :
    (∀ q, ¬ Under p q → putAt t p n' q = t q) ∧
      (∀ q, Under p q → Good (putAt t p n') F' K' q) := by
  constructor
  · intro q hq
    exact putAt_ne (fun e => hq (by rw [e]; exact Under.refl p))
  · intro q hq
    rcases under_cases hq with rfl | ⟨c, j, rfl⟩
    · exact Good.mk_present putAt_self node
    · exact (hs _).transport (putAt_ne (snoc_ne p c j)) (same c j)

/-- A step at `p` after the descent into byte `b` (`t2`) and an optional
reclaim (`t3`): siblings keep their nodes and content. -/
theorem step_good {t2 t3 : Trie} {p : List Nat} {b : Nat} {n' : Node}
    (hs : Sound t F K)
    (off2 : ∀ q, ¬ Under (p ++ [b]) q → t2 q = t q)
    (off3 : ∀ q, ¬ Under (p ++ [b]) q → t3 q = t2 q)
    (on3 : ∀ q, Under (p ++ [b]) q → Good t3 F' K' q)
    (same : ∀ c j, c ≠ b → Same F F' K K' (p ++ c :: j))
    (node : NodeSound F' K' p n') :
    (∀ q, ¬ Under p q → putAt t3 p n' q = t q) ∧
      (∀ q, Under p q → Good (putAt t3 p n') F' K' q) := by
  constructor
  · intro q hq
    have hne : q ≠ p := fun e => hq (by rw [e]; exact Under.refl p)
    have hq' : ¬ Under (p ++ [b]) q := fun h => hq h.of_snoc
    rw [putAt_ne hne, off3 q hq', off2 q hq']
  · intro q hq
    rcases under_cases hq with rfl | ⟨c, j, rfl⟩
    · exact Good.mk_present putAt_self node
    · by_cases hcb : c = b
      · subst hcb
        exact Good.congr (on3 _ (under_snoc_iff.mpr rfl)) (putAt_ne (snoc_ne _ _ _))
      · have hn : ¬ Under (p ++ [b]) (p ++ c :: j) := fun h => hcb (under_snoc_iff.mp h)
        exact (hs _).transport ((putAt_ne (snoc_ne p c j)).trans ((off3 _ hn).trans (off2 _ hn)))
          (same c j hcb)

/-- `reclaim` drops the child only when nothing is below it. -/
theorem reclaim_good {t2 : Trie} {p : List Nat} {b : Nat}
    (on2 : ∀ q, Under (p ++ [b]) q → Good t2 F K q) :
    (∀ q, ¬ Under (p ++ [b]) q → reclaim t2 p b q = t2 q) ∧
      (∀ q, Under (p ++ [b]) q → Good (reclaim t2 p b) F K q) := by
  by_cases hd : ∃ c, t2 (p ++ [b]) = some c ∧ c.isEmpty
  · obtain ⟨c, hc, he⟩ := hd
    have e : reclaim t2 p b = dropBelow t2 (p ++ [b]) := by
      simp only [reclaim, hc]
      exact if_pos he
    rw [e]
    have z : Vacant F K (p ++ [b]) :=
      ((on2 _ (Under.refl _)).present hc).vacant_of_empty he
    constructor
    · intro q hq
      exact if_neg hq
    · intro q hq
      exact Good.mk_vacant (if_pos hq) (z.extend hq)
  · have e : reclaim t2 p b = t2 := by
      cases hc : t2 (p ++ [b]) with
      | none => simp only [reclaim, hc]
      | some c =>
        have he : ¬ c.isEmpty := fun he => hd ⟨c, hc, he⟩
        simp only [reclaim, hc]
        exact if_neg he
    rw [e]
    exact ⟨fun _ _ => rfl, on2⟩

/-! ### `insert` -/

theorem NodeSound.insert_here {p : List Nat} {n : Node} {seq : Nat} (g : NodeSound F K p n) :
    NodeSound F (upd K seq (some p)) p ((n.addSeq seq).addOnKey seq) where
  floor := g.floor
  le_max := g.le_max
  max_attained := g.max_attained
  here s := by
    show (s = seq ∨ n.onKey s) ↔ upd K seq (some p) s = some p
    by_cases h : s = seq
    · rw [h, upd_self]
      exact ⟨fun _ => rfl, fun _ => Or.inl rfl⟩
    · rw [upd_ne h, ← g.here s]
      exact ⟨fun e => e.resolve_left h, Or.inr⟩
  below s := by
    show (s = seq ∨ n.sequences s) ↔ ∃ k, upd K seq (some p) s = some (p ++ k)
    by_cases h : s = seq
    · rw [h]
      exact ⟨fun _ => ⟨[], by rw [upd_self, List.append_nil]⟩, fun _ => Or.inl rfl⟩
    · simp only [upd_ne h]
      rw [← g.below s]
      exact ⟨fun e => e.resolve_left h, Or.inr⟩

theorem NodeSound.insert_above {p r : List Nat} {b : Nat} {n : Node} {seq : Nat}
    (g : NodeSound F K p n) (hnone : K seq = none) :
    NodeSound F (upd K seq (some (p ++ b :: r))) p (n.addSeq seq) where
  floor := g.floor
  le_max := g.le_max
  max_attained := g.max_attained
  here s := by
    show n.onKey s ↔ upd K seq (some (p ++ b :: r)) s = some p
    by_cases h : s = seq
    · rw [h, upd_self, g.here seq, hnone]
      exact ⟨fun e => (by cases e), fun e => absurd (Option.some.inj e) (snoc_ne p b r)⟩
    · rw [upd_ne h]
      exact g.here s
  below s := by
    show (s = seq ∨ n.sequences s) ↔ ∃ k, upd K seq (some (p ++ b :: r)) s = some (p ++ k)
    by_cases h : s = seq
    · rw [h]
      exact ⟨fun _ => ⟨b :: r, upd_self⟩, fun _ => Or.inl rfl⟩
    · simp only [upd_ne h]
      rw [← g.below s]
      exact ⟨fun e => e.resolve_left h, Or.inr⟩

theorem insertAt_good {seq : Nat} (hs : Sound t F K) (hnone : K seq = none) (key : List Nat) :
    ∀ rest p, p ++ rest = key →
      (∀ q, ¬ Under p q → insertAt seq t p rest q = t q) ∧
        (∀ q, Under p q → Good (insertAt seq t p rest) F (upd K seq (some key)) q)
  | [], p, he => by
    have e : key = p := by rw [← he, List.append_nil]
    subst e
    simp only [insertAt]
    exact base_good hs
      (fun c j => ⟨fun _ => rfl, upd_off (fun k h => by rw [hnone] at h; cases h)
        (fun k h => desc_ne _ c j k (Option.some.inj h))⟩)
      (hs.atNode _).insert_here
  | b :: r, p, he => by
    have ih := insertAt_good hs hnone key r (p ++ [b]) (by rw [← he]; simp)
    subst he
    have hp : ¬ Under (p ++ [b]) p := not_under_snoc_self
    have hn : nodeAt (insertAt seq t (p ++ [b]) r) p = nodeAt t p := by
      unfold nodeAt
      rw [ih.1 p hp]
    simp only [insertAt]
    rw [hn]
    exact step_good hs ih.1 (fun _ _ => rfl) ih.2
      (fun c j hcb => ⟨fun _ => rfl, upd_off (fun k h => by rw [hnone] at h; cases h)
        (fun k h => sib_ne hcb (Option.some.inj h))⟩)
      ((hs.atNode p).insert_above hnone)

/-! ### `remove` -/

theorem NodeSound.remove_here {p : List Nat} {n : Node} {seq : Nat} (g : NodeSound F K p n) :
    NodeSound F (upd K seq none) p ((n.delSeq seq).delOnKey seq) where
  floor := g.floor
  le_max := g.le_max
  max_attained := g.max_attained
  here s := by
    show (s ≠ seq ∧ n.onKey s) ↔ upd K seq none s = some p
    by_cases h : s = seq
    · rw [h, upd_self]
      exact ⟨fun e => absurd rfl e.1, fun e => by cases e⟩
    · rw [upd_ne h, ← g.here s]
      exact ⟨fun e => e.2, fun e => ⟨h, e⟩⟩
  below s := by
    show (s ≠ seq ∧ n.sequences s) ↔ ∃ k, upd K seq none s = some (p ++ k)
    by_cases h : s = seq
    · rw [h]
      exact ⟨fun e => absurd rfl e.1, fun ⟨k, e⟩ => by rw [upd_self] at e; cases e⟩
    · simp only [upd_ne h]
      rw [← g.below s]
      exact ⟨fun e => e.2, fun e => ⟨h, e⟩⟩

theorem NodeSound.remove_above {p r : List Nat} {b : Nat} {n : Node} {seq : Nat}
    (g : NodeSound F K p n) (hkey : K seq = some (p ++ b :: r)) :
    NodeSound F (upd K seq none) p (n.delSeq seq) where
  floor := g.floor
  le_max := g.le_max
  max_attained := g.max_attained
  here s := by
    show n.onKey s ↔ upd K seq none s = some p
    by_cases h : s = seq
    · rw [h, upd_self, g.here seq, hkey]
      exact ⟨fun e => absurd (Option.some.inj e) (snoc_ne p b r), fun e => by cases e⟩
    · rw [upd_ne h]
      exact g.here s
  below s := by
    show (s ≠ seq ∧ n.sequences s) ↔ ∃ k, upd K seq none s = some (p ++ k)
    by_cases h : s = seq
    · rw [h]
      exact ⟨fun e => absurd rfl e.1, fun ⟨k, e⟩ => by rw [upd_self] at e; cases e⟩
    · simp only [upd_ne h]
      rw [← g.below s]
      exact ⟨fun e => e.2, fun e => ⟨h, e⟩⟩

theorem removeAt_good {seq : Nat} {key : List Nat} (hs : Sound t F K) (hk : K seq = some key) :
    ∀ rest p, p ++ rest = key →
      (∀ q, ¬ Under p q → removeAt seq t p rest q = t q) ∧
        (∀ q, Under p q → Good (removeAt seq t p rest) F (upd K seq none) q)
  | [], p, he => by
    have e : key = p := by rw [← he, List.append_nil]
    subst e
    simp only [removeAt]
    exact base_good hs
      (fun c j => ⟨fun _ => rfl, upd_off
        (fun k h => desc_ne _ c j k (Option.some.inj (hk.symm.trans h)))
        (fun k h => by cases h)⟩)
      (hs.atNode _).remove_here
  | b :: r, p, he => by
    have ih := removeAt_good hs hk r (p ++ [b]) (by rw [← he]; simp)
    subst he
    have rc := reclaim_good ih.2
    have hp : ¬ Under (p ++ [b]) p := not_under_snoc_self
    have hn : nodeAt (reclaim (removeAt seq t (p ++ [b]) r) p b) p = nodeAt t p := by
      unfold nodeAt
      rw [rc.1 p hp, ih.1 p hp]
    simp only [removeAt]
    rw [hn]
    exact step_good hs ih.1 rc.1 rc.2
      (fun c j hcb => ⟨fun _ => rfl, upd_off
        (fun k h => sib_ne hcb (Option.some.inj (hk.symm.trans h)))
        (fun k h => by cases h)⟩)
      ((hs.atNode p).remove_above hk)

/-! ### `set_floor` -/

/-- The local `max_floor` recomputation is the subtree maximum when every child
describes its own subtree. -/
theorem childMax_sound {p : List Nat} {fl : Nat} (hfl : fl = F p)
    (hb : ∀ k, F k ≠ 0 → ∀ x ∈ k, x < 256) (hc : ∀ b, b < 256 → Good t F K (p ++ [b])) :
    (∀ k, F (p ++ k) ≤ childMax t p fl) ∧
      (childMax t p fl = 0 ∨ ∃ k, F (p ++ k) = childMax t p fl) := by
  unfold childMax
  obtain ⟨hinit, hall, hpick⟩ := foldMax_spec (childVal t p) (List.range 256) fl
  constructor
  · intro k
    cases k with
    | nil =>
      rw [List.append_nil, ← hfl]
      exact hinit
    | cons x k =>
      by_cases hz : F (p ++ x :: k) = 0
      · rw [hz]
        exact Nat.zero_le _
      · have hx : x < 256 := hb _ hz x (by simp)
        have hval := hall x (List.mem_range.mpr hx)
        cases e : t (p ++ [x]) with
        | none =>
          exact absurd (by rw [← app_cons]; exact ((hc x hx).vacant e).no_floor k) hz
        | some c =>
          have hle := ((hc x hx).present e).le_max k
          rw [app_cons] at hle
          have hv : childVal t p x = c.maxFloor := by simp [childVal, e]
          rw [hv] at hval
          exact Nat.le_trans hle hval
  · rcases hpick with h | ⟨x, hx, h⟩
    · exact Or.inr ⟨[], by rw [List.append_nil, ← hfl]; exact h.symm⟩
    · have hx' : x < 256 := List.mem_range.mp hx
      cases e : t (p ++ [x]) with
      | none =>
        have hv : childVal t p x = 0 := by simp [childVal, e]
        exact Or.inl (h.trans hv)
      | some c =>
        have hv : childVal t p x = c.maxFloor := by simp [childVal, e]
        rcases ((hc x hx').present e).max_attained with h0 | ⟨k, hk⟩
        · exact Or.inl (h.trans (hv.trans h0))
        · exact Or.inr ⟨x :: k, by rw [← app_cons, hk, h, hv]⟩

theorem NodeSound.recompute {p : List Nat} {n : Node}
    (hhere : ∀ s, n.onKey s ↔ K s = some p) (hbelow : ∀ s, n.sequences s ↔ ∃ k, K s = some (p ++ k))
    (hfl : n.floor = F' p) (hbF : ∀ k, F' k ≠ 0 → ∀ x ∈ k, x < 256)
    (hc : ∀ b, b < 256 → Good t F' K (p ++ [b])) :
    NodeSound F' K p (n.withMax (childMax t p n.floor)) :=
  by
    obtain ⟨leMax, attained⟩ :=
      childMax_sound (t := t) (F := F') (K := K) (p := p) (fl := n.floor) hfl hbF hc
    exact ⟨hfl, leMax, attained, hhere, hbelow⟩

theorem setFloorAt_good {f : Nat} {key : List Nat} (hs : Sound t F K)
    (hbF : ∀ k, updF F key f k ≠ 0 → ∀ x ∈ k, x < 256) :
    ∀ rest p, p ++ rest = key →
      (∀ q, ¬ Under p q → setFloorAt f t p rest q = t q) ∧
        (∀ q, Under p q → Good (setFloorAt f t p rest) (updF F key f) K q)
  | [], p, he => by
    have e : key = p := by rw [← he, List.append_nil]
    subst e
    simp only [setFloorAt, recompute]
    refine base_good hs
      (fun c j => ⟨fun k => updF_ne (fun h => desc_ne _ c j k h.symm), fun _ _ => Iff.rfl⟩) ?_
    exact NodeSound.recompute (fun s => (hs.atNode _).here s) (fun s => (hs.atNode _).below s)
      updF_self.symm hbF
      (fun c _ => (hs _).transport rfl
        ⟨fun k => updF_ne (fun h => desc_ne _ c [] k h.symm), fun _ _ => Iff.rfl⟩)
  | b :: r, p, he => by
    have ih := setFloorAt_good hs hbF r (p ++ [b]) (by rw [← he]; simp)
    subst he
    have rc := reclaim_good ih.2
    have hp : ¬ Under (p ++ [b]) p := not_under_snoc_self
    have hn : nodeAt (reclaim (setFloorAt f t (p ++ [b]) r) p b) p = nodeAt t p := by
      unfold nodeAt
      rw [rc.1 p hp, ih.1 p hp]
    have same : ∀ c j, c ≠ b → Same F (updF F (p ++ b :: r) f) K K (p ++ c :: j) :=
      fun c j hcb => ⟨fun k => updF_ne (fun h => sib_ne hcb h.symm), fun _ _ => Iff.rfl⟩
    simp only [setFloorAt, recompute]
    rw [hn]
    refine step_good hs ih.1 rc.1 rc.2 same ?_
    refine NodeSound.recompute (hs.atNode p).here (hs.atNode p).below ?_ hbF ?_
    · exact ((hs.atNode p).floor).trans (updF_ne (fun h => snoc_ne p b r h.symm)).symm
    · intro c _
      by_cases hcb : c = b
      · subst hcb
        exact rc.2 _ (Under.refl _)
      · have hn' : ¬ Under (p ++ [b]) (p ++ [c]) := fun h => hcb (under_snoc_iff.mp h)
        exact (hs _).transport ((rc.1 _ hn').trans (ih.1 _ hn')) (same c [] hcb)

end Mutations

/-! ## `RangeIndex` -/

structure Index where
  root : Trie
  keys : Nat → Option (List Nat)

/-- The index describes the floors `F` and its own `keys`. -/
structure Inv (idx : Index) (F : List Nat → Nat) : Prop where
  sound : Sound idx.root F idx.keys
  bytes : Bytes F idx.keys

/-- `RangeIndex::default()`. -/
def Index.empty : Index := ⟨fun q => if q = [] then some Node.empty else none, fun _ => none⟩

/-- `RangeIndex::insert`: `false` when the sequence is already indexed. -/
def Index.insert (idx : Index) (key : List Nat) (seq : Nat) : Index × Bool :=
  match idx.keys seq with
  | some _ => (idx, false)
  | none => (⟨insertAt seq idx.root [] key, upd idx.keys seq (some key)⟩, true)

/-- `RangeIndex::remove`, for an indexed `(key, seq)`. -/
noncomputable def Index.remove (idx : Index) (key : List Nat) (seq : Nat) : Index :=
  ⟨removeAt seq idx.root [] key, upd idx.keys seq none⟩

/-- `RangeIndex::set_floor`. -/
noncomputable def Index.setFloor (idx : Index) (key : List Nat) (f : Nat) : Index :=
  ⟨setFloorAt f idx.root [] key, idx.keys⟩

/-- `RangeIndex::floor`: `floor = floor.max(max)` over the visit, from 0. -/
def Index.floor (idx : Index) (start : List Nat) (stop : Option (List Nat)) : Nat :=
  foldMax Prod.snd 0 (visit idx.root (span start stop + 1) [] start stop)

theorem Index.empty_inv : Inv Index.empty (fun _ => 0) := by
  refine ⟨fun q => ?_, fun _ h => absurd rfl h, fun _ _ h => by cases h⟩
  have z : Vacant (fun _ => 0) (fun _ => none) q := ⟨fun _ => rfl, fun _ _ h => by cases h⟩
  by_cases h : q = []
  · exact Good.mk_present (by simp [Index.empty, h]) z.empty
  · exact Good.mk_vacant (by simp [Index.empty, h]) z

theorem Index.insert_inv {idx : Index} {F : List Nat → Nat} {key : List Nat} {seq : Nat}
    (h : Inv idx F) (hkey : ∀ x ∈ key, x < 256) : Inv (idx.insert key seq).1 F := by
  unfold Index.insert
  cases e : idx.keys seq with
  | some _ => exact h
  | none =>
    show Inv ⟨insertAt seq idx.root [] key, upd idx.keys seq (some key)⟩ F
    have hg := insertAt_good h.sound e key key [] (List.nil_append key)
    refine ⟨fun q => hg.2 q ⟨q, rfl⟩, h.bytes.floor, fun s k hk => ?_⟩
    change upd idx.keys seq (some key) s = some k at hk
    by_cases hs : s = seq
    · rw [hs, upd_self] at hk
      cases hk
      exact hkey
    · rw [upd_ne hs] at hk
      exact h.bytes.key s k hk

theorem Index.remove_inv {idx : Index} {F : List Nat → Nat} {key : List Nat} {seq : Nat}
    (h : Inv idx F) (hk : idx.keys seq = some key) : Inv (idx.remove key seq) F := by
  have hg := removeAt_good h.sound hk key [] (List.nil_append key)
  refine ⟨fun q => hg.2 q ⟨q, rfl⟩, h.bytes.floor, fun s k hs => ?_⟩
  change upd idx.keys seq none s = some k at hs
  by_cases e : s = seq
  · rw [e, upd_self] at hs
    cases hs
  · rw [upd_ne e] at hs
    exact h.bytes.key s k hs

theorem Index.setFloor_inv {idx : Index} {F : List Nat → Nat} {key : List Nat} {f : Nat}
    (h : Inv idx F) (hkey : ∀ x ∈ key, x < 256) : Inv (idx.setFloor key f) (updF F key f) := by
  have hbF : ∀ k, updF F key f k ≠ 0 → ∀ x ∈ k, x < 256 := by
    intro k hk
    by_cases e : k = key
    · rw [e]
      exact hkey
    · rw [updF_ne e] at hk
      exact h.bytes.floor k hk
  have hg := setFloorAt_good h.sound hbF key [] (List.nil_append key)
  exact ⟨fun q => hg.2 q ⟨q, rfl⟩, hbF, h.bytes.key⟩

/-- `RangeIndex::floor` is the greatest floor of a key in the interval, or 0. -/
theorem Index.floor_spec {idx : Index} {F : List Nat → Nat} (h : Inv idx F)
    (start : List Nat) (stop : Option (List Nat)) :
    (∀ k, InRange start stop k → F k ≤ idx.floor start stop) ∧
      (idx.floor start stop = 0 ∨ ∃ k, InRange start stop k ∧ F k = idx.floor start stop) := by
  have hv := visit_visits h.sound h.bytes (span start stop + 1) [] start stop (by omega)
  obtain ⟨_, hall, hpick⟩ :=
    foldMax_spec Prod.snd (visit idx.root (span start stop + 1) [] start stop) 0
  constructor
  · intro k hr
    rcases hv.bounded k hr with h0 | ⟨v, hv', hle⟩
    · rw [List.nil_append] at h0
      rw [h0]
      exact Nat.zero_le _
    · rw [List.nil_append] at hle
      exact Nat.le_trans hle (hall v hv')
  · rcases hpick with h0 | ⟨v, hv', e⟩
    · exact Or.inl h0
    · rcases hv.attained v hv' with h0 | ⟨k, hr, hk⟩
      · exact Or.inl (e.trans h0)
      · rw [List.nil_append] at hk
        exact Or.inr ⟨k, hr, hk.trans e.symm⟩

/-- A floor outside the interval cannot change the interval's floor. -/
theorem Index.floor_isolated {idx idx' : Index} {F F' : List Nat → Nat} (h : Inv idx F)
    (h' : Inv idx' F') {start : List Nat} {stop : Option (List Nat)}
    (agree : ∀ k, InRange start stop k → F' k = F k) :
    idx'.floor start stop = idx.floor start stop := by
  have s := Index.floor_spec h start stop
  have s' := Index.floor_spec h' start stop
  refine sup_unique (P := InRange start stop) (G := F) ⟨fun k hk => ?_, ?_⟩ s
  · rw [← agree k hk]
    exact s'.1 k hk
  · rcases s'.2 with h0 | ⟨k, hk, e⟩
    · exact Or.inl h0
    · exact Or.inr ⟨k, hk, (agree k hk).symm.trans e⟩

/-- `first` selects among exactly the sequences whose key is in the interval. -/
theorem Index.candidates {idx : Index} {F : List Nat → Nat} (h : Inv idx F)
    (start : List Nat) (stop : Option (List Nat)) (s : Nat) :
    (∃ v ∈ visit idx.root (span start stop + 1) [] start stop, v.1 s) ↔
      ∃ k, idx.keys s = some k ∧ InRange start stop k := by
  have hv := visit_visits h.sound h.bytes (span start stop + 1) [] start stop (by omega)
  rw [hv.seqs s]
  exact ⟨fun ⟨k, hk, hr⟩ => ⟨k, hk, hr⟩, fun ⟨k, hk, hr⟩ => ⟨k, hk, hr⟩⟩

/-- AUDIT3-S1-visit-disjoint: the sets `visit` hands `first` are pairwise
disjoint, because `insert` keeps one key per sequence (`Index.insert_inv`). -/
theorem Index.visit_disjoint {idx : Index} {F : List Nat → Nat} (h : Inv idx F)
    (start : List Nat) (stop : Option (List Nat)) :
    (visit idx.root (span start stop + 1) [] start stop).Pairwise
      (fun v w => ∀ s, v.1 s → ¬ w.1 s) :=
  (visit_visits h.sound h.bytes (span start stop + 1) [] start stop (by omega)).disjoint

/-- A valid `FeedKeyRange` never reaches the panicking `BTreeMap::range`. -/
theorem Index.floor_never_panics (idx : Index) {start : List Nat} {stop : Option (List Nat)}
    (valid : ∀ e, stop = some e → LexLt start e) (hb : ∀ x ∈ start, x < 256) :
    ¬ panics idx.root (span start stop + 1) [] start stop :=
  visit_never_panics idx.root _ _ _ _ (rangeOk_of_valid valid) hb

/-- `ScopeFeed::floor`: the scope retirement watermark, raised by the
in-interval floors of live shards. -/
def scopeFloor (retired : Nat) (idx : Index) (start : List Nat) (stop : Option (List Nat)) : Nat :=
  max retired (idx.floor start stop)

theorem scopeFloor_isolated {idx idx' : Index} {F F' : List Nat → Nat} (h : Inv idx F)
    (h' : Inv idx' F') (retired : Nat) {start : List Nat} {stop : Option (List Nat)}
    (agree : ∀ k, InRange start stop k → F' k = F k) :
    scopeFloor retired idx' start stop = scopeFloor retired idx start stop := by
  unfold scopeFloor
  rw [Index.floor_isolated h h' agree]

/-! ## Controls -/

/-- Mutation: a scope-wide discard floor (the root's `max_floor`) for an
interval. Key `[1]` holds floor 5; the interval `[[0], [1])` excludes it, so
its exact floor is 0 while the scope-wide one is 5. -/
theorem scope_wide_floor_control {idx : Index} {F : List Nat → Nat} {n : Node} (h : Inv idx F)
    (hroot : idx.root [] = some n) (h1 : F [1] = 5) (h0 : ∀ k, k ≠ [1] → F k = 0) :
    n.maxFloor = 5 ∧ idx.floor [0] (some [1]) = 0 := by
  have ns := h.sound.present hroot
  constructor
  · have ge : 5 ≤ n.maxFloor := by
      have := ns.le_max [1]
      rw [List.nil_append, h1] at this
      exact this
    rcases ns.max_attained with e | ⟨k, e⟩
    · omega
    · rw [List.nil_append] at e
      by_cases hk : k = [1]
      · rw [hk, h1] at e
        exact e.symm
      · rw [h0 k hk] at e
        omega
  · rcases (Index.floor_spec h [0] (some [1])).2 with e | ⟨k, hr, e⟩
    · exact e
    · have hk : k ≠ [1] := by
        rintro rfl
        simp [InRange, Below] at hr
      rw [h0 k hk] at e
      exact e.symm

theorem insertAt_nil (seq : Nat) (t : Trie) (p : List Nat) :
    insertAt seq t p [] = putAt t p (((nodeAt t p).addSeq seq).addOnKey seq) := rfl

theorem insertAt_cons (seq : Nat) (t : Trie) (p : List Nat) (b : Nat) (rest : List Nat) :
    insertAt seq t p (b :: rest) =
      putAt (insertAt seq t (p ++ [b]) rest) p
        ((nodeAt (insertAt seq t (p ++ [b]) rest) p).addSeq seq) := rfl

/-- Mutation: `insert` without the held-sequence refusal. A sequence already on
key `[0]` inserted again under `[1]` sits on both siblings' exact sets, so no
key map makes the trie `Sound`, and the visit of `[[0], none)` would hand
over two sets sharing it. -/
theorem held_insert_control {t : Trie} {n0 : Node} {seq : Nat} (h0 : t [0] = some n0)
    (held : n0.onKey seq) (F : List Nat → Nat) (K : Nat → Option (List Nat)) :
    ¬ Sound (insertAt seq t [] [1]) F K := by
  intro hs
  have e0 : insertAt seq t [] [1] [0] = some n0 := by
    rw [insertAt_cons, putAt_ne (show ([0] : List Nat) ≠ [] from List.cons_ne_nil 0 []),
      List.nil_append, insertAt_nil, putAt_ne (show ([0] : List Nat) ≠ [1] by decide)]
    exact h0
  have e1 : insertAt seq t [] [1] [1] = some (((nodeAt t [1]).addSeq seq).addOnKey seq) := by
    rw [insertAt_cons, putAt_ne (show ([1] : List Nat) ≠ [] from List.cons_ne_nil 1 []),
      List.nil_append, insertAt_nil, putAt_self]
  have k0 : K seq = some [0] := ((hs.present e0).here seq).mp held
  have k1 : K seq = some [1] := ((hs.present e1).here seq).mp
    (show (((nodeAt t [1]).addSeq seq).addOnKey seq).onKey seq from Or.inl rfl)
  have same : ([0] : List Nat) = [1] := Option.some.inj (k0.symm.trans k1)
  exact absurd same (by decide)

/-- Mutation: a walk that hands over a node's subtree set and also descends into
its child hands over two sets sharing every sequence keyed below that child. -/
theorem ancestor_overlap_control {t : Trie} {F : List Nat → Nat} {K : Nat → Option (List Nat)}
    (hs : Sound t F K) {p : List Nat} {b seq : Nat} {n c : Node} (hn : t p = some n)
    (hc : t (p ++ [b]) = some c) (hk : K seq = some (p ++ [b])) :
    ¬ [(n.sequences, n.maxFloor), (c.sequences, c.maxFloor)].Pairwise
      (fun v w : (Nat → Prop) × Nat => ∀ s, v.1 s → ¬ w.1 s) := by
  intro hp
  have h1 : n.sequences seq := ((hs.present hn).below seq).mpr ⟨[b], hk⟩
  have h2 : c.sequences seq :=
    ((hs.present hc).below seq).mpr ⟨[], by rw [List.append_nil]; exact hk⟩
  exact (List.pairwise_cons.mp hp).1 (c.sequences, c.maxFloor) (List.mem_cons.mpr (Or.inl rfl))
    seq h1 h2

end Logkeeper.Feed.RangeIndex
