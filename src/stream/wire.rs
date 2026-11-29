//! Keeper protocol messages. Rules for each request are in `verification/writer-driven-endgame.md`,
//! section 7, and `verification/target-journal.md`, section 3.

use std::sync::Arc;

use bytes::Bytes;

use super::timed::{TimedEvidence, TimedOriginal, TimedSample};

pub use journal_contract::{Epoch, Genesis, Identity, Lsn, StreamId};
pub use journal_history::{
    Authority, Certificate, CertifiedLink, Digest, KeeperId, Leaf, Link, LinkIndex, Share,
};

/// One contiguous run of records written under one epoch, used to rank histories at seal.
///
/// Interim: P2 and P3 replace runs with `Seal` links and delete this type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EpochRun {
    pub epoch: Epoch,
    pub first: Lsn,
    pub last: Lsn,
}

/// Most entries in one `Reply::Listed`.
pub const LIST_MAX: u32 = 4096;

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

/// The records of entries that hold one run of records or nothing.
///
/// Interim adapter for the keeper and proposer, which still handle records
/// only. P2 and P3 delete it when they handle every entry.
pub fn interim_records(entries: &[Entry]) -> Option<&[Bytes]> {
    match entries {
        [] => Some(&[]),
        [Entry::Records(records)] if !records.is_empty() => Some(records),
        _ => None,
    }
}

/// Interim (P2 and P3): the records of entries that [`interim_records`] accepts.
pub fn interim_into_records(entries: Vec<Entry>) -> Vec<Bytes> {
    match entries.into_iter().next() {
        Some(Entry::Records(records)) => records,
        _ => Vec::new(),
    }
}

/// Entries holding `records`: none for an empty batch.
pub fn records_entries(records: Vec<Bytes>) -> Vec<Entry> {
    if records.is_empty() {
        Vec::new()
    } else {
        vec![Entry::Records(records)]
    }
}

/// A member whose key is derived from its keeper ID, for tests whose keepers
/// hold no history keys.
#[cfg(test)]
fn test_member(keeper: KeeperId) -> journal_history::Member {
    let mut key = [0; 32];
    key[..16].copy_from_slice(&keeper.0.to_be_bytes());
    journal_history::Member {
        keeper,
        key,
        attestation: None,
    }
}

/// Interim test helper (P2 keepers check genesis keys): a genesis of `nonce`
/// on `ensemble`, with keys derived from the keeper IDs.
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
    /// Persist chain `[genesis]` on a genesis member. The stream is the genesis digest.
    Create {
        genesis: Genesis,
    },
    /// Verify `authority` and persist a learner copy.
    Join {
        stream: StreamId,
        authority: Authority,
    },
    /// Promise `epoch` to this proposer. Refused as stale when this keeper's
    /// committed chain head is newer than `chain_head`.
    ///
    /// Interim: `ensemble` stays until P2 checks `chain_head` instead.
    Seal {
        stream: StreamId,
        epoch: Epoch,
        proposal: u128,
        chain_head: LinkIndex,
        certified: Option<Certified>,
        ensemble: [KeeperId; 3],
    },
    /// Install a range of entries from the chosen history, and leaves from the
    /// first missing one. `floor` and `head` describe the prefix installed by this chunk.
    ///
    /// Interim: `runs` covers exactly the records until P2 and P3 rank by links.
    Sync {
        stream: StreamId,
        epoch: Epoch,
        floor: Lsn,
        from: Lsn,
        entries: Vec<Entry>,
        leaves: Vec<Leaf>,
        head: Lsn,
        chain_head: LinkIndex,
        complete: bool,
        certified: Option<Certified>,
        runs: Vec<EpochRun>,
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
    },
    Check {
        stream: StreamId,
        epoch: Epoch,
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
    /// The genesis and the certified links from `from`.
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
    /// Write exact original bytes to an original keeper's protected staging area.
    StageOriginal {
        stream: StreamId,
        original: TimedOriginal,
        payload: Bytes,
    },
    /// Enumerate the keeper's copies whose chain names `member`, in ascending
    /// stream order after the exclusive `cursor`. It only observes state.
    List {
        cursor: StreamId,
        member: KeeperId,
        max: u32,
    },
    /// Drop a copy that `authority` shows this keeper no longer serves.
    Discard {
        stream: StreamId,
        authority: Authority,
    },
    /// Node-level envelope: independent single-stream requests from one client process,
    /// decided in arrival order in one keeper round with one sync. Never nested or empty.
    Envelope(Vec<Request>),
    /// Interim (deleted with the sweep in P6 and P9): create a replacement copy
    /// with an explicit ensemble.
    CreateCopy {
        stream: StreamId,
        ensemble: [KeeperId; 3],
    },
    /// Interim (P2 replaces it with the `Delete` link).
    Delete {
        stream: StreamId,
        ensemble: [KeeperId; 3],
    },
    /// Interim (deleted with the sweep in P6 and P9): install a one-keeper
    /// replacement at a synced epoch.
    Replace {
        stream: StreamId,
        epoch: Epoch,
        from: [KeeperId; 3],
        to: [KeeperId; 3],
    },
    /// Interim (P7 makes timed originals entries): admit a singleton at its
    /// original position with its original write quorum.
    AppendOriginal {
        stream: StreamId,
        evidence: Arc<TimedEvidence>,
        payload: Bytes,
        head: Lsn,
    },
    /// Interim (P7): stage one certified record while installing a successor's history.
    SyncOriginal {
        stream: StreamId,
        epoch: Epoch,
        floor: Lsn,
        evidence: Arc<TimedEvidence>,
        payload: Bytes,
        head: Lsn,
    },
    /// Interim (P7 serves it as `Path`): read retained evidence for a committed position.
    ProveOriginal {
        stream: StreamId,
        at: Lsn,
    },
    /// Interim (P5 serves history through `Chain`, `Leaves`, `Path` and
    /// `Consistency`): a `stream::authenticated::protocol::AuthRequest` body.
    Authenticated {
        stream: StreamId,
        request: Bytes,
    },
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
    pub chain_tail: LinkIndex,
    pub chain_head: LinkIndex,
    /// The newest certified head a writer piggybacked.
    pub certified: Option<Certificate>,
    /// Whether the keeper holds every leaf from 1 through `head`.
    pub ledger_complete: bool,
    /// Time since the promised proposer's last mutation.
    pub idle_ms: u64,
    /// Interim (P2 and P3 rank by links).
    pub runs: Vec<EpochRun>,
    /// Interim (P2 derives the ensemble from the chain).
    pub ensemble: [KeeperId; 3],
    /// Interim (P2 derives it from the chain).
    pub learner: bool,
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
    },
    Checked(StreamView),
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
    /// Matching streams with their ensembles. Fewer than `max` entries ends the listing.
    Listed {
        streams: Vec<(StreamId, [KeeperId; 3])>,
    },
    Discarded,
    Refused(Refusal),
    /// One reply per request of a `Request::Envelope`, in request order.
    Envelope(Vec<Reply>),
    /// Interim (P7).
    OriginalRecord {
        evidence: Arc<TimedEvidence>,
        payload: Bytes,
    },
    /// Interim (P7).
    OriginalEvidence(Arc<TimedEvidence>),
    /// Interim (P2).
    Deleted,
    /// Interim (P6 and P9).
    Replaced,
    /// Interim (P5): an `AuthReply` body answering `Request::Authenticated`.
    Authenticated(Bytes),
}

impl Reply {
    /// Interim (P2 replies with the round's shares): a `Sealed` reply without shares.
    pub fn sealed(view: StreamView) -> Self {
        Self::Sealed {
            view,
            shares: Vec::new(),
        }
    }

    /// Interim (P2): a `Synced` reply without shares or admission.
    pub fn synced(tail: Lsn) -> Self {
        Self::Synced {
            tail,
            shares: Vec::new(),
            admission: None,
        }
    }

    /// Interim (P2): an `Appended` reply without links, shares or admission.
    pub fn appended(tail: Lsn) -> Self {
        Self::Appended {
            tail,
            chain_tail: LinkIndex(0),
            shares: Vec::new(),
            admission: None,
        }
    }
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
    /// Interim (P2 refuses with `Stale` instead).
    WrongEnsemble {
        ensemble: [KeeperId; 3],
    },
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
