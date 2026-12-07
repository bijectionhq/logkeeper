/-!
AUDIT3-S1-first-limit: `RangeIndex::first` in `keeper/src/advances/index.rs`.

`visit` hands the callback one `BTreeSet` of sequences per visited prefix node.
For each, the loop walks `sequences.range((Excluded(after), Unbounded))` in
ascending order: when the bounded set `first` is full and its greatest
element is at most `seq`, it leaves this node (`break`); when full otherwise,
it pops its greatest element; then it inserts `seq`. Sets are modelled as
strictly ascending lists: `ins` is `BTreeSet::insert` of an absent element,
`lastOf` is `BTreeSet::last` and `dropLast` is `pop_last`. `first` restricts
each node above `after` first, which is the same walk.

`first_eq`: for `0 < limit`, when the visited nodes are ascending and no
sequence appears in two of them, `first` returns the `limit` least distinct
sequences above `after` (`ranking_sorted`, `ranking_mem`, `first_least`). The
distinctness premise holds because every sequence is indexed under exactly
one key (`RangeIndex::insert` refuses a held sequence) and `visit` hands over
disjoint subtrees; with a repeated sequence, `pop_last` followed by a no-op
insert would drop an element. For `limit = 0` the loop never stops inserting
(`limit_zero_control`); `ScopeFeed::select` returns before calling `first`
when `limit == 0`.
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

/-- One visited node's ascending sequences above `after`. -/
def scan (limit : Nat) : List Nat → List Nat → List Nat
  | acc, [] => acc
  | acc, s :: ss =>
    if acc.length = limit ∧ (lastOf acc).any (fun last => decide (last ≤ s)) = true then acc
    else scan limit (setInsert s (if acc.length = limit then acc.dropLast else acc)) ss

/-- `RangeIndex::first` over the sets `visit` hands the callback. -/
def rangeFirst (limit after : Nat) (nodes : List (List Nat)) : List Nat :=
  (nodes.map (fun node => node.filter (fun seq => decide (after < seq)))).foldl (scan limit) []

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

/-! ## One node -/

theorem scan_break {limit s : Nat} {acc ss : List Nat}
    (h : acc.length = limit ∧ (lastOf acc).any (fun last => decide (last ≤ s)) = true) :
    scan limit acc (s :: ss) = acc := if_pos h

theorem scan_continue {limit s : Nat} {acc ss : List Nat}
    (h : ¬ (acc.length = limit ∧ (lastOf acc).any (fun last => decide (last ≤ s)) = true)) :
    scan limit acc (s :: ss) =
      scan limit (setInsert s (if acc.length = limit then acc.dropLast else acc)) ss := if_neg h

/-- Once the bounded set is full with greatest element `z`, later sequences
at or above `z` leave the `limit` least unchanged. -/
theorem skip_all (limit : Nat) (init : List Nat) (z : Nat) (hlen : (init ++ [z]).length = limit) :
    ∀ (ys R : List Nat), R.Pairwise (· < ·) → R.take limit = init ++ [z] →
      ys.Pairwise (· < ·) → (∀ y ∈ ys, z ≤ y ∧ y ∉ R) →
      (ys.foldl rankStep R).take limit = init ++ [z] := by
  intro ys
  induction ys with
  | nil =>
    intro R _ htake _ _
    exact htake
  | cons y ys ih =>
    intro R sortedR htake sortedY above
    have sortedY' := List.pairwise_cons.mp sortedY
    have hy := above y (List.mem_cons.mpr (Or.inl rfl))
    have zR : z ∈ R := by
      have mem : z ∈ R.take limit := by
        rw [htake]
        exact List.mem_append.mpr (Or.inr (List.mem_singleton.mpr rfl))
      exact List.mem_of_mem_take mem
    have zy : z < y := Nat.lt_of_le_of_ne hy.1 (fun eq => hy.2 (by rw [← eq]; exact zR))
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
    have step : rankStep R y = ins y R := rankStep_fresh hy.2
    show (ys.foldl rankStep (rankStep R y)).take limit = init ++ [z]
    rw [step]
    refine ih (ins y R) (ins_sorted y R sortedR hy.2) taken sortedY'.2 ?_
    intro w mem
    have hw := above w (List.mem_cons.mpr (Or.inr mem))
    refine ⟨hw.1, ?_⟩
    intro inR
    rcases (mem_ins y w R).mp inR with eq | old
    · have yw := sortedY'.1 w mem
      rw [eq] at yw
      exact Nat.lt_irrefl y yw
    · exact hw.2 old

/-- One node's loop keeps the bounded set equal to the `limit` least sequences seen. -/
theorem scan_take (limit : Nat) (pos : 0 < limit) : ∀ (ss R : List Nat),
    R.Pairwise (· < ·) → ss.Pairwise (· < ·) → (∀ y ∈ ss, y ∉ R) →
    scan limit (R.take limit) ss = (ss.foldl rankStep R).take limit := by
  intro ss
  induction ss with
  | nil =>
    intro R _ _ _
    rfl
  | cons s ss ih =>
    intro R sortedR sortedS fresh
    have sortedS' := List.pairwise_cons.mp sortedS
    have freshS : s ∉ R := fresh s (List.mem_cons.mpr (Or.inl rfl))
    have freshT : ∀ y ∈ ss, y ∉ R := fun y mem => fresh y (List.mem_cons.mpr (Or.inr mem))
    have sortedR' : (ins s R).Pairwise (· < ·) := ins_sorted s R sortedR freshS
    have freshT' : ∀ y ∈ ss, y ∉ ins s R := by
      intro y mem inR
      rcases (mem_ins s y R).mp inR with eq | old
      · have sy := sortedS'.1 y mem
        rw [eq] at sy
        exact Nat.lt_irrefl s sy
      · exact freshT y mem old
    have sortedTake : (R.take limit).Pairwise (· < ·) :=
      List.Pairwise.sublist (List.take_sublist ..) sortedR
    have notTaken : s ∉ R.take limit := fun mem => freshS (List.mem_of_mem_take mem)
    show scan limit (R.take limit) (s :: ss) = (ss.foldl rankStep (rankStep R s)).take limit
    rw [rankStep_fresh freshS]
    by_cases brk : (R.take limit).length = limit ∧
        (lastOf (R.take limit)).any (fun last => decide (last ≤ s)) = true
    · rw [scan_break brk]
      have nonempty : R.take limit ≠ [] := by
        intro empty
        have noLength := brk.1
        rw [empty, List.length_nil] at noLength
        omega
      obtain ⟨z, hz⟩ := lastOf_some _ nonempty
      have zs : z ≤ s := by
        have test := brk.2
        rw [hz] at test
        exact of_decide_eq_true test
      have shape := lastOf_split _ z hz
      have hlen : ((R.take limit).dropLast ++ [z]).length = limit := by
        rw [← shape]
        exact brk.1
      have whole : (ins s R).take limit = (R.take limit).dropLast ++ [z] := by
        have one := skip_all limit (R.take limit).dropLast z hlen [s] R sortedR shape
          (List.pairwise_cons.mpr ⟨fun _ mem => by simp at mem, List.Pairwise.nil⟩)
          (fun y mem => by
            rw [List.mem_singleton.mp mem]
            exact ⟨zs, freshS⟩)
        rw [show [s].foldl rankStep R = rankStep R s from rfl, rankStep_fresh freshS] at one
        exact one
      have rest := skip_all limit (R.take limit).dropLast z hlen ss (ins s R) sortedR' whole
        sortedS'.2 (fun y mem => ⟨Nat.le_trans zs (Nat.le_of_lt (sortedS'.1 y mem)), freshT' y mem⟩)
      rw [rest, ← shape]
    · rw [scan_continue brk]
      by_cases full : (R.take limit).length = limit
      · rw [if_pos full]
        have nonempty : R.take limit ≠ [] := by
          intro empty
          have noLength := full
          rw [empty, List.length_nil] at noLength
          omega
        obtain ⟨z, hz⟩ := lastOf_some _ nonempty
        have sz : s < z := by
          apply Nat.not_le.mp
          intro zs
          apply brk
          refine ⟨full, ?_⟩
          rw [hz]
          exact decide_eq_true zs
        have shape := lastOf_split _ z hz
        have freshInit : s ∉ (R.take limit).dropLast := by
          intro mem
          apply notTaken
          rw [shape]
          exact List.mem_append.mpr (Or.inl mem)
        have hlen : (R.take limit).dropLast.length + 1 = limit := by
          have total : ((R.take limit).dropLast ++ [z]).length = limit := by
            rw [← shape]
            exact full
          rw [List.length_append] at total
          exact total
        generalize hinit : (R.take limit).dropLast = init at shape freshInit hlen ⊢
        have key : setInsert s init = (ins s R).take limit := by
          rw [show setInsert s init = ins s init from if_neg freshInit, ← ins_take s limit R, shape,
            ins_append_last s z sz, ← hlen, ← length_ins s, take_append_length]
        rw [key]
        exact ih (ins s R) sortedR' sortedS'.2 freshT'
      · rw [if_neg full]
        have short : R.length < limit := by
          have taken : (R.take limit).length = min limit R.length := List.length_take
          omega
        have same : R.take limit = R := take_all limit R (Nat.le_of_lt short)
        have key : setInsert s (R.take limit) = (ins s R).take limit := by
          rw [same, take_all limit (ins s R) (by rw [length_ins]; omega)]
          exact if_neg freshS
        rw [key]
        exact ih (ins s R) sortedR' sortedS'.2 freshT'

/-! ## All nodes -/

theorem fold_nodes (limit : Nat) (pos : 0 < limit) : ∀ (segs : List (List Nat)) (R : List Nat),
    R.Pairwise (· < ·) → (∀ seg ∈ segs, seg.Pairwise (· < ·)) →
    segs.flatten.Pairwise (· ≠ ·) → (∀ y ∈ segs.flatten, y ∉ R) →
    segs.foldl (scan limit) (R.take limit) = (segs.flatten.foldl rankStep R).take limit := by
  intro segs
  induction segs with
  | nil =>
    intro R _ _ _ _
    rfl
  | cons seg rest ih =>
    intro R sortedR sortedSegs distinct fresh
    have distinct' : (seg ++ rest.flatten).Pairwise (· ≠ ·) := distinct
    have parts := List.pairwise_append.mp distinct'
    have freshSeg : ∀ y ∈ seg, y ∉ R := fun y mem => fresh y (List.mem_append.mpr (Or.inl mem))
    have sortedSeg := sortedSegs seg (List.mem_cons.mpr (Or.inl rfl))
    have one := scan_take limit pos seg R sortedR sortedSeg freshSeg
    show rest.foldl (scan limit) (scan limit (R.take limit) seg) =
      ((seg ++ rest.flatten).foldl rankStep R).take limit
    rw [one, List.foldl_append]
    refine ih (seg.foldl rankStep R) (fold_sorted seg R sortedR)
      (fun s mem => sortedSegs s (List.mem_cons.mpr (Or.inr mem))) parts.2.1 ?_
    intro y mem inFold
    rcases (fold_mem y seg R).mp inFold with old | inSeg
    · exact fresh y (List.mem_append.mpr (Or.inr mem)) old
    · exact parts.2.2 y inSeg y mem rfl

/-- `RangeIndex::first` returns the `limit` least distinct sequences above `after`. -/
theorem first_eq (limit after : Nat) (pos : 0 < limit) (nodes : List (List Nat))
    (sorted : ∀ node ∈ nodes, node.Pairwise (· < ·))
    (distinct : (nodes.map (fun node => node.filter (fun seq => decide (after < seq)))).flatten.Pairwise
      (· ≠ ·)) :
    rangeFirst limit after nodes =
      (ranking (nodes.map (fun node => node.filter (fun seq => decide (after < seq)))).flatten).take
        limit := by
  have sortedSegs : ∀ seg ∈ nodes.map (fun node => node.filter (fun seq => decide (after < seq))),
      seg.Pairwise (· < ·) := by
    intro seg mem
    obtain ⟨node, inNodes, rfl⟩ := List.mem_map.mp mem
    exact (sorted node inNodes).filter _
  have main := fold_nodes limit pos _ [] List.Pairwise.nil sortedSegs distinct
    (fun _ _ mem => by simp at mem)
  rw [List.take_nil] at main
  exact main

/-- A sequence left out ranks above every returned one. -/
theorem first_least (limit after : Nat) (pos : 0 < limit) (nodes : List (List Nat))
    (sorted : ∀ node ∈ nodes, node.Pairwise (· < ·))
    (distinct : (nodes.map (fun node => node.filter (fun seq => decide (after < seq)))).flatten.Pairwise
      (· ≠ ·))
    {x y : Nat} (candidate : y ∈ (nodes.map (fun node => node.filter (fun seq => decide (after < seq)))).flatten)
    (out : y ∉ rangeFirst limit after nodes) (chosen : x ∈ rangeFirst limit after nodes) : x < y := by
  rw [first_eq limit after pos nodes sorted distinct] at out chosen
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

/-- The loop with a different stop test or without `pop_last`. -/
def scanControl (halts : Nat → Nat → Bool) (pop : Bool) (limit : Nat) : List Nat → List Nat → List Nat
  | acc, [] => acc
  | acc, s :: ss =>
    if acc.length = limit ∧ (lastOf acc).any (fun last => halts last s) = true then acc
    else scanControl halts pop limit
      (setInsert s (if acc.length = limit ∧ pop = true then acc.dropLast else acc)) ss

/-- `last >= seq` keeps the greater sequence; without `pop_last` the set
exceeds `limit`; without the stop test a full set trades its least element
for a greater one. -/
theorem stop_and_pop_controls :
    [[5], [3]].foldl (scan 1) [] = [3] ∧
      [[5], [3]].foldl (scanControl (fun last s => decide (s ≤ last)) true 1) [] = [5] ∧
      [[5], [3]].foldl (scanControl (fun last s => decide (last ≤ s)) false 1) [] = [3, 5] ∧
      [[1, 2]].foldl (scan 1) [] = [1] ∧
      [[1, 2]].foldl (scanControl (fun _ _ => false) true 1) [] = [2] := by
  decide

/-- With `limit = 0` the loop never stops inserting; `select` guards it. -/
theorem limit_zero_control : rangeFirst 0 0 [[1, 2]] = [1, 2] := by decide

end Logkeeper.Feed.FirstLimit
