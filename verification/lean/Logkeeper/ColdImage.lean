import Std

/-!
W4d-cold-image: `contract/src/head.rs` (`Cut`, `ColdImage`,
`HeadRecord::{bytes,decode}`), `contract/src/verify.rs` (`Birth::initial_head`)
and `contract/src/seal_plan.rs` (`fenced_successor`).

`Cut` groups a position, its chain digest and its last masking position. A
birth, a parked head and a recovered fence share it. The register encoding of
a cold head is unchanged by the grouping: tag `2`, the length-prefixed root,
the cut position, the chain, the basis and then the masking position. Fixed
width fields (`u64`, the 32-byte digest) are one element each here; the basis
uses its own codec, given with its round trip.
-/

namespace Logkeeper.ColdImage

structure Cut where
  through : Nat
  chain : Nat
  lastMasking : Nat
  deriving DecidableEq

structure ColdImage (Basis : Type) where
  root : List Nat
  cut : Cut
  basis : Basis

/-- The fields as the cold image held them before `Cut`. -/
structure Legacy (Basis : Type) where
  root : List Nat
  through : Nat
  chain : Nat
  basis : Basis
  lastMasking : Nat

def ColdImage.legacy (img : ColdImage B) : Legacy B :=
  ⟨img.root, img.cut.through, img.cut.chain, img.basis, img.cut.lastMasking⟩

/-! ## The register encoding -/

/-- The prior encoder: root, position, chain, basis, masking. -/
def legacyBytes (putBasis : B → List Nat) (l : Legacy B) : List Nat :=
  2 :: l.root.length :: (l.root ++ l.through :: l.chain :: (putBasis l.basis ++ [l.lastMasking]))

/-- `HeadRecord::bytes` on `Head::Cold`. -/
def coldBytes (putBasis : B → List Nat) (img : ColdImage B) : List Nat :=
  2 :: img.root.length :: (img.root ++ img.cut.through :: img.cut.chain :: (putBasis img.basis ++ [img.cut.lastMasking]))

/-- `HeadRecord::decode` on tag `2`; the annex and anything after follow. -/
def decodeCold (readBasis : List Nat → Option (B × List Nat)) : List Nat → Option (ColdImage B × List Nat)
  | 2 :: len :: rest =>
    if len ≤ rest.length then
      match rest.drop len with
      | through :: chain :: tail =>
        match readBasis tail with
        | some (basis, masking :: annex) => some (⟨rest.take len, ⟨through, chain, masking⟩, basis⟩, annex)
        | _ => none
      | _ => none
    else none
  | _ => none

/-- Grouping the cut leaves the canonical byte order unchanged. -/
theorem cold_bytes_keep_field_order (putBasis : B → List Nat) (img : ColdImage B) :
    coldBytes putBasis img = legacyBytes putBasis img.legacy := rfl

theorem cold_roundtrip (putBasis : B → List Nat) (readBasis : List Nat → Option (B × List Nat))
    (basisRoundtrip : ∀ b rest, readBasis (putBasis b ++ rest) = some (b, rest))
    (img : ColdImage B) (annex : List Nat) :
    decodeCold readBasis (coldBytes putBasis img ++ annex) = some (img, annex) := by
  obtain ⟨root, ⟨through, chain, masking⟩, basis⟩ := img
  have shape : coldBytes putBasis ⟨root, ⟨through, chain, masking⟩, basis⟩ ++ annex =
      2 :: root.length :: (root ++ through :: chain :: (putBasis basis ++ masking :: annex)) := by
    simp [coldBytes]
  rw [shape]
  simp [decodeCold, List.drop_left, List.take_left, basisRoundtrip]

/-! ## One cut for birth, park and recovered fence -/

/-- `Birth::initial_head`: the masking point is clamped to the position. -/
def initialImage (img : ColdImage B) : ColdImage B :=
  { img with cut := { img.cut with lastMasking := min img.cut.lastMasking img.cut.through } }

theorem birth_keeps_position_and_chain (img : ColdImage B) :
    (initialImage img).cut.through = img.cut.through ∧ (initialImage img).cut.chain = img.cut.chain ∧
      (initialImage img).cut.lastMasking ≤ (initialImage img).cut.through ∧
      (initialImage img).cut.lastMasking ≤ img.cut.lastMasking ∧
      (initialImage img).root = img.root ∧ (initialImage img).basis = img.basis :=
  ⟨rfl, rfl, Nat.min_le_right _ _, Nat.min_le_left _ _, rfl, rfl⟩

/-- `fenced_successor` on `Park`: the transition's position, the parked chain,
and the larger masking point clamped to the position. The checkpoint
evidence keeps the recovered cut's position and chain with that masking point. -/
def parkCut (through chain nextMasking : Nat) (recovered : Cut) : Cut :=
  ⟨through, chain, min (max nextMasking recovered.lastMasking) through⟩

def parkEvidence (through nextMasking : Nat) (recovered : Cut) : Cut :=
  ⟨recovered.through, recovered.chain, min (max nextMasking recovered.lastMasking) through⟩

theorem park_keeps_admitted_cut (through chain nextMasking : Nat) (recovered : Cut) :
    (parkCut through chain nextMasking recovered).through = through ∧
      (parkCut through chain nextMasking recovered).chain = chain ∧
      (parkCut through chain nextMasking recovered).lastMasking ≤ through ∧
      (parkEvidence through nextMasking recovered).lastMasking =
        (parkCut through chain nextMasking recovered).lastMasking ∧
      (parkEvidence through nextMasking recovered).through = recovered.through ∧
      (parkEvidence through nextMasking recovered).chain = recovered.chain :=
  ⟨rfl, rfl, Nat.min_le_right _ _, rfl, rfl, rfl⟩

/-- `fenced_successor` on `Install`: the predecessor carries the recovered cut. -/
structure Predecessor where
  endAt : Nat
  chain : Nat
  masking : Nat

def installPredecessor (recovered : Cut) : Predecessor := ⟨recovered.through, recovered.chain, recovered.lastMasking⟩

theorem install_inherits_recovered_cut (recovered : Cut) :
    (installPredecessor recovered).endAt = recovered.through ∧
      (installPredecessor recovered).chain = recovered.chain ∧
      (installPredecessor recovered).masking = recovered.lastMasking := ⟨rfl, rfl, rfl⟩

/-! ## Control -/

/-- Mutation: the encoder swaps the cut position and the masking position. -/
def swappedBytes (putBasis : B → List Nat) (img : ColdImage B) : List Nat :=
  2 :: img.root.length :: (img.root ++ img.cut.lastMasking :: img.cut.chain :: (putBasis img.basis ++ [img.cut.through]))

def swapCut (img : ColdImage B) : ColdImage B :=
  { img with cut := ⟨img.cut.lastMasking, img.cut.chain, img.cut.through⟩ }

/-- The byte-order regression: under the swapped encoder a cold image with
distinct position and masking point decodes to a different cut. -/
theorem swapped_order_control (putBasis : B → List Nat) (readBasis : List Nat → Option (B × List Nat))
    (basisRoundtrip : ∀ b rest, readBasis (putBasis b ++ rest) = some (b, rest))
    (img : ColdImage B) (annex : List Nat) (distinct : img.cut.through ≠ img.cut.lastMasking) :
    decodeCold readBasis (swappedBytes putBasis img ++ annex) = some (swapCut img, annex) ∧
      (swapCut img).cut ≠ img.cut := by
  refine ⟨cold_roundtrip putBasis readBasis basisRoundtrip (swapCut img) annex, ?_⟩
  intro same
  exact distinct (congrArg Cut.lastMasking same)

end Logkeeper.ColdImage
