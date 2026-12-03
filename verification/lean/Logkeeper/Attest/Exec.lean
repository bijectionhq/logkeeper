import Lean
import Logkeeper.Attest.Cut

/-! JSONL reference verifier for the W4 Rust differential gate. Signature
    validity is supplied for exact messages. The test digest replaces the
    production hash only in this executable. -/

namespace Logkeeper.Attest.Exec

open Lean Kernel

abbrev Digest := Nat
abbrev Signature := Nat
abbrev Bytes := List UInt8

private def word (width n : Nat) : Bytes :=
  (List.range width).map fun i => UInt8.ofNat (n >>> (8 * (width - 1 - i)))

private def tag (s : String) : Bytes := s.toUTF8.toList ++ [0]

private def readWord (bytes : Bytes) (initial : Nat := 0) : Nat :=
  bytes.foldl (fun n byte => 256 * n + byte.toNat) initial

private def zoneBytes (zone : Zone) : Bytes :=
  let length := zone.log2 / 8
  UInt8.ofNat length :: word length zone

private def memberBytes (member : Member) (zone : Zone) : Bytes :=
  word 16 member.keeper ++ word 32 member.key ++ zoneBytes zone

private def paramsBytes (params : Params) : Bytes :=
  word 1 params.n ++ word 8 params.quietMs ++ word 8 params.quotaBytes ++
    word 4 params.maxRecordBytes ++ word 4 params.maxBatchBytes

private def genesisBytes (genesis : Genesis) : Bytes :=
  tag "logkeeper/genesis" ++ word 16 genesis.journal ++ word 32 genesis.creator.val ++
    word 16 genesis.nonce ++ word 8 genesis.rosterAt ++ paramsBytes genesis.params ++
    genesis.members.flatMap (fun (member, zone) => memberBytes member zone)

private def linkBytes (link : LinkEnvelope Digest) : Bytes :=
  tag "logkeeper/link" ++ word 16 link.stream ++ word 8 link.index ++ word 32 link.previous ++
    word 8 link.body.epoch ++ word 8 link.body.at ++
    match link.body with
    | .seal _ _ proposal tenure =>
      [1] ++ word 16 proposal ++ [if tenure == .writer then 0 else 1]
    | .reconfigure _ _ slot member zone rosterAt_ =>
      [2] ++ word 1 slot ++ memberBytes member zone ++ word 8 rosterAt_
    | .end_ .. => [3]

private def statementBytes (stmt : Committed Digest) : Bytes :=
  tag "logkeeper/committed" ++ word 16 stmt.stream ++ word 8 stmt.size ++ word 32 stmt.root ++
    word 8 stmt.link ++ word 32 stmt.digest

private def rosterEntryBytes (entry : RosterEntry) : Bytes :=
  memberBytes entry.member entry.zone ++
    match entry.attestationKey with
    | none => [0]
    | some key => [1] ++ word 32 key

private def rosterBytes (record : RosterRecord) : Bytes :=
  tag "logkeeper/roster" ++
    match record with
    | .enroll entry => 1 :: rosterEntryBytes entry
    | .retire keeper => 2 :: word 16 keeper
    | .rotate entry => 3 :: rosterEntryBytes entry

private def digest (bytes : Bytes) : Digest :=
  let start : UInt64 := 0xcbf29ce484222325
  let first := bytes.foldl (fun h byte => (h ^^^ byte.toUInt64) * 0x100000001b3) start
  let next (h : UInt64) : UInt64 :=
    let x := h * 0x9e3779b97f4a7c15
    (x <<< 17) ||| (x >>> 47)
  let second := next first
  let third := next second
  let fourth := next third
  [first, second, third, fourth].foldl (fun value h => (value <<< 64) + h.toNat) 0

private def merkleHash {Leaf : Type} (encode : Leaf → Bytes) : Merkle.Hash Leaf Digest :=
  digest ∘ Merkle.encodeInput encode (fun (left, right) => word 32 left ++ word 32 right)

private def hashes : Hashing Digest where
  records := merkleHash (fun leaf => tag "logkeeper/leaf/v2" ++ word 32 leaf)
  rounds := merkleHash statementBytes
  genesis := digest ∘ genesisBytes
  link := digest ∘ linkBytes
  truncate := (· >>> 128)

private def field (j : Json) (name : String) : Except String Json :=
  j.getObjVal? name

private def nat (bits : Nat) (value : Json) : Except String Nat := do
  let n ← value.getNat?
  if n < 2 ^ bits then return n
  throw s!"integer wider than {bits} bits"

private def number (j : Json) (name : String) (bits : Nat := 64) :=
  field j name >>= nat bits

private def hexDigit (digit : Char) : Except String Nat :=
  if '0' ≤ digit && digit ≤ '9' then return digit.toNat - '0'.toNat
  else if 'a' ≤ digit && digit ≤ 'f' then return digit.toNat - 'a'.toNat + 10
  else if 'A' ≤ digit && digit ≤ 'F' then return digit.toNat - 'A'.toNat + 10
  else throw "bad hex digit"

private def hex (digits : Nat) (j : Json) : Except String Nat := do
  let s ← j.getStr?
  if s.length != digits then throw s!"expected {digits} hex digits"
  s.toList.foldlM (fun result digit => return result * 16 + (← hexDigit digit)) 0

private def raw (j : Json) (key : String) (digits : Nat := 64) :=
  field j key >>= hex digits

private def name (j : Json) (key : String) := field j key >>= Json.getStr?

private def list (parse : Json → Except String α) (j : Json) : Except String (List α) := do
  (← j.getArr?).toList.mapM parse

private def nullable (parse : Json → Except String α) : Json → Except String (Option α)
  | .null => pure none
  | j => some <$> parse j

private def readMember (j : Json) : Except String (Member × Zone) := do
  let zone := (← name j "zone").toUTF8
  if zone.size = 0 ∨ zone.size > 255 then throw "invalid zone length"
  return (⟨← raw j "keeper" 32, ← raw j "key"⟩, readWord zone.toList 1)

private def readParams (j : Json) : Except String Params := do
  return ⟨← number j "n" 8, ← number j "quietMs", ← number j "quotaBytes",
    ← number j "maxRecordBytes" 32, ← number j "maxBatchBytes" 32⟩

private def readGenesis (j : Json) : Except String Genesis := do
  let ident ← raw j "creator"
  if bound : ident < 2 ^ 256 then
    return ⟨← raw j "journal" 32, ⟨ident, bound⟩, ← raw j "nonce" 32, ← number j "rosterAt",
      ← field j "params" >>= readParams, ← field j "members" >>= list readMember⟩
  else throw "creator must fit 32 bytes"

private def readLink (j : Json) : Except String (LinkEnvelope Digest) := do
  let epoch ← number j "epoch"
  let at_ ← number j "at"
  let body ←
    match ← name j "kind" with
    | "seal" => do
      let tenure ← match ← name j "tenure" with
        | "writer" => pure Tenure.writer
        | "custody" => pure Tenure.custody
        | _ => throw "invalid tenure"
      pure (Link.seal epoch at_ (← raw j "proposal" 32) tenure)
    | "reconfigure" => do
      let (member, zone) ← field j "member" >>= readMember
      pure (Link.reconfigure epoch at_ (← number j "slot" 8) member zone (← number j "rosterAt"))
    | "end" => pure (Link.end_ epoch at_)
    | _ => throw "invalid link kind"
  return ⟨← raw j "stream" 32, ← number j "index", ← raw j "previous", body⟩

private def readDigests (j : Json) (key : String) :=
  field j key >>= list (hex 64)

private def readPath (j : Json) : Except String (List Digest) := do
  let path ← readDigests j "path"
  if path.length > 64 then throw "path exceeds wire limit"
  return path

private def readShare (j : Json) : Except String (Share Digest Signature) := do
  return ⟨← raw j "keeper" 32, ← number j "roundSize" 32, ← number j "index" 32,
    ← readPath j, ← raw j "signature" 128⟩

private def readShares (j : Json) : Except String (List (Share Digest Signature)) := do
  let shares ← field j "shares" >>= list readShare
  if shares.length > 255 then throw "too many shares"
  return shares

private def readStatement (j : Json) : Except String (Committed Digest) := do
  return ⟨← raw j "stream" 32, ← number j "size", ← raw j "root", ← number j "link", ← raw j "digest"⟩

private def readCertificate (j : Json) : Except String (Certificate Digest Signature) := do
  return ⟨← field j "statement" >>= readStatement, ← readShares j⟩

private def readCertifiedLink (j : Json) : Except String (CertifiedLink Digest Signature) := do
  let link ← field j "link" >>= readLink
  let stmt := ⟨link.stream, link.body.at, ← raw j "root", link.index, hashes.link link⟩
  return ⟨link, stmt, ← readShares j⟩

private def readCut (j : Json) : Except String (CertifiedCut Digest Signature) := do
  return ⟨← field j "head" >>= readCertificate, ← number j "end", ← raw j "root", ← readPath j⟩

private def readRosterEntry (j : Json) : Except String RosterEntry := do
  let (member, zone) ← readMember j
  return ⟨member, zone, ← field j "attestation" >>= nullable (hex 64)⟩

private def readRosterRecord (j : Json) : Except String RosterRecord := do
  match ← name j "kind" with
  | "enroll" => return .enroll (← field j "entry" >>= readRosterEntry)
  | "retire" => return .retire (← raw j "keeper" 32)
  | "rotate" => return .rotate (← field j "entry" >>= readRosterEntry)
  | _ => throw "invalid roster record kind"

private def readAnchor (j : Json) : Except String Anchor := do
  let anchor : Anchor := ⟨← raw j "journal" 32, ← field j "params" >>= readParams,
    ← field j "initial" >>= list readRosterEntry⟩
  let attestation : List Nat := anchor.initial.filterMap (·.attestationKey)
  if !genesisWellFormed anchor.genesis || anchor.params.quietMs < 10000 ||
      !(decide attestation.Nodup) then throw "invalid anchor"
  return anchor

private def readLinks (j : Json) := field j "links" >>= list readCertifiedLink

private def readAuthority (j : Json) : Except String (FullAuthority Digest Signature) := do
  let journal ← field j "journal"
  return ⟨⟨← readLinks journal, ← field journal "cut" >>= nullable readCut,
    ← field journal "records" >>= list readRosterRecord⟩,
    ⟨← field j "genesis" >>= readGenesis, ← readLinks j⟩⟩

private abbrev SignatureCheck := Nat × Nat × Nat × Digest × Signature

private def readSignatureCheck (j : Json) : Except String SignatureCheck := do
  return (← raw j "key", ← raw j "keeper" 32, ← number j "roundSize" 32,
    ← raw j "root", ← raw j "signature" 128)

private def verifyRequest (j : Json) : Except String Bool := do
  let anchor ← field j "anchor" >>= readAnchor
  let authority ← field j "authority" >>= readAuthority
  let proof ← field j "proof" >>= readCut
  let signatures ← field j "signatures" >>= list readSignatureCheck
  let valid := fun key (round : Round Digest) signature =>
    signatures.contains (key, round.keeper, round.size, round.root, signature)
  let rosterLeaf := fun record => digest (tag "logkeeper/record/v1" ++ [0] ++ rosterBytes record)
  match ← name j "kind" with
  | "cut" => return (verifyCut hashes rosterLeaf valid anchor authority proof).isSome
  | "inclusion" => return (verifyInclusion hashes rosterLeaf valid anchor authority proof
      (← number j "at") (← raw j "leaf") (← readPath j)).isSome
  | "archive" => return (verifyArchive hashes rosterLeaf valid anchor authority proof
      (← readDigests j "leaves")).isSome
  | _ => throw "invalid operation"

def verifyLine (line : String) : Bool :=
  ((Json.parse line).bind verifyRequest).toOption.getD false

end Logkeeper.Attest.Exec

def main : IO Unit := do
  let input ← IO.getStdin
  let output ← IO.getStdout
  repeat
    let line ← input.getLine
    if line.isEmpty then break
    output.putStrLn (if Logkeeper.Attest.Exec.verifyLine line then "true" else "false")
    output.flush
