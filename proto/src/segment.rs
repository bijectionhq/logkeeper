//! The segment-wire vocabulary (`IDEAL.md` §0): the requests a writer sends a
//! keeper, the replies and refusals it gets back, a keeper's view of one
//! segment, and the durable events a keeper persists. The keeper state machine
//! (`logkeeper_keeper::Segments`) decides them; the codec ([`crate::wire`])
//! encodes them; ports and adapters carry them. This module depends on the
//! contract only.

use logkeeper_contract::{
    AdvanceReplayPage, AdvanceReplayPoint, AdvanceVector, AdvanceRouting, AdvanceStream, Scope, FeedKeyRange, MAX_ADVANCE_HOLD_MS, OwnerCheckpoint, OwnerCursor, OwnerPage, RangeTraffic, SourceAdvance, SourceIncarnation, SourceMarker,
    BatchSeal, CellId, Digest32, KeeperId, Lsn, PlainBatch, Record, SegmentGenesis, SegmentId, SignKind,
    SignedFenced, SignedWitness, verify_signature,
};

/// Most records one message may carry.
pub const MAX_RECORDS: u32 = 65_536;

/// A keeper's authenticated contribution to another keeper's owner journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnerMutation {
    Backfill { source: SourceIncarnation, floor: u64, through: u64 },
    Forward(SourceAdvance),
    Watermark { source: SourceIncarnation, through: u64, at_us: i64 },
    Replicate { checkpoint: OwnerCheckpoint, retired_before: Option<u64> },
    Boundary(SourceMarker),
    Starts { transition: u64, cursors: Vec<OwnerCursor> },
    Origin,
    Load,
    Relay { predecessor: u64, checkpoint: OwnerCheckpoint, retired_before: Option<u64> },
    /// Ask a view member to resume delivery to the authenticated owner.
    Catchup { generation: u128 },
}

/// What a held [`SegRequest::AdvancePosition`] waits past, and for how long.
/// The owner answers once its tail of the stream passes the exclusive
/// position (`generation`, `seq`) ([`OwnerCursor::passed_by`]) or the range
/// closes, or [`SegReply::AdvanceElapsed`] once `bound_ms` elapses first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdvanceHold {
    /// The owner journal generation of the caller's cursor.
    pub generation: u128,
    /// The caller's exclusive sequence in that generation.
    pub seq: u64,
    /// At most [`MAX_ADVANCE_HOLD_MS`]; the keeper refuses a longer hold as
    /// [`SegRefusal::Malformed`]. Zero decides at once.
    pub bound_ms: u32,
}

impl AdvanceHold {
    /// The hold waiting past `cursor`'s position for `bound_ms`.
    pub fn after(cursor: &OwnerCursor, bound_ms: u32) -> Self {
        Self { generation: cursor.generation, seq: cursor.seq, bound_ms }
    }

    /// Whether `tail` passes the held position, as [`OwnerCursor::passed_by`].
    pub fn passed_by(&self, tail: &OwnerCursor) -> bool {
        tail.generation != self.generation || tail.seq > self.seq
    }

    /// Whether `tail` is behind the held position in its generation: the
    /// held position cannot come from this owner.
    pub fn ahead_of(&self, tail: &OwnerCursor) -> bool {
        tail.generation == self.generation && self.seq > tail.seq
    }

    /// Whether the keeper may hold this long ([`MAX_ADVANCE_HOLD_MS`]).
    pub fn bounded(&self) -> bool {
        self.bound_ms <= MAX_ADVANCE_HOLD_MS
    }
}

/// Whether `seal` is the segment writer's batch signature (`SignKind::Batch`)
/// for `segment`.
pub fn seal_verifies(genesis: &SegmentGenesis, segment: SegmentId, seal: &BatchSeal) -> bool {
    let payload = seal.payload_of(segment);
    verify_signature(
        &genesis.segment_key,
        SignKind::Batch,
        &payload,
        &seal.signature.0,
    )
}

/// One request on the segment wire.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SegRequest {
    OwnerAdvance { stream: AdvanceStream, view: u64, mutation: OwnerMutation },
    Genesis {
        genesis: SegmentGenesis,
    },
    Append {
        segment: SegmentId,
        at: Lsn,
        records: Vec<Record>,
        /// The writer's `SignKind::Batch` signature of the batch.
        seal: BatchSeal,
    },
    /// The writer's commit index alone, signed at its last position; also
    /// proves the writer is alive.
    Beacon {
        segment: SegmentId,
        seal: BatchSeal,
    },
    Fence {
        segment: SegmentId,
    },
    Repair {
        segment: SegmentId,
        at: Lsn,
        records: Vec<Record>,
        /// The writer's seals of the batches the records belong to.
        seals: Vec<BatchSeal>,
    },
    Query {
        segment: SegmentId,
    },
    Read {
        segment: SegmentId,
        from: Lsn,
        max: u32,
    },
    /// Signed commitments for the batch holding `at`, including after trim.
    PlainBatch { segment: SegmentId, at: Lsn },
    /// The segment's genesis, for walking predecessors.
    Describe {
        segment: SegmentId,
    },
    /// Keepers may release ciphertext bytes at or below `through` (local hygiene).
    Trim {
        segment: SegmentId,
        through: Lsn,
    },
    /// Drops a fenced segment's bytes to a tombstone (hygiene after `K_S` deletion).
    Drop {
        segment: SegmentId,
    },
    /// This keeper's signed wall clock for `cell` and the caller's `nonce`.
    /// Touches no segment.
    Witness {
        cell: CellId,
        nonce: [u8; 32],
    },
    ReadAdvances {
        stream: AdvanceStream,
        view: u64,
        cursor: Option<OwnerCursor>,
        delivered: Option<AdvanceVector>,
        interval: FeedKeyRange,
        limit: u32,
    },
    AdvanceRoutes { scope: Scope, interval: FeedKeyRange, held: Vec<AdvanceStream> },
    /// The owner's tail of `stream`. With `hold`, the owner holds the read
    /// until its tail passes the held position or the range closes, and
    /// answers [`SegReply::AdvancePosition`]; or [`SegReply::AdvanceElapsed`]
    /// when the bound runs out. Refusals are those of the unheld read.
    AdvancePosition { stream: AdvanceStream, view: u64, hold: Option<AdvanceHold> },
    AdvanceReplayVector { cursor: OwnerCursor },
    ReplayAdvances {
        stream: AdvanceStream,
        view: u64,
        interval: FeedKeyRange,
        after: AdvanceVector,
        through: AdvanceVector,
        point: Option<AdvanceReplayPoint>,
        limit: u32,
    },
}

impl SegRequest {
    /// How long the keeper may hold this request before it answers: `Some`
    /// only for a held [`SegRequest::AdvancePosition`].
    pub fn hold_bound(&self) -> Option<std::time::Duration> {
        match self {
            SegRequest::AdvancePosition { hold: Some(hold), .. } => {
                Some(std::time::Duration::from_millis(u64::from(hold.bound_ms)))
            }
            _ => None,
        }
    }

    /// The segment a request names (its genesis's id for `Genesis`); `None`
    /// for clock and pool advance requests.
    pub fn segment(&self) -> Option<SegmentId> {
        Some(match self {
            SegRequest::Witness { .. } | SegRequest::ReadAdvances { .. }
            | SegRequest::AdvanceReplayVector { .. } | SegRequest::ReplayAdvances { .. }
            | SegRequest::AdvancePosition { .. } | SegRequest::AdvanceRoutes { .. } | SegRequest::OwnerAdvance { .. } => return None,
            SegRequest::Genesis { genesis } => genesis.id(),
            SegRequest::Append { segment, .. }
            | SegRequest::Beacon { segment, .. }
            | SegRequest::Fence { segment }
            | SegRequest::Repair { segment, .. }
            | SegRequest::Query { segment }
            | SegRequest::Read { segment, .. }
            | SegRequest::PlainBatch { segment, .. }
            | SegRequest::Describe { segment }
            | SegRequest::Trim { segment, .. }
            | SegRequest::Drop { segment } => *segment,
        })
    }
}

/// A segment is open or fenced. Ordinary fenced reads carry no signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fencing {
    Open,
    Fenced(Option<SignedFenced>),
}

/// A keeper's view of one segment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegState {
    pub fencing: Fencing,
    pub accepted: Lsn,
    pub commit: Lsn,
    pub last_masking: Lsn,
    /// Lowest retained position (`genesis.base` initially; advances on `Trim`).
    pub base: Lsn,
    /// The writer's seal of the batch ending at `accepted` (`None` while empty).
    pub tip: Option<BatchSeal>,
    /// The writer-signed seal with the highest commit index seen here.
    pub signed: Option<BatchSeal>,
}

impl SegState {
    pub fn is_fenced(&self) -> bool {
        matches!(self.fencing, Fencing::Fenced(_))
    }

    /// The signed fence reply of `keeper`, if this state carries one for its own `accepted`.
    pub fn signed_fenced(&self, keeper: KeeperId) -> Option<SignedFenced> {
        match &self.fencing {
            Fencing::Fenced(Some(fence)) if fence.keeper == keeper && fence.accepted == self.accepted => {
                Some(fence.clone())
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SegReply {
    Created,
    Accepted {
        accepted: Lsn,
        /// This keeper's wall clock when it acknowledged, µs since Unix epoch.
        /// Witness only: it decides nothing.
        witnessed_us: i64,
    },
    State(SegState),
    Records {
        state: SegState,
        /// The chain digest just below the first record.
        chain: Digest32,
        records: Vec<(Lsn, Record)>,
        /// The writer's seals of batches ending within the page.
        seals: Vec<BatchSeal>,
        /// The commitments before the page for the first batch ending in it.
        plain_prefix: Vec<Digest32>,
    },
    PlainBatch(PlainBatch),
    Described {
        genesis: SegmentGenesis,
    },
    /// This keeper's signed clock reading (`SignKind::Witness`).
    Witnessed(SignedWitness),
    Refused(SegRefusal),
    OwnerPage(OwnerPage),
    AdvancePosition(OwnerCursor),
    /// A held [`SegRequest::AdvancePosition`]'s bound ran out with the
    /// owner's tail still at the held position.
    AdvanceElapsed,
    AdvanceReplayVector(AdvanceVector),
    AdvanceReplayPage(AdvanceReplayPage),
    AdvanceRoutes(AdvanceRouting),
    AdvanceLoad(RangeTraffic),
    /// Durable source high water for backfill, owner sequence for a forward,
    /// or the acknowledged prefix for a watermark or checkpoint.
    OwnerAdvanced { seq: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SegRefusal {
    Fenced,
    NotWriter,
    NotSilent { remaining_ms: u64 },
    NotInScope,
    NotMember,
    Malformed,
    FormatUnsupported,
    Gap { accepted: Lsn },
    Conflict { at: Lsn },
    NotFenced,
    Full,
    NotFound,
    /// The requested read position is below the lowest retained position `base`.
    Trimmed { base: Lsn },
    Forged,
    Expired,
    /// The keeper's clock jumped more than [`MAX_WITNESS_STEP`](logkeeper_contract::MAX_WITNESS_STEP) past its last
    /// signed witness time: it signs no witness.
    ClockAhead,
    /// This operation has no capacity or its owner state is not ready.
    Busy,
    /// The authenticated peer's certificate expired before the decision.
    PeerExpired,
    /// The keeper is shutting down and no longer holds reads.
    Stopping,
    /// SCALE-v1.1 S7: the keeper is draining and takes no new segment.
    /// Definite: nothing was created, and the writer places the segment on
    /// another keeper. It still serves the segments it holds.
    Draining,
    /// HEADS-v1 H2: the seal's `previous` is not this keeper's chain at the
    /// seal's `previous_last`, which it holds (or the seal equivocates with
    /// one it holds). Definite: nothing was stored. Equivocation evidence:
    /// `held` is this keeper's own writer seal at the same `last`, else the
    /// one signing a different digest at a disputed position. When no held
    /// seal demonstrates the disagreement, `held` is `None`.
    Equivocated { held: Option<BatchSeal> },
    /// Stored commitments disagree with this writer seal.
    PlainRootMismatch { seal: BatchSeal },
    CursorExpired { floor: OwnerCursor },
}

/// A durable change. The shell persists it before replying.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Created {
        genesis: SegmentGenesis,
    },
    Accepted {
        segment: SegmentId,
        at: Lsn,
        records: Vec<Record>,
        /// The verified writer seals of batches ending within the records.
        seals: Vec<BatchSeal>,
        /// This keeper's wall clock when it stored them (witness only).
        witnessed_us: i64,
    },
    Fenced {
        segment: SegmentId,
    },
    Trimmed {
        segment: SegmentId,
        through: Lsn,
    },
    Dropped {
        segment: SegmentId,
    },
    /// A valid Beacon or duplicate Append raised the commit watermark.
    SealNoted {
        segment: SegmentId,
        seal: BatchSeal,
    },
}
