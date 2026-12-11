//! A segment's [`SegmentGenesis`] (its header and predecessor, signed by
//! the writer) and the [`SegmentRef`] the log API passes around.

use crate::feed_key::FeedKey;
use crate::basis::Predecessor;
use crate::codec::{Cursor, put_db, put_members, put_str};
use crate::identity::{DbRef, DomainId, KeeperId, KeyDigest, Member, NodeId};
use crate::segment::{LOG_FORMAT, Lsn, MEMBERS, SegmentHeader, SegmentId};

/// A segment's genesis. Created at the members before any head names the
/// segment; keepers check scope, shape, and predecessor evidence.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SegmentGenesis {
    pub format: u16,
    /// The database; its cell and pool are the segment's scope.
    pub db: DbRef,
    /// The storage domain of `db.pool` (R88). Keepers admit the genesis only
    /// from a creator whose certificate names this domain, so it is
    /// CA-attested; reads, fences, repair and drop are then admitted from any
    /// pool of the domain.
    pub domain: DomainId,
    pub feed_key: FeedKey,
    /// The only key whose `append` keepers admit.
    pub writer: KeyDigest,
    /// The writer's node, a redirect hint that decides nothing.
    pub writer_node: NodeId,
    /// The segment writer key: a fresh Ed25519 public key for this segment.
    /// Signs batch seals (`SignKind::Batch`) and checkpoint seals (`SignKind::Checkpoint`).
    pub segment_key: [u8; 32],
    /// Position of the segment's first record (`>= 1`).
    pub base: Lsn,
    pub predecessor: Predecessor,
    /// Exactly three, in three distinct zones. Fixed for the segment's life.
    pub members: Vec<Member>,
    /// `last_masking` of the history at `base - 1`.
    pub masking_base: Lsn,
    /// Makes the id unique when two sealers prepare the same continuation.
    /// On keeper admission the high 64 bits give the Unix issue time in ms.
    /// The low 64 bits are random, and the complete value is bound by the id.
    pub nonce: u128,
}

impl SegmentGenesis {
    /// Fixed-size header committing to every field including `predecessor.digest()`.
    pub fn header(&self) -> SegmentHeader {
        SegmentHeader {
            format: self.format,
            db: self.db.clone(),
            domain: self.domain.clone(),
            feed_key: self.feed_key.clone(),
            writer: self.writer,
            writer_node: self.writer_node,
            segment_key: self.segment_key,
            base: self.base,
            predecessor_digest: self.predecessor.digest(),
            members: self.members.clone(),
            masking_base: self.masking_base,
            nonce: self.nonce,
        }
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(256);
        out.extend_from_slice(&self.format.to_be_bytes());
        put_db(&mut out, &self.db);
        put_str(&mut out, self.domain.as_str());
        self.feed_key.put(&mut out);
        out.extend_from_slice(&self.writer);
        out.extend_from_slice(&self.writer_node.0.to_be_bytes());
        out.extend_from_slice(&self.segment_key);
        out.extend_from_slice(&self.base.0.to_be_bytes());
        self.predecessor.put(&mut out);
        put_members(&mut out, &self.members);
        out.extend_from_slice(&self.masking_base.0.to_be_bytes());
        out.extend_from_slice(&self.nonce.to_be_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = Cursor(bytes);
        let genesis = Self::read(&mut input)?;
        input.0.is_empty().then_some(genesis)
    }

    pub(crate) fn read(input: &mut Cursor<'_>) -> Option<Self> {
        let format = input.u16()?;
        if format != LOG_FORMAT {
            return None;
        }
        Some(Self {
            format,
            db: input.db()?,
            domain: input.domain()?,
            feed_key: FeedKey::read(input)?,
            writer: input.array()?,
            writer_node: NodeId(input.u128()?),
            segment_key: input.array()?,
            base: Lsn(input.u64()?),
            predecessor: Predecessor::read(input)?,
            members: input.members()?,
            masking_base: Lsn(input.u64()?),
            nonce: input.u128()?,
        })
    }

    /// The segment's id: equal to `self.header().id()`.
    pub fn id(&self) -> SegmentId {
        self.header().id()
    }

    /// Shape check: header well-formed and predecessor ends at `base - 1`.
    pub fn well_formed(&self) -> bool {
        let continues = match &self.predecessor {
            Predecessor::Empty => self.base == Lsn(1),
            Predecessor::Checkpoint(cp) => {
                cp.db.same_database(&self.db) && cp.through.0.checked_add(1) == Some(self.base.0)
            }
            Predecessor::Root { through, .. } => through.0.checked_add(1) == Some(self.base.0),
            Predecessor::Segment {
                base,
                end,
                members,
                seal,
                checkpoint,
                ..
            } => {
                checkpoint
                    .as_ref()
                    .is_none_or(|c| c.db.same_database(&self.db) && c.through <= *end)
                    && end.0.checked_add(1) == Some(self.base.0)
                    && base.0 >= 1
                    && base.0 - 1 <= end.0
                    && members.len() == MEMBERS
                    && match seal {
                        None => end.0 == base.0 - 1,
                        Some(seal) => seal.last == *end && end.0 >= base.0,
                    }
            }
        };
        self.header().well_formed() && continues
    }

    /// The highest position before this segment (`base - 1`).
    pub fn predecessor_end(&self) -> Lsn {
        Lsn(self.base.0 - 1)
    }

    pub fn is_member(&self, keeper: KeeperId) -> bool {
        self.members.iter().any(|m| m.keeper == keeper)
    }
}

/// A segment named by its genesis. The id is derived, never trusted.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SegmentRef {
    pub id: SegmentId,
    pub genesis: SegmentGenesis,
}

impl SegmentRef {
    pub fn new(genesis: SegmentGenesis) -> Self {
        Self {
            id: genesis.id(),
            genesis,
        }
    }

    pub fn consistent(&self) -> bool {
        self.id == self.genesis.id()
    }

    pub fn db(&self) -> &DbRef {
        &self.genesis.db
    }

    pub fn members(&self) -> &[Member] {
        &self.genesis.members
    }
}
