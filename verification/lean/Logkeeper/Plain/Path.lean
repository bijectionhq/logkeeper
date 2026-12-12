import Logkeeper.Plain.Payload

namespace Logkeeper.Plain.Path

open Logkeeper.Ideal (BatchSeal)

inductive Side where
  | left | right

/-- The two recursive branches of `fold_path` derive sibling order from the
signed size and position. The instructions run from leaf toward root. -/
def turns (size index : Nat) : List Side :=
  if large : 1 < size then
    let cut := split size
    if index < cut then turns cut index ++ [.left]
    else turns (size - cut) (index - cut) ++ [.right]
  else []
termination_by size
decreasing_by
  · exact (split_bounds large).2
  · have positive := (split_bounds large).1
    omega

def combine (hash : HashInput C D → D) (side : Side) (current sibling : D) : D :=
  match side with
  | .left => hash (.node current sibling)
  | .right => hash (.node sibling current)

def fold (hash : HashInput C D → D) : List Side → D → List D → Option (D × List D)
  | [], current, siblings => some (current, siblings)
  | _ :: _, _, [] => none
  | side :: rest, current, sibling :: siblings =>
    fold hash rest (combine hash side current sibling) siblings

theorem exact_siblings {hash : HashInput C D → D} {sides : List Side} {start root : D}
    {siblings remaining : List D} (result : fold hash sides start siblings = some (root, remaining)) :
    siblings.length = sides.length + remaining.length := by
  induction sides generalizing start siblings with
  | nil =>
    have pair : (start, siblings) = (root, remaining) := Option.some.inj result
    have same : siblings = remaining := congrArg Prod.snd pair
    simpa only [List.length_nil, Nat.zero_add] using congrArg List.length same
  | cons side rest ih =>
    cases siblings with
    | nil => cases result
    | cons sibling siblings =>
      have h := ih (start := combine hash side start sibling) (siblings := siblings) result
      simp only [List.length_cons]
      omega

theorem leaf_domain_is_distinct {hash : HashInput C D → D}
    (collisionFree : ∀ a b, hash a = hash b → a = b) (pos : Nat) (commitment : C) (left right : D) :
    hash (.leaf pos commitment) ≠ hash (.node left right) ∧ hash (.leaf pos commitment) ≠ hash .empty := by
  constructor
  · intro equal
    cases collisionFree _ _ equal
  · intro equal
    cases collisionFree _ _ equal

theorem empty_and_node_domains_are_distinct {hash : HashInput C D → D}
    (collisionFree : ∀ a b, hash a = hash b → a = b) (left right : D) :
    hash .empty ≠ hash (.node left right) := by
  intro equal
  cases collisionFree _ _ equal

private theorem combine_binds_current {hash : HashInput C D → D}
    (collisionFree : ∀ a b, hash a = hash b → a = b) (side : Side) {a b sa sb : D}
    (same : combine hash side a sa = combine hash side b sb) : a = b := by
  cases side with
  | left =>
    have fields : HashInput.node a sa = HashInput.node b sb := collisionFree _ _ same
    cases fields
    rfl
  | right =>
    have fields : HashInput.node sa a = HashInput.node sb b := collisionFree _ _ same
    cases fields
    rfl

theorem folding_binds_leaf {hash : HashInput C D → D}
    (collisionFree : ∀ a b, hash a = hash b → a = b) {a b root : D}
    {xs ys : List D} (sides : List Side) (hx : fold hash sides a xs = some (root, []))
    (hy : fold hash sides b ys = some (root, [])) : a = b := by
  induction sides generalizing a b xs ys with
  | nil =>
    exact (congrArg Prod.fst (Option.some.inj hx)).trans (congrArg Prod.fst (Option.some.inj hy)).symm
  | cons side rest ih =>
    cases xs with
    | nil => cases hx
    | cons x xs =>
      cases ys with
      | nil => cases hy
      | cons y ys =>
        exact combine_binds_current collisionFree side (ih hx hy)

structure PublicHeader (W : Type) where
  key : W
  segment : Nat
  base : Nat

structure Witness (D : Type) where
  index : Nat
  siblings : List D

def Verifies (hash : HashInput C D → D) (authentic : W → Nat → BatchSeal D → Prop)
    (header : PublicHeader W) («seal» : BatchSeal D) (pos : Nat) (commitment : C) (path : Witness D) : Prop :=
  «seal».SpanValid header.base ∧ authentic header.key header.segment «seal» ∧
    «seal».previousLast + 1 ≤ pos ∧ pos ≤ «seal».last ∧ «seal».last - «seal».previousLast ≤ 4096 ∧
    path.index = pos - («seal».previousLast + 1) ∧
    fold hash (turns («seal».last - «seal».previousLast) path.index) (hash (.leaf pos commitment)) path.siblings =
      some («seal».plainRoot, [])

theorem verified_path_uses_exact_offset_and_siblings {hash : HashInput C D → D}
    {authentic : W → Nat → BatchSeal D → Prop} {header : PublicHeader W} {«seal» : BatchSeal D}
    {pos : Nat} {commitment : C} {path : Witness D}
    (verified : Verifies hash authentic header «seal» pos commitment path) :
    path.index = pos - («seal».previousLast + 1) ∧
      path.siblings.length = (turns («seal».last - «seal».previousLast) path.index).length := by
  obtain ⟨_, _, _, _, _, offset, pathCheck⟩ := verified
  exact ⟨offset, by simpa using exact_siblings pathCheck⟩

theorem witness_cannot_replay_at_different_lsn {hash : HashInput C D → D}
    {authentic : W → Nat → BatchSeal D → Prop} {header : PublicHeader W} {«seal» : BatchSeal D}
    {a b : Nat} {c1 c2 : C} {path : Witness D}
    (ha : Verifies hash authentic header «seal» a c1 path) (hb : Verifies hash authentic header «seal» b c2 path) :
    a = b := by
  obtain ⟨_, _, lowerA, _, _, offsetA, _⟩ := ha
  obtain ⟨_, _, lowerB, _, _, offsetB, _⟩ := hb
  omega

theorem verified_commitment_unique {hash : HashInput C D → D}
    (collisionFree : ∀ a b, hash a = hash b → a = b)
    {authentic : W → Nat → BatchSeal D → Prop} {header : PublicHeader W} {«seal» : BatchSeal D}
    {pos : Nat} {a b : C} {p q : Witness D}
    (hp : Verifies hash authentic header «seal» pos a p) (hq : Verifies hash authentic header «seal» pos b q) :
    a = b := by
  obtain ⟨_, _, _, _, _, ip, fp⟩ := hp
  obtain ⟨_, _, _, _, _, iq, fq⟩ := hq
  rw [iq.trans ip.symm] at fq
  have equal := folding_binds_leaf collisionFree _ fp fq
  have leaf : HashInput.leaf pos a = HashInput.leaf pos b := collisionFree _ _ equal
  cases leaf
  rfl

theorem omitted_lsn_control (hash : C → D) (commitment : C) :
    let mutant := fun (_ : Nat) c => hash c
    (1 : Nat) ≠ 2 ∧ mutant 1 commitment = mutant 2 commitment := ⟨by decide, rfl⟩

theorem missing_index_control {hash : HashInput C D → D}
    {authentic : W → Nat → BatchSeal D → Prop} {header : PublicHeader W} {«seal» : BatchSeal D}
    {pos : Nat} {commitment : C} {path : Witness D}
    (verified : Verifies hash authentic header «seal» pos commitment path) :
    ¬ Verifies hash authentic header «seal» pos commitment { path with index := path.index + 1 } := by
  intro changed
  have good := (verified_path_uses_exact_offset_and_siblings verified).1
  have wrong := (verified_path_uses_exact_offset_and_siblings changed).1
  change path.index + 1 = pos - («seal».previousLast + 1) at wrong
  omega

theorem ignored_siblings_control (hash : HashInput C D → D) (root unused : D) :
    fold hash [] root [unused] = some (root, [unused]) ∧ (some (root, [unused]) : Option (D × List D)) ≠
      some (root, []) := ⟨rfl, fun equal => by cases equal⟩

end Logkeeper.Plain.Path
