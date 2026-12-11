/-!
POOLFEED-OWNER-RENDEZVOUS: `AdvanceStream::owners` in `contract/src/advances.rs`.

The owner key. `owners` hashes the domain `logkeeper/advance-owner/v2\0`, then
`range.start.put`, one end flag byte, `range.end.put` when the end is
present, the eight bytes `birth.to_be_bytes()`, and last the sixteen bytes
`keeper.0.to_be_bytes()`. `FeedKey::put` writes the length as one byte and
then the key bytes; a `FeedKey` holds at most `MAX_FEED_KEY_BYTES = 64` bytes,
so that byte is the exact length. `ownerKey` is the part between the domain and
the keeper bytes. It is injective (`ownerKey_injective`), and with the keeper
bytes of fixed width the whole hashed message determines both the stream and
the keeper (`message_injective`): both range endpoints, the end flag and the
birth view participate in the hash. The scope is not hashed (ruling of
2026-12-07): every caller ranks over the membership of the stream's own
(cell, pool) view snapshot (`Views::install` in `keeper/src/store/owner/views.rs`,
`range_owner` in `proto/src/directory/view_chain.rs`, the view update loop in
`server/src/forwarding.rs` and `AdvanceForwarder::new`).

The ranking. For one stream, `score keeper` is the big-endian value of the
SHA-256 digest of that message, so comparing digests as byte arrays compares
scores. `best` holds `(digest, Reverse(keeper))` in descending order: `a` is
held before `b` when `Before score a b`, a greater score first and, for equal
scores, the smaller keeper id first. Two entries are equal exactly when their
keepers are. On a strictly descending `best`,
`binary_search_by(|current| ranked.cmp(current))` returns `Ok` exactly when
the keeper is already held, and otherwise `Err(position)` with `position` the
number of held entries ranked before it (`countBefore`). The loop body is then
`step`: skip a held keeper; for `position < REPLICAS = 3`, `pop` when full and
`insert(position, ranked)`; otherwise keep `best`.

`owners_eq` proves the loop returns the first three entries of `ranking`, the
distinct members in descending rank (`ranking_sorted`, `ranking_mem`), and
`owners_congr` that any two membership lists with the same members, so any
permutation (`owners_perm`) or duplicated input (`owners_duplicate`), rank
identically.
-/

namespace Logkeeper.Feed.OwnerRanking

/-! ## The owner key -/

/-- The stream fields `owners` hashes, as bytes: `start` and `stop` are
`FeedKey` bytes and `birth` is `birth.to_be_bytes()`. -/
structure OwnerStream where
  start : List Nat
  stopKey : Option (List Nat)
  birth : List Nat

/-- The end flag, then `end.put` when the range has an end. -/
def endBytes : Option (List Nat) → List Nat
  | none => [0]
  | some stopKey => 1 :: stopKey.length :: stopKey

/-- `start.put`, the end flag and `end.put`, then the birth view. -/
def ownerKey (s : OwnerStream) : List Nat :=
  s.start.length :: (s.start ++ (endBytes s.stopKey ++ s.birth))

theorem endBytes_inj {a b : Option (List Nat)} {x y : List Nat}
    (h : endBytes a ++ x = endBytes b ++ y) : a = b ∧ x = y := by
  cases a with
  | none =>
    cases b with
    | none =>
      have h' : 0 :: x = 0 :: y := h
      exact ⟨rfl, (List.cons.inj h').2⟩
    | some e =>
      have h' : 0 :: x = 1 :: e.length :: (e ++ y) := h
      exact absurd (List.cons.inj h').1 (by decide)
  | some d =>
    cases b with
    | none =>
      have h' : 1 :: d.length :: (d ++ x) = 0 :: y := h
      exact absurd (List.cons.inj h').1 (by decide)
    | some e =>
      have h' : 1 :: d.length :: (d ++ x) = 1 :: e.length :: (e ++ y) := h
      have lengths := List.cons.inj (List.cons.inj h').2
      have parts := List.append_inj lengths.2 lengths.1
      exact ⟨congrArg some parts.1, parts.2⟩

/-- Distinct streams have distinct owner keys. -/
theorem ownerKey_injective {s t : OwnerStream} (h : ownerKey s = ownerKey t) : s = t := by
  cases s with
  | mk start stopKey birth =>
    cases t with
    | mk start' stopKey' birth' =>
      have h' : start.length :: (start ++ (endBytes stopKey ++ birth)) =
          start'.length :: (start' ++ (endBytes stopKey' ++ birth')) := h
      have heads := List.cons.inj h'
      have parts := List.append_inj heads.2 heads.1
      have fields := endBytes_inj parts.2
      rw [parts.1, fields.1, fields.2]

/-- The hashed message after the fixed domain: the owner key, then the
fixed-width keeper bytes. It determines both the stream and the keeper. -/
theorem message_injective {s t : OwnerStream} {keeper keeper' : List Nat}
    (fixed : keeper.length = keeper'.length) (h : ownerKey s ++ keeper = ownerKey t ++ keeper') :
    s = t ∧ keeper = keeper' :=
  have parts := List.append_inj' h fixed
  ⟨ownerKey_injective parts.1, parts.2⟩

/-! ### Controls for the owner key

Dropping the birth view, the start, or the end flag and end from the hashed
bytes makes two distinct streams of one scope share every score, so a
successor range (birth 2) or the two sides of a split rank identically. -/

def keyWithoutBirth (s : OwnerStream) : List Nat := s.start.length :: (s.start ++ endBytes s.stopKey)

def keyWithoutStart (s : OwnerStream) : List Nat := endBytes s.stopKey ++ s.birth

def keyWithoutEnd (s : OwnerStream) : List Nat := s.start.length :: (s.start ++ s.birth)

theorem dropping_birth_control :
    keyWithoutBirth ⟨[], none, [0, 0, 0, 0, 0, 0, 0, 1]⟩ =
        keyWithoutBirth ⟨[], none, [0, 0, 0, 0, 0, 0, 0, 2]⟩ ∧
      ownerKey ⟨[], none, [0, 0, 0, 0, 0, 0, 0, 1]⟩ ≠ ownerKey ⟨[], none, [0, 0, 0, 0, 0, 0, 0, 2]⟩ := by
  decide

theorem dropping_start_control :
    keyWithoutStart ⟨[], none, [0, 0, 0, 0, 0, 0, 0, 1]⟩ =
        keyWithoutStart ⟨[109], none, [0, 0, 0, 0, 0, 0, 0, 1]⟩ ∧
      ownerKey ⟨[], none, [0, 0, 0, 0, 0, 0, 0, 1]⟩ ≠ ownerKey ⟨[109], none, [0, 0, 0, 0, 0, 0, 0, 1]⟩ := by
  decide

theorem dropping_end_control :
    keyWithoutEnd ⟨[], none, [0, 0, 0, 0, 0, 0, 0, 1]⟩ =
        keyWithoutEnd ⟨[], some [109], [0, 0, 0, 0, 0, 0, 0, 1]⟩ ∧
      ownerKey ⟨[], none, [0, 0, 0, 0, 0, 0, 0, 1]⟩ ≠ ownerKey ⟨[], some [109], [0, 0, 0, 0, 0, 0, 0, 1]⟩ := by
  decide

/-! ## List lemmas -/

/-- `best.insert(position, keeper)` for `position ≤ best.len()`. -/
def insertAt (p k : Nat) (l : List Nat) : List Nat := l.take p ++ k :: l.drop p

/-- The loop body once `position` is known: `pop` when full, then insert. -/
def stepAt (best : List Nat) (k p : Nat) : List Nat :=
  if p < 3 then insertAt p k (if best.length = 3 then best.dropLast else best) else best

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

/-- Pop-then-insert below `REPLICAS` is insert-then-truncate. -/
theorem stepAt_eq (best : List Nat) (k p : Nat) (short : best.length ≤ 3)
    (inside : p ≤ best.length) : stepAt best k p = (insertAt p k best).take 3 := by
  rcases best with _ | ⟨a, _ | ⟨b, _ | ⟨c, _ | ⟨d, rest⟩⟩⟩⟩
  · simp only [List.length_nil] at inside
    have atZero : p = 0 := by omega
    subst atZero
    rfl
  · simp only [List.length_cons, List.length_nil] at inside
    have choices : p = 0 ∨ p = 1 := by omega
    rcases choices with rfl | rfl <;> rfl
  · simp only [List.length_cons, List.length_nil] at inside
    have choices : p = 0 ∨ p = 1 ∨ p = 2 := by omega
    rcases choices with rfl | rfl | rfl <;> rfl
  · simp only [List.length_cons, List.length_nil] at inside
    have choices : p = 0 ∨ p = 1 ∨ p = 2 ∨ p = 3 := by omega
    rcases choices with rfl | rfl | rfl | rfl <;> rfl
  · simp only [List.length_cons] at short <;> omega

/-! ## The ranking loop -/

section Ranking

variable (score : Nat → Nat)

/-- `(digest(a), Reverse(a)) > (digest(b), Reverse(b))`. -/
def Before (a b : Nat) : Prop := score b < score a ∨ (score a = score b ∧ a < b)

instance (a b : Nat) : Decidable (Before score a b) :=
  inferInstanceAs (Decidable (score b < score a ∨ (score a = score b ∧ a < b)))

theorem before_irrefl (a : Nat) : ¬ Before score a a := by
  intro h
  unfold Before at h
  rcases h with lt | ⟨_, lt⟩
  · exact Nat.lt_irrefl _ lt
  · exact Nat.lt_irrefl _ lt

theorem before_trans {a b c : Nat} (ab : Before score a b) (bc : Before score b c) :
    Before score a c := by
  unfold Before at *
  rcases ab with ab | ⟨ab, ab'⟩ <;> rcases bc with bc | ⟨bc, bc'⟩
  · exact Or.inl (by omega)
  · exact Or.inl (by omega)
  · exact Or.inl (by omega)
  · exact Or.inr ⟨by omega, by omega⟩

theorem before_asymm {a b : Nat} (ab : Before score a b) (ba : Before score b a) : False :=
  before_irrefl score a (before_trans score ab ba)

theorem before_total {a b : Nat} (ne : a ≠ b) : Before score a b ∨ Before score b a := by
  unfold Before
  rcases Nat.lt_trichotomy (score a) (score b) with lt | eq | gt
  · exact Or.inr (Or.inl lt)
  · rcases Nat.lt_or_gt_of_ne ne with ab | ba
    · exact Or.inl (Or.inr ⟨eq, ab⟩)
    · exact Or.inr (Or.inr ⟨eq.symm, ba⟩)
  · exact Or.inl (Or.inl gt)

/-- `Err(position)`: the number of held entries ranked before `k`. -/
def countBefore (k : Nat) : List Nat → Nat
  | [] => 0
  | x :: xs => if Before score x k then countBefore k xs + 1 else countBefore k xs

/-- One iteration of the loop in `AdvanceStream::owners`. -/
def step (best : List Nat) (k : Nat) : List Nat :=
  if k ∈ best then best else stepAt best k (countBefore score k best)

/-- `AdvanceStream::owners` over a membership snapshot. -/
def owners (membership : List Nat) : List Nat := membership.foldl (step score) []

/-- Insert into a descending list before the first entry not ranked before `k`. -/
def ins (k : Nat) : List Nat → List Nat
  | [] => [k]
  | x :: xs => if Before score x k then x :: ins k xs else k :: x :: xs

def rankStep (acc : List Nat) (k : Nat) : List Nat := if k ∈ acc then acc else ins score k acc

/-- Every distinct member, in descending rank. -/
def ranking (membership : List Nat) : List Nat := membership.foldl (rankStep score) []

theorem ins_cons_pos {k x : Nat} {xs : List Nat} (h : Before score x k) :
    ins score k (x :: xs) = x :: ins score k xs := if_pos h

theorem ins_cons_neg {k x : Nat} {xs : List Nat} (h : ¬ Before score x k) :
    ins score k (x :: xs) = k :: x :: xs := if_neg h

theorem countBefore_cons_pos {k x : Nat} {xs : List Nat} (h : Before score x k) :
    countBefore score k (x :: xs) = countBefore score k xs + 1 := if_pos h

theorem rankStep_held {acc : List Nat} {k : Nat} (held : k ∈ acc) : rankStep score acc k = acc :=
  if_pos held

theorem rankStep_fresh {acc : List Nat} {k : Nat} (fresh : k ∉ acc) :
    rankStep score acc k = ins score k acc :=
  if_neg fresh

theorem step_held {best : List Nat} {k : Nat} (held : k ∈ best) : step score best k = best :=
  if_pos held

theorem step_fresh {best : List Nat} {k : Nat} (fresh : k ∉ best) :
    step score best k = stepAt best k (countBefore score k best) :=
  if_neg fresh

theorem countBefore_le (k : Nat) (l : List Nat) : countBefore score k l ≤ l.length := by
  induction l with
  | nil => exact Nat.le_refl 0
  | cons x xs ih =>
    show (if Before score x k then countBefore score k xs + 1 else countBefore score k xs) ≤
      xs.length + 1
    split <;> omega

theorem countBefore_zero (k : Nat) (l : List Nat) (after : ∀ y ∈ l, ¬ Before score y k) :
    countBefore score k l = 0 := by
  induction l with
  | nil => rfl
  | cons x xs ih =>
    show (if Before score x k then countBefore score k xs + 1 else countBefore score k xs) = 0
    rw [if_neg (after x (List.mem_cons.mpr (Or.inl rfl))),
      ih (fun y mem => after y (List.mem_cons.mpr (Or.inr mem)))]

theorem mem_ins (k y : Nat) (l : List Nat) : y ∈ ins score k l ↔ y = k ∨ y ∈ l := by
  induction l with
  | nil =>
    show y ∈ [k] ↔ y = k ∨ y ∈ []
    simp
  | cons x xs ih =>
    by_cases h : Before score x k
    · rw [ins_cons_pos score h, List.mem_cons, ih, List.mem_cons]
      constructor
      · rintro (e | e | e)
        · exact Or.inr (Or.inl e)
        · exact Or.inl e
        · exact Or.inr (Or.inr e)
      · rintro (e | e | e)
        · exact Or.inr (Or.inl e)
        · exact Or.inl e
        · exact Or.inr (Or.inr e)
    · rw [ins_cons_neg score h]
      exact List.mem_cons

/-- On a descending list without `k`, `ins` is `insert(position, k)`. -/
theorem ins_eq_insertAt (k : Nat) (l : List Nat) (sorted : l.Pairwise (Before score))
    (fresh : k ∉ l) : ins score k l = insertAt (countBefore score k l) k l := by
  induction l with
  | nil => rfl
  | cons x xs ih =>
    have sorted' := List.pairwise_cons.mp sorted
    have fresh' : k ∉ xs := fun mem => fresh (List.mem_cons.mpr (Or.inr mem))
    by_cases h : Before score x k
    · rw [ins_cons_pos score h, countBefore_cons_pos score h, ih sorted'.2 fresh']
      rfl
    · have below : ∀ y ∈ x :: xs, ¬ Before score y k := by
        intro y mem
        rcases List.mem_cons.mp mem with eq | mem
        · rw [eq]
          exact h
        · exact fun yk => h (before_trans score (sorted'.1 y mem) yk)
      rw [ins_cons_neg score h, countBefore_zero score k (x :: xs) below]
      rfl

theorem ins_pairwise (k : Nat) (l : List Nat) (sorted : l.Pairwise (Before score))
    (fresh : k ∉ l) : (ins score k l).Pairwise (Before score) := by
  induction l with
  | nil =>
    show [k].Pairwise (Before score)
    exact List.pairwise_cons.mpr ⟨fun _ mem => by simp at mem, List.Pairwise.nil⟩
  | cons x xs ih =>
    have sorted' := List.pairwise_cons.mp sorted
    have ne : k ≠ x := fun eq => fresh (List.mem_cons.mpr (Or.inl eq))
    have fresh' : k ∉ xs := fun mem => fresh (List.mem_cons.mpr (Or.inr mem))
    by_cases h : Before score x k
    · rw [ins_cons_pos score h]
      refine List.pairwise_cons.mpr ⟨?_, ih sorted'.2 fresh'⟩
      intro y mem
      rcases (mem_ins score k y xs).mp mem with eq | mem
      · rw [eq]
        exact h
      · exact sorted'.1 y mem
    · rw [ins_cons_neg score h]
      have kx : Before score k x := (before_total score ne).resolve_right h
      refine List.pairwise_cons.mpr ⟨?_, sorted⟩
      intro y mem
      rcases List.mem_cons.mp mem with eq | mem
      · rw [eq]
        exact kx
      · exact before_trans score kx (sorted'.1 y mem)

/-- Inserting into the first `n` entries keeps the first `n` of inserting into all. -/
theorem ins_take (k : Nat) (n : Nat) (l : List Nat) :
    (ins score k (l.take n)).take n = (ins score k l).take n := by
  induction l generalizing n with
  | nil => rw [List.take_nil]
  | cons x xs ih =>
    cases n with
    | zero => rfl
    | succ m =>
      show (ins score k (x :: xs.take m)).take (m + 1) = (ins score k (x :: xs)).take (m + 1)
      by_cases h : Before score x k
      · rw [ins_cons_pos score h, ins_cons_pos score h]
        show x :: (ins score k (xs.take m)).take m = x :: (ins score k xs).take m
        rw [ih m]
      · rw [ins_cons_neg score h, ins_cons_neg score h]
        show k :: (x :: xs.take m).take m = k :: (x :: xs).take m
        rw [take_cons_take]

/-- A held member outside the first `n` entries lands outside them again. -/
theorem ins_take_held (k : Nat) (n : Nat) (l : List Nat) (sorted : l.Pairwise (Before score))
    (held : k ∈ l) (out : k ∉ l.take n) : (ins score k l).take n = l.take n := by
  induction l generalizing n with
  | nil => simp at held
  | cons x xs ih =>
    cases n with
    | zero => rfl
    | succ m =>
      have out' : k ∉ x :: xs.take m := out
      have ne : k ≠ x := fun eq => out' (List.mem_cons.mpr (Or.inl eq))
      have outTail : k ∉ xs.take m := fun mem => out' (List.mem_cons.mpr (Or.inr mem))
      have heldTail : k ∈ xs := (List.mem_cons.mp held).resolve_left ne
      have sorted' := List.pairwise_cons.mp sorted
      rw [ins_cons_pos score (sorted'.1 k heldTail)]
      show x :: (ins score k xs).take m = x :: xs.take m
      rw [ih m sorted'.2 heldTail outTail]

theorem rankStep_pairwise (acc : List Nat) (k : Nat) (sorted : acc.Pairwise (Before score)) :
    (rankStep score acc k).Pairwise (Before score) := by
  by_cases held : k ∈ acc
  · rw [rankStep_held score held]
    exact sorted
  · rw [rankStep_fresh score held]
    exact ins_pairwise score k acc sorted held

theorem rankStep_mem (acc : List Nat) (k y : Nat) :
    y ∈ rankStep score acc k ↔ y ∈ acc ∨ y = k := by
  by_cases held : k ∈ acc
  · rw [rankStep_held score held]
    constructor
    · exact Or.inl
    · intro e
      rcases e with mem | eq
      · exact mem
      · rw [eq]
        exact held
  · rw [rankStep_fresh score held, mem_ins score k y acc]
    exact Or.comm

/-- One loop iteration on the first three ranked entries is the first three
of one ranking step. -/
theorem step_take (acc : List Nat) (k : Nat) (sorted : acc.Pairwise (Before score)) :
    step score (acc.take 3) k = (rankStep score acc k).take 3 := by
  have sortedTake : (acc.take 3).Pairwise (Before score) :=
    List.Pairwise.sublist (List.take_sublist ..) sorted
  by_cases top : k ∈ acc.take 3
  · rw [step_held score top, rankStep_held score (List.mem_of_mem_take top)]
  · have short : (acc.take 3).length ≤ 3 := by
      rw [List.length_take]
      omega
    rw [step_fresh score top, stepAt_eq _ k _ short (countBefore_le score k _),
      ← ins_eq_insertAt score k _ sortedTake top, ins_take score k 3 acc]
    by_cases held : k ∈ acc
    · rw [rankStep_held score held, ins_take_held score k 3 acc sorted held top]
    · rw [rankStep_fresh score held]

theorem fold_take (l : List Nat) : ∀ acc : List Nat, acc.Pairwise (Before score) →
    l.foldl (step score) (acc.take 3) = (l.foldl (rankStep score) acc).take 3 := by
  induction l with
  | nil =>
    intro acc _
    rfl
  | cons k ks ih =>
    intro acc sorted
    show ks.foldl (step score) (step score (acc.take 3) k) =
      (ks.foldl (rankStep score) (rankStep score acc k)).take 3
    rw [step_take score acc k sorted]
    exact ih _ (rankStep_pairwise score acc k sorted)

theorem fold_pairwise (l : List Nat) : ∀ acc : List Nat, acc.Pairwise (Before score) →
    (l.foldl (rankStep score) acc).Pairwise (Before score) := by
  induction l with
  | nil =>
    intro acc sorted
    exact sorted
  | cons k ks ih =>
    intro acc sorted
    exact ih _ (rankStep_pairwise score acc k sorted)

theorem fold_mem (y : Nat) (l : List Nat) : ∀ acc : List Nat,
    y ∈ l.foldl (rankStep score) acc ↔ y ∈ acc ∨ y ∈ l := by
  induction l with
  | nil =>
    intro acc
    simp
  | cons k ks ih =>
    intro acc
    show y ∈ ks.foldl (rankStep score) (rankStep score acc k) ↔ y ∈ acc ∨ y ∈ k :: ks
    rw [ih, List.mem_cons, rankStep_mem score]
    exact or_assoc

/-! ## The shipped result -/

/-- The ranking is strictly descending: distinct members, greater score first,
and for equal scores the smaller keeper id first. -/
theorem ranking_sorted (l : List Nat) : (ranking score l).Pairwise (Before score) :=
  fold_pairwise score l [] List.Pairwise.nil

theorem ranking_mem (y : Nat) (l : List Nat) : y ∈ ranking score l ↔ y ∈ l :=
  (fold_mem score y l []).trans (by simp)

/-- The loop returns the first three distinct members in descending rank. -/
theorem owners_eq (l : List Nat) : owners score l = (ranking score l).take 3 :=
  fold_take score l [] List.Pairwise.nil

theorem owners_sorted (l : List Nat) : (owners score l).Pairwise (Before score) := by
  rw [owners_eq score l]
  exact List.Pairwise.sublist (List.take_sublist ..) (ranking_sorted score l)

theorem owners_mem {l : List Nat} {y : Nat} (h : y ∈ owners score l) : y ∈ l := by
  rw [owners_eq score l] at h
  exact (ranking_mem score y l).mp (List.mem_of_mem_take h)

theorem owners_length (l : List Nat) :
    (owners score l).length = min 3 (ranking score l).length := by
  rw [owners_eq score l, List.length_take]

/-- A member left out ranks after every chosen owner. -/
theorem owners_best {l : List Nat} {x y : Nat} (member : y ∈ l) (out : y ∉ owners score l)
    (chosen : x ∈ owners score l) : Before score x y := by
  rw [owners_eq score l] at out chosen
  have sorted : ((ranking score l).take 3 ++ (ranking score l).drop 3).Pairwise (Before score) := by
    rw [List.take_append_drop]
    exact ranking_sorted score l
  have ranked : y ∈ (ranking score l).take 3 ++ (ranking score l).drop 3 := by
    rw [List.take_append_drop]
    exact (ranking_mem score y l).mpr member
  rcases List.mem_append.mp ranked with top3 | later
  · exact absurd top3 out
  · exact (List.pairwise_append.mp sorted).2.2 x chosen y later

/-- Two strictly descending lists with the same members are equal. -/
theorem sorted_ext (a : List Nat) : ∀ b : List Nat, a.Pairwise (Before score) →
    b.Pairwise (Before score) → (∀ y, y ∈ a ↔ y ∈ b) → a = b := by
  induction a with
  | nil =>
    intro b _ _ same
    cases b with
    | nil => rfl
    | cons y ys => exact absurd ((same y).mpr (List.mem_cons.mpr (Or.inl rfl))) (by simp)
  | cons x xs ih =>
    intro b sa sb same
    cases b with
    | nil => exact absurd ((same x).mp (List.mem_cons.mpr (Or.inl rfl))) (by simp)
    | cons y ys =>
      have sa' := List.pairwise_cons.mp sa
      have sb' := List.pairwise_cons.mp sb
      have heads : x = y := by
        apply Classical.byContradiction
        intro ne
        have xb := (same x).mp (List.mem_cons.mpr (Or.inl rfl))
        have ya := (same y).mpr (List.mem_cons.mpr (Or.inl rfl))
        have xys : x ∈ ys := (List.mem_cons.mp xb).resolve_left ne
        have yxs : y ∈ xs := (List.mem_cons.mp ya).resolve_left (fun eq => ne eq.symm)
        exact before_asymm score (sa'.1 y yxs) (sb'.1 x xys)
      subst heads
      have tails : ∀ z, z ∈ xs ↔ z ∈ ys := by
        intro z
        constructor
        · intro zx
          rcases List.mem_cons.mp ((same z).mp (List.mem_cons.mpr (Or.inr zx))) with eq | zy
          · rw [eq] at zx
            exact absurd (sa'.1 _ zx) (before_irrefl score _)
          · exact zy
        · intro zy
          rcases List.mem_cons.mp ((same z).mpr (List.mem_cons.mpr (Or.inr zy))) with eq | zx
          · rw [eq] at zy
            exact absurd (sb'.1 _ zy) (before_irrefl score _)
          · exact zx
      rw [ih ys sa'.2 sb'.2 tails]

/-- Two membership lists with the same members rank identically. -/
theorem owners_congr {l l' : List Nat} (same : ∀ y, y ∈ l ↔ y ∈ l') :
    owners score l = owners score l' := by
  rw [owners_eq score l, owners_eq score l',
    sorted_ext score (ranking score l) (ranking score l') (ranking_sorted score l)
      (ranking_sorted score l')
      (fun y => (ranking_mem score y l).trans ((same y).trans (ranking_mem score y l').symm))]

theorem owners_perm {l l' : List Nat} (h : l.Perm l') : owners score l = owners score l' :=
  owners_congr score (fun _ => h.mem_iff)

theorem owners_duplicate (l extra : List Nat) (held : ∀ y ∈ extra, y ∈ l) :
    owners score (l ++ extra) = owners score l :=
  owners_congr score (fun y => ⟨fun mem => (List.mem_append.mp mem).elim id (held y),
    fun mem => List.mem_append.mpr (Or.inl mem)⟩)

end Ranking

/-! ## Controls for the ranking

With the identity score a greater keeper id ranks first; with a constant
score the ties go to the smaller ids. Ranking a truncated membership loses a
better member, and dropping the `Ok` (held) check lets one member occupy
more than one place. -/

theorem ties_ascending_keeper_id : owners (fun _ => 0) [5, 3, 1, 2] = [1, 2, 3] := by decide

theorem truncating_membership_control :
    owners id [1, 2, 3, 4] = [4, 3, 2] ∧ owners id ([1, 2, 3, 4].take 3) ≠ [4, 3, 2] := by
  decide

def ownersWithoutHeldCheck (membership : List Nat) : List Nat :=
  membership.foldl (fun best k => stepAt best k (countBefore id k best)) []

theorem duplicate_occupancy_control :
    owners id [7, 7, 15] = [15, 7] ∧ ownersWithoutHeldCheck [7, 7, 15] = [15, 7, 7] := by
  decide

end Logkeeper.Feed.OwnerRanking
