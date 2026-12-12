import Logkeeper.Ideal.System
import Logkeeper.Plain.Writer

namespace Logkeeper.Plain.Payload

open Logkeeper.Ideal (BatchSeal)

abbrev Bytes := List UInt8

def bigEndian (width n : Nat) : Bytes :=
  (List.range width).map (fun i => UInt8.ofNat (n / 256^(width - 1 - i)))

/-- The numerical digest parameters represent the 32 opaque bytes as a
big-endian integer. The Rust digest values already have that width. -/
def fields («seal» : BatchSeal Nat) : List Bytes :=
  [bigEndian 8 «seal».last, bigEndian 8 «seal».previousLast, bigEndian 32 «seal».previous,
    bigEndian 32 «seal».chain, bigEndian 32 «seal».plainRoot, bigEndian 8 «seal».commit]

def signingBytes (segment : Nat) («seal» : BatchSeal Nat) : Bytes :=
  bigEndian 16 segment ++ (fields «seal»).flatten

def storedFields («seal» : BatchSeal Nat) (signature : Nat) : List Bytes :=
  fields «seal» ++ [bigEndian 64 signature]

def sealBytes («seal» : BatchSeal Nat) (signature : Nat) : Bytes := (storedFields «seal» signature).flatten

def readFields : List Nat → Bytes → Option (List Bytes)
  | [], [] => some []
  | [], _ :: _ => none
  | width :: widths, bytes => do
    if bytes.length < width then none
    else return bytes.take width :: (← readFields widths (bytes.drop width))

def decode (bytes : Bytes) : Option (List Bytes) := readFields [8, 8, 32, 32, 32, 8, 64] bytes

private theorem unpack_flatten (chunks : List Bytes) :
    readFields (chunks.map List.length) chunks.flatten = some chunks := by
  induction chunks with
  | nil => rfl
  | cons chunk chunks ih =>
    have fits : chunk.length ≤ (chunk ++ chunks.flatten).length := by simp
    simp only [List.map_cons, List.flatten_cons, readFields, if_neg (Nat.not_lt_of_ge fits),
      List.take_append_length, List.drop_append_length, ih, Option.bind_some] <;> rfl

theorem stored_seal_round_trips («seal» : BatchSeal Nat) (signature : Nat) :
    decode (sealBytes «seal» signature) = some (storedFields «seal» signature) := by
  have widths : (storedFields «seal» signature).map List.length = [8, 8, 32, 32, 32, 8, 64] := by
    simp [storedFields, fields, bigEndian]
  simpa only [widths, decode, sealBytes] using unpack_flatten (storedFields «seal» signature)

theorem byte_widths (segment : Nat) («seal» : BatchSeal Nat) (signature : Nat) :
    (signingBytes segment «seal»).length = 136 ∧ (sealBytes «seal» signature).length = 184 := by
  simp [signingBytes, sealBytes, storedFields, fields, bigEndian]

theorem v3_context_matches_writer : Logkeeper.Ideal.BatchSeal.context = batchContext := rfl

theorem same_end_different_root_equivocates {a b : BatchSeal D} (last : a.last = b.last)
    (roots : a.plainRoot ≠ b.plainRoot) : a.Equivocates b := by
  simp [Logkeeper.Ideal.BatchSeal.Equivocates, last, roots]

private def segmentVector : Nat := 0x0102030405060708090a0b0c0d0e0f10
private def prevPos : Nat := 0x1112131415161718
private def previous : Nat := 0x3031323334353637383961626364656630313233343536373839616263646566
private def chain : Nat := 0x4142434445464748494a4b4c4d4e4f505152535455565758595a616263646566
private def emptyRoot : Nat := 0x13ef1ae7d140aeda90a0d47fb233b6cbc7c32aba52d7ca853a4d9d5bdf9f679b
private def threeRoot : Nat := 0xd74f3d0e0c6f4de37af8b60ad279904f5e8ee481537a06cb87fd170a28fa7132

private def vectorSeal : BatchSeal Nat :=
  ⟨prevPos + 3, prevPos, previous, chain, threeRoot, prevPos⟩

private def vectorBeacon : BatchSeal Nat :=
  ⟨prevPos, prevPos, previous, previous, emptyRoot, prevPos⟩

private def expectedPayload : Bytes :=
  [0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f, 0x10, 
    0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x1b, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 
    0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x61, 0x62, 0x63, 0x64, 0x65, 0x66, 
    0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x61, 0x62, 0x63, 0x64, 0x65, 0x66, 
    0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x4b, 0x4c, 0x4d, 0x4e, 0x4f, 0x50, 
    0x51, 0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x61, 0x62, 0x63, 0x64, 0x65, 0x66, 
    0xd7, 0x4f, 0x3d, 0x0e, 0x0c, 0x6f, 0x4d, 0xe3, 0x7a, 0xf8, 0xb6, 0x0a, 0xd2, 0x79, 0x90, 0x4f, 
    0x5e, 0x8e, 0xe4, 0x81, 0x53, 0x7a, 0x06, 0xcb, 0x87, 0xfd, 0x17, 0x0a, 0x28, 0xfa, 0x71, 0x32, 
    0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18]

private def expectedBeacon : Bytes :=
  [0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f, 0x10, 
    0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 
    0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x61, 0x62, 0x63, 0x64, 0x65, 0x66, 
    0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x61, 0x62, 0x63, 0x64, 0x65, 0x66, 
    0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x61, 0x62, 0x63, 0x64, 0x65, 0x66, 
    0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x61, 0x62, 0x63, 0x64, 0x65, 0x66, 
    0x13, 0xef, 0x1a, 0xe7, 0xd1, 0x40, 0xae, 0xda, 0x90, 0xa0, 0xd4, 0x7f, 0xb2, 0x33, 0xb6, 0xcb, 
    0xc7, 0xc3, 0x2a, 0xba, 0x52, 0xd7, 0xca, 0x85, 0x3a, 0x4d, 0x9d, 0x5b, 0xdf, 0x9f, 0x67, 0x9b, 
    0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18]

set_option maxRecDepth 8192 in
set_option maxHeartbeats 4000000 in
/-- Independently encoded Rust known answers. The contract test also checks
the actual Ed25519 signatures under the v3 domain. -/
theorem known_answer_payloads :
    signingBytes segmentVector vectorSeal = expectedPayload ∧
    signingBytes segmentVector vectorBeacon = expectedBeacon := by
  decide

private def leafA : Nat := 0xde2e8b2891fad5b5f4a0785c86b9434a9f58ab6b28e9ea8caa0358150f43bae9
private def leafB : Nat := 0x01741a3334ac55797c603b148177b91a4926000924a60291bd7ad91cc18f3eca
private def leafC : Nat := 0x7e3abbe5b10d4946241e3f02411cd326765c61f8183fb8bfe8746e8d06f8d4cd
private def leftRoot : Nat := 0x2efcd04201a91e302930d6bc5823d6a462928f341ea4a25e975adfc859a2b062

/-- Independently computed SHA-256 values for the fixture's leaf and node
encodings. The equation below checks their ordering in the symbolic tree. -/
private def vectorHash : HashInput Nat Nat → Nat
  | .empty => emptyRoot
  | .leaf pos commitment =>
    if (pos = prevPos + 1) ∧ commitment = 0x0101010101010101010101010101010101010101010101010101010101010101 then leafA
    else if (pos = prevPos + 2) ∧ commitment = 0x0202020202020202020202020202020202020202020202020202020202020202 then leafB
    else if (pos = prevPos + 3) ∧ commitment = 0x0303030303030303030303030303030303030303030303030303030303030303 then leafC
    else 0
  | .node a b =>
    if a = leafA ∧ b = leafB then leftRoot
    else if a = leftRoot ∧ b = leafC then threeRoot
    else 0

private theorem merkle_three (hash : HashInput C D → D) (a b c : D) :
    merkle hash [a, b, c] = hash (.node (hash (.node a b)) c) := by
  simp [merkle, split, show Nat.log2 2 = 1 by decide, show Nat.log2 1 = 0 by decide]

theorem known_answer_roots :
    merkle vectorHash [] = vectorBeacon.plainRoot ∧
      merkle vectorHash [
        vectorHash (.leaf (prevPos + 1) 0x0101010101010101010101010101010101010101010101010101010101010101),
        vectorHash (.leaf (prevPos + 2) 0x0202020202020202020202020202020202020202020202020202020202020202),
        vectorHash (.leaf (prevPos + 3) 0x0303030303030303030303030303030303030303030303030303030303030303)
      ] = vectorSeal.plainRoot := by
  constructor
  · simp [merkle, vectorHash, vectorBeacon]
  · rw [merkle_three]
    decide

set_option maxRecDepth 8192 in
set_option maxHeartbeats 4000000 in
theorem omitted_or_reordered_root_control :
    signingBytes segmentVector vectorSeal ≠
      bigEndian 16 segmentVector ++ bigEndian 8 vectorSeal.last ++ bigEndian 8 vectorSeal.previousLast ++
        bigEndian 32 vectorSeal.previous ++ bigEndian 32 vectorSeal.chain ++ bigEndian 8 vectorSeal.commit ∧
    signingBytes segmentVector vectorSeal ≠
        bigEndian 16 segmentVector ++ bigEndian 8 vectorSeal.last ++ bigEndian 8 vectorSeal.previousLast ++
          bigEndian 32 vectorSeal.previous ++ bigEndian 32 vectorSeal.plainRoot ++
          bigEndian 32 vectorSeal.chain ++ bigEndian 8 vectorSeal.commit := by
  decide

end Logkeeper.Plain.Payload
