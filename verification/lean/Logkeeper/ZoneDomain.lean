import Std

/-!
W4d-zone-domain: `contract/src/identity.rs` (`Zone::new`, `valid_scope_name`),
`contract/src/codec.rs` (`put_str`, `put_members`, `Cursor::{string,members}`),
`contract/src/segment.rs` (`SegmentHeader::well_formed`),
`contract/src/api.rs` (`SignedWitness::{message,zones}`) and
`proto/src/hint.rs` (`KeeperHint::{bytes,decode}`).

A zone is the bytes of a Rust `String` (valid UTF-8, the predicate `Utf8`)
of 1 to `MAX_SCOPE_NAME` = 255 bytes. Every decoder reads a length, the bytes,
checks UTF-8 (`String::from_utf8`) and then calls `Zone::new`. Length tokens are
modelled as one list element: the genesis and member codec writes a `u8`, the
hint and witness message a `u16`. Since a valid zone fits under either cap,
its bytes are written whole and read back exactly. Zone equality and order
are those of its bytes, so typing the zone keeps the distinct-zone checks and
the placement order.
-/

namespace Logkeeper.ZoneDomain

def MAX_SCOPE_NAME : Nat := 255

structure Zone (Utf8 : List Nat → Bool) where
  bytes : List Nat
  utf8 : Utf8 bytes = true
  nonempty : 1 ≤ bytes.length
  bounded : bytes.length ≤ MAX_SCOPE_NAME

variable {Utf8 : List Nat → Bool}

/-- `Zone::new` on a `String`, whose bytes are UTF-8. -/
def Zone.new (Utf8 : List Nat → Bool) (b : List Nat) (utf8 : Utf8 b = true) : Option (Zone Utf8) :=
  if h : 1 ≤ b.length ∧ b.length ≤ MAX_SCOPE_NAME then some ⟨b, utf8, h.1, h.2⟩ else none

/-- `String::from_utf8` followed by `Zone::new`. -/
def zoneOf (Utf8 : List Nat → Bool) (b : List Nat) : Option (Zone Utf8) :=
  if u : Utf8 b = true then Zone.new Utf8 b u else none

theorem zone_new_keeps_bytes {b : List Nat} {u : Utf8 b = true} {z : Zone Utf8}
    (made : Zone.new Utf8 b u = some z) : z.bytes = b := by
  unfold Zone.new at made
  split at made
  next => cases made; rfl
  next => cases made

/-- The admitted names: 1 to 255 bytes. -/
theorem zone_new_iff {b : List Nat} (u : Utf8 b = true) :
    (Zone.new Utf8 b u).isSome = true ↔ 1 ≤ b.length ∧ b.length ≤ MAX_SCOPE_NAME := by
  unfold Zone.new
  split
  next h => exact ⟨fun _ => h, fun _ => rfl⟩
  next h => exact ⟨fun bad => by simp at bad, fun ok => absurd ok h⟩

theorem zoneOf_bytes (z : Zone Utf8) : zoneOf Utf8 z.bytes = some z := by
  unfold zoneOf
  split
  next u =>
    unfold Zone.new
    split
    next => rfl
    next outside => exact absurd ⟨z.nonempty, z.bounded⟩ outside
  next notUtf8 => exact absurd z.utf8 notUtf8

theorem bytes_inj {a b : Zone Utf8} (same : a.bytes = b.bytes) : a = b := by
  cases a
  cases b
  cases same
  rfl

theorem zone_eq_iff (a b : Zone Utf8) : a = b ↔ a.bytes = b.bytes :=
  ⟨fun h => congrArg Zone.bytes h, bytes_inj⟩

/-! ## Length-prefixed fields -/

/-- `put_str` (cap 255, `u8` length) and the hint `put_str` (cap 65535, `u16`
length): the length is capped and only that many bytes are written. -/
def putStr (cap : Nat) (b : List Nat) : List Nat :=
  min b.length cap :: b.take (min b.length cap)

/-- `Cursor::string` and `HintReader::str`: length, bytes, then UTF-8. -/
def readStr (Utf8 : List Nat → Bool) : List Nat → Option (List Nat × List Nat)
  | [] => none
  | n :: rest =>
    if n ≤ rest.length ∧ Utf8 (rest.take n) = true then some (rest.take n, rest.drop n) else none

/-- A decoded zone field: the string reader, then `Zone::new`. -/
def readZone (Utf8 : List Nat → Bool) (bytes : List Nat) : Option (Zone Utf8 × List Nat) :=
  (readStr Utf8 bytes).bind fun r => (zoneOf Utf8 r.1).map fun z => (z, r.2)

theorem putStr_zone {cap : Nat} (fits : MAX_SCOPE_NAME ≤ cap) (z : Zone Utf8) :
    putStr cap z.bytes = z.bytes.length :: z.bytes := by
  unfold putStr
  rw [Nat.min_eq_left (Nat.le_trans z.bounded fits), List.take_length]

/-- A valid zone is written whole and read back exactly, under either cap. -/
theorem zone_roundtrip {cap : Nat} (fits : MAX_SCOPE_NAME ≤ cap) (z : Zone Utf8) (rest : List Nat) :
    readZone Utf8 (putStr cap z.bytes ++ rest) = some (z, rest) := by
  have read : readStr Utf8 (putStr cap z.bytes ++ rest) = some (z.bytes, rest) := by
    rw [putStr_zone fits z, List.cons_append]
    simp [readStr, z.utf8, List.take_left, List.drop_left]
  unfold readZone
  rw [read]
  simp [zoneOf_bytes]

/-- Two zone fields with equal bytes carry the same zone and the same tail. -/
theorem zone_field_injective {cap : Nat} (fits : MAX_SCOPE_NAME ≤ cap) {a b : Zone Utf8}
    {r₁ r₂ : List Nat} (same : putStr cap a.bytes ++ r₁ = putStr cap b.bytes ++ r₂) :
    a = b ∧ r₁ = r₂ := by
  have h₁ := zone_roundtrip fits a r₁
  have h₂ := zone_roundtrip fits b r₂
  rw [same, h₂] at h₁
  cases h₁
  exact ⟨rfl, rfl⟩

def U8_CAP : Nat := 255
def U16_CAP : Nat := 65535

/-- The genesis members and every contract record (`put_members`, `members`). -/
theorem genesis_zone_roundtrip (z : Zone Utf8) (rest : List Nat) :
    readZone Utf8 (putStr U8_CAP z.bytes ++ rest) = some (z, rest) :=
  zone_roundtrip (Nat.le_refl _) z rest

/-- `KeeperHint::bytes` and `KeeperHint::decode`. -/
theorem hint_zone_roundtrip (z : Zone Utf8) (rest : List Nat) :
    readZone Utf8 (putStr U16_CAP z.bytes ++ rest) = some (z, rest) :=
  zone_roundtrip (by decide) z rest

/-- `SignedWitness::message` writes a `u16` length and the whole string: for a
zone that is the capped field, so the signed bytes determine the zone. -/
def witnessField (z : Zone Utf8) : List Nat := z.bytes.length :: z.bytes

theorem witness_field_is_capped_field (z : Zone Utf8) : witnessField z = putStr U16_CAP z.bytes :=
  (putStr_zone (by decide) z).symm

theorem witness_zone_is_signed {a b : Zone Utf8} {r₁ r₂ : List Nat}
    (same : witnessField a ++ r₁ = witnessField b ++ r₂) : a = b ∧ r₁ = r₂ := by
  rw [witness_field_is_capped_field, witness_field_is_capped_field] at same
  exact zone_field_injective (by decide) same

/-! ## Distinct zones and placement order -/

/-- `SegmentHeader::well_formed` compares typed zones; `SignedWitness::zones`
counts distinct `as_str`. Both are the distinctness of the bytes. -/
theorem distinct_zones_iff (zs : List (Zone Utf8)) : (zs.map Zone.bytes).Nodup ↔ zs.Nodup := by
  constructor
  · intro distinct
    have pairs : (zs.map Zone.bytes).Pairwise (· ≠ ·) := distinct
    show zs.Pairwise (· ≠ ·)
    exact (List.pairwise_map.mp pairs).imp fun differ same => differ (congrArg Zone.bytes same)
  · intro distinct
    have pairs : zs.Pairwise (· ≠ ·) := distinct
    show (zs.map Zone.bytes).Pairwise (· ≠ ·)
    exact List.pairwise_map.mpr (pairs.imp fun differ same => differ (bytes_inj same))

/-- The derived `Ord` on the `String` newtype: lexicographic on the bytes. -/
def Zone.lt (a b : Zone Utf8) : Prop := a.bytes < b.bytes

theorem placement_order_is_byte_order (a b : Zone Utf8) : Zone.lt a b ↔ a.bytes < b.bytes := Iff.rfl

/-- Decoding keeps each zone's bytes, so the placement order of decoded zones
is the order of the names that were written. -/
theorem decoded_order {cap : Nat} (fits : MAX_SCOPE_NAME ≤ cap) {a b z₁ z₂ : Zone Utf8}
    {r₁ r₂ s₁ s₂ : List Nat}
    (read₁ : readZone Utf8 (putStr cap a.bytes ++ r₁) = some (z₁, s₁))
    (read₂ : readZone Utf8 (putStr cap b.bytes ++ r₂) = some (z₂, s₂)) :
    (Zone.lt z₁ z₂ ↔ Zone.lt a b) ∧ (z₁ = z₂ ↔ a = b) := by
  rw [zone_roundtrip fits a r₁] at read₁
  rw [zone_roundtrip fits b r₂] at read₂
  cases read₁
  cases read₂
  exact ⟨Iff.rfl, Iff.rfl⟩

/-! ## Controls -/

/-- The constructor regression: the empty name and a 256-byte name are
refused, a 255-byte name is admitted. -/
theorem zone_constructor_controls (x : Nat) (u₀ : Utf8 [] = true)
    (u₂₅₅ : Utf8 (List.replicate 255 x) = true) (u₂₅₆ : Utf8 (List.replicate 256 x) = true) :
    Zone.new Utf8 [] u₀ = none ∧ Zone.new Utf8 (List.replicate 256 x) u₂₅₆ = none ∧
      (Zone.new Utf8 (List.replicate 255 x) u₂₅₅).isSome = true := by
  refine ⟨?_, ?_, ?_⟩
  · simp [Zone.new]
  · unfold Zone.new
    exact dite_eq_right (by rw [List.length_replicate]; decide)
  · unfold Zone.new
    rw [dite_eq_left (by rw [List.length_replicate]; decide)]
    rfl

end Logkeeper.ZoneDomain
