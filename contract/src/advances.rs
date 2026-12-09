//! Cursor and evidence for a keeper's pool change feed.

use std::{cmp::Reverse, collections::BTreeMap, sync::Arc};

use sha2::{Digest, Sha256};

use crate::feed_key::FeedKey;
use crate::genesis::SegmentGenesis;
use crate::identity::{DbRef, KeeperId, Scope};
use crate::segment::{BatchSeal, SegmentId, chain_base};

/// A lexicographic `[start, end)` interval. `None` is an unbounded end.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FeedKeyRange {
    pub start: FeedKey,
    pub end: Option<FeedKey>,
}

impl FeedKeyRange {
    pub fn valid(&self) -> bool {
        self.end.as_ref().is_none_or(|end| self.start < *end)
    }

    pub fn contains(&self, key: &FeedKey) -> bool {
        *key >= self.start && self.end.as_ref().is_none_or(|end| key < end)
    }

    /// Whether a cursor for `self` also covers `child`.
    pub fn covers(&self, child: &Self) -> bool {
        child.start >= self.start && self.end.as_ref().is_none_or(|end| {
            child.end.as_ref().is_some_and(|child_end| child_end <= end)
        })
    }
}

/// One leaf of a pool's feed-key shard tree.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AdvanceStream {
    pub scope: Scope,
    pub range: FeedKeyRange,
    pub birth: u64,
}

impl AdvanceStream {
    pub fn valid(&self) -> bool {
        !self.scope.pool.is_reserved() && self.birth != 0 && self.range.valid()
    }

    /// Rank up to three distinct owners from a snapshot of the pool's membership.
    /// Refresh the ranking on membership or shard changes and reuse it for polls.
    pub fn owners(&self, membership: &[KeeperId]) -> Vec<KeeperId> {
        const REPLICAS: usize = 3;
        let mut key = Vec::new();
        self.range.start.put(&mut key);
        key.push(u8::from(self.range.end.is_some()));
        if let Some(end) = &self.range.end {
            end.put(&mut key);
        }

        key.extend_from_slice(&self.birth.to_be_bytes());
        let mut prefix = Sha256::new();
        prefix.update(b"logkeeper/advance-owner/v2\0");
        prefix.update(key);
        let mut best = Vec::<([u8; 32], Reverse<KeeperId>)>::with_capacity(REPLICAS);
        for &keeper in membership {
            let mut hasher = prefix.clone();
            hasher.update(keeper.0.to_be_bytes());
            let ranked = (hasher.finalize().into(), Reverse(keeper));
            if let Err(position) = best.binary_search_by(|current| ranked.cmp(current))
                && position < REPLICAS
            {
                if best.len() == REPLICAS {
                    best.pop();
                }
                best.insert(position, ranked);
            }
        }
        best.into_iter().map(|(_, Reverse(keeper))| keeper).collect()
    }
}

/// Maximum entries returned by an advance page.
pub const MAX_ADVANCES: u32 = 128;

/// Longest an owner holds one advance-position read before it answers
/// [`HeldAdvance::Elapsed`]. A keeper refuses a longer hold as malformed. The
/// bound stays under the keeper wire's call and stream timeouts, so a held
/// read always ends with a keeper answer rather than a transport timeout.
pub const MAX_ADVANCE_HOLD_MS: u32 = 20_000;

/// A single keeper's observation of a held batch or an advancing commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealAdvance {
    pub sequence: u64,
    pub segment: SegmentId,
    pub db: DbRef,
    pub feed_key: FeedKey,
    pub seal: BatchSeal,
    /// Included even at the first occurrence of this segment on a resumed page.
    /// Entries share it in memory and on the wire.
    pub genesis: Arc<SegmentGenesis>,
}

impl SealAdvance {
    /// Check the segment id, signer, scope and span. Establishing authority for
    /// the database and checking continuity against a stored cut are caller duties.
    pub fn verifies(&self, keeper: KeeperId, scope: &Scope) -> bool {
        self.db == self.genesis.db
            && self.feed_key == self.genesis.feed_key
            && self.db.cell == scope.cell
            && self.db.pool == scope.pool
            && !scope.pool.is_reserved()
            && self.genesis.is_member(keeper)
            && self.genesis.well_formed()
            && self.genesis.id() == self.segment
            && self.seal.span_valid(self.genesis.base)
            && (self.seal.previous_last != self.genesis.predecessor_end()
                || self.seal.previous == chain_base(self.segment))
            && self.seal.verifies_batch(&self.genesis.header())
    }

    /// Check an already verified seal against an already verified cursor seal
    /// in this segment. A commit-only advance can re-sign the same batch.
    pub fn links_onto(&self, before: &Self) -> bool {
        self.segment == before.segment
            && self.db == before.db
            && (self.seal.links_onto(&before.seal)
                || (self.seal.reseals(&before.seal) && self.seal.commit > before.seal.commit))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourceIncarnation {
    pub keeper: KeeperId,
    pub incarnation: u128,
}

impl SourceIncarnation {
    pub fn generation(self) -> u128 { self.incarnation }
}

/// An exclusive position in an issuing owner's stream generation.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct OwnerCursor {
    pub stream: AdvanceStream,
    pub generation: u128,
    pub owner: KeeperId,
    pub seq: u64,
}

impl OwnerCursor {
    /// Whether `tail`, the issuing owner's tail of this cursor's stream,
    /// passes this exclusive position: a later sequence in the same
    /// generation, or another generation of the owner's journal.
    pub fn passed_by(&self, tail: &OwnerCursor) -> bool {
        tail.generation != self.generation || tail.seq > self.seq
    }
}

/// The answer of a held owner-addressed advance read
/// ([`crate::PoolFeed::await_advance`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeldAdvance {
    /// The owner's tail passed the cursor ([`OwnerCursor::passed_by`]), or
    /// the range closed: a closed range's tail is final, and its last page
    /// names its successors, so a read may find something new.
    Advanced { tail: OwnerCursor },
    /// The bound elapsed with the owner's tail still at the cursor.
    Elapsed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceAdvance {
    pub source: SourceIncarnation,
    pub src_seq: u64,
    pub accepted_at_us: i64,
    pub evidence: SealAdvance,
}

/// The last source sequence in a closed predecessor range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceMarker {
    pub predecessor: AdvanceStream,
    pub source: SourceIncarnation,
    pub sequence: u64,
    pub view: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerAdvance {
    pub seq: u64,
    pub advance: SourceAdvance,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerPage {
    pub entries: Vec<OwnerAdvance>,
    pub next: OwnerCursor,
    pub complete_through: Option<i64>,
    /// Present only on the predecessor's final page.
    pub successors: Vec<OwnerCursor>,
}

/// A scoped interval lookup in the keeper-owned directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdvanceRouting {
    pub view: u64,
    pub routes: Vec<OwnerRoute>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerRoute {
    pub stream: AdvanceStream,
    pub owners: Vec<KeeperId>,
    pub active: bool,
}

/// Sampled high and low water for one range at a ranked owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RangeTraffic {
    pub hot_key: Option<FeedKey>,
    pub cool: bool,
    pub reconsider_at_us: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnerReadError {
    Invalid,
    Busy,
    Unavailable,
    /// Local expiry evidence. The client must confirm it with every live owner.
    CursorExpired { floor: OwnerCursor },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerCheckpoint {
    pub position: OwnerCursor,
    /// Delta base in the same owner generation. None denotes a full vector.
    pub previous: Option<u64>,
    pub changes: BTreeMap<SourceIncarnation, u64>,
}

/// Exclusive offsets in one logical range, keyed by the original source generation.
pub type AdvanceVector = BTreeMap<SourceIncarnation, u64>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct AdvanceReplayPoint {
    pub source: SourceIncarnation,
    pub sequence: u64,
}

impl AdvanceReplayPoint {
    pub fn new(keeper: KeeperId, generation: u128, sequence: u64) -> Self {
        Self { source: SourceIncarnation { keeper, incarnation: generation }, sequence }
    }
}

/// A keeper-authenticated selection for a cold read of the writer's evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdvanceReplayChange {
    pub point: AdvanceReplayPoint,
    pub db: crate::identity::DbId,
    pub feed_key: FeedKey,
    pub segment: crate::segment::SegmentId,
    pub committed: crate::segment::Lsn,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdvanceReplayPage {
    pub changes: Vec<AdvanceReplayChange>,
    pub more: bool,
}
