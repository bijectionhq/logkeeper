import Logkeeper.Attest.Crypto

/-! The canonical Merkle split and bottom-up inclusion and consistency paths. -/

namespace Logkeeper.Attest.Merkle

/-- Empty, leaf, and binary-node inputs have disjoint encodings. -/
inductive Input (Leaf Digest : Type) where
  | empty
  | leaf (value : Leaf)
  | node (left right : Digest)
  deriving DecidableEq

abbrev Hash (Leaf Digest : Type) := Input Leaf Digest → Digest

/-- Byte framing of the three Merkle inputs. -/
def encodeInput (encodeLeaf : Leaf → List UInt8) (encodeNode : Digest × Digest → List UInt8) :
    Input Leaf Digest → List UInt8
  | .empty => []
  | .leaf leaf => 0 :: encodeLeaf leaf
  | .node left right => 1 :: encodeNode (left, right)

def split (size : Nat) : Nat := 2 ^ (size - 1).log2

theorem split_spec {size : Nat} (branch : 2 ≤ size) :
    (∃ h, split size = 2 ^ h) ∧ split size < size ∧ size ≤ 2 * split size := by
  refine ⟨⟨_, rfl⟩, ?_, ?_⟩
  · have := Nat.log2_self_le (n := size - 1) (by omega)
    simp only [split]
    omega
  · have := Nat.lt_log2_self (n := size - 1)
    rw [Nat.pow_succ, Nat.mul_comm] at this
    simp only [split]
    omega

private theorem split_pos (size : Nat) : 0 < split size :=
  Nat.pow_pos (by decide)

private theorem split_lt {size : Nat} (branch : 2 ≤ size) : split size < size :=
  (split_spec branch).2.1

private theorem split_right {earlier later : Nat} (branch : 2 ≤ later)
    (past : split later < earlier) (before : earlier ≤ later) : split earlier = split later := by
  have ⟨⟨height, power⟩, _, upper⟩ := split_spec branch
  have lowerBound : 2 ^ height ≤ earlier - 1 := by omega
  have upperBound : earlier - 1 < 2 ^ (height + 1) := by
    rw [Nat.pow_succ, Nat.mul_comm, ← power]
    omega
  have log := (Nat.log2_eq_iff (n := earlier - 1) (k := height) (by omega)).2
    ⟨lowerBound, upperBound⟩
  calc
    split earlier = 2 ^ height := by simp [split, log]
    _ = split later := power.symm

variable {Leaf Digest : Type}

private theorem lengthRecOn {motive : List Leaf → Prop} (xs : List Leaf)
    (ind : ∀ xs, (∀ ys, ys.length < xs.length → motive ys) → motive xs) : motive xs :=
  (measure (List.length : List Leaf → Nat)).wf.induction xs ind

def mth (hash : Hash Leaf Digest) (leaves : List Leaf) : Digest :=
  match leaves with
  | [] => hash .empty
  | [leaf] => hash (.leaf leaf)
  | a :: b :: rest =>
    let k := split (a :: b :: rest).length
    hash (.node (mth hash ((a :: b :: rest).take k)) (mth hash ((a :: b :: rest).drop k)))
termination_by leaves.length
decreasing_by
  all_goals
    have lt := split_lt (size := (a :: b :: rest).length) (by simp)
    have pos := split_pos (a :: b :: rest).length
    simp only [List.length_take, List.length_drop]
    omega

@[simp] theorem mth_nil (hash : Hash Leaf Digest) : mth hash [] = hash .empty := by
  rw [mth]

@[simp] theorem mth_singleton (hash : Hash Leaf Digest) (leaf : Leaf) :
    mth hash [leaf] = hash (.leaf leaf) := by
  rw [mth]

theorem mth_node (hash : Hash Leaf Digest) {xs : List Leaf} (branch : 2 ≤ xs.length) :
    mth hash xs =
      hash (.node (mth hash (xs.take (split xs.length))) (mth hash (xs.drop (split xs.length)))) := by
  match xs with
  | [] | [_] => simp at branch
  | _ :: _ :: _ => rw [mth]

/-- HM1. Equality of roots identifies the full ordered leaf sequence. -/
theorem mth_injective {hash : Hash Leaf Digest} (injective : HInj hash) :
    HInj (mth hash) := by
  intro xs
  induction xs using lengthRecOn with
  | ind xs ih =>
    intro ys same
    match xs, ys with
    | [], [] => rfl
    | [a], [b] =>
      have := injective (by simpa using same : hash (.leaf a) = hash (.leaf b))
      cases this
      rfl
    | [], [_] | [_], [] =>
      simp only [mth_nil, mth_singleton] at same
      cases injective same
    | [], b :: c :: rest | [_], b :: c :: rest =>
      rw [mth_node hash (xs := b :: c :: rest) (by simp)] at same
      simp only [mth_nil, mth_singleton] at same
      cases injective same
    | a :: b :: rest, [] | a :: b :: rest, [_] =>
      rw [mth_node hash (xs := a :: b :: rest) (by simp)] at same
      simp only [mth_nil, mth_singleton] at same
      cases injective same
    | a :: b :: rest, c :: d :: tail =>
      let xs := a :: b :: rest
      let ys := c :: d :: tail
      change mth hash xs = mth hash ys at same
      rw [mth_node hash (xs := xs) (by simp [xs]), mth_node hash (xs := ys) (by simp [ys])] at same
      injection injective same with left right
      have lt := split_lt (size := xs.length) (by simp [xs])
      have pos := split_pos xs.length
      have leftEq := ih (xs.take (split xs.length)) (by change (xs.take (split xs.length)).length < xs.length; simp only [List.length_take]; omega) left
      have rightEq := ih (xs.drop (split xs.length)) (by change (xs.drop (split xs.length)).length < xs.length; simp only [List.length_drop]; omega) right
      change xs = ys
      rw [← List.take_append_drop (split xs.length) xs, ← List.take_append_drop (split ys.length) ys,
        leftEq, rightEq]

namespace Encoded

/-- HM1 for byte hashes. The framing separates leaves from nodes even when their payloads agree. -/
theorem mth_injective {hash : List UInt8 → Digest} (hashInj : HInj hash)
    {encodeLeaf : Leaf → List UInt8} (leafInj : HInj encodeLeaf)
    {encodeNode : Digest × Digest → List UInt8} (nodeInj : HInj encodeNode) :
    HInj (mth (hash ∘ encodeInput encodeLeaf encodeNode)) := by
  apply Merkle.mth_injective
  intro a b same
  have encoded := hashInj same
  cases a <;> cases b <;> simp [encodeInput] at encoded
  · rfl
  · rw [leafInj encoded]
  · obtain ⟨left, right⟩ := Prod.mk.inj (nodeInj encoded)
    rw [left, right]

end Encoded

/-- Replay an inclusion path, leaving any suffix for callers higher in the tree. -/
def inclusion (hash : Hash Leaf Digest) (index size : Nat) (leaf : Digest)
    (proof : List Digest) : Option (Digest × List Digest) :=
  if _branch : 2 ≤ size then
    let k := split size
    if index < k then do
      let (left, rest) ← inclusion hash index k leaf proof
      match rest with
      | right :: suffix => pure (hash (.node left right), suffix)
      | [] => none
    else do
      let (right, rest) ← inclusion hash (index - k) (size - k) leaf proof
      match rest with
      | left :: suffix => pure (hash (.node left right), suffix)
      | [] => none
  else some (leaf, proof)
termination_by size
decreasing_by
  · exact split_lt _branch
  · have := split_pos size
    omega

def rootFromPath (hash : Hash Leaf Digest) (at_ : Nat) (leaf : Leaf) (size : Nat)
    (proof : List Digest) : Option Digest := do
  if at_ = 0 ∨ size < at_ then none
  else
    let (root, rest) ← inclusion hash (at_ - 1) size (hash (.leaf leaf)) proof
    if rest.isEmpty then some root else none

/-- The expected number of siblings, independent of leaf and proof values. -/
def pathLength (index size : Nat) : Nat :=
  if _branch : 2 ≤ size then
    let k := split size
    if index < k then pathLength index k + 1
    else pathLength (index - k) (size - k) + 1
  else 0
termination_by size
decreasing_by
  · exact split_lt _branch
  · have := split_pos size
    omega

def path (hash : Hash Leaf Digest) (xs : List Leaf) (index : Nat) : List Digest :=
  if _branch : 2 ≤ xs.length then
    let k := split xs.length
    if index < k then path hash (xs.take k) index ++ [mth hash (xs.drop k)]
    else path hash (xs.drop k) (index - k) ++ [mth hash (xs.take k)]
  else []
termination_by xs.length
decreasing_by
  · have := split_lt _branch
    simp only [List.length_take]
    omega
  · have := split_pos xs.length
    simp only [List.length_drop]
    omega

private theorem split_take_length {xs : List Leaf} (branch : 2 ≤ xs.length) :
    (xs.take (split xs.length)).length = split xs.length := by
  simp [Nat.min_eq_left (Nat.le_of_lt (split_lt branch))]

private theorem inclusion_replay (hash : Hash Leaf Digest) (xs : List Leaf) (index : Nat)
    (value : Leaf) (suffix : List Digest) (atIndex : xs[index]? = some value) :
    inclusion hash index xs.length (hash (.leaf value)) (path hash xs index ++ suffix) =
      some (mth hash xs, suffix) := by
  induction xs using lengthRecOn generalizing index suffix with
  | ind xs ih =>
    rw [inclusion, path]
    by_cases branch : 2 ≤ xs.length
    · simp only [dite_eq_left branch]
      rw [mth_node hash branch]
      let k := split xs.length
      have leftLen : (xs.take k).length = k := split_take_length branch
      have rightLen : (xs.drop k).length = xs.length - k := List.length_drop
      have lt := split_lt branch
      have pos := split_pos xs.length
      by_cases left : index < split xs.length
      · simp only [ite_eq_left left, List.append_assoc, List.singleton_append]
        have atLeft : (xs.take k)[index]? = some value := by rwa [List.getElem?_take_of_lt left]
        have hit := ih (xs.take k) (by omega) index (mth hash (xs.drop k) :: suffix) atLeft
        rw [leftLen] at hit
        rw [hit]
        rfl
      · simp only [ite_eq_right left, List.append_assoc, List.singleton_append]
        have atRight : (xs.drop k)[index - k]? = some value := by
          rw [List.getElem?_drop, show k + (index - k) = index by omega]
          exact atIndex
        have hit := ih (xs.drop k) (by omega) (index - k) (mth hash (xs.take k) :: suffix) atRight
        rw [rightLen] at hit
        rw [hit]
        rfl
    · simp only [dite_eq_right branch, List.nil_append]
      match xs with
      | [] => simp at atIndex
      | [a] =>
        cases index with
        | zero => simp_all
        | succ index => simp at atIndex
      | _ :: _ :: _ => simp at branch

/-- HM4, inclusion. Producing the canonical path gives the requested root. -/
theorem complete (hash : Hash Leaf Digest) {xs : List Leaf} {index : Nat} {leaf : Leaf}
    (atIndex : xs[index]? = some leaf) :
    rootFromPath hash (index + 1) leaf xs.length (path hash xs index) = some (mth hash xs) := by
  have bound : index < xs.length := by
    exact (List.getElem?_eq_some_iff.mp atIndex).1
  have replay := inclusion_replay hash xs index leaf [] atIndex
  simp only [List.append_nil] at replay
  simp [rootFromPath, show ¬ (xs.length < index + 1) by omega, replay]

private theorem inclusion_read (hash : Hash Leaf Digest) (xs : List Leaf) (index : Nat)
    (value : Leaf) (proof suffix : List Digest) (inj : HInj hash) (bound : index < xs.length)
    (replay : inclusion hash index xs.length (hash (.leaf value)) proof = some (mth hash xs, suffix)) :
    xs[index]? = some value := by
  induction xs using lengthRecOn generalizing index proof suffix with
  | ind xs ih =>
    rw [inclusion] at replay
    by_cases branch : 2 ≤ xs.length
    · simp only [dite_eq_left branch] at replay
      rw [mth_node hash branch] at replay
      let k := split xs.length
      have leftLen : (xs.take k).length = k := split_take_length branch
      have rightLen : (xs.drop k).length = xs.length - k := List.length_drop
      have lt := split_lt branch
      have pos := split_pos xs.length
      by_cases left : index < split xs.length
      · simp only [ite_eq_left left] at replay
        cases step : inclusion hash index (split xs.length) (hash (.leaf value)) proof with
        | none => simp [step] at replay
        | some res =>
          obtain ⟨root, rest⟩ := res
          cases rest with
          | nil => simp [step] at replay
          | cons sibling rest =>
            simp [step, Option.bind] at replay
            injection inj replay.1 with rootEq _
            have read := ih (xs.take k) (by omega) index proof (sibling :: rest) (by omega) (by
              rw [leftLen, step, rootEq])
            exact (List.getElem?_take_of_lt left).symm.trans read
      · simp only [ite_eq_right left] at replay
        cases step : inclusion hash (index - split xs.length) (xs.length - split xs.length) (hash (.leaf value)) proof with
        | none => simp [step] at replay
        | some res =>
          obtain ⟨root, rest⟩ := res
          cases rest with
          | nil => simp [step] at replay
          | cons sibling rest =>
            simp [step, Option.bind] at replay
            injection inj replay.1 with _ rootEq
            have read := ih (xs.drop k) (by omega) (index - k) proof (sibling :: rest) (by omega) (by
              rw [rightLen, step, rootEq])
            rwa [List.getElem?_drop, show k + (index - k) = index by omega] at read
    · simp only [dite_eq_right branch, Option.some.injEq, Prod.mk.injEq] at replay
      match xs with
      | [] => simp at bound
      | [a] =>
        have zero : index = 0 := by simpa using bound
        have leafEq := inj (by simpa using replay.1 : hash (.leaf value) = hash (.leaf a))
        cases leafEq
        simp [zero]
      | _ :: _ :: _ => simp at branch

/-- HM2. A path identifies the leaf at its one-based position in the committed tree. -/
theorem inclusion_sound {hash : Hash Leaf Digest} (inj : HInj hash) {xs : List Leaf}
    {at_ : Nat} {leaf : Leaf} {proof : List Digest}
    (verified : rootFromPath hash at_ leaf xs.length proof = some (mth hash xs)) :
    xs[at_ - 1]? = some leaf := by
  unfold rootFromPath at verified
  split at verified
  · contradiction
  · rename_i valid
    cases replay : inclusion hash (at_ - 1) xs.length (hash (.leaf leaf)) proof with
    | none => simp [replay] at verified
    | some res =>
      obtain ⟨root, rest⟩ := res
      cases rest with
      | nil =>
        simp [replay] at verified
        apply inclusion_read hash xs _ leaf proof [] inj (by omega)
        simpa [verified] using replay
      | cons _ _ => simp [replay] at verified

private theorem inclusion_consumed (hash : Hash Leaf Digest) (index size : Nat) (leaf : Digest)
    (proof : List Digest) {root : Digest} {suffix : List Digest}
    (replay : inclusion hash index size leaf proof = some (root, suffix)) :
    proof.length = pathLength index size + suffix.length := by
  induction size using Nat.strongRecOn generalizing index proof root suffix with
  | ind size ih =>
    rw [inclusion] at replay
    rw [pathLength]
    by_cases branch : 2 ≤ size
    · simp only [dite_eq_left branch] at replay ⊢
      have lt := split_lt branch
      have pos := split_pos size
      by_cases left : index < split size
      · simp only [ite_eq_left left] at replay ⊢
        cases step : inclusion hash index (split size) leaf proof with
        | none => simp [step] at replay
        | some res =>
          obtain ⟨sub, rest⟩ := res
          cases rest with
          | nil => simp [step] at replay
          | cons sibling rest =>
            simp [step, Option.bind] at replay
            have count := ih (split size) lt index proof step
            simp only [List.length_cons, replay.2] at count
            omega
      · simp only [ite_eq_right left] at replay ⊢
        cases step : inclusion hash (index - split size) (size - split size) leaf proof with
        | none => simp [step] at replay
        | some res =>
          obtain ⟨sub, rest⟩ := res
          cases rest with
          | nil => simp [step] at replay
          | cons sibling rest =>
            simp [step, Option.bind] at replay
            have count := ih (size - split size) (by omega) (index - split size) proof step
            simp only [List.length_cons, replay.2] at count
            omega
    · simp [dite_eq_right branch] at replay ⊢
      simp [replay.2]

/-- HM6, inclusion. A valid path consumes every sibling and no extra values. -/
theorem path_exact {hash : Hash Leaf Digest} {at_ size : Nat} {leaf : Leaf}
    {proof : List Digest} {root : Digest}
    (verified : rootFromPath hash at_ leaf size proof = some root) :
    proof.length = pathLength (at_ - 1) size := by
  unfold rootFromPath at verified
  split at verified
  · contradiction
  · cases replay : inclusion hash (at_ - 1) size (hash (.leaf leaf)) proof with
    | none => simp [replay] at verified
    | some res =>
      obtain ⟨sub, rest⟩ := res
      cases rest with
      | nil => simpa using inclusion_consumed hash _ _ _ _ replay
      | cons _ _ => simp [replay] at verified

/-- The leftmost subtree can reuse the claimed earlier root. Right subtrees
    must take their base root from the proof. -/
def consistency (hash : Hash Leaf Digest) (earlier later : Nat) (known : Option Digest)
    (proof : List Digest) : Option (Digest × Digest × List Digest) :=
  if _branch : earlier < later ∧ 0 < earlier then
    let k := split later
    if earlier ≤ k then do
      let (before, left, rest) ← consistency hash earlier k known proof
      match rest with
      | right :: suffix => pure (before, hash (.node left right), suffix)
      | [] => none
    else do
      let (before, after, rest) ← consistency hash (earlier - k) (later - k) none proof
      match rest with
      | left :: suffix => pure (hash (.node left before), hash (.node left after), suffix)
      | [] => none
  else
    match known, proof with
    | some root, _ => some (root, root, proof)
    | none, root :: rest => some (root, root, rest)
    | none, [] => none
termination_by later
decreasing_by
  · exact split_lt (by omega)
  · have := split_pos later
    omega

/-- Rebuild both roots for a positive-size prefix and reject trailing siblings. -/
def consRoots (hash : Hash Leaf Digest) (earlier later : Nat) (first : Digest)
    (proof : List Digest) : Option (Digest × Digest) := do
  if earlier = 0 ∨ later < earlier then none
  else
    let (left, right, rest) ← consistency hash earlier later (some first) proof
    if rest.isEmpty then some (left, right) else none

def verifyConsistency [DecidableEq Digest] (hash : Hash Leaf Digest) (earlier later : Nat)
    (first last : Digest) (proof : List Digest) : Bool :=
  if earlier = 0 then decide (first = hash .empty ∧ proof = [])
  else decide (consRoots hash earlier later first proof = some (first, last))

private def consistencyPathAux (hash : Hash Leaf Digest) (xs : List Leaf)
    (earlier : Nat) (known : Bool) : List Digest :=
  if _branch : earlier < xs.length ∧ 0 < earlier then
    let k := split xs.length
    if earlier ≤ k then
      consistencyPathAux hash (xs.take k) earlier known ++ [mth hash (xs.drop k)]
    else
      consistencyPathAux hash (xs.drop k) (earlier - k) false ++ [mth hash (xs.take k)]
  else if known then [] else [mth hash xs]
termination_by xs.length
decreasing_by
  · have := split_lt (size := xs.length) (by omega)
    simp only [List.length_take]
    omega
  · have := split_pos xs.length
    simp only [List.length_drop]
    omega

def consistencyPath (hash : Hash Leaf Digest) (xs : List Leaf) (earlier : Nat) : List Digest :=
  if earlier = 0 then [] else consistencyPathAux hash xs earlier true

private theorem prefix_node (hash : Hash Leaf Digest) {xs : List Leaf} {earlier : Nat}
    (branch : 2 ≤ xs.length) (past : split xs.length < earlier) (before : earlier ≤ xs.length) :
    mth hash (xs.take earlier) =
      hash (.node (mth hash (xs.take (split xs.length)))
        (mth hash ((xs.drop (split xs.length)).take (earlier - split xs.length)))) := by
  have lengthEq : (xs.take earlier).length = earlier := by
    simp [Nat.min_eq_left before]
  have pos := split_pos xs.length
  rw [mth_node hash (by omega), lengthEq, split_right branch past before, List.take_take,
    Nat.min_eq_left (Nat.le_of_lt past), List.drop_take]

private theorem consistency_replay (hash : Hash Leaf Digest) (xs : List Leaf) (earlier : Nat)
    (known : Bool) (suffix : List Digest) (pos : 0 < earlier) (bound : earlier ≤ xs.length) :
    consistency hash earlier xs.length
        (if known then some (mth hash (xs.take earlier)) else none)
        (consistencyPathAux hash xs earlier known ++ suffix) =
      some (mth hash (xs.take earlier), mth hash xs, suffix) := by
  induction xs using lengthRecOn generalizing earlier known suffix with
  | ind xs ih =>
    rw [consistency.eq_def, consistencyPathAux]
    by_cases branch : earlier < xs.length ∧ 0 < earlier
    · simp only [dite_eq_left branch]
      have big : 2 ≤ xs.length := by omega
      rw [mth_node hash big]
      have leftLen := split_take_length big
      have rightLen : (xs.drop (split xs.length)).length = xs.length - split xs.length :=
        List.length_drop
      have lt := split_lt big
      have smallPos := split_pos xs.length
      by_cases left : earlier ≤ split xs.length
      · simp only [ite_eq_left left, List.append_assoc, List.singleton_append]
        have hit := ih (xs.take (split xs.length)) (by omega) earlier known
          (mth hash (xs.drop (split xs.length)) :: suffix) pos (by omega)
        rw [leftLen, List.take_take, Nat.min_eq_left left] at hit
        rw [hit]
        rfl
      · simp only [ite_eq_right left, List.append_assoc, List.singleton_append]
        have hit := ih (xs.drop (split xs.length)) (by omega)
          (earlier - split xs.length) false
          (mth hash (xs.take (split xs.length)) :: suffix) (by omega) (by omega)
        simp only [rightLen, Bool.false_eq_true, ite_false] at hit
        rw [hit, prefix_node hash big (by omega) bound]
        rfl
    · have eq : earlier = xs.length := by omega
      simp only [dite_eq_right branch]
      cases known <;> simp [eq]

/-- HM4, consistency. The producer's path verifies for every prefix. -/
theorem consistency_complete [DecidableEq Digest] (hash : Hash Leaf Digest)
    (xs : List Leaf) {earlier : Nat} (bound : earlier ≤ xs.length) :
    verifyConsistency hash earlier xs.length (mth hash (xs.take earlier))
      (mth hash xs) (consistencyPath hash xs earlier) = true := by
  by_cases zero : earlier = 0
  · simp [zero, verifyConsistency, consistencyPath]
  · have replay := consistency_replay hash xs earlier true [] (by omega) bound
    simp at replay
    simp [verifyConsistency, consistencyPath, consRoots, zero,
      show ¬ xs.length < earlier by omega, replay]

private theorem consistency_read (hash : Hash Leaf Digest) (xs : List Leaf) (earlier : Nat)
    (known : Option Digest) (proof suffix : List Digest) (first : Digest) (inj : HInj hash)
    (pos : 0 < earlier) (bound : earlier ≤ xs.length)
    (replay : consistency hash earlier xs.length known proof = some (first, mth hash xs, suffix)) :
    first = mth hash (xs.take earlier) := by
  induction xs using lengthRecOn generalizing earlier known proof suffix first with
  | ind xs ih =>
    rw [consistency.eq_def] at replay
    by_cases branch : earlier < xs.length ∧ 0 < earlier
    · simp only [dite_eq_left branch] at replay
      have big : 2 ≤ xs.length := by omega
      rw [mth_node hash big] at replay
      have leftLen := split_take_length big
      have rightLen : (xs.drop (split xs.length)).length = xs.length - split xs.length :=
        List.length_drop
      have lt := split_lt big
      have smallPos := split_pos xs.length
      by_cases left : earlier ≤ split xs.length
      · simp only [ite_eq_left left] at replay
        cases step : consistency hash earlier (split xs.length) known proof with
        | none => simp [step] at replay
        | some res =>
          obtain ⟨before, root, rest⟩ := res
          cases rest with
          | nil => simp [step] at replay
          | cons sibling rest =>
            simp [step, Option.bind] at replay
            injection inj replay.2.1 with rootEq _
            have read := ih (xs.take (split xs.length)) (by omega) earlier known proof
              (sibling :: rest) before pos (by omega) (by rw [leftLen, step, rootEq])
            rw [List.take_take, Nat.min_eq_left left] at read
            exact replay.1.symm.trans read
      · simp only [ite_eq_right left] at replay
        cases step : consistency hash (earlier - split xs.length) (xs.length - split xs.length)
            none proof with
        | none => simp [step] at replay
        | some res =>
          obtain ⟨before, root, rest⟩ := res
          cases rest with
          | nil => simp [step] at replay
          | cons sibling rest =>
            simp [step, Option.bind] at replay
            injection inj replay.2.1 with siblingEq rootEq
            have read := ih (xs.drop (split xs.length)) (by omega)
              (earlier - split xs.length) none proof (sibling :: rest) before
              (by omega) (by omega) (by rw [rightLen, step, rootEq])
            rw [prefix_node hash big (by omega) bound, ← read, ← siblingEq]
            exact replay.1.symm
    · have eq : earlier = xs.length := by omega
      rw [eq, List.take_length]
      simp only [dite_eq_right branch] at replay
      cases known with
      | some root =>
        simp at replay
        exact replay.1.symm.trans replay.2.1
      | none =>
        cases proof with
        | nil => contradiction
        | cons root rest =>
          simp at replay
          exact replay.1.symm.trans replay.2.1

/-- HM3. The earlier root equals the root of the actual earlier prefix. -/
theorem consistency_sound [DecidableEq Digest] {hash : Hash Leaf Digest} (inj : HInj hash)
    {xs : List Leaf} {earlier : Nat} {first : Digest} {proof : List Digest}
    (verified : verifyConsistency hash earlier xs.length first (mth hash xs) proof = true) :
    first = mth hash (xs.take earlier) := by
  unfold verifyConsistency at verified
  split at verified
  · rename_i zero
    simpa [zero] using (of_decide_eq_true verified).1
  · have checked := of_decide_eq_true verified
    unfold consRoots at checked
    split at checked
    · contradiction
    · rename_i valid
      cases replay : consistency hash earlier xs.length (some first) proof with
      | none => simp [replay] at checked
      | some res =>
        obtain ⟨before, after, rest⟩ := res
        cases rest with
        | nil =>
          simp [replay] at checked
          apply consistency_read hash xs earlier (some first) proof [] first inj (by omega) (by omega)
          simpa [checked.1, checked.2] using replay
        | cons _ _ => simp [replay] at checked

private def consistencyLengthAux (earlier later : Nat) (known : Bool) : Nat :=
  if _branch : earlier < later ∧ 0 < earlier then
    let k := split later
    if earlier ≤ k then consistencyLengthAux earlier k known + 1
    else consistencyLengthAux (earlier - k) (later - k) false + 1
  else if known then 0 else 1
termination_by later
decreasing_by
  · exact split_lt (by omega)
  · have := split_pos later
    omega

def consistencyPathLength (earlier later : Nat) : Nat :=
  if earlier = 0 then 0 else consistencyLengthAux earlier later true

private theorem consistency_consumed (hash : Hash Leaf Digest) (earlier later : Nat)
    (known : Option Digest) (proof suffix : List Digest) (first last : Digest)
    (checked : consistency hash earlier later known proof = some (first, last, suffix)) :
    proof.length = consistencyLengthAux earlier later known.isSome + suffix.length := by
  induction later using Nat.strongRecOn generalizing earlier known proof suffix first last with
  | ind later ih =>
    rw [consistency.eq_def] at checked
    rw [consistencyLengthAux]
    by_cases branch : earlier < later ∧ 0 < earlier
    · simp only [dite_eq_left branch] at checked ⊢
      have lt := split_lt (size := later) (by omega)
      have pos := split_pos later
      by_cases left : earlier ≤ split later
      · simp only [ite_eq_left left] at checked ⊢
        cases step : consistency hash earlier (split later) known proof with
        | none => simp [step] at checked
        | some res =>
          obtain ⟨prior, root, rest⟩ := res
          cases rest with
          | nil => simp [step] at checked
          | cons sibling rest =>
            simp [step, Option.bind] at checked
            have count := ih (split later) lt earlier known proof (sibling :: rest) prior root step
            simp only [List.length_cons, checked.2.2] at count
            omega
      · simp only [ite_eq_right left] at checked ⊢
        cases step : consistency hash (earlier - split later) (later - split later) none proof with
        | none => simp [step] at checked
        | some res =>
          obtain ⟨prior, root, rest⟩ := res
          cases rest with
          | nil => simp [step] at checked
          | cons sibling rest =>
            simp [step, Option.bind] at checked
            have count := ih (later - split later) (by omega)
              (earlier - split later) none proof (sibling :: rest) prior root step
            simp only [Option.isSome_none, List.length_cons, checked.2.2] at count
            omega
    · simp only [dite_eq_right branch] at checked ⊢
      cases known with
      | some root =>
        simp at checked
        simp [checked.2.2]
      | none =>
        cases proof with
        | nil => contradiction
        | cons root rest =>
          simp at checked
          simp [checked.2.2, Nat.add_comm]

/-- HM6, consistency. No verified path can omit or append a digest. -/
theorem consistency_path_exact [DecidableEq Digest] {hash : Hash Leaf Digest}
    {earlier later : Nat} {first last : Digest} {proof : List Digest}
    (checked : verifyConsistency hash earlier later first last proof = true) :
    proof.length = consistencyPathLength earlier later := by
  unfold verifyConsistency at checked
  split at checked
  · rename_i zero
    have empty := (of_decide_eq_true checked).2
    simp [consistencyPathLength, zero, empty]
  · rename_i positive
    have verified := of_decide_eq_true checked
    unfold consRoots at verified
    split at verified
    · contradiction
    · cases replay : consistency hash earlier later (some first) proof with
      | none => simp [replay] at verified
      | some res =>
        obtain ⟨before, after, rest⟩ := res
        cases rest with
        | nil =>
          simpa [consistencyPathLength, positive] using
            consistency_consumed hash earlier later (some first) proof [] before after replay
        | cons _ _ => simp [replay] at verified

end Logkeeper.Attest.Merkle
