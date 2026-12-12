import Logkeeper.Split

namespace Logkeeper.Split.Metadata

structure DbRef where
  cell : Nat
  pool : Nat
  db : Nat
  deriving DecidableEq

def DbRef.identity (db : DbRef) : Nat × Nat := (db.cell, db.db)

abbrev Digest32 := { bytes : List UInt8 // bytes.length = 32 }
abbrev Successor := DbRef × Digest32

def maxSuccessors : Nat := 16

structure SplitRequest where
  expectedEnd : Nat
  successors : List Successor

/-- `Next::shape` projects the split's exact cut before the law runs. -/
def SplitRequest.shape (request : SplitRequest) : Nat := request.expectedEnd

theorem successor_metadata_does_not_change_transition (transition : Nat → E) (expected : Nat)
    (before after : List Successor) :
    transition (SplitRequest.mk expected before).shape =
      transition (SplitRequest.mk expected after).shape := rfl

def distinct (parent : DbRef) : List Successor → Bool
  | [] => true
  | (db, _) :: rest => (db.identity != parent.identity) &&
      rest.all (fun other => other.1.identity != db.identity) && distinct parent rest

def valid (parent : DbRef) (successors : List Successor) : Bool :=
  decide (successors.length ≤ maxSuccessors) && distinct parent successors

theorem distinct_iff (parent : DbRef) (successors : List Successor) :
    distinct parent successors = true ↔
      (∀ child ∈ successors, child.1.identity ≠ parent.identity) ∧
      successors.Pairwise (fun a b => b.1.identity ≠ a.1.identity) := by
  induction successors with
  | nil => simp [distinct]
  | cons child rest ih =>
    rcases child with ⟨db, digest⟩
    simp only [distinct, Bool.and_eq_true, bne_iff_ne, List.all_eq_true, ih, List.pairwise_cons]
    constructor
    · rintro ⟨⟨parentOk, unique⟩, parents, pairs⟩
      refine ⟨?_, unique, pairs⟩
      intro child h
      rcases List.mem_cons.mp h with rfl | earlier
      · exact parentOk
      · exact parents child earlier
    · rintro ⟨parents, unique, pairs⟩
      exact ⟨⟨parents (db, digest) List.mem_cons_self, unique⟩,
        fun child h => parents child (List.mem_cons_of_mem _ h), pairs⟩

theorem valid_metadata_iff (parent : DbRef) (successors : List Successor) :
    valid parent successors = true ↔ successors.length ≤ maxSuccessors ∧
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

/-- Each settled pair writes the canonical `DbRef` followed by the digest.
Only the list has a count byte. A digest has no length field. -/
def pairBytes (putDb : DbRef → List UInt8) (child : Successor) : List UInt8 :=
  putDb child.1 ++ child.2.val

theorem encoded_pair_has_exact_width (putDb : DbRef → List UInt8) (child : Successor) :
    (pairBytes putDb child).length = (putDb child.1).length + 32 := by
  simp [pairBytes, child.2.property]

/-- A grouped view after `Cursor::db` reads the reference. The decoder
consumes one fixed-width digest, and the outer framing checks the tail. -/
structure EncodedSuccessor where
  db : DbRef
  bytes : List UInt8

def encode (child : Successor) : EncodedSuccessor := ⟨child.1, child.2.val⟩

def readPairs : Nat → List EncodedSuccessor → Option (List Successor)
  | 0, [] => some []
  | n + 1, pair :: rest =>
    if fits : pair.bytes.length = 32 then do
      return (pair.db, ⟨pair.bytes, fits⟩) :: (← readPairs n rest)
    else none
  | _, _ => none

private theorem read_encoded_pairs (successors : List Successor) :
    readPairs successors.length (successors.map encode) = some successors := by
  induction successors with
  | nil => rfl
  | cons child rest ih =>
    rcases child with ⟨db, ⟨bytes, width⟩⟩
    simp [readPairs, encode, width, ih]

def decode (tag format : Nat) (framingOk : Bool) (parent : DbRef) (count : Nat)
    (entries : List EncodedSuccessor) : Option (List Successor) := do
  if tag != 20 || format != 20 || !framingOk || decide (maxSuccessors < count) then none
  else
    let pairs ← readPairs count entries
    if distinct parent pairs then some pairs else none

theorem split_codec_round_trip (parent : DbRef) (successors : List Successor)
    (validPairs : valid parent successors = true) :
    decode 20 20 true parent successors.length (successors.map encode) = some successors := by
  simp only [valid, Bool.and_eq_true, decide_eq_true_eq] at validPairs
  obtain ⟨count, identities⟩ := validPairs
  simp [decode, Nat.not_lt_of_ge count, read_encoded_pairs successors, identities]

theorem settled_split_retains_exact_digest_pairs (source : Source D R Fence Parked)
    (parent : DbRef) (pairs : List Successor) (admitted : valid parent pairs = true) :
    let settled := settle source pairs
    decode 20 20 true parent settled.successors.length (settled.successors.map encode) = some pairs := by
  cases source <;> exact split_codec_round_trip parent pairs admitted

theorem refuses_wrong_format_or_framing (tag format : Nat) (framingOk : Bool) (parent : DbRef)
    (count : Nat) (entries : List EncodedSuccessor)
    (wrong : tag ≠ 20 ∨ format ≠ 20 ∨ framingOk = false ∨ maxSuccessors < count) :
    decode tag format framingOk parent count entries = none := by
  rcases wrong with ht | hv | hf | hc <;> simp [decode, *]

theorem refuses_malformed_pairs (parent : DbRef) (count : Nat) (entries : List EncodedSuccessor)
    (malformed : readPairs count entries = none) : decode 20 20 true parent count entries = none := by
  by_cases large : maxSuccessors < count <;> simp [decode, large, malformed]

theorem refuses_repeated_identity (parent : DbRef) (count : Nat) (entries : List EncodedSuccessor)
    (pairs : List Successor) (decoded : readPairs count entries = some pairs)
    (invalid : distinct parent pairs = false) : decode 20 20 true parent count entries = none := by
  by_cases large : maxSuccessors < count <;> simp [decode, large, decoded, invalid]

def settledBy (cut expected : Nat) (recorded requested : List Successor) : Bool :=
  decide (cut = expected) && decide (recorded = requested)

theorem replay_recognizes_exact_cut_and_order (cut expected : Nat) (recorded requested : List Successor) :
    settledBy cut expected recorded requested = true ↔ cut = expected ∧ recorded = requested := by
  simp [settledBy]

private def digestByte (byte : UInt8) : Digest32 := ⟨List.replicate 32 byte, by simp⟩

/-- The two pairs differ in placement and digest but name one database. -/
theorem pool_independent_identity_control :
    valid ⟨0, 0, 0⟩ [(⟨1, 0, 2⟩, digestByte 3), (⟨1, 1, 2⟩, digestByte 4)] = false := rfl

theorem comparing_only_successor_refs_control :
    let db : DbRef := ⟨1, 0, 2⟩
    settledBy 4 4 [(db, digestByte 3)] [(db, digestByte 4)] = false := rfl

theorem v19_tag_control (parent : DbRef) : decode 19 20 true parent 0 [] = none := rfl

theorem length_prefix_control (parent : DbRef) :
    decode 20 20 true parent 1 [⟨⟨1, 0, 2⟩, [0, 0, 0, 32] ++ (digestByte 3).val⟩] = none := rfl

end Logkeeper.Split.Metadata
