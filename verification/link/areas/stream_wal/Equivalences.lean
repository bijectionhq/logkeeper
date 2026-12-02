import Logkeeper.Generated.Verus
import Logkeeper.Generated.Areas.stream_wal.KernelLayout
import Logkeeper.Legacy.StreamWAL

set_option warningAsError true
set_option autoImplicit false
set_option linter.unusedSimpArgs false

namespace Logkeeper.Generated

open Logkeeper.Legacy

namespace stream_wal

open _root_.Logkeeper.Legacy.StreamWAL

theorem link_publication : PublicationOrder publication := by decide

theorem link_round_publication : RoundPublicationOrder round_publication := by decide

theorem link_append_writer : append_writer = AppendWireLayout := by decide

theorem link_append_reader : append_reader = AppendWireLayout := by decide

theorem link_append_wal_writer : append_wal_writer = AppendWireLayout := by decide

theorem link_replayable_prefix (endOffset : Nat) (newest : Bool) (bytes : Bytes) :
    replayable_prefix bytes.length endOffset newest ↔
      durablePrefix newest endOffset bytes = some (bytes.take endOffset) := by
  unfold replayable_prefix durablePrefix
  split <;> simp_all

theorem link_replay_routes (frameStream requestStream : Nat) (hasIdentity isSeal : Bool) :
    replay_routes frameStream requestStream hasIdentity isSeal ↔
      ReplayRoute frameStream requestStream hasIdentity isSeal := by
  rfl

theorem link_next_record_at (tail atLsn : Nat) :
    next_record_at tail atLsn ↔ NextRecord tail atLsn := by
  unfold next_record_at NextRecord
  omega

theorem linked_replay_append_extends_at_the_decoded_position {Payload : Type} [DecidableEq Payload]
    (history : StreamJournal.History Payload) (floor identity epoch atLsn : Nat) (payload : Payload)
    (retained : floor ≤ atLsn) (next : next_record_at history.length atLsn) :
    StreamJournal.appendAt history floor identity epoch identity epoch atLsn payload = .append := by
  exact (StreamJournal.append_is_conditional_and_idempotent history).1.mpr
    ⟨rfl, rfl, retained, ((link_next_record_at _ _).mp next).1.symm⟩

theorem link_frame_wire (word : Nat → Bytes) (crc : Bytes → Nat) (body : Bytes) :
    frame_wire word crc body = FrameWire word crc body := by
  unfold frame_wire FrameWire
  have cast : clipUnsigned 32 (body.length : Int) = body.length % 2 ^ 32 := by
    change ((body.length : Int) % ((2 ^ 32 : Nat) : Int)).toNat = _
    rw [← Int.natCast_emod]
    rfl
  rw [cast, List.append_assoc]

theorem link_frame_decode_wire (bytes body : Bytes) (declared stored actual limit : Nat) :
    frame_decode_wire bytes body declared stored actual limit ↔
      FrameDecodeWire bytes body declared stored actual limit := by
  have afterHeader (size : bytes.length = 8 + declared) : seqDrop bytes 8 = bytes.drop 8 := by
    have before : (8 : Int) ≤ (bytes.length : Int) := by omega
    have length : ((bytes.length : Int) - 8).toNat = bytes.length - 8 := by omega
    simp [seqDrop, seqSubrange, before, length]
    exact List.take_of_length_le (by simp)
  constructor
  · rintro ⟨⟨⟨size, fits⟩, payload⟩, checked⟩
    exact ⟨size, fits, payload.trans (afterHeader size), checked⟩
  · rintro ⟨size, fits, payload, checked⟩
    exact ⟨⟨⟨size, fits⟩, payload.trans (afterHeader size).symm⟩, checked⟩

theorem link_fragment_wire (stream : Bytes) (flags : UInt8) :
    fragment_wire stream flags = FragmentWire stream flags := by rfl

theorem link_extent_wire (epoch sequence offset length crc : Bytes) :
    extent_wire epoch sequence offset length crc = ExtentWire epoch sequence offset length crc := by rfl

theorem link_stream_index_wire (stream : Bytes) (deleted : UInt8)
    (length view retained staged : Bytes) :
    stream_index_wire stream deleted length view retained staged =
      StreamIndexWire stream deleted length view retained staged := by rfl

theorem link_encode_word32 (n : Nat) : encode_word32 n = EncodeWord32 n := by rfl

theorem link_decode_word32 (bytes : Bytes) : decode_word32 bytes = DecodeWord32 bytes := by
  simp only [decode_word32, DecodeWord32]

theorem linked_wal_replays {Stream Image : Type} [DecidableEq Stream]
    (crc : Bytes → Nat) (limit : Nat) (classify : Bytes → Frame Stream Image) (bodies : List Bytes)
    (bounded : ∀ body ∈ bodies, body.length < 2 ^ 32 ∧ body.length ≤ limit ∧ crc body < 2 ^ 32)
    (newest continued : Bool) (pending : Stream → Bool) :
    let word : WordCodec :=
      ⟨encode_word32, decode_word32, fun n => by rw [link_encode_word32]; rfl,
        fun n h => by rw [link_encode_word32, link_decode_word32]; exact word32_round_trip n h⟩
    scanSegment newest continued pending
      ((bodies.map (frame_wire word.encode crc)).map (byteFrame word crc limit classify)) =
    scanSegment newest continued pending (bodies.map classify) := by
  intro word
  rw [funext (link_frame_wire word.encode crc)]
  exact encoded_frame_replays word crc limit classify bodies bounded newest continued pending

theorem link_frame_body_fits (remaining len max : Nat) :
    frame_body_fits remaining len max ↔ FrameBodyFits remaining len max := by
  unfold frame_body_fits FrameBodyFits
  omega

theorem link_checksum_matches (expected actual : Nat) :
    checksum_matches expected actual ↔ ChecksumMatches expected actual := Iff.rfl

theorem link_extent_fits (seq next offset len max size : Nat) :
    extent_fits seq next offset len max size ↔ ExtentFits seq next offset len max size := by
  unfold extent_fits ExtentFits
  omega

theorem link_place_extent (offset len : Nat) :
    place_extent offset len = PlaceExtent offset len := by
  have same : ((len : Int) ≤ 4294967295 ∧ (offset : Int) + (len : Int) ≤ 18446744073709551615) ↔
      (len ≤ 4294967295 ∧ offset + len ≤ 18446744073709551615) := by omega
  by_cases fits : len ≤ 4294967295 ∧ offset + len ≤ 18446744073709551615
  · simp only [place_extent, PlaceExtent, ite_eq_left fits, ite_eq_left (same.mpr fits)]
    have lenBound : len < 2 ^ 32 := by omega
    have endBound : offset + len < 2 ^ 64 := by omega
    rw [clipUnsigned_nat 32 len lenBound, ← Int.natCast_add, clipUnsigned_nat 64 _ endBound]
  · simp [place_extent, PlaceExtent, fits, mt same.mp fits]


theorem link_durable_end_wire (word : Logkeeper.StreamWAL.WordCodec)
    (crc : Logkeeper.StreamWAL.Bytes → Nat) (sequence ending : Nat) :
    durable_end_layout (Logkeeper.WalLink.markerWord64 word) word.encode crc sequence ending =
      Logkeeper.StreamWAL.DurableEndWire word crc sequence ending := by
  rfl

theorem link_classify (complete headerOk bodyOk : Bool) :
    (classify_data_frame complete headerOk bodyOk).toNat =
      Logkeeper.StreamWAL.classifyDataFrame complete (Logkeeper.WalLink.checkedDataHeader headerOk) bodyOk := by
  cases complete <;> cases headerOk <;> cases bodyOk <;>
    simp [classify_data_frame, Logkeeper.StreamWAL.classifyDataFrame]

end stream_wal

end Logkeeper.Generated
