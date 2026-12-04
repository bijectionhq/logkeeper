import Logkeeper.Split

namespace Logkeeper.Split.Metadata

structure DbRef where
  cell : Nat
  pool : Nat
  db : Nat
  deriving DecidableEq

def DbRef.identity (db : DbRef) : Nat × Nat := (db.cell, db.db)

abbrev Successor := DbRef × List UInt8

def maxSuccessors : Nat := 16
def maxFilterBytes : Nat := 256

def distinct (parent : DbRef) : List Successor → Bool
  | [] => true
  | (db, _) :: rest => (db.identity != parent.identity) &&
      rest.all (fun other => other.1.identity != db.identity) && distinct parent rest

def valid (parent : DbRef) (successors : List Successor) : Bool :=
  decide (successors.length ≤ maxSuccessors) &&
    successors.all (fun child => decide (child.2.length ≤ maxFilterBytes)) && distinct parent successors

theorem distinct_iff (parent : DbRef) (successors : List Successor) :
    distinct parent successors = true ↔
      (∀ child ∈ successors, child.1.identity ≠ parent.identity) ∧
      successors.Pairwise (fun a b => b.1.identity ≠ a.1.identity) := by
  induction successors with
  | nil => simp [distinct]
  | cons child rest ih =>
    rcases child with ⟨db, filter⟩
    simp only [distinct, Bool.and_eq_true, bne_iff_ne, List.all_eq_true, ih, List.pairwise_cons]
    constructor
    · rintro ⟨⟨parentOk, unique⟩, parents, pairs⟩
      refine ⟨?_, unique, pairs⟩
      intro child h
      rcases List.mem_cons.mp h with rfl | earlier
      · exact parentOk
      · exact parents child earlier
    · rintro ⟨parents, unique, pairs⟩
      exact ⟨⟨parents _ (by simp), unique⟩, fun child h => parents child (by simp [h]), pairs⟩

theorem valid_metadata_iff (parent : DbRef) (successors : List Successor) :
    valid parent successors = true ↔ successors.length ≤ maxSuccessors ∧
      (∀ child ∈ successors, child.2.length ≤ maxFilterBytes) ∧
      (∀ child ∈ successors, child.1.identity ≠ parent.identity) ∧
      successors.Pairwise (fun a b => b.1.identity ≠ a.1.identity) := by
  simp [valid, distinct_iff, and_assoc]

inductive BeforeSeal where
  | refused | fence | cas
  deriving DecidableEq

def preflight (hot : Bool) (parent : DbRef) (successors : List Successor) : BeforeSeal :=
  if valid parent successors then if hot then .fence else .cas else .refused

theorem invalid_metadata_cannot_fence_or_cas (hot : Bool) (parent : DbRef) (successors : List Successor)
    (invalid : valid parent successors = false) : preflight hot parent successors = .refused := by
  simp [preflight, invalid]

/-- A grouped view of `Cursor` after canonical `DbRef` parsing. Each byte
slice still has its declared u32 length, and the count comes from the u8. -/
structure EncodedSuccessor where
  db : DbRef
  size : Nat
  bytes : List UInt8

def encode (child : Successor) : EncodedSuccessor := ⟨child.1, child.2.length, child.2⟩

def readPairs : Nat → List EncodedSuccessor → Option (List Successor)
  | 0, [] => some []
  | n + 1, pair :: rest => do
    if decide (maxFilterBytes < pair.size) || pair.size != pair.bytes.length then none
    else return (pair.db, pair.bytes) :: (← readPairs n rest)
  | _, _ => none

private theorem read_encoded_pairs (successors : List Successor)
    (sizes : ∀ child ∈ successors, child.2.length ≤ maxFilterBytes) :
    readPairs successors.length (successors.map encode) = some successors := by
  induction successors with
  | nil => rfl
  | cons child rest ih =>
    have size := sizes child (by simp)
    have restSizes : ∀ child ∈ rest, child.2.length ≤ maxFilterBytes :=
      fun child h => sizes child (by simp [h])
    simp [readPairs, encode, Nat.not_lt_of_ge size, ih restSizes]

def decode (tag format : Nat) (framingOk : Bool) (parent : DbRef) (count : Nat)
    (entries : List EncodedSuccessor) : Option (List Successor) := do
  if tag != 17 || format != 17 || !framingOk || decide (maxSuccessors < count) then none
  else
    let pairs ← readPairs count entries
    if distinct parent pairs then some pairs else none

theorem split_codec_round_trip (parent : DbRef) (successors : List Successor)
    (validPairs : valid parent successors = true) :
    decode 17 17 true parent successors.length (successors.map encode) = some successors := by
  simp only [valid, Bool.and_eq_true, decide_eq_true_eq, List.all_eq_true] at validPairs
  obtain ⟨⟨count, sizes⟩, identities⟩ := validPairs
  simp [decode, Nat.not_lt_of_ge count, read_encoded_pairs successors sizes, identities]

theorem refuses_wrong_format_or_framing (tag format : Nat) (framingOk : Bool) (parent : DbRef)
    (count : Nat) (entries : List EncodedSuccessor)
    (wrong : tag ≠ 17 ∨ format ≠ 17 ∨ framingOk = false ∨ maxSuccessors < count) :
    decode tag format framingOk parent count entries = none := by
  rcases wrong with ht | hv | hf | hc <;> simp [decode, *]

theorem refuses_malformed_pairs (parent : DbRef) (count : Nat) (entries : List EncodedSuccessor)
    (malformed : readPairs count entries = none) : decode 17 17 true parent count entries = none := by
  by_cases large : maxSuccessors < count <;> simp [decode, large, malformed]

theorem refuses_repeated_identity (parent : DbRef) (count : Nat) (entries : List EncodedSuccessor)
    (pairs : List Successor) (decoded : readPairs count entries = some pairs)
    (invalid : distinct parent pairs = false) : decode 17 17 true parent count entries = none := by
  by_cases large : maxSuccessors < count <;> simp [decode, large, decoded, invalid]

def settledBy (cut expected : Nat) (recorded requested : List Successor) : Bool :=
  decide (cut = expected) && decide (recorded = requested)

theorem replay_recognizes_exact_cut_and_order (cut expected : Nat) (recorded requested : List Successor) :
    settledBy cut expected recorded requested = true ↔ cut = expected ∧ recorded = requested := by
  simp [settledBy]

/-- The two pairs differ in placement and filter but name one database. -/
theorem pool_independent_identity_control :
    valid ⟨0, 0, 0⟩ [(⟨1, 0, 2⟩, [3]), (⟨1, 1, 2⟩, [4])] = false := rfl

theorem comparing_only_successor_refs_control :
    let db : DbRef := ⟨1, 0, 2⟩
    settledBy 4 4 [(db, [3])] [(db, [4])] = false := rfl

end Logkeeper.Split.Metadata
