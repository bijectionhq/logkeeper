//! Local interval probes used by the source WAL regressions.

use logkeeper_contract::{FeedKeyRange, SealAdvance, Scope};

/// The greatest sequence consumed in an interval of one keeper and scope.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AdvanceCursor {
    /// Durable keeper feed generation.
    pub generation: u128,
    pub sequence: u64,
    pub scope: Scope,
    pub range: FeedKeyRange,
}

/// One interval and the last position consumed in it, if any.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdvanceInterval {
    pub range: FeedKeyRange,
    pub cursor: Option<AdvanceCursor>,
}

/// Maximum intervals in a local probe.
pub const MAX_ADVANCE_INTERVALS: u32 = 16;

/// A page of verified evidence and the exclusive cursor for the next page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdvancePage {
    pub entries: Vec<SealAdvance>,
    pub next: AdvanceCursor,
}

/// One page per requested interval, in request order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advances {
    pub pages: Vec<AdvancePage>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LocalReadError {
    Malformed,
    Unavailable,
    CursorExpired { interval: u32, floor: AdvanceCursor },
}
