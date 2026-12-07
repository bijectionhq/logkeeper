import Std

/-!
W4d-fencing-format: `proto/src/segment.rs` (`Fencing`, `SegState::signed_fenced`),
`proto/src/wire/{encode,decode}.rs` (`WireWriter::state`, `WireReader::state`,
`WireReader::open`, `decode_reply`), `keeper/src/store/{checkpoint,wal}.rs`
(`write_slot`, `read_live`, `read_magic`, `read_header`) and
`SegmentReader::fence_recover`.

* A state carries one fencing value, written as one tag: `0` Open, `1` Fenced
  without a certificate, `2` Fenced with the signing keeper's certificate.
  Open has no certificate field.
* `signed_fenced(keeper)` returns a certificate only from a Fenced state, only
  for that keeper and only for the state's own accepted position.
* `fence_recover` builds its certificate from those replies and needs
  `law::fence_end`'s quorum flag. That flag (proved in Verus) is set only for
  distinct member keepers with verifying signatures, at least `QUORUM` of them.
* The slot image writes `Live::state()`, whose fencing is Open or Fenced
  without a certificate, and `read_live` refuses a certificate.
* Every reader compares its header (version byte, magic and version, or the
  WAL header) before it parses the body.
-/

namespace Logkeeper.Keeper.FencingFormat

/-- `SignedFenced`: the signing keeper, the position it signs, and whether the
signature verifies under that keeper's identity (`SignedFenced::verifies`). -/
structure SignedFence where
  keeper : Nat
  accepted : Nat
  valid : Bool
  deriving DecidableEq

inductive Fencing where
  | open_
  | fenced (cert : Option SignedFence)
  deriving DecidableEq

structure SegState where
  fencing : Fencing
  accepted : Nat

def isFenced : Fencing → Bool
  | .open_ => false
  | .fenced _ => true

/-- `SegState::signed_fenced`. -/
def signedFenced (s : SegState) (keeper : Nat) : Option SignedFence :=
  match s.fencing with
  | .fenced (some c) => if c.keeper = keeper ∧ c.accepted = s.accepted then some c else none
  | _ => none

theorem open_carries_no_certificate (accepted keeper : Nat) :
    signedFenced ⟨.open_, accepted⟩ keeper = none := rfl

theorem signed_fenced_spec {s : SegState} {keeper : Nat} {c : SignedFence}
    (signed : signedFenced s keeper = some c) :
    s.fencing = .fenced (some c) ∧ c.keeper = keeper ∧ c.accepted = s.accepted := by
  obtain ⟨fencing, accepted⟩ := s
  cases fencing with
  | open_ => simp [signedFenced] at signed
  | fenced cert =>
    cases cert with
    | none => simp [signedFenced] at signed
    | some found =>
      by_cases own : found.keeper = keeper
      · by_cases at_ : found.accepted = accepted
        · simp [signedFenced, own, at_] at signed
          subst signed
          exact ⟨rfl, own, at_⟩
        · simp [signedFenced, at_] at signed
      · simp [signedFenced, own] at signed

/-! ## The wire tag -/

/-- `WireWriter::state` on the fencing field. `enc` writes a certificate. -/
def encodeFencing (enc : SignedFence → List Nat) : Fencing → List Nat
  | .open_ => [0]
  | .fenced none => [1]
  | .fenced (some c) => 2 :: enc c

/-- `WireReader::state` on the fencing field. `dec` reads a certificate. -/
def decodeFencing (dec : List Nat → Option (SignedFence × List Nat)) : List Nat → Option (Fencing × List Nat)
  | [] => none
  | t :: rest =>
    if t = 0 then some (.open_, rest)
    else if t = 1 then some (.fenced none, rest)
    else if t = 2 then (dec rest).map (fun r => (.fenced (some r.1), r.2))
    else none

theorem fencing_roundtrip (enc : SignedFence → List Nat) (dec : List Nat → Option (SignedFence × List Nat))
    (roundtrip : ∀ c rest, dec (enc c ++ rest) = some (c, rest)) (f : Fencing) (rest : List Nat) :
    decodeFencing dec (encodeFencing enc f ++ rest) = some (f, rest) := by
  cases f with
  | open_ => simp [encodeFencing, decodeFencing]
  | fenced cert =>
    cases cert with
    | none => simp [encodeFencing, decodeFencing]
    | some c => simp [encodeFencing, decodeFencing, roundtrip]

/-- One tag per state: the encoding determines the fencing value. -/
theorem one_tag_per_state (enc : SignedFence → List Nat) (dec : List Nat → Option (SignedFence × List Nat))
    (roundtrip : ∀ c rest, dec (enc c ++ rest) = some (c, rest)) {f₁ f₂ : Fencing}
    (same : encodeFencing enc f₁ = encodeFencing enc f₂) : f₁ = f₂ := by
  have h₁ := fencing_roundtrip enc dec roundtrip f₁ []
  have h₂ := fencing_roundtrip enc dec roundtrip f₂ []
  rw [same, h₂] at h₁
  cases h₁
  rfl

/-- Every other tag, including the retired one, is refused. -/
theorem unknown_fencing_tag_is_refused (dec : List Nat → Option (SignedFence × List Nat)) {t : Nat}
    (rest : List Nat) (unknown : 3 ≤ t) : decodeFencing dec (t :: rest) = none := by
  have h₀ : t ≠ 0 := by omega
  have h₁ : t ≠ 1 := by omega
  have h₂ : t ≠ 2 := by omega
  simp [decodeFencing, h₀, h₁, h₂]

/-- The reply tags `decode_reply` interprets. `0x83`, the retired fenced
reply, is not among them: a fenced state travels as `0x84` (`State`). -/
def liveReplyTags : List Nat :=
  [0x81, 0x82, 0x84, 0x85, 0x86, 0x87, 0x88, 0x8A, 0x8B, 0x8C, 0x8D, 0x8E, 0x8F, 0x90, 0x91]

def decodeReplyTag (body : Nat → List Nat → Option α) : List Nat → Option α
  | [] => none
  | t :: rest => if t ∈ liveReplyTags then body t rest else none

theorem retired_fenced_reply_is_refused (body : Nat → List Nat → Option α) (rest : List Nat) :
    decodeReplyTag body (0x83 :: rest) = none := by
  have retired : (0x83 : Nat) ∉ liveReplyTags := by decide
  simp only [decodeReplyTag, if_neg retired]

/-! ## Versioned readers -/

def VERSION : Nat := 0xDF
def EVENT_VERSION : Nat := 0xE7

/-- `WireReader::open`, `read_magic` and `read_header`: the header is compared
before the body parser runs on the remaining bytes. -/
def readHeader (header : List Nat) (body : List Nat → Option α) (bytes : List Nat) : Option α :=
  if header <+: bytes then body (bytes.drop header.length) else none

theorem readHeader_some {header bytes : List Nat} {body : List Nat → Option α} {x : α}
    (read : readHeader header body bytes = some x) :
    ∃ rest, bytes = header ++ rest ∧ body rest = some x := by
  unfold readHeader at read
  split at read
  next pre =>
    obtain ⟨rest, rfl⟩ := pre
    rw [List.drop_left] at read
    exact ⟨rest, rfl, read⟩
  next => cases read

/-- A retired version byte is refused whatever the body parser would accept. -/
theorem retired_version_is_refused {magic more rest : List Nat} {version v : Nat}
    (body : List Nat → Option α) (retired : v ≠ version) :
    readHeader (magic ++ version :: more) body (magic ++ v :: rest) = none := by
  have refused : ¬ magic ++ version :: more <+: magic ++ v :: rest := by
    rw [List.prefix_append_right_inj, List.cons_prefix_cons]
    exact fun h => retired h.1.symm
  rw [readHeader, if_neg refused]

theorem wire_refuses_retired_version (body : List Nat → Option α) {v : Nat} (rest : List Nat)
    (retired : v ≠ VERSION) : readHeader [VERSION] body (v :: rest) = none := by
  have refused : ¬ [VERSION] <+: v :: rest := by
    rw [List.cons_prefix_cons]
    exact fun h => retired h.1.symm
  rw [readHeader, if_neg refused]

/-- `read_header`: the WAL header is the magic, the event version and the generation. -/
theorem wal_refuses_retired_version (magic generation : List Nat) (body : List Nat → Option α)
    {v : Nat} (rest : List Nat) (retired : v ≠ EVENT_VERSION) :
    readHeader (magic ++ EVENT_VERSION :: generation) body (magic ++ v :: rest) = none :=
  retired_version_is_refused body retired

/-- `read_magic` for the manifest (`CUT_MAGIC`) and slot images (`SLOT_MAGIC`). -/
theorem image_refuses_retired_version (magic : List Nat) (body : List Nat → Option α)
    {v : Nat} (rest : List Nat) (retired : v ≠ EVENT_VERSION) :
    readHeader (magic ++ [EVENT_VERSION]) body (magic ++ v :: rest) = none :=
  retired_version_is_refused body retired

/-! ## The durable slot image -/

/-- `Live::state()`: a slot keeps the fence bit, never a reply certificate. -/
def imageFencing (fenced : Bool) : Fencing := if fenced then .fenced none else .open_

/-- `read_live`: a certificate in a slot image is refused; otherwise the fence
bit is `state.is_fenced()`. -/
def readImageFencing : Fencing → Option Bool
  | .fenced (some _) => none
  | .fenced none => some true
  | .open_ => some false

theorem image_records_fence_bit (fenced : Bool) :
    readImageFencing (imageFencing fenced) = some fenced ∧
      isFenced (imageFencing fenced) = fenced ∧ ∀ c, imageFencing fenced ≠ .fenced (some c) := by
  cases fenced with
  | false => exact ⟨rfl, rfl, fun c h => by simp [imageFencing] at h⟩
  | true => exact ⟨rfl, rfl, fun c h => by simp [imageFencing] at h⟩

theorem image_refuses_certificate (c : SignedFence) : readImageFencing (.fenced (some c)) = none := rfl

theorem image_encodes_without_certificate (enc : SignedFence → List Nat) (fenced : Bool) :
    encodeFencing enc (imageFencing fenced) = [if fenced then 1 else 0] := by
  cases fenced <;> rfl

/-! ## Recovering a fenced end -/

/-- The certificate `fence_recover` builds from the fenced replies. -/
def certificate (fenced : List (Nat × SegState)) : List SignedFence :=
  fenced.filterMap fun r => signedFenced r.2 r.1

/-- The quorum flag of `law::fence_end`, whose Verus contract fixes it: every
reply verifies and is a member, keepers are distinct, and the flag is
`len ≥ quorum`. Otherwise `check_for` refuses `InvalidFence`. -/
def fenceQuorum (members : List Nat) (quorum : Nat) (cert : List SignedFence) : Option Bool :=
  if (∀ c ∈ cert, c.valid = true ∧ c.keeper ∈ members) ∧ (cert.map (·.keeper)).Nodup then
    some (decide (quorum ≤ cert.length))
  else none

/-- `FenceCertificate::admits` in its fenced mode holds only with the
quorum flag set (`law::certificate_admits` with `lost = false`). -/
theorem recovery_needs_signed_quorum {members : List Nat} {quorum : Nat} {fenced : List (Nat × SegState)}
    (admitted : fenceQuorum members quorum (certificate fenced) = some true) :
    quorum ≤ (certificate fenced).length ∧ ((certificate fenced).map (·.keeper)).Nodup ∧
      ∀ c ∈ certificate fenced, c.valid = true ∧ c.keeper ∈ members ∧
        ∃ s, (c.keeper, s) ∈ fenced ∧ s.fencing = .fenced (some c) ∧ c.accepted = s.accepted := by
  unfold fenceQuorum at admitted
  split at admitted
  next checks =>
    have enough : quorum ≤ (certificate fenced).length := by simpa using admitted
    refine ⟨enough, checks.2, ?_⟩
    intro c mem
    have each := checks.1 c mem
    obtain ⟨⟨k, s⟩, inFenced, signed⟩ := List.mem_filterMap.mp mem
    have signed' : signedFenced s k = some c := signed
    obtain ⟨fencing, own, acc⟩ := signed_fenced_spec signed'
    refine ⟨each.1, each.2, s, ?_, fencing, acc⟩
    rw [own]
    exact inFenced
  next => cases admitted

/-! ## Controls -/

/-- Mutation: count fenced replies instead of certificate signatures. -/
def countFenced (fenced : List (Nat × SegState)) : Nat :=
  (fenced.filter fun r => isFenced r.2.fencing).length

def unsignedReplies : List (Nat × SegState) :=
  [(1, ⟨.fenced none, 5⟩), (2, ⟨.fenced none, 5⟩)]

/-- The retired fencing tag is refused, and two fenced replies without
certificates reach the quorum of a counting mutant but not the real check. -/
theorem fencing_format_controls :
    decodeFencing (fun _ => none) [3] = none ∧
    certificate unsignedReplies = [] ∧
    fenceQuorum [1, 2, 3] 2 (certificate unsignedReplies) = some false ∧
    countFenced unsignedReplies = 2 := by
  refine ⟨?_, rfl, ?_, rfl⟩
  · exact unknown_fencing_tag_is_refused _ [] (by decide)
  · show fenceQuorum [1, 2, 3] 2 [] = some false
    simp [fenceQuorum]

end Logkeeper.Keeper.FencingFormat
