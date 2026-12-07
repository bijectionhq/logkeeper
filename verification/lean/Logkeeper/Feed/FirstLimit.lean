/-!
AUDIT3-S1-first-limit: `RangeIndex::first` in `keeper/src/advances/index.rs`
(after ed7c9d5e).

`first` returns the empty set for `limit == 0`. Otherwise `visit` hands the
callback one `BTreeSet` of sequences per visited prefix node. For each, the
loop walks `sequences.range((Excluded(after), Unbounded))` in ascending order:
when the bounded set `first` is full and its greatest element is at most
`seq`, it leaves this node (`break`); otherwise it inserts `seq` and, only when
that insert grew the set past `limit`, pops its greatest element. Sets are
modelled as strictly ascending lists: `ins` is `BTreeSet::insert` of an absent
element, `lastOf` is `BTreeSet::last` and `dropLast` is `pop_last`. `first`
restricts each node above `after` first, which is the same walk.

`first_eq`: for every `limit`, when each visited node is ascending, `first`
returns the `limit` least distinct sequences above `after`
(`ranking_sorted`, `ranking_mem`, `first_least`), with no premise on the
callers: no `limit == 0` guard in `ScopeFeed::select` (`first_zero`) and no
disjointness of the visited sets (a sequence handed over twice is a no-op
insert, `step_take`). Controls: `stop_and_pop_controls` (a reversed stop test,
no `pop_last`) and `old_loop_controls` (the loop before ed7c9d5e, which popped
before a no-op insert and filled the set for `limit = 0`). Dropping the
`break` or the `limit == 0` return alone changes no result: the greater
sequence is inserted and popped again, so both are early exits.
-/

namespace Logkeeper.Feed.FirstLimit

/-! ## The loop -/

/-- `BTreeSet::insert` of an absent sequence into an ascending set. -/
def ins (s : Nat) : List Nat → List Nat
  | [] => [s]
  | x :: xs => if x < s then x :: ins s xs else s :: x :: xs

/-- `BTreeSet::insert`. -/
def setInsert (s : Nat) (acc : List Nat) : List Nat := if s ∈ acc then acc else ins s acc

/-- `BTreeSet::last`. -/
def lastOf : List Nat → Option Nat
  | [] => none
  | [x] => some x
  | _ :: y :: ys => lastOf (y :: ys)

/-- `if first.insert(seq) && first.len() > limit { first.pop_last(); }` -/
def step (limit s : Nat) (acc : List Nat) : List Nat :=
  if s ∈ acc then acc
  else if limit < (ins s acc).length then (ins s acc).dropLast else ins s acc

/-- One visited node's ascending sequences above `after`. -/
def scan (limit : Nat) : List Nat → List Nat → List Nat
  | acc, [] => acc
  | acc, s :: ss =>
    if acc.length = limit ∧ (lastOf acc).any (fun last => decide (last ≤ s)) = true then acc
    else scan limit (step limit s acc) ss

/-- `RangeIndex::first` over the sets `visit` hands the callback. -/
def rangeFirst (limit after : Nat) (nodes : List (List Nat)) : List Nat :=
  if limit = 0 then []
  else (nodes.map (fun node => node.filter (fun seq => decide (after < seq)))).foldl (scan limit) []

def rankStep (acc : List Nat) (s : Nat) : List Nat := setInsert s acc

/-- Every distinct sequence, ascending. -/
def ranking (l : List Nat) : List Nat := l.foldl rankStep []

/-! ## List lemmas -/

theorem ins_pos {s x : Nat} {xs : List Nat} (h : x < s) : ins s (x :: xs) = x :: ins s xs := if_pos h

theorem ins_neg {s x : Nat} {xs : List Nat} (h : ¬ x < s) : ins s (x :: xs) = s :: x :: xs := if_neg h

theorem mem_ins (s y : Nat) (l : List Nat) : y ∈ ins s l ↔ y = s ∨ y ∈ l := by
  induction l with
  | nil =>
    show y ∈ [s] ↔ y = s ∨ y ∈ []
    simp
  | cons x xs ih =>
    by_cases h : x < s
    · rw [ins_pos h, List.mem_cons, ih, List.mem_cons]
      constructor
      · rintro (e | e | e)
        · exact Or.inr (Or.inl e)
        · exact Or.inl e
        · exact Or.inr (Or.inr e)
      · rintro (e | e | e)
        · exact Or.inr (Or.inl e)
        · exact Or.inl e
        · exact Or.inr (Or.inr e)
    · rw [ins_neg h]
      exact List.mem_cons

theorem length_ins (s : Nat) (l : List Nat) : (ins s l).length = l.length + 1 := by
  induction l with
  | nil => rfl
  | cons x xs ih =>
    by_cases h : x < s
    · rw [ins_pos h]
      show (ins s xs).length + 1 = xs.length + 1 + 1
      rw [ih]
    · exact (congrArg List.length (ins_neg h)).trans rfl

theorem ins_sorted (s : Nat) (l : List Nat) (sorted : l.Pairwise (· < ·)) (fresh : s ∉ l) :
    (ins s l).Pairwise (· < ·) := by
  induction l with
  | nil =>
    show [s].Pairwise (· < ·)
    exact List.pairwise_cons.mpr ⟨fun _ mem => by simp at mem, List.Pairwise.nil⟩
  | cons x xs ih =>
    have sorted' := List.pairwise_cons.mp sorted
    have ne : s ≠ x := fun eq => fresh (List.mem_cons.mpr (Or.inl eq))
    have fresh' : s ∉ xs := fun mem => fresh (List.mem_cons.mpr (Or.inr mem))
    by_cases h : x < s
    · rw [ins_pos h]
      refine List.pairwise_cons.mpr ⟨?_, ih sorted'.2 fresh'⟩
      intro y mem
      rcases (mem_ins s y xs).mp mem with eq | mem
      · rw [eq]
        exact h
      · exact sorted'.1 y mem
    · rw [ins_neg h]
      have sx : s < x := Nat.lt_of_le_of_ne (Nat.not_lt.mp h) ne
      refine List.pairwise_cons.mpr ⟨?_, sorted⟩
      intro y mem
      rcases List.mem_cons.mp mem with eq | mem
      · rw [eq]
        exact sx
      · exact Nat.lt_trans sx (sorted'.1 y mem)

/-- Inserting above a prefix of smaller elements leaves the prefix in place. -/
theorem ins_append_lt (s : Nat) (rest : List Nat) :
    ∀ pre : List Nat, (∀ x ∈ pre, x < s) → ins s (pre ++ rest) = pre ++ ins s rest
  | [], _ => rfl
  | x :: xs, below => by
    have hx : x < s := below x (List.mem_cons.mpr (Or.inl rfl))
    show ins s (x :: (xs ++ rest)) = x :: (xs ++ ins s rest)
    rw [ins_pos hx, ins_append_lt s rest xs (fun y mem => below y (List.mem_cons.mpr (Or.inr mem)))]

/-- Inserting below the last element keeps it last. -/
theorem ins_append_last (s z : Nat) (lt : s < z) :
    ∀ init : List Nat, ins s (init ++ [z]) = ins s init ++ [z]
  | [] => (ins_neg (Nat.lt_asymm lt)).trans rfl
  | x :: xs => by
    show ins s (x :: (xs ++ [z])) = ins s (x :: xs) ++ [z]
    by_cases h : x < s
    · rw [ins_pos h, ins_pos h, ins_append_last s z lt xs, List.cons_append]
    · rw [ins_neg h, ins_neg h, List.cons_append, List.cons_append]

theorem take_append_length : ∀ (l t : List Nat), (l ++ t).take l.length = l
  | [], _ => rfl
  | x :: xs, t => by
    show x :: (xs ++ t).take xs.length = x :: xs
    rw [take_append_length xs t]

theorem take_all : ∀ (n : Nat) (l : List Nat), l.length ≤ n → l.take n = l
  | _, [], _ => by simp
  | 0, _ :: _, h => absurd h (Nat.not_succ_le_zero _)
  | n + 1, x :: xs, h => by
    show x :: xs.take n = x :: xs
    rw [take_all n xs (Nat.le_of_succ_le_succ h)]

theorem take_take_succ : ∀ (m : Nat) (l : List Nat), (l.take (m + 1)).take m = l.take m
  | 0, _ => rfl
  | _ + 1, [] => rfl
  | m + 1, x :: xs => by
    show x :: (xs.take (m + 1)).take m = x :: xs.take m
    rw [take_take_succ m xs]

theorem take_cons_take (x : Nat) (l : List Nat) : ∀ m : Nat, (x :: l.take m).take m = (x :: l).take m
  | 0 => rfl
  | m + 1 => by
    show x :: (l.take (m + 1)).take m = x :: l.take m
    rw [take_take_succ m l]

theorem ins_take (s : Nat) (n : Nat) (l : List Nat) :
    (ins s (l.take n)).take n = (ins s l).take n := by
  induction l generalizing n with
  | nil => rw [List.take_nil]
  | cons x xs ih =>
    cases n with
    | zero => rfl
    | succ m =>
      show (ins s (x :: xs.take m)).take (m + 1) = (ins s (x :: xs)).take (m + 1)
      by_cases h : x < s
      · rw [ins_pos h, ins_pos h]
        show x :: (ins s (xs.take m)).take m = x :: (ins s xs).take m
        rw [ih m]
      · rw [ins_neg h, ins_neg h]
        show s :: (x :: xs.take m).take m = s :: (x :: xs).take m
        rw [take_cons_take]

theorem lastOf_some : ∀ (l : List Nat), l ≠ [] → ∃ z, lastOf l = some z
  | [], h => absurd rfl h
  | [x], _ => ⟨x, rfl⟩
  | _ :: y :: ys, _ => lastOf_some (y :: ys) (by simp)

theorem lastOf_split : ∀ (l : List Nat) (z : Nat), lastOf l = some z → l = l.dropLast ++ [z]
  | [], _, h => by cases h
  | [x], z, h => by
    have same : x = z := Option.some.inj h
    subst same
    rfl
  | x :: y :: ys, z, h => by
    have ih := lastOf_split (y :: ys) z h
    show x :: y :: ys = x :: ((y :: ys).dropLast ++ [z])
    rw [← ih]

/-! ## The ranking -/

theorem rankStep_held {acc : List Nat} {s : Nat} (held : s ∈ acc) : rankStep acc s = acc := if_pos held

theorem rankStep_fresh {acc : List Nat} {s : Nat} (fresh : s ∉ acc) : rankStep acc s = ins s acc :=
  if_neg fresh

theorem rankStep_sorted (acc : List Nat) (s : Nat) (sorted : acc.Pairwise (· < ·)) :
    (rankStep acc s).Pairwise (· < ·) := by
  by_cases held : s ∈ acc
  · rw [rankStep_held held]
    exact sorted
  · rw [rankStep_fresh held]
    exact ins_sorted s acc sorted held

theorem rankStep_mem (acc : List Nat) (s y : Nat) : y ∈ rankStep acc s ↔ y ∈ acc ∨ y = s := by
  by_cases held : s ∈ acc
  · rw [rankStep_held held]
    constructor
    · exact Or.inl
    · intro e
      rcases e with mem | eq
      · exact mem
      · rw [eq]
        exact held
  · rw [rankStep_fresh held, mem_ins s y acc]
    exact Or.comm

theorem fold_sorted (l : List Nat) : ∀ acc : List Nat, acc.Pairwise (· < ·) →
    (l.foldl rankStep acc).Pairwise (· < ·) := by
  induction l with
  | nil =>
    intro acc sorted
    exact sorted
  | cons s ss ih =>
    intro acc sorted
    exact ih _ (rankStep_sorted acc s sorted)

theorem fold_mem (y : Nat) (l : List Nat) : ∀ acc : List Nat,
    y ∈ l.foldl rankStep acc ↔ y ∈ acc ∨ y ∈ l := by
  induction l with
  | nil =>
    intro acc
    simp
  | cons s ss ih =>
    intro acc
    show y ∈ ss.foldl rankStep (rankStep acc s) ↔ y ∈ acc ∨ y ∈ s :: ss
    rw [ih, List.mem_cons, rankStep_mem]
    exact or_assoc

theorem ranking_sorted (l : List Nat) : (ranking l).Pairwise (· < ·) :=
  fold_sorted l [] List.Pairwise.nil

theorem ranking_mem (y : Nat) (l : List Nat) : y ∈ ranking l ↔ y ∈ l :=
  (fold_mem y l []).trans (by simp)

/-! ## One step -/

theorem dropLast_eq_take : ∀ (l : List Nat) (n : Nat), l.length = n + 1 → l.dropLast = l.take n
  | [], n, h => absurd h (Nat.succ_ne_zero n).symm
  | [_], n, h => by
    have one : n + 1 = 0 + 1 := h.symm
    have zero : n = 0 := by omega
    subst zero
    rfl
  | x :: y :: ys, n, h => by
    have len : ys.length + 1 + 1 = n + 1 := h
    cases n with
    | zero => omega
    | succ m =>
      show x :: (y :: ys).dropLast = x :: (y :: ys).take m
      rw [dropLast_eq_take (y :: ys) m (by show ys.length + 1 = m + 1; omega)]

/-- One step on the `limit` least of a ranking is the `limit` least of the next
ranking, whether or not `s` is already ranked or held. -/
theorem step_take (limit s : Nat) (R : List Nat) (sorted : R.Pairwise (· < ·)) :
    step limit s (R.take limit) = (rankStep R s).take limit := by
  by_cases inTake : s ∈ R.take limit
  · rw [rankStep_held (List.mem_of_mem_take inTake)]
    exact if_pos inTake
  · have hle : (R.take limit).length ≤ limit := by
      rw [List.length_take]
      exact Nat.min_le_left _ _
    have bounded : step limit s (R.take limit) = (ins s R).take limit := by
      have e : step limit s (R.take limit) =
          (if limit < (ins s (R.take limit)).length then (ins s (R.take limit)).dropLast
            else ins s (R.take limit)) := if_neg inTake
      rw [e, ← ins_take s limit R]
      by_cases over : limit < (ins s (R.take limit)).length
      · rw [if_pos over]
        exact dropLast_eq_take _ limit (by rw [length_ins] at over ⊢; omega)
      · rw [if_neg over]
        exact (take_all limit _ (Nat.not_lt.mp over)).symm
    by_cases inR : s ∈ R
    · rw [rankStep_held inR, bounded]
      have full : (R.take limit).length = limit := by
        have taken : (R.take limit).length = min limit R.length := List.length_take
        by_cases short : R.length < limit
        · exact absurd (by rw [take_all limit R (Nat.le_of_lt short)]; exact inR) inTake
        · omega
      have parts : (R.take limit ++ R.drop limit).Pairwise (· < ·) := by
        rw [List.take_append_drop]
        exact sorted
      have inDrop : s ∈ R.drop limit := by
        have whole : s ∈ R.take limit ++ R.drop limit := by
          rw [List.take_append_drop]
          exact inR
        rcases List.mem_append.mp whole with early | later
        · exact absurd early inTake
        · exact later
      have below : ∀ x ∈ R.take limit, x < s :=
        fun x mem => (List.pairwise_append.mp parts).2.2 x mem s inDrop
      have expand : ins s R = R.take limit ++ ins s (R.drop limit) := by
        have h1 : ins s (R.take limit ++ R.drop limit) = R.take limit ++ ins s (R.drop limit) :=
          ins_append_lt s (R.drop limit) (R.take limit) below
        rw [List.take_append_drop] at h1
        exact h1
      rw [expand]
      have kept := take_append_length (R.take limit) (ins s (R.drop limit))
      rw [full] at kept
      exact kept
    · rw [rankStep_fresh inR, bounded]

/-! ## One node -/

theorem scan_break {limit s : Nat} {acc ss : List Nat}
    (h : acc.length = limit ∧ (lastOf acc).any (fun last => decide (last ≤ s)) = true) :
    scan limit acc (s :: ss) = acc := if_pos h

theorem scan_continue {limit s : Nat} {acc ss : List Nat}
    (h : ¬ (acc.length = limit ∧ (lastOf acc).any (fun last => decide (last ≤ s)) = true)) :
    scan limit acc (s :: ss) = scan limit (step limit s acc) ss := if_neg h

/-- Once the `limit` least end with `z`, later sequences at or above `z`, held
or not, leave the `limit` least unchanged. -/
theorem skip_all (limit : Nat) (init : List Nat) (z : Nat) (hlen : (init ++ [z]).length = limit) :
    ∀ (ys R : List Nat), R.Pairwise (· < ·) → R.take limit = init ++ [z] →
      (∀ y ∈ ys, z ≤ y) → (ys.foldl rankStep R).take limit = init ++ [z] := by
  intro ys
  induction ys with
  | nil =>
    intro R _ htake _
    exact htake
  | cons y ys ih =>
    intro R sortedR htake above
    have hy : z ≤ y := above y (List.mem_cons.mpr (Or.inl rfl))
    have rest : ∀ w ∈ ys, z ≤ w := fun w mem => above w (List.mem_cons.mpr (Or.inr mem))
    show (ys.foldl rankStep (rankStep R y)).take limit = init ++ [z]
    by_cases inR : y ∈ R
    · rw [rankStep_held inR]
      exact ih R sortedR htake rest
    · have zR : z ∈ R := by
        have mem : z ∈ R.take limit := by
          rw [htake]
          exact List.mem_append.mpr (Or.inr (List.mem_singleton.mpr rfl))
        exact List.mem_of_mem_take mem
      have zy : z < y := Nat.lt_of_le_of_ne hy (fun eq => inR (by rw [← eq]; exact zR))
      have sortedTake : (init ++ [z]).Pairwise (· < ·) := by
        rw [← htake]
        exact List.Pairwise.sublist (List.take_sublist ..) sortedR
      have below : ∀ x ∈ R.take limit, x < y := by
        rw [htake]
        intro x mem
        rcases List.mem_append.mp mem with early | last
        · exact Nat.lt_trans
            ((List.pairwise_append.mp sortedTake).2.2 x early z (List.mem_singleton.mpr rfl)) zy
        · rw [List.mem_singleton.mp last]
          exact zy
      have expand : ins y R = (init ++ [z]) ++ ins y (R.drop limit) := by
        have h1 : ins y (R.take limit ++ R.drop limit) = R.take limit ++ ins y (R.drop limit) :=
          ins_append_lt y (R.drop limit) (R.take limit) below
        rw [List.take_append_drop] at h1
        rw [h1, htake]
      have taken : (ins y R).take limit = init ++ [z] := by
        rw [expand, ← hlen]
        exact take_append_length _ _
      rw [rankStep_fresh inR]
      exact ih (ins y R) (ins_sorted y R sortedR inR) taken rest

/-- One node's loop keeps the bounded set equal to the `limit` least sequences seen. -/
theorem scan_take (limit : Nat) : ∀ (ss R : List Nat),
    R.Pairwise (· < ·) → ss.Pairwise (· < ·) →
    scan limit (R.take limit) ss = (ss.foldl rankStep R).take limit := by
  intro ss
  induction ss with
  | nil =>
    intro R _ _
    rfl
  | cons s ss ih =>
    intro R sortedR sortedS
    have sortedS' := List.pairwise_cons.mp sortedS
    show scan limit (R.take limit) (s :: ss) = (ss.foldl rankStep (rankStep R s)).take limit
    by_cases brk : (R.take limit).length = limit ∧
        (lastOf (R.take limit)).any (fun last => decide (last ≤ s)) = true
    · rw [scan_break brk]
      cases hz : lastOf (R.take limit) with
      | none =>
        have test := brk.2
        rw [hz] at test
        have never : false = true := test
        cases never
      | some z =>
        have zs : z ≤ s := by
          have test := brk.2
          rw [hz] at test
          exact of_decide_eq_true test
        have shape := lastOf_split _ z hz
        have hlen : ((R.take limit).dropLast ++ [z]).length = limit := by
          rw [← shape]
          exact brk.1
        have all := skip_all limit (R.take limit).dropLast z hlen (s :: ss) R sortedR shape
          (fun y mem => by
            rcases List.mem_cons.mp mem with eq | later
            · rw [eq]
              exact zs
            · exact Nat.le_trans zs (Nat.le_of_lt (sortedS'.1 y later)))
        rw [← shape] at all
        exact all.symm
    · rw [scan_continue brk, step_take limit s R sortedR]
      exact ih (rankStep R s) (rankStep_sorted R s sortedR) sortedS'.2

/-! ## All nodes -/

theorem fold_nodes (limit : Nat) : ∀ (segs : List (List Nat)) (R : List Nat),
    R.Pairwise (· < ·) → (∀ seg ∈ segs, seg.Pairwise (· < ·)) →
    segs.foldl (scan limit) (R.take limit) = (segs.flatten.foldl rankStep R).take limit := by
  intro segs
  induction segs with
  | nil =>
    intro R _ _
    rfl
  | cons seg rest ih =>
    intro R sortedR sortedSegs
    have sortedSeg := sortedSegs seg (List.mem_cons.mpr (Or.inl rfl))
    show rest.foldl (scan limit) (scan limit (R.take limit) seg) =
      ((seg ++ rest.flatten).foldl rankStep R).take limit
    rw [scan_take limit seg R sortedR sortedSeg, List.foldl_append]
    exact ih (seg.foldl rankStep R) (fold_sorted seg R sortedR)
      (fun s mem => sortedSegs s (List.mem_cons.mpr (Or.inr mem)))

/-- `first` is empty for `limit = 0` on its own, without `select`'s guard. -/
theorem first_zero (after : Nat) (nodes : List (List Nat)) : rangeFirst 0 after nodes = [] :=
  if_pos rfl

/-- `RangeIndex::first` returns the `limit` least distinct sequences above `after`. -/
theorem first_eq (limit after : Nat) (nodes : List (List Nat))
    (sorted : ∀ node ∈ nodes, node.Pairwise (· < ·)) :
    rangeFirst limit after nodes =
      (ranking (nodes.map (fun node => node.filter (fun seq => decide (after < seq)))).flatten).take
        limit := by
  unfold rangeFirst
  by_cases zero : limit = 0
  · rw [if_pos zero]
    subst zero
    rfl
  · rw [if_neg zero]
    have sortedSegs : ∀ seg ∈ nodes.map (fun node => node.filter (fun seq => decide (after < seq))),
        seg.Pairwise (· < ·) := by
      intro seg mem
      obtain ⟨node, inNodes, rfl⟩ := List.mem_map.mp mem
      exact (sorted node inNodes).filter _
    have main := fold_nodes limit _ [] List.Pairwise.nil sortedSegs
    rw [List.take_nil] at main
    exact main

/-- A sequence left out ranks above every returned one. -/
theorem first_least (limit after : Nat) (nodes : List (List Nat))
    (sorted : ∀ node ∈ nodes, node.Pairwise (· < ·))
    {x y : Nat} (candidate : y ∈ (nodes.map (fun node => node.filter (fun seq => decide (after < seq)))).flatten)
    (out : y ∉ rangeFirst limit after nodes) (chosen : x ∈ rangeFirst limit after nodes) : x < y := by
  rw [first_eq limit after nodes sorted] at out chosen
  have whole := ranking_sorted (nodes.map (fun node => node.filter (fun seq => decide (after < seq)))).flatten
  have ordered : ((ranking (nodes.map (fun node => node.filter (fun seq => decide (after < seq)))).flatten).take
      limit ++ (ranking (nodes.map (fun node => node.filter (fun seq => decide (after < seq)))).flatten).drop
      limit).Pairwise (· < ·) := by
    rw [List.take_append_drop]
    exact whole
  have ranked : y ∈ (ranking (nodes.map (fun node => node.filter (fun seq => decide (after < seq)))).flatten).take
      limit ++ (ranking (nodes.map (fun node => node.filter (fun seq => decide (after < seq)))).flatten).drop
      limit := by
    rw [List.take_append_drop]
    exact (ranking_mem y _).mpr candidate
  rcases List.mem_append.mp ranked with top | later
  · exact absurd top out
  · exact (List.pairwise_append.mp ordered).2.2 x chosen y later

/-! ## Controls -/

/-- The step without `pop_last` when `pop` is false. -/
def stepControl (pop : Bool) (limit s : Nat) (acc : List Nat) : List Nat :=
  if s ∈ acc then acc
  else if pop = true ∧ limit < (ins s acc).length then (ins s acc).dropLast else ins s acc

/-- The loop with a different stop test or without `pop_last`. -/
def scanControl (halts : Nat → Nat → Bool) (pop : Bool) (limit : Nat) : List Nat → List Nat → List Nat
  | acc, [] => acc
  | acc, s :: ss =>
    if acc.length = limit ∧ (lastOf acc).any (fun last => halts last s) = true then acc
    else scanControl halts pop limit (stepControl pop limit s acc) ss

/-- `last >= seq` keeps the greater sequence; without `pop_last` the set
exceeds `limit`. -/
theorem stop_and_pop_controls :
    [[5], [3]].foldl (scan 1) [] = [3] ∧
      [[5], [3]].foldl (scanControl (fun last s => decide (s ≤ last)) true 1) [] = [5] ∧
      [[5], [3]].foldl (scanControl (fun last s => decide (last ≤ s)) false 1) [] = [3, 5] := by
  decide

/-- The loop before ed7c9d5e: pop when full, then insert. -/
def scanOld (limit : Nat) : List Nat → List Nat → List Nat
  | acc, [] => acc
  | acc, s :: ss =>
    if acc.length = limit ∧ (lastOf acc).any (fun last => decide (last ≤ s)) = true then acc
    else scanOld limit (setInsert s (if acc.length = limit then acc.dropLast else acc)) ss

/-- `RangeIndex::first` before ed7c9d5e, without the `limit == 0` return. -/
def rangeFirstOld (limit after : Nat) (nodes : List (List Nat)) : List Nat :=
  (nodes.map (fun node => node.filter (fun seq => decide (after < seq)))).foldl (scanOld limit) []

/-- Sequence 1 handed over twice: the old loop pops 2 before the no-op insert
of 1 and returns one entry for `limit = 2`; the new loop keeps both. For
`limit = 0` the old loop fills the set; the new `first` is empty. -/
theorem old_loop_controls :
    rangeFirst 2 0 [[1, 2], [1]] = [1, 2] ∧ rangeFirstOld 2 0 [[1, 2], [1]] = [1] ∧
      rangeFirst 0 0 [[1, 2]] = [] ∧ rangeFirstOld 0 0 [[1, 2]] = [1, 2] := by
  decide

end Logkeeper.Feed.FirstLimit
