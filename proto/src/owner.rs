//! Requests, outcomes and keeper-to-keeper updates for the pool feed.

use logkeeper_contract::{
    AdvanceReplayPage, AdvanceReplayPoint, AdvanceRouting, AdvanceStream, AdvanceVector,
    FeedKeyRange, MAX_ADVANCE_HOLD_MS, OwnerCheckpoint, OwnerCursor, OwnerPage, RangeTraffic,
    Scope, SourceAdvance, SourceIncarnation, SourceMarker,
};

/// An operation on the owner feed, independent of any single segment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnerRequest {
    Apply {
        stream: AdvanceStream,
        epoch: u64,
        mutation: OwnerMutation,
    },
    Read {
        stream: AdvanceStream,
        epoch: u64,
        cursor: Option<OwnerCursor>,
        delivered: Option<AdvanceVector>,
        interval: FeedKeyRange,
        limit: u32,
    },
    Routes {
        scope: Scope,
        interval: FeedKeyRange,
        held: Vec<AdvanceStream>,
    },
    /// With a hold, wait until the tail passes the position or the range closes.
    Tail {
        stream: AdvanceStream,
        epoch: u64,
        hold: Option<OwnerHold>,
    },
    ReplayCursor {
        cursor: OwnerCursor,
    },
    Replay {
        stream: AdvanceStream,
        epoch: u64,
        interval: FeedKeyRange,
        after: AdvanceVector,
        through: AdvanceVector,
        point: Option<AdvanceReplayPoint>,
        limit: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnerReply {
    Page(OwnerPage),
    Tail(OwnerCursor),
    /// A hold's bound ran out while the tail still matched the held position.
    Elapsed,
    ReplayCursor(AdvanceVector),
    ReplayPage(AdvanceReplayPage),
    Routes(AdvanceRouting),
    Load(RangeTraffic),
    /// Durable source high water, owner sequence, or acknowledged prefix.
    Applied {
        seq: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnerRefusal {
    CursorExpired { floor: OwnerCursor },
}

/// A keeper's authenticated contribution to another keeper's owner journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnerMutation {
    Backfill {
        source: SourceIncarnation,
        floor: u64,
        through: u64,
    },
    Forward(SourceAdvance),
    Watermark {
        source: SourceIncarnation,
        through: u64,
        at_us: i64,
    },
    Replicate {
        checkpoint: OwnerCheckpoint,
        retired_before: Option<u64>,
    },
    Boundary(SourceMarker),
    Starts {
        transition: u64,
        cursors: Vec<OwnerCursor>,
    },
    Origin,
    Load,
    Relay {
        predecessor: u64,
        checkpoint: OwnerCheckpoint,
        retired_before: Option<u64>,
    },
    /// Ask a view member to resume delivery to the authenticated owner.
    Catchup {
        generation: u128,
    },
}

/// The exclusive owner cursor position and maximum wait for a held tail read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnerHold {
    pub generation: u128,
    pub seq: u64,
    /// At most [`MAX_ADVANCE_HOLD_MS`]. Zero decides immediately.
    pub bound_ms: u32,
}

impl OwnerHold {
    pub fn after(cursor: &OwnerCursor, bound_ms: u32) -> Self {
        Self {
            generation: cursor.generation,
            seq: cursor.seq,
            bound_ms,
        }
    }

    pub fn passed_by(&self, tail: &OwnerCursor) -> bool {
        tail.generation != self.generation || tail.seq > self.seq
    }

    pub fn ahead_of(&self, tail: &OwnerCursor) -> bool {
        tail.generation == self.generation && self.seq > tail.seq
    }

    pub fn bounded(&self) -> bool {
        self.bound_ms <= MAX_ADVANCE_HOLD_MS
    }
}
