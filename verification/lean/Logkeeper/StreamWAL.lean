import Std

/-! The keeper WAL byte and publication boundary. A completed entry supplies
the durable image after applying the entry, including retained and staged records. -/

namespace Logkeeper.StreamWAL

set_option warningAsError true
set_option autoImplicit false

variable {Stream Image : Type} [DecidableEq Stream]

abbrev Entry (Stream Image : Type) := Stream × Image

def FrameBodyFits (remaining length limit : Nat) : Prop :=
  8 + length ≤ remaining ∧ length ≤ limit

def ChecksumMatches (expected actual : Nat) : Prop :=
  expected = actual

def ExtentFits (sequence boundary offset length limit size : Nat) : Prop :=
  sequence ≤ boundary ∧ length ≤ limit ∧ offset + length ≤ size

def PlaceExtent (offset length : Nat) : Option (Nat × Nat) :=
  if length ≤ 4294967295 ∧ offset + length ≤ 18446744073709551615 then
    some (length, offset + length)
  else none

abbrev Bytes := List UInt8

def FrameWire (word : Nat → Bytes) (crc : Bytes → Nat) (body : Bytes) : Bytes :=
  word (body.length % 2 ^ 32) ++ word (crc body) ++ body

def FragmentWire (stream : Bytes) (flags : UInt8) : Bytes :=
  stream ++ [flags]

def ExtentWire (epoch sequence offset length crc : Bytes) : Bytes :=
  epoch ++ sequence ++ offset ++ length ++ crc

def StreamIndexWire (stream : Bytes) (deleted : UInt8) (size view retained staged : Bytes) : Bytes :=
  stream ++ [deleted] ++ size ++ view ++ retained ++ staged

/-- The word codec is instantiated by the verified four-byte big-endian codec.
    The CRC parameter is the deterministic checksum of the exact body. -/
structure WordCodec where
  encode : Nat → Bytes
  decode : Bytes → Nat
  width : ∀ n, (encode n).length = 4
  roundTrip : ∀ n, n < 2 ^ 32 → decode (encode n) = n

def EncodeWord32 (n : Nat) : Bytes :=
  let word := BitVec.ofNat 32 n
  [UInt8.ofBitVec (word.extractLsb' 24 8), UInt8.ofBitVec (word.extractLsb' 16 8),
   UInt8.ofBitVec (word.extractLsb' 8 8), UInt8.ofBitVec (word.extractLsb' 0 8)]

def DecodeWord32 (bytes : Bytes) : Nat :=
  let byte := fun (index : Nat) => bytes[index]!.toBitVec.zeroExtend 32
  ((byte 0 <<< 24) ||| (byte 1 <<< 16) ||| (byte 2 <<< 8) ||| byte 3).toNat

theorem word32_round_trip (n : Nat) (bounded : n < 2 ^ 32) :
    DecodeWord32 (EncodeWord32 n) = n := by
  have merged (bits : BitVec 32) :
      ((bits.extractLsb' 24 8).zeroExtend 32 <<< 24) |||
        ((bits.extractLsb' 16 8).zeroExtend 32 <<< 16) |||
        ((bits.extractLsb' 8 8).zeroExtend 32 <<< 8) |||
        (bits.extractLsb' 0 8).zeroExtend 32 = bits := by
    apply BitVec.eq_of_getLsbD_eq_iff.mpr
    intro i inside
    have lane (start : Nat) :
        (((bits.extractLsb' start 8).zeroExtend 32) <<< start).getLsbD i =
          if start ≤ i ∧ i < start + 8 then bits.getLsbD i else false := by
      by_cases before : i < start
      · simp [before, show ¬ start ≤ i by omega]
      · have lower : start ≤ i := by omega
        have add : start + (i - start) = i := by omega
        by_cases within : i < start + 8
        · have offset : i - start < 8 := by omega
          simp [inside, before, lower, within, offset, add]
        · have offset : ¬ i - start < 8 := by omega
          simp [inside, before, lower, within, offset]
    have low : ((bits.extractLsb' 0 8).zeroExtend 32).getLsbD i =
        if i < 8 then bits.getLsbD i else false := by simpa using lane 0
    simp only [BitVec.getLsbD_or, lane, low]
    by_cases a : i < 8
    · simp [a, show ¬ 8 ≤ i by omega, show ¬ 16 ≤ i by omega, show ¬ 24 ≤ i by omega]
    by_cases b : i < 16
    · simp [a, b, show 8 ≤ i by omega, show ¬ 16 ≤ i by omega, show ¬ 24 ≤ i by omega]
    by_cases c : i < 24
    · simp [a, b, c, show 16 ≤ i by omega, show ¬ 24 ≤ i by omega]
    simp [a, b, c, inside, show 24 ≤ i by omega]
  simp [EncodeWord32, DecodeWord32, merged, Nat.mod_eq_of_lt bounded]

def word32 : WordCodec :=
  ⟨EncodeWord32, DecodeWord32, fun _ => rfl, word32_round_trip⟩

def FrameDecodeWire (bytes body : Bytes) (declared stored actual limit : Nat) : Prop :=
  bytes.length = 8 + declared ∧ declared ≤ limit ∧ body = bytes.drop 8 ∧ stored = actual

instance (bytes body : Bytes) (declared stored actual limit : Nat) :
    Decidable (FrameDecodeWire bytes body declared stored actual limit) :=
  inferInstanceAs (Decidable (_ ∧ _ ∧ _ ∧ _))

def decodeFrame (word : WordCodec) (crc : Bytes → Nat) (limit : Nat) (bytes : Bytes) :
    Option Bytes :=
  let length := word.decode (bytes.take 4)
  let body := bytes.drop 8
  if FrameDecodeWire bytes body length (word.decode ((bytes.drop 4).take 4)) (crc body) limit
      ∧ length < 2 ^ 32 then some body else none

private theorem encoded_frame_fields (word : WordCodec) (len stored : Nat) (body : Bytes) :
    let bytes := word.encode len ++ word.encode stored ++ body
    bytes.take 4 = word.encode len ∧ (bytes.drop 4).take 4 = word.encode stored ∧
      bytes.drop 8 = body ∧ bytes.length = 8 + body.length := by
  dsimp
  have first : (word.encode len).length = 4 := word.width len
  have second : (word.encode stored).length = 4 := word.width stored
  constructor
  · rw [List.append_assoc, ← first, List.take_left]
  constructor
  · have drop : (word.encode len ++ (word.encode stored ++ body)).drop 4 =
        word.encode stored ++ body := by rw [← first, List.drop_left]
    rw [List.append_assoc, drop, ← second, List.take_left]
  constructor
  · have both : (word.encode len ++ word.encode stored).length = 8 := by simp [first, second]
    rw [← both, List.drop_left]
  · simp [first, second]
    omega

theorem encoded_frame_decodes (word : WordCodec) (crc : Bytes → Nat) (body : Bytes) (limit : Nat)
    (bounded : body.length < 2 ^ 32) (fits : body.length ≤ limit)
    (checksumBound : crc body < 2 ^ 32) :
    decodeFrame word crc limit (FrameWire word.encode crc body) = some body := by
  have fields := encoded_frame_fields word body.length (crc body) body
  simp only [FrameWire, Nat.mod_eq_of_lt bounded, decodeFrame, FrameDecodeWire]
  rw [fields.1, fields.2.1, fields.2.2.1, fields.2.2.2, word.roundTrip _ bounded]
  simp [fits, bounded, word.roundTrip _ checksumBound]

theorem encoded_frame_truncation (word : WordCodec) (crc : Bytes → Nat) (body : Bytes)
    (limit cut : Nat) (bounded : body.length < 2 ^ 32) (cutInside : cut < 8 + body.length) :
    decodeFrame word crc limit ((FrameWire word.encode crc body).take cut) = none := by
  have fields := encoded_frame_fields word body.length (crc body) body
  have total : (FrameWire word.encode crc body).length = 8 + body.length := by
    simpa [FrameWire, Nat.mod_eq_of_lt bounded, List.append_assoc] using fields.2.2.2
  by_cases short : cut < 4
  · simp [decodeFrame, FrameDecodeWire, List.length_take, total, Nat.min_eq_left (by omega : cut ≤ 8 + body.length)]
    omega
  · have head : ((FrameWire word.encode crc body).take cut).take 4 = word.encode body.length := by
      rw [List.take_take, Nat.min_eq_left (by omega : 4 ≤ cut)]
      simpa [FrameWire, Nat.mod_eq_of_lt bounded, List.append_assoc] using fields.1
    simp [decodeFrame, FrameDecodeWire, head, word.roundTrip _ bounded, List.length_take, total,
      Nat.min_eq_left (by omega : cut ≤ 8 + body.length), Nat.ne_of_lt cutInside]

theorem mismatched_frame_crc_is_rejected (word : WordCodec) (crc : Bytes → Nat)
    (body : Bytes) (stored limit : Nat) (bounded : body.length < 2 ^ 32)
    (storedBound : stored < 2 ^ 32)
    (different : stored ≠ crc body) :
    decodeFrame word crc limit (word.encode body.length ++ word.encode stored ++ body) = none := by
  have fields := encoded_frame_fields word body.length stored body
  simp only [decodeFrame, FrameDecodeWire]
  rw [fields.1, fields.2.1, fields.2.2.1, fields.2.2.2,
    word.roundTrip _ bounded, word.roundTrip _ storedBound]
  simp [different]

inductive Frame (Stream Image : Type) where
  | start (stream : Stream)
  | middle (stream : Stream)
  | finish (entry : Entry Stream Image)
  | whole (entry : Entry Stream Image)
  | torn
  | damaged
  /-- A frame whose body fails its CRC while its header check names its stream. -/
  | lost (stream : Stream)

def update (f : Stream → Bool) (stream : Stream) (value : Bool) : Stream → Bool :=
  fun s => if s = stream then value else f s

abbrev Scan (Stream Image : Type) := List (Entry Stream Image) × (Stream → Bool)

/-- Bytes beyond the published end are represented as an
    uncommitted suffix marker. Only completed committed entries contribute an image.
    A damaged committed frame fails the scan in every segment. A lost frame that
    quarantine did not remove fails it too. -/
def scan (newest : Bool) (pending : Stream → Bool) :
    List (Frame Stream Image) → Option (Scan Stream Image)
  | [] => some ([], pending)
  | .torn :: _ => if newest then some ([], pending) else none
  | .damaged :: _ => none
  | .lost _ :: _ => none
  | .start stream :: frames =>
      if pending stream then none else scan newest (update pending stream true) frames
  | .middle stream :: frames =>
      if pending stream then scan newest pending frames else none
  | .finish entry :: frames =>
      if pending entry.1 then
        (scan newest (update pending entry.1 false) frames).map fun (entries, remaining) =>
          (entry :: entries, remaining)
      else none
  | .whole entry :: frames =>
      if pending entry.1 then none
      else (scan newest pending frames).map fun (entries, remaining) => (entry :: entries, remaining)

/-- A continuation marker carries unfinished fragments across a physical rollover.
    A fresh segment after reopening clears them. -/
def scanSegment (newest continued : Bool) (pending : Stream → Bool)
    (frames : List (Frame Stream Image)) : Option (Scan Stream Image) :=
  scan newest (if continued then pending else fun _ => false) frames

theorem torn_tail_keeps_complete_entries (pending : Stream → Bool)
    (frames : List (Frame Stream Image)) :
    scan true pending (frames ++ [.torn]) = scan true pending frames := by
  induction frames generalizing pending with
  | nil => rfl
  | cons frame frames ih => cases frame <;> simp [scan, ih]

theorem torn_closed_segment_fails (pending : Stream → Bool) :
    scan false pending ([.torn] : List (Frame Stream Image)) = none := by
  rfl

theorem damaged_frame_fails (newest : Bool) (pending : Stream → Bool)
    (frames : List (Frame Stream Image)) :
    scan newest pending (.damaged :: frames) = none := by
  rfl

/-- The stream a frame belongs to. A torn or damaged frame names none that can be trusted. -/
def frameStream : Frame Stream Image → Option Stream
  | .start stream | .middle stream | .lost stream => some stream
  | .finish entry | .whole entry => some entry.1
  | .torn | .damaged => none

def isLost (stream : Stream) : Frame Stream Image → Bool
  | .lost other => decide (other = stream)
  | _ => false

def lostIn (frames : List (Frame Stream Image)) (stream : Stream) : Bool :=
  frames.any (isLost stream)

def keeps (lost : Stream → Bool) (frame : Frame Stream Image) : Bool :=
  match frameStream frame with
  | some stream => !lost stream
  | none => true

/-- Every frame of a stream that a lost frame names is dropped before the scan,
    and the keeper answers for that stream as one that never held it. -/
def quarantine (frames : List (Frame Stream Image)) : List (Frame Stream Image) :=
  frames.filter (keeps (lostIn frames))

theorem quarantine_drops_lost_streams (frames : List (Frame Stream Image))
    (frame : Frame Stream Image) (stream : Stream)
    (kept : frame ∈ quarantine frames) (named : frameStream frame = some stream) :
    lostIn frames stream = false := by
  have := (List.mem_filter.mp kept).2
  simpa [keeps, named] using this

theorem quarantine_keeps_intact_streams (frames : List (Frame Stream Image)) (stream : Stream)
    (intact : lostIn frames stream = false) :
    (quarantine frames).filter (fun frame => frameStream frame == some stream) =
      frames.filter (fun frame => frameStream frame == some stream) := by
  simp only [quarantine, List.filter_filter]
  apply List.filter_congr
  intro frame _
  cases named : frameStream frame with
  | none => simp [keeps, named]
  | some other =>
    by_cases same : other = stream
    · subst same; simp [keeps, named, intact]
    · simp [same]

theorem damaged_header_fails_after_quarantine (newest : Bool) (pending : Stream → Bool)
    (frames : List (Frame Stream Image)) :
    scan newest pending (quarantine (.damaged :: frames)) = none := by
  unfold quarantine
  rw [List.filter_cons]
  simp only [keeps, frameStream, ite_true]
  rfl

theorem incomplete_entry_is_discarded (stream : Stream) :
    (scan true (fun _ => false) ([.start stream, .middle stream, .torn] :
      List (Frame Stream Image))).map Prod.fst = some [] := by
  simp [scan, update]

theorem fragments_are_demultiplexed (a b : Stream) (image : Image) (distinct : a ≠ b) :
    scan true (fun _ => false) [.start a, .finish (b, image)] = none := by
  simp [scan, update, distinct.symm]

theorem continued_fragments_finish_after_rollover (a b : Stream) (x y : Image) (distinct : a ≠ b) :
    ((scanSegment false false (fun _ => false) ([.start a] : List (Frame Stream Image))).bind fun prior =>
      scanSegment true true prior.2 [.whole (b, y), .finish (a, x), .torn]).map Prod.fst =
      some [(b, y), (a, x)] := by
  simp [scanSegment, scan, update, distinct.symm]

theorem fresh_segment_discards_incomplete_entries (stream : Stream) (image : Image) :
    scanSegment true false (fun _ => true) [.finish (stream, image)] = none := by
  rfl

/-- The entry reconstructed from a frame belongs to the stream that held
    the fragments. Only a Seal carries a persisted proposer identity. -/
def ReplayRoute (frameStream requestStream : Nat) (hasIdentity isSeal : Bool) : Prop :=
  frameStream = requestStream ∧ hasIdentity = isSeal

/-- The last representable position stays available as a fully trimmed floor. -/
def NextRecord (tail atLsn : Nat) : Prop :=
  tail + 1 = atLsn ∧ atLsn < 18446744073709551615

/-- Fields of one canonical WAL Append, followed by the field repeated in
    each ordinary record run. The codes include their protobuf wire types. -/
def AppendWireLayout : List (String × Nat) :=
  [("stream", 10), ("append", 42), ("epoch", 9), ("at", 17), ("entries", 26),
    ("head", 33), ("chain_head", 41), ("certified", 50), ("record", 10)]

/-- The published end has already been decoded and checked. A closed segment
    must match it exactly. Only the newest segment may contain an uncommitted suffix. -/
def durablePrefix (newest : Bool) (endOffset : Nat) (bytes : Bytes) : Option Bytes :=
  if endOffset ≤ bytes.length ∧ (newest = true ∨ endOffset = bytes.length) then
    some (bytes.take endOffset)
  else none

theorem longer_durable_end_fails (newest : Bool) (endOffset : Nat) (bytes : Bytes)
    (short : bytes.length < endOffset) : durablePrefix newest endOffset bytes = none := by
  have tooShort : ¬ endOffset ≤ bytes.length := by omega
  simp [durablePrefix, tooShort]

theorem unpublished_suffix_is_outside_replay (published suffix : Bytes) :
    durablePrefix true published.length (published ++ suffix) = some published := by
  simp [durablePrefix, List.take_append_of_le_length (Nat.le_refl published.length)]

/-- Each chunk is taken from the range protected by the published durable end.
    An undecodable chunk in that range is damaged regardless of its declared length. -/
def checkedByteFrame (word : WordCodec) (crc : Bytes → Nat) (limit : Nat)
    (classify : Bytes → Frame Stream Image) (bytes : Bytes) : Frame Stream Image :=
  match decodeFrame word crc limit bytes with
  | none => .damaged
  | some body => classify body

theorem encoded_frame_replays (word : WordCodec) (crc : Bytes → Nat) (limit : Nat)
    (classify : Bytes → Frame Stream Image) (bodies : List Bytes)
    (bounded : ∀ body ∈ bodies, body.length < 2 ^ 32 ∧ body.length ≤ limit ∧ crc body < 2 ^ 32)
    (newest continued : Bool) (pending : Stream → Bool) :
    scanSegment newest continued pending
      ((bodies.map (FrameWire word.encode crc)).map (checkedByteFrame word crc limit classify)) =
    scanSegment newest continued pending (bodies.map classify) := by
  have decoded : (bodies.map (FrameWire word.encode crc)).map (checkedByteFrame word crc limit classify) =
      bodies.map classify := by
    rw [List.map_map]
    apply List.map_congr_left
    intro body member
    have ⟨size, fits, checksumBound⟩ := bounded body member
    simp [checkedByteFrame, encoded_frame_decodes word crc body limit size fits checksumBound]
  rw [decoded]

omit [DecidableEq Stream] in
theorem truncated_durable_frame_is_damage (word : WordCodec) (crc : Bytes → Nat)
    (limit cut : Nat) (classify : Bytes → Frame Stream Image) (body : Bytes)
    (bounded : body.length < 2 ^ 32) (truncated : cut < 8 + body.length) :
    checkedByteFrame word crc limit classify ((FrameWire word.encode crc body).take cut) = .damaged := by
  simp [checkedByteFrame, encoded_frame_truncation word crc body limit cut bounded truncated]

def replay (stream : Stream) (before : Image) (entries : List (Entry Stream Image)) : Image :=
  entries.foldl (fun image entry => if entry.1 = stream then entry.2 else image) before

theorem replay_reads_only_its_stream (stream : Stream) (before : Image)
    (entries : List (Entry Stream Image)) :
    replay stream before entries = replay stream before (entries.filter fun entry => entry.1 = stream) := by
  induction entries generalizing before with
  | nil => rfl
  | cons entry entries ih =>
    by_cases same : entry.1 = stream
    · simp [replay, same] at ih ⊢; exact ih _
    · simp [replay, same] at ih ⊢; exact ih _

/-- The boundary is captured before a checkpoint starts. The index publication
    covers the entire prefix in one step. Newer synced entries accrue independently. -/
structure Rotation (Stream Image : Type) where
  oldOnDisk : Bool := true
  packDurable : Bool := false
  index : Option (Stream → Image) := none
  newer : List (Entry Stream Image) := []

def boundary (base : Stream → Image) (old : List (Entry Stream Image)) (stream : Stream) :
    Image := replay stream (base stream) old

def readBack (base : Stream → Image) (old : List (Entry Stream Image))
    (r : Rotation Stream Image) (stream : Stream) : Option Image :=
  match r.index with
  | some images =>
      if r.packDurable then some (replay stream (images stream) r.newer) else none
  | none =>
      if r.oldOnDisk then some (replay stream (boundary base old stream) r.newer) else none

inductive Next (base : Stream → Image) (old : List (Entry Stream Image)) :
    Rotation Stream Image → Rotation Stream Image → Prop
  | append {r} (entries : List (Entry Stream Image)) :
      Next base old r { r with newer := r.newer ++ entries }
  | syncPack {r} : Next base old r { r with packDurable := true }
  | publish {r} : r.packDurable = true →
      Next base old r { r with index := some (boundary base old) }
  | retire {r} : r.index.isSome = true →
      Next base old r { r with oldOnDisk := false }

inductive Reachable (base : Stream → Image) (old : List (Entry Stream Image)) :
    Rotation Stream Image → Prop
  | initial : Reachable base old {}
  | next {r r'} : Reachable base old r → Next base old r r' → Reachable base old r'

structure Sound (base : Stream → Image) (old : List (Entry Stream Image))
    (r : Rotation Stream Image) : Prop where
  exact : ∀ images, r.index = some images → images = boundary base old
  referenced : r.index.isSome = true → r.packDurable = true
  retirement : r.oldOnDisk = false → r.index.isSome = true

theorem next_sound {base : Stream → Image} {old : List (Entry Stream Image)} {r r'}
    (sound : Sound base old r) (step : Next base old r r') : Sound base old r' := by
  cases step with
  | append => exact ⟨sound.exact, sound.referenced, sound.retirement⟩
  | syncPack => exact ⟨sound.exact, fun _ => rfl, sound.retirement⟩
  | publish synced =>
      exact ⟨fun _ captured => (Option.some.inj captured).symm, fun _ => synced, fun _ => rfl⟩
  | retire published =>
      exact ⟨sound.exact, sound.referenced, fun _ => published⟩

theorem reachable_sound {base : Stream → Image} {old : List (Entry Stream Image)} {r}
    (reachable : Reachable base old r) : Sound base old r := by
  induction reachable with
  | initial => exact ⟨(fun _ h => by cases h), (fun h => by cases h), (fun h => by cases h)⟩
  | next _ step ih => exact next_sound ih step

theorem reopen_recovers_each_stream {base : Stream → Image} {old : List (Entry Stream Image)} {r}
    (reachable : Reachable base old r) (stream : Stream) :
    readBack base old r stream = some (replay stream (base stream) (old ++ r.newer)) := by
  have sound := reachable_sound reachable
  have suffix : replay stream (base stream) (old ++ r.newer) =
      replay stream (boundary base old stream) r.newer := by
    simp [replay, boundary, List.foldl_append]
  rw [suffix]
  cases published : r.index with
  | some images =>
      have exactImage := sound.exact images published
      have packed := sound.referenced (by simp [published])
      simp [readBack, published, packed, exactImage]
  | none =>
      cases oldOnDisk : r.oldOnDisk
      · have impossible := sound.retirement oldOnDisk
        simp [published] at impossible
      · simp [readBack, published, oldOnDisk]

theorem background_checkpoint_witness :
    ∃ copying published retired : Rotation Bool Nat,
      Reachable (fun _ => 0) [(false, 1), (true, 2)] copying ∧
      Reachable (fun _ => 0) [(false, 1), (true, 2)] published ∧
      Reachable (fun _ => 0) [(false, 1), (true, 2)] retired ∧
      copying.index.isNone = true ∧ published.oldOnDisk = true ∧ retired.oldOnDisk = false ∧
      readBack (fun _ => 0) [(false, 1), (true, 2)] copying false = some 3 ∧
      readBack (fun _ => 0) [(false, 1), (true, 2)] copying true = some 2 ∧
      readBack (fun _ => 0) [(false, 1), (true, 2)] published false = some 3 ∧
      readBack (fun _ => 0) [(false, 1), (true, 2)] retired true = some 4 := by
  let start : Rotation Bool Nat := {}
  let copying := { start with newer := [(false, 3)] }
  let packed := { copying with packDurable := true }
  let published := { packed with index := some (boundary (fun _ => 0) [(false, 1), (true, 2)]) }
  let appended := { published with newer := published.newer ++ [(true, 4)] }
  let retired := { appended with oldOnDisk := false }
  have rc : Reachable (fun _ => 0) [(false, 1), (true, 2)] copying :=
    .next .initial (.append [(false, 3)])
  have rp : Reachable (fun _ => 0) [(false, 1), (true, 2)] published :=
    .next (.next rc .syncPack) (.publish rfl)
  have rr : Reachable (fun _ => 0) [(false, 1), (true, 2)] retired :=
    .next (.next rp (.append [(true, 4)])) (.retire rfl)
  exact ⟨copying, published, retired, rc, rp, rr, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩

/-- A file sync persists contents. The directory sync persists its name. A crash
    after rename and before the directory sync may select either complete index. -/
structure Publication where
  segmentSynced : Bool := false
  segmentNamed : Bool := false
  packSynced : Bool := false
  packNamed : Bool := false
  indexSynced : Bool := false
  indexRenamed : Bool := false
  indexNamed : Bool := false
  retired : Bool := false

inductive PublishStep : Publication → Publication → Prop
  | syncSegmentFile {p} : PublishStep p { p with segmentSynced := true }
  | nameSegment {p} : p.segmentSynced = true → PublishStep p { p with segmentNamed := true }
  | syncPackFile {p} : p.segmentNamed = true → PublishStep p { p with packSynced := true }
  | syncPackDirectory {p} : p.packSynced = true → PublishStep p { p with packNamed := true }
  | syncIndexFile {p} : p.packNamed = true → PublishStep p { p with indexSynced := true }
  | renameIndex {p} : p.indexSynced = true → PublishStep p { p with indexRenamed := true }
  | syncIndexDirectory {p} : p.indexRenamed = true → PublishStep p { p with indexNamed := true }
  | retireFiles {p} : p.indexNamed = true → PublishStep p { p with retired := true }

inductive PublicationReached : Publication → Prop
  | initial : PublicationReached {}
  | step {p q} : PublicationReached p → PublishStep p q → PublicationReached q

structure Ordered (p : Publication) : Prop where
  segmentVisible : p.segmentNamed = true → p.segmentSynced = true
  packed : p.packSynced = true → p.segmentNamed = true
  packVisible : p.packNamed = true → p.packSynced = true
  indexed : p.indexSynced = true → p.packNamed = true
  renamed : p.indexRenamed = true → p.indexSynced = true
  indexVisible : p.indexNamed = true → p.indexRenamed = true
  retired : p.retired = true → p.indexNamed = true

theorem publish_step_ordered {p q : Publication} (o : Ordered p) (step : PublishStep p q) :
    Ordered q := by
  obtain ⟨segmentVisible, packed, packVisible, indexed, renamed, indexVisible, retired⟩ := o
  cases step with
  | syncSegmentFile => exact ⟨fun _ => rfl, packed, packVisible, indexed, renamed, indexVisible, retired⟩
  | nameSegment h => exact ⟨fun _ => h, fun _ => rfl, packVisible, indexed, renamed, indexVisible, retired⟩
  | syncPackFile h => exact ⟨segmentVisible, fun _ => h, fun _ => rfl, indexed, renamed, indexVisible, retired⟩
  | syncPackDirectory h => exact ⟨segmentVisible, packed, fun _ => h, fun _ => rfl, renamed, indexVisible, retired⟩
  | syncIndexFile h => exact ⟨segmentVisible, packed, packVisible, fun _ => h, fun _ => rfl, indexVisible, retired⟩
  | renameIndex h => exact ⟨segmentVisible, packed, packVisible, indexed, fun _ => h, fun _ => rfl, retired⟩
  | syncIndexDirectory h => exact ⟨segmentVisible, packed, packVisible, indexed, renamed, fun _ => h, fun _ => rfl⟩
  | retireFiles h => exact ⟨segmentVisible, packed, packVisible, indexed, renamed, indexVisible, fun _ => h⟩

theorem publication_ordered {p : Publication} (reach : PublicationReached p) : Ordered p := by
  induction reach with
  | initial => exact ⟨nofun, nofun, nofun, nofun, nofun, nofun, nofun⟩
  | step _ step ih => exact publish_step_ordered ih step

inductive PublishEvent where
  | syncSegmentFile | nameSegment | syncPackFile | syncPackDirectory
  | syncIndexFile | renameIndex | syncIndexDirectory | retireFiles

def publishEvent (p : Publication) : PublishEvent → Option Publication
  | .syncSegmentFile => some { p with segmentSynced := true }
  | .nameSegment => if p.segmentSynced then some { p with segmentNamed := true } else none
  | .syncPackFile => if p.segmentNamed then some { p with packSynced := true } else none
  | .syncPackDirectory => if p.packSynced then some { p with packNamed := true } else none
  | .syncIndexFile => if p.packNamed then some { p with indexSynced := true } else none
  | .renameIndex => if p.indexSynced then some { p with indexRenamed := true } else none
  | .syncIndexDirectory => if p.indexRenamed then some { p with indexNamed := true } else none
  | .retireFiles => if p.indexNamed then some { p with retired := true } else none

theorem publish_event_step {p q : Publication} {event : PublishEvent}
    (accepted : publishEvent p event = some q) : PublishStep p q := by
  cases event <;> simp only [publishEvent] at accepted
  · cases accepted; exact .syncSegmentFile
  all_goals split at accepted <;> cases accepted <;> constructor <;> assumption

def PublicationOrder (events : List PublishEvent) : Prop :=
  ((events.foldlM publishEvent ({} : Publication)).map (·.retired)) = some true

instance (events : List PublishEvent) : Decidable (PublicationOrder events) :=
  inferInstanceAs (Decidable (_ = some true))

theorem execute_publication {p q : Publication} (start : PublicationReached p)
    (events : List PublishEvent) (run : events.foldlM publishEvent p = some q) :
    PublicationReached q := by
  induction events generalizing p with
  | nil => cases run; exact start
  | cons event rest ih =>
    simp only [List.foldlM_cons] at run
    cases performed : publishEvent p event with
    | none => simp [performed] at run
    | some next =>
      exact ih (.step start (publish_event_step performed)) (by simpa [performed] using run)

theorem publication_prefix_reachable {done later : List PublishEvent}
    (ordered : PublicationOrder (done ++ later)) :
    ∃ p, done.foldlM publishEvent ({} : Publication) = some p ∧ PublicationReached p := by
  cases atPrefix : done.foldlM publishEvent ({} : Publication) with
  | none => simp [PublicationOrder, List.foldlM_append, atPrefix] at ordered
  | some p => exact ⟨p, rfl, execute_publication .initial done atPrefix⟩

/-- The storage interface permits either name at the unsynced rename boundary.
    Old files may be missing after retirement. -/
def CrashChoice (p : Publication) (newIndex : Bool) : Prop :=
  if newIndex then p.indexRenamed = true else p.indexNamed = false

def durableRotation (base : Stream → Image) (old newer : List (Entry Stream Image))
    (p : Publication) (newIndex : Bool) : Rotation Stream Image :=
  { oldOnDisk := !p.retired
    packDurable := p.packNamed
    index := if newIndex then some (boundary base old) else none
    newer }

theorem crash_recovers_across_index_rename {p : Publication} (reach : PublicationReached p)
    {newIndex : Bool} (choice : CrashChoice p newIndex)
    (base : Stream → Image) (old newer : List (Entry Stream Image)) (stream : Stream) :
    readBack base old (durableRotation base old newer p newIndex) stream =
      some (replay stream (base stream) (old ++ newer)) := by
  have ordered := publication_ordered reach
  have appended : replay stream (base stream) (old ++ newer) =
      replay stream (boundary base old stream) newer := by
    simp [replay, boundary, List.foldl_append]
  cases newIndex
  · have named : p.indexNamed = false := choice
    have kept : p.retired = false := by
      cases retired : p.retired
      · rfl
      · have impossible := ordered.retired retired
        simp [named] at impossible
    simp [readBack, durableRotation, kept, appended]
  · have renamed : p.indexRenamed = true := choice
    have pack : p.packNamed = true := ordered.indexed (ordered.renamed renamed)
    simp [readBack, durableRotation, pack, appended]

theorem rename_crash_witness :
    ∃ p : Publication, PublicationReached p ∧ CrashChoice p false ∧ CrashChoice p true := by
  let segment : Publication := { segmentSynced := true }
  let openSegment := { segment with segmentNamed := true }
  let packed := { openSegment with packSynced := true }
  let named := { packed with packNamed := true }
  let indexed := { named with indexSynced := true }
  let renamed := { indexed with indexRenamed := true }
  have step0 : PublicationReached openSegment := .step (.step .initial .syncSegmentFile) (.nameSegment rfl)
  have step1 : PublicationReached packed := .step step0 (.syncPackFile rfl)
  have step2 : PublicationReached named := .step step1 (.syncPackDirectory rfl)
  have step3 : PublicationReached indexed := .step step2 (.syncIndexFile rfl)
  exact ⟨renamed, .step step3 (.renameIndex rfl), rfl, rfl⟩

#print axioms word32_round_trip
#print axioms encoded_frame_decodes
#print axioms encoded_frame_truncation
#print axioms mismatched_frame_crc_is_rejected
#print axioms encoded_frame_replays
#print axioms truncated_durable_frame_is_damage
#print axioms longer_durable_end_fails
#print axioms unpublished_suffix_is_outside_replay
#print axioms torn_tail_keeps_complete_entries
#print axioms torn_closed_segment_fails
#print axioms damaged_frame_fails
#print axioms quarantine_drops_lost_streams
#print axioms quarantine_keeps_intact_streams
#print axioms damaged_header_fails_after_quarantine
#print axioms replay_reads_only_its_stream
#print axioms incomplete_entry_is_discarded
#print axioms fragments_are_demultiplexed
#print axioms continued_fragments_finish_after_rollover
#print axioms fresh_segment_discards_incomplete_entries
#print axioms next_sound
#print axioms reopen_recovers_each_stream
#print axioms background_checkpoint_witness
#print axioms publish_step_ordered
#print axioms execute_publication
#print axioms publication_prefix_reachable
#print axioms crash_recovers_across_index_rename
#print axioms rename_crash_witness

/-- The durable end uses eight magic bytes, big-endian segment and end fields,
    and one big-endian word checking the preceding 24 bytes. -/
def durableEndMagic : Bytes := [76, 75, 87, 69, 78, 68, 48, 49]

def encode64 (word : WordCodec) (n : Nat) : Bytes :=
  word.encode (n / 2 ^ 32) ++ word.encode (n % 2 ^ 32)

def decode64 (word : WordCodec) (bytes : Bytes) : Nat :=
  word.decode (bytes.take 4) * 2 ^ 32 + word.decode (bytes.drop 4)

@[simp] theorem encode64_width (word : WordCodec) (n : Nat) : (encode64 word n).length = 8 := by
  simp [encode64, word.width]

theorem word64_round_trip (word : WordCodec) (n : Nat) (bounded : n < 2 ^ 64) :
    decode64 word (encode64 word n) = n := by
  have high : n / 2 ^ 32 < 2 ^ 32 := by omega
  have low : n % 2 ^ 32 < 2 ^ 32 := by omega
  have a : (encode64 word n).take 4 = word.encode (n / 2 ^ 32) := by
    simp [encode64, ← word.width (n / 2 ^ 32)]
  have b : (encode64 word n).drop 4 = word.encode (n % 2 ^ 32) := by
    simp [encode64, ← word.width (n / 2 ^ 32)]
  rw [decode64, a, b, word.roundTrip _ high, word.roundTrip _ low]
  omega

def durableEndBody (word : WordCodec) (sequence ending : Nat) : Bytes :=
  durableEndMagic ++ encode64 word sequence ++ encode64 word ending

def DurableEndWire (word : WordCodec) (crc : Bytes → Nat) (sequence ending : Nat) : Bytes :=
  let body := durableEndBody word sequence ending
  body ++ word.encode (crc body)

def decodeDurableEnd (word : WordCodec) (crc : Bytes → Nat) (sequence : Nat)
    (bytes : Bytes) : Option Nat :=
  let body := bytes.take 24
  if bytes.length = 28 ∧ body.take 8 = durableEndMagic ∧
      decode64 word ((body.drop 8).take 8) = sequence ∧
      word.decode (bytes.drop 24) = crc body then
    some (decode64 word (body.drop 16))
  else none

theorem durable_end_round_trip (word : WordCodec) (crc : Bytes → Nat) (sequence ending : Nat)
    (sequenceBound : sequence < 2 ^ 64) (endBound : ending < 2 ^ 64)
    (crcBound : crc (durableEndBody word sequence ending) < 2 ^ 32) :
    decodeDurableEnd word crc sequence (DurableEndWire word crc sequence ending) = some ending := by
  let body := durableEndBody word sequence ending
  have bodyWidth : body.length = 24 := by simp [body, durableEndBody, durableEndMagic]
  have wire : DurableEndWire word crc sequence ending = body ++ word.encode (crc body) := rfl
  have byteWidth : (DurableEndWire word crc sequence ending).length = 28 := by
    simp [wire, bodyWidth, word.width]
  have take : (DurableEndWire word crc sequence ending).take 24 = body := by
    rw [wire, ← bodyWidth, List.take_left]
  have drop : (DurableEndWire word crc sequence ending).drop 24 = word.encode (crc body) := by
    rw [wire, ← bodyWidth, List.drop_left]
  have magic : body.take 8 = durableEndMagic := by
    simp [body, durableEndBody, List.append_assoc, show durableEndMagic.length = 8 from rfl]
  have fields : body.drop 8 = encode64 word sequence ++ encode64 word ending := by
    change (durableEndMagic ++ encode64 word sequence ++ encode64 word ending).drop 8 = _
    rw [List.append_assoc, ← show durableEndMagic.length = 8 from rfl, List.drop_left]
  have named : ((body.drop 8).take 8) = encode64 word sequence := by
    rw [fields, ← encode64_width word sequence, List.take_left]
  have offset : body.drop 16 = encode64 word ending := by
    rw [show 16 = 8 + 8 from rfl, ← List.drop_drop, fields,
      ← encode64_width word sequence, List.drop_left]
  have crcRoundTrip : word.decode (word.encode (crc body)) = crc body := word.roundTrip _ crcBound
  simp [decodeDurableEnd, byteWidth, take, drop, magic, named, offset,
    word64_round_trip word _ sequenceBound, word64_round_trip word _ endBound, crcRoundTrip]

inductive CheckedHeader (S : Type) where
  | entry (stream : S)
  | continuation
  | refused
  deriving DecidableEq, Repr

inductive DataFragment (I : Type) where
  | start | middle | finish (value : I) | whole (value : I)
  deriving DecidableEq, Repr

inductive BodyCheck (I : Type) where
  | data (fragment : DataFragment I)
  | continued
  | badCrc
  | malformed
  deriving DecidableEq, Repr

inductive PublishedFrame (S I : Type) where
  | intact (frame : Frame S I)
  | continued
  | lost (stream : S)
  | refused

variable {S I : Type}

/-- The entry route already authenticates length, stream and flags. A
    continuation marker has no independent route check and cannot name a loss. -/
def classifyPublished (inBounds atStart : Bool) (header : CheckedHeader S)
    (body : BodyCheck I) : PublishedFrame S I :=
  if !inBounds then .refused else
  match header, body with
  | .entry stream, .badCrc => .lost stream
  | .entry stream, .data .start => .intact (.start stream)
  | .entry stream, .data .middle => .intact (.middle stream)
  | .entry stream, .data (.finish value) => .intact (.finish (stream, value))
  | .entry stream, .data (.whole value) => .intact (.whole (stream, value))
  | .continuation, .continued => if atStart then .continued else .refused
  | _, _ => .refused

/-- DU10. A body checksum failure is stream-local exactly when a complete,
    independently checked entry header identifies its owner. -/
theorem classify_lost_iff_header_ok_body_bad (inBounds atStart : Bool) (header : CheckedHeader S)
    (body : BodyCheck I) (stream : S) :
    classifyPublished inBounds atStart header body = .lost stream ↔
    inBounds = true ∧ header = .entry stream ∧ body = .badCrc := by
  cases inBounds <;> cases header <;> cases body <;> cases atStart <;>
    simp [classifyPublished]
  all_goals rename_i fragment; cases fragment <;> simp

theorem failed_header_refuses (inBounds atStart : Bool) (body : BodyCheck I) :
    (classifyPublished inBounds atStart (.refused : CheckedHeader S) body) = .refused := by
  cases inBounds <;> cases body <;> rfl

/-- The canonical `Accept` fields in the request layer. Record bytes and
    below-floor leaves have distinct tags in its entry representation. -/
def acceptLayout : List Nat :=
  [3, 16, 8, 32, 16, 1, 8, 8, 8, 4, 1, 2, 3, 4, 32]

/-- The scalar classification for an entry frame, after recognizing any
    continuation marker. Its values are shared with the verified WAL decoder. -/
def classifyDataFrame (complete headerOk bodyOk : Bool) : Nat :=
  if !complete || !headerOk then 0 else if bodyOk then 1 else 2

theorem classify_data_frame_lost (complete headerOk bodyOk : Bool) :
    classifyDataFrame complete headerOk bodyOk = 2 ↔
    complete = true ∧ headerOk = true ∧ bodyOk = false := by
  cases complete <;> cases headerOk <;> cases bodyOk <;> decide

/-- The exact frame bytes must fit the length word. An independently checked
    data header can identify a stream when the body checksum fails. -/
def byteFrame (word : WordCodec) (crc : Bytes → Nat) (limit : Nat)
    (atStart : Bool) (checkHeader : Nat → Bytes → CheckedHeader S)
    (parse : Bytes → Option (Option (DataFragment I))) (bytes : Bytes) : PublishedFrame S I :=
  let length := word.decode (bytes.take 4)
  let body := bytes.drop 8
  let bounds := decide (bytes.length = 8 + length ∧ length ≤ limit)
  let bodyCheck :=
    if word.decode ((bytes.drop 4).take 4) = crc body then
      match parse body with
      | some (some fragment) => BodyCheck.data fragment
      | some none => .continued
      | none => .malformed
    else .badCrc
  classifyPublished bounds atStart (checkHeader length body) bodyCheck

theorem damaged_published_body_identifies_stream (word : WordCodec) (crc : Bytes → Nat) (limit : Nat)
    (atStart : Bool) (checkHeader : Nat → Bytes → CheckedHeader S)
    (parse : Bytes → Option (Option (DataFragment I))) (bytes : Bytes) (stream : S)
    (span : bytes.length = 8 + word.decode (bytes.take 4))
    (bounded : word.decode (bytes.take 4) ≤ limit)
    (header : checkHeader (word.decode (bytes.take 4)) (bytes.drop 8) = .entry stream)
    (badCrc : word.decode ((bytes.drop 4).take 4) ≠ crc (bytes.drop 8)) :
    byteFrame word crc limit atStart checkHeader parse bytes = .lost stream := by
  simp [byteFrame, span, bounded, header, badCrc, classifyPublished]

end Logkeeper.StreamWAL
