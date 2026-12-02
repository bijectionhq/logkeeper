//! Keeper protocol messages. Rules for each request are in `verification/writer-driven-endgame.md`,
//! section 7, and `verification/target-journal.md`, section 3.

use std::sync::Arc;

use bytes::Bytes;

use super::{
    clock::ClockSample,
    timed::{TimedEvidence, TimedOriginal, TimedSample},
};

pub use journal_contract::{Epoch, Genesis, Identity, Lsn, StreamId};
pub use journal_history::{
    Authority, Certificate, CertifiedLink, Digest, KeeperId, Leaf, Link, LinkIndex, Share,
};

/// Most entries in one `Reply::Listed`.
pub const LIST_MAX: u32 = 4096;

/// Most streams in one `Reply::Damaged`.
pub const DAMAGED_MAX: u32 = 256;

/// Most damaged positions a keeper keeps, and reports, for one stream.
pub const DAMAGED_PER_STREAM: usize = 1024;

/// The keeper log's unit of acceptance. A run of records takes one LSN per
/// record; a link takes none and records `at`, the LSN of the record before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// One or more records at consecutive LSNs.
    Records(Vec<Bytes>),
    /// One timed original at its reserved position.
    Timed {
        evidence: Arc<TimedEvidence>,
        payload: Bytes,
    },
    Link(Link),
}

/// The newest certified head and the link certificates a writer piggybacks
/// on a request. Keepers store them without verifying them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Certified {
    pub head: Certificate,
    pub links: Vec<CertifiedLink>,
}

/// Entries holding `records`: none for an empty batch.
pub fn records_entries(records: Vec<Bytes>) -> Vec<Entry> {
    if records.is_empty() {
        Vec::new()
    } else {
        vec![Entry::Records(records)]
    }
}

/// A member whose key is [`super::keeper::test_signer`]'s, so test keepers
/// hold it.
#[cfg(test)]
pub(crate) fn test_member(keeper: KeeperId) -> journal_history::Member {
    journal_history::Member {
        keeper,
        key: super::keeper::test_signer(keeper).public_key(),
        attestation: None,
    }
}

/// Test helper (P3 builds geneses from the verified roster): a genesis of
/// `nonce` on `ensemble`, with each member's key from [`test_member`].
#[cfg(test)]
pub(crate) fn test_genesis(nonce: u128, ensemble: [KeeperId; 3]) -> Genesis {
    let members = ensemble.map(test_member);
    journal_history::genesis(
        journal_history::JournalId(1),
        &Identity::from_static("urn:logkeeper:client:test"),
        nonce,
        LinkIndex(0),
        &members,
    )
}

/// The anchor of [`test_genesis`]'s journal, on keepers 1, 2 and 3. Keepers
/// that serve no journal chain leave a writer's roster unchecked.
#[cfg(test)]
pub(crate) fn test_anchor() -> journal_history::Anchor {
    let enrolled = |id: u128, zone: &str| journal_history::Enrolled {
        member: test_member(KeeperId(id)),
        zone: zone.to_owned(),
    };
    journal_history::Anchor::new(
        journal_history::JournalId(1),
        [enrolled(1, "a"), enrolled(2, "b"), enrolled(3, "c")],
    )
    .expect("a valid test anchor")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Persist the genesis and its roster prefix on a genesis member.
    /// The stream is the genesis digest.
    Create {
        genesis: Genesis,
        roster: Vec<CertifiedLink>,
    },
    /// Verify `authority` and persist a learner copy.
    Join {
        stream: StreamId,
        authority: Authority,
    },
    /// Promise `epoch` to this proposer. Refused as stale when this keeper's
    /// committed chain head is newer than `chain_head`.
    Seal {
        stream: StreamId,
        epoch: Epoch,
        proposal: u128,
        chain_head: LinkIndex,
        certified: Option<Certified>,
    },
    /// Persist a ballot for managed recovery. It grants no application writer authority.
    Prepare {
        stream: StreamId,
        epoch: Epoch,
        proposal: u128,
        chain_head: LinkIndex,
        certified: Option<Certified>,
    },
    /// Install a range of entries from the chosen history, and leaves from the
    /// first missing one. `floor` and `head` describe the prefix installed by this chunk.
    Sync {
        stream: StreamId,
        epoch: Epoch,
        floor: Lsn,
        bookmark: Option<Lsn>,
        replay: Option<ReplayBookmark>,
        from: Lsn,
        entries: Vec<Entry>,
        leaves: Vec<Leaf>,
        head: Lsn,
        chain_head: LinkIndex,
        complete: bool,
        certified: Option<Certified>,
    },
    Append {
        stream: StreamId,
        epoch: Epoch,
        at: Lsn,
        entries: Vec<Entry>,
        head: Lsn,
        chain_head: LinkIndex,
        certified: Option<Certified>,
    },
    Trim {
        stream: StreamId,
        epoch: Epoch,
        through: Lsn,
        bookmark: Option<Lsn>,
    },
    /// Index an already published record independently of retention.
    MarkReplay {
        stream: StreamId,
        epoch: Epoch,
        through: Lsn,
        at: Lsn,
    },
    Check {
        stream: StreamId,
        epoch: Epoch,
    },
    /// One signature share over this keeper's locally published head.
    HeadShare {
        stream: StreamId,
    },
    /// Finish publication of a proved prefix under an unchanged promise.
    /// `records` holds the missing ordinary records at the end of the cut.
    FinishPublication {
        stream: StreamId,
        epoch: Epoch,
        proposal: u128,
        published: Certificate,
        records: Vec<Bytes>,
    },
    /// Fetch accepted history under the current promise, including above `head`.
    Recover {
        stream: StreamId,
        epoch: Epoch,
        from: Lsn,
        max: u32,
    },
    /// Fetch committed history. A page can stop early at the wire byte limit.
    Read {
        stream: StreamId,
        from: Lsn,
        max: u32,
        wait_ms: u32,
    },
    /// Fetch the genesis, its roster prefix and the certified links after `from`.
    Chain {
        stream: StreamId,
        from: LinkIndex,
    },
    /// Committed leaves from `from`.
    Leaves {
        stream: StreamId,
        from: Lsn,
        max: u32,
    },
    /// The leaf at `at` and its inclusion path in the tree of `size`.
    Path {
        stream: StreamId,
        at: Lsn,
        size: Lsn,
    },
    /// The consistency path from the tree of `earlier` to the tree of `later`.
    Consistency {
        stream: StreamId,
        earlier: Lsn,
        later: Lsn,
    },
    /// Sample this keeper's commissioned clock for `challenge`, outside any round.
    SampleClock {
        stream: StreamId,
        challenge: [u8; 32],
    },
    /// Write exact original bytes to an original keeper's protected staging area.
    StageOriginal {
        stream: StreamId,
        original: TimedOriginal,
        payload: Bytes,
    },
    /// Enumerate copies that name `member` in a committed or pending placement,
    /// in ascending stream order after the exclusive `cursor`.
    List {
        cursor: StreamId,
        member: KeeperId,
        max: u32,
    },
    /// This keeper's roster entry, its member keys and zone, with its
    /// admission over them: `journal init` and `journal enroll` build the
    /// roster from it. The node answers it, not a stream.
    Enrollment,
    /// Drop a copy that `authority` shows this keeper no longer serves.
    Discard {
        stream: StreamId,
        authority: Authority,
    },
    /// Enumerate the committed records this keeper found damaged and has not
    /// restored, in ascending stream order after the exclusive `cursor`.
    Damaged {
        cursor: StreamId,
        max: u32,
    },
    /// Replace the stored bytes of the committed record at `at` with `record`,
    /// its stored form. Accepted only when `record`'s leaf equals the leaf this
    /// keeper's ledger holds for that position.
    Restore {
        stream: StreamId,
        at: Lsn,
        record: Bytes,
    },
    /// Node-level envelope: independent single-stream requests from one client process,
    /// decided in arrival order in one durable keeper round. Never nested or empty.
    Envelope(Vec<Request>),
}

/// A keeper's durable view of one stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamView {
    /// The epoch, authenticated identity and proposal ID of the current promise.
    pub promised: Option<(Epoch, Identity, u128)>,
    pub synced: Option<Epoch>,
    pub tail: Lsn,
    pub head: Lsn,
    pub floor: Lsn,
    /// Retained record named by the trim that established this floor.
    pub bookmark: Option<Lsn>,
    /// Newest indexed replay checkpoint that still covers a retained suffix.
    pub replay: Option<ReplayBookmark>,
    /// Charge of the published retained records when there is no accepted tail beyond the head.
    pub retained_bytes: Option<u64>,
    pub chain_tail: LinkIndex,
    pub chain_head: LinkIndex,
    /// The newest certified head a writer piggybacked.
    pub certified: Option<Certificate>,
    /// Whether the keeper holds every leaf from 1 through `head`.
    pub ledger_complete: bool,
    /// Time since the promised proposer's last mutation.
    pub idle_ms: u64,
    /// This keeper can receive FinishPublication on this connection.
    pub can_finish_publication: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReplayBookmark {
    pub through: Lsn,
    pub at: Lsn,
}

impl ReplayBookmark {
    pub(super) fn covers(self, floor: Lsn, head: Lsn) -> bool {
        floor.0 != 0 && self.through.0 >= floor.0 - 1 && self.through < self.at && self.at <= head
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Retained {
    pub floor: Lsn,
    pub bookmark: Option<Lsn>,
    pub replay: Option<ReplayBookmark>,
}

impl Retained {
    pub const fn unmarked(floor: Lsn) -> Self {
        Self {
            floor,
            bookmark: None,
            replay: None,
        }
    }

    pub fn with_replay(mut self, replay: Option<ReplayBookmark>, head: Lsn) -> Self {
        self.replay = self
            .replay
            .into_iter()
            .chain(replay)
            .filter(|mark| mark.covers(self.floor, head))
            .max();
        self
    }

    pub fn is_valid(self) -> bool {
        self.floor.0 != 0
            && self
                .bookmark
                .is_none_or(|at| at >= self.floor && at.0 != u64::MAX)
    }
}

impl StreamView {
    pub(super) const fn retained(&self) -> Retained {
        Retained {
            floor: self.floor,
            bookmark: self.bookmark,
            replay: self.replay,
        }
    }
}

/// The replies to `Seal`, `Sync` and `Append` carry `shares`: this keeper's
/// share of each statement its deciding round signed for the stream, each as
/// a one-share [`Certificate`] so that the writer can merge identical
/// statements from different keepers without recomputing them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Created,
    Joined,
    Sealed {
        view: StreamView,
        shares: Vec<Certificate>,
    },
    Synced {
        tail: Lsn,
        shares: Vec<Certificate>,
        admission: Option<Share>,
    },
    Appended {
        tail: Lsn,
        chain_tail: LinkIndex,
        shares: Vec<Certificate>,
        admission: Option<Share>,
    },
    Trimmed {
        floor: Lsn,
        bookmark: Option<Lsn>,
    },
    Checked(StreamView),
    HeadShare(Certificate),
    Records {
        floor: Lsn,
        records: Vec<(Lsn, Bytes)>,
        head: Lsn,
    },
    /// Accepted entries answering `Recover`, from its `from`.
    Entries {
        floor: Lsn,
        entries: Vec<Entry>,
        head: Lsn,
    },
    Chain {
        genesis: Genesis,
        links: Vec<CertifiedLink>,
        roster: Vec<CertifiedLink>,
    },
    Leaves {
        leaves: Vec<Leaf>,
    },
    Path {
        leaf: Leaf,
        path: Vec<Digest>,
    },
    /// The root of the earlier tree and the path to the later one.
    Consistency {
        root: Digest,
        path: Vec<Digest>,
    },
    OriginalSample(TimedSample),
    ClockSample(ClockSample),
    /// Matching streams with an ensemble naming the requested member, preferring
    /// the committed placement. Fewer than `max` entries ends the listing.
    Listed {
        streams: Vec<(StreamId, [KeeperId; 3])>,
    },
    Discarded,
    /// Streams with damaged committed records, each with its damaged positions in
    /// ascending order. Fewer than `max` streams ends the listing.
    Damaged {
        streams: Vec<(StreamId, Vec<Lsn>)>,
    },
    /// The record holds the restored bytes durably.
    Restored,
    /// The answer to `Enrollment`: the keeper's newest history key, its
    /// attestation key and zone, and its signature over
    /// `Statement::Admission { previous: [0; 32], member }`.
    Enrollment {
        enrolled: journal_history::Enrolled,
        admission: Share,
    },
    Refused(Refusal),
    /// One reply per request of a `Request::Envelope`, in request order.
    Envelope(Vec<Reply>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    Fenced {
        promised: Epoch,
    },
    NotSynced,
    Gap {
        head: Lsn,
    },
    Conflict {
        head: Lsn,
    },
    BelowFloor {
        floor: Lsn,
    },
    AboveHead {
        head: Lsn,
    },
    Full {
        floor: Lsn,
    },
    TooLarge {
        max: u32,
    },
    NotFound,
    Deleted,
    Unauthorized,
    /// This keeper's committed chain is newer: these certified links follow the caller's.
    Stale {
        links: Vec<CertifiedLink>,
    },
    /// This keeper no longer serves the stream, except chain reads.
    Departed,
    /// This keeper has no ordinary payload-read capacity for this request.
    Busy,
}

/// A transport failure. The request may or may not have taken effect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportError {
    Unreachable,
    TimedOut,
    Protocol(String),
}

/// How the writer reaches keepers. The keeper side owns the TCP implementation (`src/stream/transport.rs`);
/// tests and simulation use in-memory implementations.
pub trait Transport: Send + Sync {
    /// Identity authenticated for requests made by this transport.
    fn identity(&self) -> &Identity;

    /// Prefer the nearest member first. The default uses ensemble order.
    fn read_order(&self, ensemble: [KeeperId; 3]) -> [KeeperId; 3] {
        ensemble
    }

    /// A capacity refusal ends delivery of this call. Return a transport error if
    /// another copy can still reach the keeper.
    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> journal_contract::BoxFuture<'_, Result<Reply, TransportError>>;
}
