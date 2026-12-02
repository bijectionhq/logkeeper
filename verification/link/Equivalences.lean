import Logkeeper.Generated.Verus

set_option warningAsError true
set_option autoImplicit false
set_option linter.unusedSimpArgs false

namespace Logkeeper.Generated

open Logkeeper.Legacy

private theorem indexed_members {T : Type} [Nonempty T] (xs : List T) (p : T → Prop) :
    (∀ i : Int, (0 ≤ i ∧ i < (↑xs.length : Int)) → p (seqIndex xs i)) ↔
      ∀ x ∈ xs, p x := by
  constructor
  · intro all x mem
    obtain ⟨i, hi⟩ := List.mem_iff_getElem?.mp mem
    have within := List.getElem?_eq_some_iff.mp hi
    obtain ⟨bounds, _⟩ := within
    simpa [seqIndex, hi] using all (i : Int) ⟨by omega, by omega⟩
  · intro all i ⟨nonnegative, bounds⟩
    have hi : i.toNat < xs.length := by omega
    have mem := List.getElem_mem (l := xs) hi
    simpa [seqIndex, nonnegative, List.getElem?_eq_getElem hi] using all _ mem

private theorem indexed_pairs {T : Type} [Nonempty T] (xs : List T) (p : T → T → Prop) :
    (∀ i j : Int, (0 ≤ i ∧ i < j ∧ j < (xs.length : Int)) → p (seqIndex xs i) (seqIndex xs j)) ↔
      xs.Pairwise p := by
  rw [List.pairwise_iff_getElem]
  constructor
  · intro all i j hi hj order
    simpa [seqIndex, List.getElem?_eq_getElem hi, List.getElem?_eq_getElem hj] using
      all (i : Int) (j : Int) ⟨by omega, by omega, by omega⟩
  · intro all i j ⟨lower, order, upper⟩
    have hi : i.toNat < xs.length := by omega
    have hj : j.toNat < xs.length := by omega
    have nonneg : 0 ≤ j := by omega
    simpa [seqIndex, lower, nonneg, List.getElem?_eq_getElem hi, List.getElem?_eq_getElem hj] using
      all i.toNat j.toNat hi hj (by omega)

namespace stream_keeper

open StreamJournal

theorem link_live {P : Type} (k : Keeper P) (created : k.created = true) :
    live k.deleted ↔ k.live := by
  simp [live, Keeper.live, created]

theorem link_seal_matches (sameOwner : Bool) (stored requested : Nat) :
    seal_matches sameOwner stored requested ↔ StreamIO.SealMatches sameOwner stored requested :=
  Iff.rfl

theorem link_record_charge (len : Nat) (within : len < 2 ^ 64) :
    record_charge len = StreamIO.RecordCharge len := by
  unfold record_charge StreamIO.RecordCharge
  split
  · omega
  · rw [clipUnsigned_nat 64 len within]
    omega

-- Model epoch zero is the initial sentinel. Real epochs, including wire epoch
-- zero, are shifted by one in the model.
theorem link_may_seal {P : Type} (k : Keeper P) (promise : Option Nat)
    (epoch holder : Nat) (projected : k.promised = (promise.map (· + 1)).getD 0) :
    may_seal promise.isSome (promise.getD 0) epoch (decide (k.identity = holder)) ↔
      SealAllowed k (epoch + 1) holder := by
  cases promise <;> simp [may_seal, SealAllowed, projected]

theorem link_preserves_head {P : Type} [DecidableEq P] (k : Keeper P) (next : History P) (start : Nat)
    (enough : k.head ≤ next.length) (unchanged : next.take (start - 1) = k.history.take (start - 1)) :
    preserves_head start k.head (decide
      (next.take k.head = k.history.take k.head)) ↔ SameCommitted k next := by
  simp only [preserves_head, decide_eq_true_eq, SameCommitted, enough, true_and]
  constructor
  · rintro (beyond | same)
    · have h : k.head ≤ start - 1 := by omega
      have cut := congrArg (List.take k.head) unchanged
      simpa [List.take_take, Nat.min_eq_left h] using cut
    · exact same
  · exact Or.inr

theorem link_may_append {P : Type} (k : Keeper P) (epoch : Nat) :
    may_append (decide (k.promised = epoch)) (decide (k.synced = epoch)) ↔ MayAppend k epoch := by
  simp [may_append, MayAppend, Synced]

theorem link_may_trim {P : Type} (k : Keeper P) (epoch through : Nat) (synced : Synced k epoch) :
    may_trim through k.head ↔ MayTrim k epoch through := by
  simp [may_trim, MayTrim, synced]

theorem link_checked_tail {P : Type} (k : Keeper P) (requested : Nat) :
    checked_tail k.tail requested = (check k).tail := rfl

theorem link_read_head {P : Type} (k : Keeper P) (start max : Nat) (page : Page P)
    (returned : readPage k start max = some page) :
    read_head k.head k.tail = page.head := by
  unfold readPage at returned
  split at returned
  · contradiction
  · cases returned
    rfl

theorem link_tombstone {P : Type} (k : Keeper P) (deleting : Bool) :
    tombstone k.deleted deleting ↔ (deleteKeeper k deleting).deleted = true := by
  cases deleting <;> simp [tombstone, deleteKeeper]

theorem link_append_retry {P : Type} [DecidableEq P] (history : History P)
    (floor holder epoch lsn : Nat) (payload : P) (retained : floor ≤ lsn) (old : lsn ≤ history.length) :
    append_retry true lsn history.length (decide (history[lsn - 1]? = some ⟨epoch, payload⟩)) ↔
      appendAt history floor holder epoch holder epoch lsn payload = .retry := by
  have notNext : lsn ≠ history.length + 1 := by omega
  simp [append_retry, appendAt, retained, Nat.not_lt_of_ge retained, old, notNext]

theorem link_may_read {P : Type} (k : Keeper P) (start max : Nat) :
    may_read k.floor start ↔ (readPage k start max).isSome = true := by
  simp only [may_read, readPage]
  split <;> simp_all <;> omega

theorem link_sync_head_valid (current head tail floor : Nat) :
    sync_head_valid current head tail floor ↔ StreamIO.SyncHeadAdmitted current head tail floor := by
  unfold sync_head_valid StreamIO.SyncHeadAdmitted
  omega

end stream_keeper

namespace stream_wal

open StreamWAL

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

end stream_wal

namespace stream_proposer

theorem link_matches_ticket (issued received : Nat) :
    matches_ticket issued received ↔ StreamProposer.MatchesTicket issued received := by
  rfl

theorem link_next_ticket (previous : Nat) (width : previous < 2^64) :
    next_ticket previous = StreamProposer.NextTicket previous := by
  by_cases terminal : previous = 2^64 - 1
  · simp [next_ticket, StreamProposer.NextTicket, terminal]
  · have within : previous + 1 < 2^64 := by omega
    simp only [next_ticket, StreamProposer.NextTicket]
    change (if previous = 2^64 - 1 then none else some (clipUnsigned 64 ((previous : Int) + 1))) = _
    have castAdd : (previous : Int) + 1 = ((previous + 1 : Nat) : Int) := by omega
    rw [ite_eq_right terminal, ite_eq_right terminal, castAdd, clipUnsigned_nat 64 _ within]

end stream_proposer

namespace stream_writer

open StreamJournal PrefixAgreement JournalRefinement

theorem link_covers {P : Type} (vote : Option (PrefixAgreement.Vote (Record P))) (epoch : Nat) (history : History P)
    (issued : ∀ v ∈ vote, history <+: v.history ∨ v.history <+: history) :
    covers (vote.map (fun v => (v.ballot, v.history.length))) epoch history.length ↔
      ∃ v ∈ vote, Covers v epoch history := by
  cases vote with
  | none => simp [covers]
  | some v =>
    change (v.ballot = epoch ∧ history.length ≤ v.history.length) ↔
      ∃ other ∈ some v, (other.ballot = epoch ∧ history <+: other.history)
    simp only [Option.mem_def, Option.some.injEq]
    constructor
    · rintro ⟨sameEpoch, bound⟩
      refine ⟨v, rfl, sameEpoch, ?_⟩
      rcases issued v (by simp) with forward | reverse
      · exact forward
      · exact (reverse.eq_of_length_le bound) ▸ List.prefix_rfl
    · rintro ⟨other, rfl, sameEpoch, contained⟩
      exact ⟨sameEpoch, contained.length_le⟩

private def slotCovers (ack : Option (Nat × Nat)) (epoch atLsn : Nat) : Prop :=
  ∃ last, ack = some (epoch, last) ∧ atLsn ≤ last

theorem link_acknowledged {P : Type} (keepers : KeeperId → Keeper P)
    (acks : KeeperId → Option (Nat × Nat)) (epoch : Nat) (history : History P)
    (observed : ∀ k, slotCovers (acks k) epoch history.length ↔
      ∃ held, (keepers k).durable.votes ⟨epoch, held⟩ ∧ history <+: held) :
    acknowledged (acks 0) (acks 1) (acks 2) epoch history.length ↔
      QuorumAccepted keepers epoch history := by
  classical
  let votes : KeeperId → Bool := fun k => decide (slotCovers (acks k) epoch history.length)
  have eligible k : votes k = true ↔ slotCovers (acks k) epoch history.length := by simp [votes]
  have count : Majority ensemble votes ↔
      (votes 0 = true ∧ votes 1 = true) ∨ (votes 0 = true ∧ votes 2 = true) ∨
        (votes 1 = true ∧ votes 2 = true) := by
    unfold Majority ensemble
    cases h0 : votes 0 <;> cases h1 : votes 1 <;> cases h2 : votes 2 <;>
      simp [List.countP_cons, h0, h1, h2]
  have slots : acknowledged (acks 0) (acks 1) (acks 2) epoch history.length ↔ Majority ensemble votes := by
    simp only [count, eligible]
    rcases acks 0 with _ | ⟨_, _⟩ <;>
      rcases acks 1 with _ | ⟨_, _⟩ <;>
      rcases acks 2 with _ | ⟨_, _⟩ <;>
      simp [acknowledged, slotCovers, or_assoc, and_assoc]
  rw [slots]
  constructor
  · exact fun majority => ⟨votes, majority, fun k _ ack => (observed k).mp ((eligible k).mp ack)⟩
  · rintro ⟨other, majority, holds⟩
    have includes : ∀ k ∈ ensemble, other k = true → votes k = true :=
      fun k present yes => (eligible k).mpr ((observed k).mpr (holds k present yes))
    have bound : ensemble.countP other ≤ ensemble.countP votes := List.countP_mono_left includes
    unfold Majority at *
    omega

/-- The seal winner key `(synced, tail, chain_tail)` over entry histories. -/
theorem link_outranks {R L : Type} (left right : Option Nat)
    (old new : List (StreamReconfiguration.Entry R L)) :
    outranks left (StreamReconfiguration.tail old) (StreamReconfiguration.chainTail old)
        right (StreamReconfiguration.tail new) (StreamReconfiguration.chainTail new) ↔
      StreamReconfiguration.SealRankBelow left old right new := by
  cases left <;> cases right <;>
    simp [outranks, StreamReconfiguration.SealRankBelow, StreamReconfiguration.RankBelow] <;> omega

theorem link_can_sync_from (floor head start : Nat) (matched : Bool) :
    can_sync_from floor head start matched ↔ StreamWriter.SyncStart floor head start matched := by
  simp [can_sync_from, StreamWriter.SyncStart, and_assoc]

theorem link_append_head (head last : Nat) :
    append_head head last = StreamWriter.AppendHead head last := by
  simp only [append_head, StreamWriter.AppendHead]
  split <;> omega

theorem link_accepted_tail (tail issued last : Nat) :
    accepted_tail tail issued last = StreamWriter.AcceptedTail tail issued last := by
  simp only [accepted_tail, StreamWriter.AcceptedTail]
  by_cases belowIssued : issued < last
  · rw [ite_eq_left belowIssued, Nat.max_eq_right (by omega)]
  · rw [ite_eq_right belowIssued]
    by_cases belowTail : tail < last
    · rw [ite_eq_left belowTail, Nat.max_eq_right (by omega)]
    · rw [ite_eq_right belowTail]
      split <;> omega

theorem link_fresh_sample (opened sent : Nat) :
    fresh_sample opened sent ↔ StreamHead.FreshSample opened sent := by
  simp [fresh_sample, StreamHead.FreshSample]

theorem link_sample_index (a b : Nat) :
    sample_index a b = StreamHead.SampleIndex a b := by
  simp only [sample_index, StreamHead.SampleIndex]
  split <;> omega

theorem link_eligible_sample (promised synced highest : Option Nat) (same : Bool) :
    eligible_sample promised synced highest same ↔
      StreamHead.EligibleSample promised synced highest same := by
  simp [eligible_sample, StreamHead.EligibleSample, and_assoc]

theorem link_head_quorum (count : Nat) :
    head_quorum count ↔ StreamHead.HeadQuorum count := by
  simp [head_quorum, StreamHead.HeadQuorum]

theorem head_quorum_is_majority (covered : KeeperId → Bool) :
    head_quorum (ensemble.countP covered) ↔ Majority ensemble covered := by
  rw [link_head_quorum]
  unfold StreamHead.HeadQuorum Majority
  have size : ensemble.length = 3 := rfl
  omega

/-- The generated recovery-start decision supplies the writer's agreement premise. -/
theorem recovery_start_agrees {P : Type} {s : StreamIO.State P}
    (reached : StreamIO.Reachable s) (keeper : KeeperId)
    {epoch floor start : Nat} {matched : Bool}
    (unstaged : (s.keeper keeper).staging = none)
    (allowed : can_sync_from floor (s.keeper keeper).head start matched)
    (observed : matched = true → ∃ a b : Record P, 1 < start ∧
      (s.keeper keeper).history[start - 2]? = some a ∧
      (s.writer.seed epoch)[start - 2]? = some b ∧ StreamWriter.MatchesEpoch (some a.epoch) b.epoch) :
    StreamIO.Agrees (s.keeper keeper) epoch (s.writer.seed epoch) floor start := by
  apply StreamWriter.recovery_agrees reached keeper unstaged ((link_can_sync_from ..).mp allowed)
  intro compared
  obtain ⟨target, seed, positive, targetAt, seedAt, same⟩ := observed compared
  exact ⟨target, seed, positive, targetAt, seedAt, same⟩

theorem recovery_fallback_record {P : Type} {w : Writer P} {left right : History P}
    (leftOrigins : StreamWriter.Origins w left) (rightOrigins : StreamWriter.Origins w right)
    {i : Nat} {a b : Record P} (leftAt : left[i]? = some a)
    (rightAt : right[i]? = some b) (same : StreamWriter.MatchesEpoch (some a.epoch) b.epoch) :
    a = b :=
  StreamWriter.recovery_record leftOrigins rightOrigins leftAt rightAt same

theorem append_head_sendable {P : Type} {w : Writer P} {keeper : Keeper P}
    {identity epoch start head : Nat} {payloads : List P}
    (elected : StreamIO.Elected w epoch identity)
    (within : start - 1 + payloads.length ≤ (w.issued epoch).length)
    (assigned : stamp epoch payloads = ((w.issued epoch).drop (start - 1)).take payloads.length)
    (certified : w.advertised ((w.issued epoch).take (append_head head (start - 1 + payloads.length)))) :
    StreamIO.Sendable w keeper identity (.append epoch start payloads (append_head head (start - 1 + payloads.length))) := by
  rw [link_append_head] at certified ⊢
  exact StreamWriter.sendable_append elected within assigned certified

theorem reused_sample_is_fresh (opened sent received : Nat) (eligible : fresh_sample opened sent)
    (inFlight : sent ≤ received) : opened ≤ received :=
  Nat.le_trans (Nat.le_of_lt ((link_fresh_sample ..).mp eligible)) inFlight

theorem sample_index_covers_both (a b : Nat) : a ≤ sample_index a b ∧ b ≤ sample_index a b := by
  rw [link_sample_index]
  exact StreamHead.sample_bounds a b

end stream_writer

end Logkeeper.Generated
