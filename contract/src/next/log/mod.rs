//! The log contract of IDEAL draft 4 (`docs/endgame/SPEC-r4-authority.md`
//! §2 to §4, `docs/endgame/CONTRACT.md` revision 3).
//!
//! A database is a log: a chain of segments. Each segment has one writer key
//! and three fixed members, one per zone. One register per database,
//! `head/<pool>/<hh>/<db>`, decides who writes; its compare-and-set inside
//! [`LogApi::seal`] is the only authority act, and no clock takes part in it.
//!
//! - [`LogApi::append`]: the writer's one keeper round trip. A writer appends
//!   nothing to a segment until it has seen its own head CAS succeed.
//! - [`LogApi::query`]: a fresh read's one keeper round trip. `target` and
//!   `commit` are different things: a reader answers at `target` only once a
//!   single query from an all-unfenced quorum, received after the read
//!   began, shows `commit >= target` ([`Query::answerable`]).
//! - [`LogApi::fence`]: stop appends at a quorum and recover the end `E`,
//!   which holds every acknowledged append, re-replicated to a quorum. A
//!   fence that reaches only a minority refuses; it never truncates.
//! - [`LogApi::seal`]: fence and recover, prepare `next`, CAS the head.
//!
//! Positions are virtual and run on across segments: a successor's `base`
//! (its first position) is `E + 1`, a parked root's `through` is `E`.

use std::fmt;

use bytes::Bytes;
use sha2::{Digest, Sha256};

pub use super::{BoxFuture, CellId, KeyDigest, Lsn, NodeId, PoolId, Record};

mod keys;
mod reference;

pub use keys::{Signer, test_fence_signer, verify_signature};
pub use reference::{MemoryLog, MemoryLogWorld};

/// The format of segment geneses and head values this build writes and
/// reads (L8). A keeper refuses a format it does not know.
pub const LOG_FORMAT: u16 = 4;

/// A segment's member count: one keeper per zone.
pub const MEMBERS: usize = 3;

/// A quorum of a segment: any two of its three members.
pub const QUORUM: usize = 2;

/// A database's id: opaque, 128 bits, never reused.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DbId(pub u128);

/// Where a database's head lives: its cell, its pool, and its id. The pool
/// is the head's IAM prefix and the scope of every segment of the database.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DbRef {
    pub cell: CellId,
    pub pool: PoolId,
    pub db: DbId,
}

/// A keeper's id (the UUID of its certificate).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeeperId(pub u128);

/// One member of a segment, with the zone its certificate names and its
/// fence key: the Ed25519 public key it signs fence replies with
/// ([`SignedFenced`]). The genesis fixes all three, so a fence certificate
/// is checked against the genesis alone.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Member {
    pub keeper: KeeperId,
    pub zone: String,
    pub key: [u8; 32],
}

/// A segment's id: `SHA-256("logkeeper/segment/v8" ‖ canonical genesis)`,
/// first 16 bytes. It commits to every field of the genesis.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SegmentId(pub u128);

impl fmt::Display for SegmentId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:032x}", self.0)
    }
}

/// What a segment continues (SPEC r4 §2.1).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Predecessor {
    /// The first segment of a database woken from `Cold{empty}`.
    Empty,
    /// A parked root: `base = through + 1`. `digest` is SHA-256 of the root
    /// reference bytes, and `chain` the history's chain digest at `through`
    /// (the root's, from `Head::Cold.chain`), so the chain runs on through
    /// every wake.
    Root {
        digest: [u8; 32],
        through: Lsn,
        chain: Digest32,
    },
    /// A sealed segment with its recorded end: `base = end + 1`. Its members
    /// let a reader of the old segment find it. `chain` is the predecessor's
    /// chain digest at `end`, and `seal` the predecessor writer's signature
    /// of the batch that ends at `end` (`None` only for an empty
    /// predecessor, whose `end` is its `base − 1`): `E` is bound to what
    /// the old writer signed, so the new writer can check it (step 0).
    /// `fence` is the quorum's signed fence replies: `end` is their max
    /// `accepted` and `chain` its chain, so `E` is bound to what the
    /// keepers held (SPEC r4 §7.1 step 6).
    Segment {
        id: SegmentId,
        end: Lsn,
        members: Vec<Member>,
        chain: Digest32,
        seal: Option<BatchSeal>,
        fence: FenceCertificate,
    },
}

/// A segment's genesis (SPEC r4 §2.1). Created at the members before any
/// head names the segment; keepers check only scope and shape.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SegmentGenesis {
    pub format: u16,
    /// The database; its cell and pool are the segment's scope.
    pub db: DbRef,
    /// The only key whose `append` keepers admit.
    pub writer: KeyDigest,
    /// The writer's node, a redirect hint that decides nothing.
    pub writer_node: NodeId,
    /// The segment key: an Ed25519 public key the writer made for this
    /// segment. Every append batch carries a [`BatchSeal`] under it, so a
    /// keeper accepts a repaired record only if the writer signed it.
    pub segment_key: [u8; 32],
    /// The position of the segment's first record (`≥ 1`).
    pub base: Lsn,
    pub predecessor: Predecessor,
    /// Exactly three, in three distinct zones. Fixed for the segment's life.
    pub members: Vec<Member>,
    /// `last_masking` of the history at `base − 1`.
    pub masking_base: Lsn,
    /// Makes the id unique when two sealers prepare the same continuation.
    pub nonce: u128,
}

const SEGMENT_TAG: &[u8] = b"logkeeper/segment/v8\0";

fn put_str(out: &mut Vec<u8>, value: &str) {
    let len = u8::try_from(value.len()).unwrap_or(u8::MAX);
    out.push(len);
    out.extend_from_slice(&value.as_bytes()[..usize::from(len)]);
}

fn put_members(out: &mut Vec<u8>, members: &[Member]) {
    out.push(u8::try_from(members.len()).unwrap_or(u8::MAX));
    for member in members.iter().take(usize::from(u8::MAX)) {
        out.extend_from_slice(&member.keeper.0.to_be_bytes());
        put_str(out, &member.zone);
        out.extend_from_slice(&member.key);
    }
}

/// Big-endian reader over canonical bytes.
pub(crate) struct Cursor<'a>(pub(crate) &'a [u8]);

impl<'a> Cursor<'a> {
    pub(crate) fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    pub(crate) fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    pub(crate) fn u8(&mut self) -> Option<u8> {
        Some(self.array::<1>()?[0])
    }
    pub(crate) fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.array()?))
    }
    pub(crate) fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.array()?))
    }
    pub(crate) fn u64(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.array()?))
    }
    pub(crate) fn u128(&mut self) -> Option<u128> {
        Some(u128::from_be_bytes(self.array()?))
    }
    pub(crate) fn string(&mut self) -> Option<String> {
        let len = usize::from(self.u8()?);
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }
    pub(crate) fn members(&mut self) -> Option<Vec<Member>> {
        let count = usize::from(self.u8()?);
        (0..count)
            .map(|_| {
                Some(Member {
                    keeper: KeeperId(self.u128()?),
                    zone: self.string()?,
                    key: self.array()?,
                })
            })
            .collect()
    }
    pub(crate) fn db(&mut self) -> Option<DbRef> {
        Some(DbRef {
            cell: CellId::new(self.string()?)?,
            pool: PoolId::new(self.string()?)?,
            db: DbId(self.u128()?),
        })
    }
}

/// Canonical bytes of a database reference: cell, pool (u8 length, UTF-8),
/// db u128.
pub fn put_db(out: &mut Vec<u8>, db: &DbRef) {
    put_str(out, db.cell.as_str());
    put_str(out, db.pool.as_str());
    out.extend_from_slice(&db.db.0.to_be_bytes());
}

impl SegmentGenesis {
    /// Canonical bytes (big-endian): format u16, db, writer 32 bytes,
    /// writer node u128, segment key 32 bytes, base u64, predecessor (u8 0
    /// Empty | 1 digest 32 bytes, through u64, chain 32 bytes | 2 id u128,
    /// end u64, members,
    /// chain 32 bytes, seal u8 0 | 1 and its 112 bytes, fence certificate),
    /// members (u8 count; keeper u128, zone u8 length and UTF-8, key 32
    /// bytes), masking base u64, nonce u128.
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(256);
        out.extend_from_slice(&self.format.to_be_bytes());
        put_db(&mut out, &self.db);
        out.extend_from_slice(&self.writer);
        out.extend_from_slice(&self.writer_node.0.to_be_bytes());
        out.extend_from_slice(&self.segment_key);
        out.extend_from_slice(&self.base.0.to_be_bytes());
        match &self.predecessor {
            Predecessor::Empty => out.push(0),
            Predecessor::Root {
                digest,
                through,
                chain,
            } => {
                out.push(1);
                out.extend_from_slice(digest);
                out.extend_from_slice(&through.0.to_be_bytes());
                out.extend_from_slice(chain);
            }
            Predecessor::Segment {
                id,
                end,
                members,
                chain,
                seal,
                fence,
            } => {
                out.push(2);
                out.extend_from_slice(&id.0.to_be_bytes());
                out.extend_from_slice(&end.0.to_be_bytes());
                put_members(&mut out, members);
                out.extend_from_slice(chain);
                match seal {
                    None => out.push(0),
                    Some(seal) => {
                        out.push(1);
                        seal.put(&mut out);
                    }
                }
                fence.put(&mut out);
            }
        }
        put_members(&mut out, &self.members);
        out.extend_from_slice(&self.masking_base.0.to_be_bytes());
        out.extend_from_slice(&self.nonce.to_be_bytes());
        out
    }

    /// Decodes exactly the canonical bytes.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = Cursor(bytes);
        let genesis = Self::read(&mut input)?;
        input.0.is_empty().then_some(genesis)
    }

    pub(crate) fn read(input: &mut Cursor<'_>) -> Option<Self> {
        Some(Self {
            format: input.u16()?,
            db: input.db()?,
            writer: input.array()?,
            writer_node: NodeId(input.u128()?),
            segment_key: input.array()?,
            base: Lsn(input.u64()?),
            predecessor: match input.u8()? {
                0 => Predecessor::Empty,
                1 => Predecessor::Root {
                    digest: input.array()?,
                    through: Lsn(input.u64()?),
                    chain: input.array()?,
                },
                2 => Predecessor::Segment {
                    id: SegmentId(input.u128()?),
                    end: Lsn(input.u64()?),
                    members: input.members()?,
                    chain: input.array()?,
                    seal: match input.u8()? {
                        0 => None,
                        1 => Some(BatchSeal::read(input)?),
                        _ => return None,
                    },
                    fence: FenceCertificate::read(input)?,
                },
                _ => return None,
            },
            members: input.members()?,
            masking_base: Lsn(input.u64()?),
            nonce: input.u128()?,
        })
    }

    /// The segment's id.
    pub fn id(&self) -> SegmentId {
        let mut hasher = Sha256::new();
        hasher.update(SEGMENT_TAG);
        hasher.update(self.bytes());
        let digest = hasher.finalize();
        let mut id = [0; 16];
        id.copy_from_slice(&digest[..16]);
        SegmentId(u128::from_be_bytes(id))
    }

    /// The shape keepers check (SPEC r4 §2.1, Q6(d)): a known format,
    /// `base ≥ 1`, exactly three members in three distinct, named zones,
    /// distinct keepers, and a predecessor that ends at `base − 1`.
    pub fn well_formed(&self) -> bool {
        let zones_distinct = self.members.len() == MEMBERS
            && self
                .members
                .iter()
                .all(|m| !m.zone.is_empty() && m.zone.len() <= 255)
            && (0..MEMBERS).all(|i| {
                (i + 1..MEMBERS).all(|j| {
                    self.members[i].zone != self.members[j].zone
                        && self.members[i].keeper != self.members[j].keeper
                })
            });
        let continues = match &self.predecessor {
            Predecessor::Empty => self.base == Lsn(1),
            Predecessor::Root { through, .. } => through.0.checked_add(1) == Some(self.base.0),
            Predecessor::Segment {
                end, members, seal, ..
            } => {
                end.0.checked_add(1) == Some(self.base.0)
                    && members.len() == MEMBERS
                    && seal.is_none_or(|seal| seal.last == *end)
            }
        };
        self.format == LOG_FORMAT
            && self.base.0 >= 1
            && self.base.0 < u64::MAX
            && zones_distinct
            && continues
            && self.masking_base.0 < self.base.0
    }

    /// The highest position a fence can find on an empty segment.
    pub fn floor(&self) -> Lsn {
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

    /// `id` is the digest of `genesis`.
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

/// A SHA-256 digest.
pub type Digest32 = [u8; 32];

/// An Ed25519 signature.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Signature(pub [u8; 64]);

impl fmt::Debug for Signature {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Signature(")?;
        for byte in &self.0[..8] {
            write!(formatter, "{byte:02x}")?;
        }
        write!(formatter, "..)")
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for Signature {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(&self.0)
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for Signature {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let bytes: Vec<u8> = serde::Deserialize::deserialize(deserializer)?;
        let array: [u8; 64] = bytes
            .try_into()
            .map_err(|_| serde::de::Error::custom("a signature is 64 bytes"))?;
        Ok(Self(array))
    }
}

const RECORD_TAG: &[u8] = b"logkeeper/record/v1\0";
const CHAIN_TAG: &[u8] = b"logkeeper/chain/v1\0";
const BATCH_TAG: &[u8] = b"logkeeper/batch/v1\0";

/// A record's leaf digest: `SHA-256("logkeeper/record/v1\0" ‖ masking u8 ‖
/// bytes)`. The masking bit is bound into it (CONTRACT §5a); it is the same
/// digest as the history proofs' `attest::record_digest`.
pub fn leaf_digest(record: &Record) -> Digest32 {
    let mut hasher = Sha256::new();
    hasher.update(RECORD_TAG);
    hasher.update([u8::from(record.masking)]);
    hasher.update(&record.bytes);
    hasher.finalize().into()
}

/// A segment's chain digest at `base − 1`: `SHA-256("logkeeper/chain/v1\0"
/// ‖ segment id)`.
pub fn chain_base(segment: SegmentId) -> Digest32 {
    let mut hasher = Sha256::new();
    hasher.update(CHAIN_TAG);
    hasher.update(segment.0.to_be_bytes());
    hasher.finalize().into()
}

/// The chain digest of the empty history (`Head::Cold.chain` after
/// `create`, `through = 0`). No chain step yields it.
pub const EMPTY_CHAIN: Digest32 = [0; 32];

/// The chain digest after `records`, laid in order after `start`.
pub fn chain_fold<'a>(start: Digest32, records: impl IntoIterator<Item = &'a Record>) -> Digest32 {
    records
        .into_iter()
        .fold(start, |chain, record| chain_step(&chain, record))
}

/// The chain digest at `p` from the one at `p − 1` and the record at `p`:
/// `SHA-256(chain(p − 1) ‖ leaf_digest(record))`.
pub fn chain_step(previous: &Digest32, record: &Record) -> Digest32 {
    let mut hasher = Sha256::new();
    hasher.update(previous);
    hasher.update(leaf_digest(record));
    hasher.finalize().into()
}

/// The writer's signature over one append batch (step 0 of phase 2): the
/// batch's last position, the segment's chain digest there, and the
/// writer's commit index, under the genesis's `segment_key`. Keepers verify
/// it on `append` and again on `repair`, so tail re-replication can copy
/// only records the segment's writer wrote; readers and replay can check it
/// too. A beacon carries one for the writer's last position with a newer
/// `commit`.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BatchSeal {
    pub last: Lsn,
    pub chain: Digest32,
    pub commit: Lsn,
    pub signature: Signature,
}

/// The size of a [`BatchSeal`]'s canonical bytes.
pub const BATCH_SEAL_BYTES: usize = 8 + 32 + 8 + 64;

impl BatchSeal {
    /// The signed message: `"logkeeper/batch/v1\0" ‖ segment u128 ‖ last
    /// u64 ‖ chain 32 bytes ‖ commit u64`.
    pub fn message(segment: SegmentId, last: Lsn, chain: &Digest32, commit: Lsn) -> Vec<u8> {
        let mut out = BATCH_TAG.to_vec();
        out.extend_from_slice(&segment.0.to_be_bytes());
        out.extend_from_slice(&last.0.to_be_bytes());
        out.extend_from_slice(chain);
        out.extend_from_slice(&commit.0.to_be_bytes());
        out
    }

    /// Canonical bytes: last u64, chain 32 bytes, commit u64, signature 64
    /// bytes.
    pub fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.last.0.to_be_bytes());
        out.extend_from_slice(&self.chain);
        out.extend_from_slice(&self.commit.0.to_be_bytes());
        out.extend_from_slice(&self.signature.0);
    }

    pub(crate) fn read(input: &mut Cursor<'_>) -> Option<Self> {
        Some(Self {
            last: Lsn(input.u64()?),
            chain: input.array()?,
            commit: Lsn(input.u64()?),
            signature: Signature(input.array()?),
        })
    }

    /// Decodes exactly [`BatchSeal::put`]'s bytes.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = Cursor(bytes);
        let seal = Self::read(&mut input)?;
        input.0.is_empty().then_some(seal)
    }
}

const FENCED_TAG: &[u8] = b"logkeeper/fenced/v1\0";

/// One keeper's signed fence reply: it is fenced for `segment`, and holds
/// `(base .. accepted]` with chain digest `chain` at `accepted`. Signed
/// under the member's fence key (`Member.key`).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SignedFenced {
    pub keeper: KeeperId,
    pub accepted: Lsn,
    pub chain: Digest32,
    pub signature: Signature,
}

impl SignedFenced {
    /// The signed message: `"logkeeper/fenced/v1\0" ‖ segment u128 ‖
    /// keeper u128 ‖ accepted u64 ‖ chain 32 bytes`.
    pub fn message(segment: SegmentId, keeper: KeeperId, accepted: Lsn, chain: &Digest32) -> Vec<u8> {
        let mut out = FENCED_TAG.to_vec();
        out.extend_from_slice(&segment.0.to_be_bytes());
        out.extend_from_slice(&keeper.0.to_be_bytes());
        out.extend_from_slice(&accepted.0.to_be_bytes());
        out.extend_from_slice(chain);
        out
    }

    /// `keeper`'s signed reply.
    pub fn sign(
        signer: &Signer,
        segment: SegmentId,
        keeper: KeeperId,
        accepted: Lsn,
        chain: Digest32,
    ) -> Self {
        Self {
            keeper,
            accepted,
            chain,
            signature: Signature(signer.sign(&Self::message(segment, keeper, accepted, &chain))),
        }
    }
}

/// The fence replies a seal's fence collected (SPEC r4 §7.1 step 6): `E`
/// is their max `accepted`, with its chain. A quorum of them binds `E` to
/// what the keepers held, so a fencer cannot record an `E` below an
/// acknowledged record.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct FenceCertificate {
    pub replies: Vec<SignedFenced>,
}

impl FenceCertificate {
    /// Canonical bytes: u8 count, then per reply keeper u128, accepted u64,
    /// chain 32 bytes, signature 64 bytes.
    pub fn put(&self, out: &mut Vec<u8>) {
        out.push(u8::try_from(self.replies.len()).unwrap_or(u8::MAX));
        for reply in self.replies.iter().take(usize::from(u8::MAX)) {
            out.extend_from_slice(&reply.keeper.0.to_be_bytes());
            out.extend_from_slice(&reply.accepted.0.to_be_bytes());
            out.extend_from_slice(&reply.chain);
            out.extend_from_slice(&reply.signature.0);
        }
    }

    /// Decodes one certificate from the front of `bytes` ([`Self::put`]'s
    /// bytes) and returns it with the rest.
    pub fn decode_prefix(bytes: &[u8]) -> Option<(Self, &[u8])> {
        let mut input = Cursor(bytes);
        let certificate = Self::read(&mut input)?;
        Some((certificate, input.0))
    }

    pub(crate) fn read(input: &mut Cursor<'_>) -> Option<Self> {
        let count = usize::from(input.u8()?);
        let replies = (0..count)
            .map(|_| {
                Some(SignedFenced {
                    keeper: KeeperId(input.u128()?),
                    accepted: Lsn(input.u64()?),
                    chain: input.array()?,
                    signature: Signature(input.array()?),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self { replies })
    }

    /// Checks every reply against `segment`'s genesis: each from a distinct
    /// member, signed under its key, its chain the segment's base chain
    /// when it holds nothing. Returns the max `accepted` and its chain
    /// (the floor and base chain when there is no reply), and whether the
    /// replies form a quorum. `InvalidFence` if any check fails or two
    /// replies at the max disagree on the chain.
    pub fn check(&self, segment: &SegmentRef) -> LogResult<(Lsn, Digest32, bool)> {
        let genesis = &segment.genesis;
        let base_chain = chain_base(segment.id);
        let mut seen = std::collections::BTreeSet::new();
        let mut end = (genesis.floor(), base_chain);
        for reply in &self.replies {
            let member = genesis
                .members
                .iter()
                .find(|m| m.keeper == reply.keeper)
                .ok_or(LogError::InvalidFence)?;
            let message = SignedFenced::message(segment.id, reply.keeper, reply.accepted, &reply.chain);
            if !seen.insert(reply.keeper)
                || reply.accepted < genesis.floor()
                || (reply.accepted == genesis.floor() && reply.chain != base_chain)
                || !verify_signature(&member.key, &message, &reply.signature.0)
            {
                return Err(LogError::InvalidFence);
            }
            if reply.accepted > end.0 {
                end = (reply.accepted, reply.chain);
            }
        }
        if self
            .replies
            .iter()
            .any(|r| r.accepted == end.0 && r.chain != end.1)
        {
            return Err(LogError::InvalidFence);
        }
        Ok((end.0, end.1, seen.len() >= QUORUM))
    }

    /// Whether this certificate admits recording `end` with `chain` for
    /// `segment`: a quorum whose max `accepted` is `end` with chain
    /// `chain`; or, for a declared loss (`lost`), valid replies from fewer
    /// than a quorum, with `end = base − 1` and the base chain.
    pub fn admits(&self, segment: &SegmentRef, end: Lsn, chain: &Digest32, lost: bool) -> LogResult<()> {
        let (max, at, quorum) = self.check(segment)?;
        let ok = if lost {
            // A loss is declared only when no quorum answered: a quorum
            // certificate always binds `E` to its max.
            !quorum && end == segment.genesis.floor() && *chain == chain_base(segment.id)
        } else {
            quorum && end == max && *chain == at
        };
        if ok { Ok(()) } else { Err(LogError::InvalidFence) }
    }

    /// The recovered end and its chain, unchecked: the max `accepted`.
    pub fn end(&self) -> Option<(Lsn, Digest32)> {
        self.replies
            .iter()
            .max_by_key(|r| r.accepted)
            .map(|r| (r.accepted, r.chain))
    }
}

/// The segment a park or an end sealed, with the fence certificate of that
/// seal: carried by `Head::Cold`, `Head::End` and `adopt`, so a reader of
/// the head alone can check the recorded end.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SealedEnd {
    pub genesis: SegmentGenesis,
    pub certificate: FenceCertificate,
}

impl SealedEnd {
    /// Whether a head may record `end` with `chain` on this sealed segment
    /// ([`FenceCertificate::admits`]); `lost` for a declared loss.
    pub fn admits(&self, end: Lsn, chain: &Digest32, lost: bool) -> LogResult<()> {
        self.certificate
            .admits(&SegmentRef::new(self.genesis.clone()), end, chain, lost)
    }

    /// Whether a head value read back (`Cold`, `End`, or `adopt`'s input)
    /// may record `end` with `chain`: a quorum certificate of exactly that
    /// end, or a declared loss's (nothing recovered: `end = base − 1`).
    pub fn admits_recorded(&self, end: Lsn, chain: &Digest32) -> LogResult<()> {
        self.admits(end, chain, false)
            .or_else(|_| self.admits(end, chain, true))
    }
}

/// SHA-256 of a root reference's bytes (`Predecessor::Root.digest`).
pub fn root_digest(root: &[u8]) -> [u8; 32] {
    Sha256::digest(root).into()
}

/// The value of a database's head register (SPEC r4 §3.1).
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Head {
    /// Awake: one segment, one writer. The head carries the segment's
    /// genesis, so a failover reads its base, members, predecessor and
    /// `masking_base` with one GET; `segment == genesis.id()` and
    /// `writer == genesis.writer`.
    Hot {
        segment: SegmentId,
        writer: KeyDigest,
        genesis: SegmentGenesis,
    },
    /// Parked: no keeper holds anything for the database. `root` is the
    /// opaque root reference (RTDB's `RootRef` or `ForkRoot`, which carries
    /// a fork's `ForkBasis` and its cap); the image is exact at `through`,
    /// and `last_masking` is the history's at `through` (Q17).
    ///
    /// `chain` is the history's chain digest at `through`: the trust anchor
    /// of history proofs below the root (CONTRACT §8). A park from `Hot`
    /// checks it against the recovered chain at `E`.
    ///
    /// `sealed` is the segment a park from `Hot` sealed, with its fence
    /// certificate: `through` is the certificate's `E` and `chain` its
    /// chain. `None` after `create`, a cold re-root (no fence) or an
    /// `adopt` without one (a fork).
    Cold {
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        sealed: Option<SealedEnd>,
        last_masking: Lsn,
    },
    /// Terminal. `end` is the recorded end of the history. `root`, when
    /// present, is the image exact at `end`: a pool move's successor pool
    /// rebuilds its head `Cold{root, through: end}` from this value alone
    /// (Q10). `successor` names the database that continues the history (a
    /// pool move or a declared loss); `lost` marks a declared loss (a CAS
    /// without a quorum fence).
    ///
    /// `last_masking` is the history's at `end` (the recovered segment's,
    /// or the parked root's), so a pool move's successor `adopt`s it and
    /// the exact-cut fast path survives the move.
    ///
    /// `chain` is the history's chain digest at `end` (the recovered
    /// segment's, the parked root's, or the segment's base chain on a
    /// declared loss). History proofs anchor on it only when `root` is
    /// present.
    ///
    /// `sealed` is the segment the seal fenced, with its certificate (a
    /// minority one for a declared loss), or the parked root's.
    End {
        end: Lsn,
        root: Option<Bytes>,
        chain: Digest32,
        sealed: Option<SealedEnd>,
        successor: Option<(PoolId, DbId)>,
        lost: bool,
        last_masking: Lsn,
    },
}

impl Head {
    /// The hot value for a segment.
    pub fn hot(genesis: SegmentGenesis) -> Self {
        Head::Hot {
            segment: genesis.id(),
            writer: genesis.writer,
            genesis,
        }
    }

    /// The hot segment, if any.
    pub fn segment(&self) -> Option<SegmentRef> {
        match self {
            Head::Hot { genesis, .. } => Some(SegmentRef::new(genesis.clone())),
            _ => None,
        }
    }

    /// The position the history has reached as far as this value records:
    /// `through` when cold, `end` when ended, the segment's `base − 1` when
    /// hot.
    pub fn recorded(&self) -> Lsn {
        match self {
            Head::Hot { genesis, .. } => genesis.floor(),
            Head::Cold { through, .. } => *through,
            Head::End { end, .. } => *end,
        }
    }
}

/// A head register version: strictly increasing per database, starting at
/// 1 for the value `create` writes. Opaque to callers except for equality.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HeadVersion(pub u64);

/// The bytes of a head register object (`head/<pool>/<hh>/<db>`): every
/// value carries its format, its database, its version and the nonce of the
/// seal that wrote it, so an ambiguous put is settled by re-reading (the
/// sealer's own nonce there means it won).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HeadRecord {
    pub db: DbRef,
    pub version: HeadVersion,
    pub nonce: u128,
    pub head: Head,
}

const HEAD_TAG: &[u8] = b"logkeeper/head/v4\0";

fn put_sealed(out: &mut Vec<u8>, sealed: &Option<SealedEnd>) {
    match sealed {
        None => out.push(0),
        Some(sealed) => {
            out.push(1);
            put_bytes(out, &sealed.genesis.bytes());
            sealed.certificate.put(out);
        }
    }
}

fn read_sealed(input: &mut Cursor<'_>) -> Option<Option<SealedEnd>> {
    match input.u8()? {
        0 => Some(None),
        1 => {
            let len = input.u32()? as usize;
            Some(Some(SealedEnd {
                genesis: SegmentGenesis::decode(input.take(len)?)?,
                certificate: FenceCertificate::read(input)?,
            }))
        }
        _ => None,
    }
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_be_bytes());
    out.extend_from_slice(bytes);
}

impl HeadRecord {
    /// Tag, format u16, db, version u64, nonce u128, then the value: u8 1
    /// Hot (genesis u32-length-prefixed, writer 32 bytes), 2 Cold (root
    /// u32-length-prefixed, through u64, chain 32 bytes, sealed, last
    /// masking u64), 3 End (end u64, root u8 0 | 1 u32-length-prefixed,
    /// chain 32 bytes, sealed, successor u8 0 | 1 pool and db u128, lost u8,
    /// last masking u64). `sealed` is u8 0, or 1, the genesis
    /// u32-length-prefixed and the fence certificate.
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = HEAD_TAG.to_vec();
        out.extend_from_slice(&LOG_FORMAT.to_be_bytes());
        put_db(&mut out, &self.db);
        out.extend_from_slice(&self.version.0.to_be_bytes());
        out.extend_from_slice(&self.nonce.to_be_bytes());
        match &self.head {
            Head::Hot {
                writer, genesis, ..
            } => {
                out.push(1);
                put_bytes(&mut out, &genesis.bytes());
                out.extend_from_slice(writer);
            }
            Head::Cold {
                root,
                through,
                chain,
                sealed,
                last_masking,
            } => {
                out.push(2);
                put_bytes(&mut out, root);
                out.extend_from_slice(&through.0.to_be_bytes());
                out.extend_from_slice(chain);
                put_sealed(&mut out, sealed);
                out.extend_from_slice(&last_masking.0.to_be_bytes());
            }
            Head::End {
                end,
                root,
                chain,
                sealed,
                successor,
                lost,
                last_masking,
            } => {
                out.push(3);
                out.extend_from_slice(&end.0.to_be_bytes());
                match root {
                    None => out.push(0),
                    Some(root) => {
                        out.push(1);
                        put_bytes(&mut out, root);
                    }
                }
                out.extend_from_slice(chain);
                put_sealed(&mut out, sealed);
                match successor {
                    None => out.push(0),
                    Some((pool, db)) => {
                        out.push(1);
                        put_str(&mut out, pool.as_str());
                        out.extend_from_slice(&db.0.to_be_bytes());
                    }
                }
                out.push(u8::from(*lost));
                out.extend_from_slice(&last_masking.0.to_be_bytes());
            }
        }
        out
    }

    /// Decodes exactly the canonical bytes. A format this build does not
    /// know decodes to `None` (L8: refuse it).
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = Cursor(bytes.strip_prefix(HEAD_TAG)?);
        if input.u16()? != LOG_FORMAT {
            return None;
        }
        let db = input.db()?;
        let version = HeadVersion(input.u64()?);
        let nonce = input.u128()?;
        let head = match input.u8()? {
            1 => {
                let len = input.u32()? as usize;
                let genesis = SegmentGenesis::decode(input.take(len)?)?;
                let writer: KeyDigest = input.array()?;
                if writer != genesis.writer {
                    return None;
                }
                Head::hot(genesis)
            }
            2 => {
                let len = input.u32()? as usize;
                Head::Cold {
                    root: Bytes::copy_from_slice(input.take(len)?),
                    through: Lsn(input.u64()?),
                    chain: input.array()?,
                    sealed: read_sealed(&mut input)?,
                    last_masking: Lsn(input.u64()?),
                }
            }
            3 => Head::End {
                end: Lsn(input.u64()?),
                root: match input.u8()? {
                    0 => None,
                    1 => {
                        let len = input.u32()? as usize;
                        Some(Bytes::copy_from_slice(input.take(len)?))
                    }
                    _ => return None,
                },
                chain: input.array()?,
                sealed: read_sealed(&mut input)?,
                successor: match input.u8()? {
                    0 => None,
                    1 => Some((PoolId::new(input.string()?)?, DbId(input.u128()?))),
                    _ => return None,
                },
                lost: match input.u8()? {
                    0 => false,
                    1 => true,
                    _ => return None,
                },
                last_masking: Lsn(input.u64()?),
            },
            _ => return None,
        };
        input.0.is_empty().then_some(Self {
            db,
            version,
            nonce,
            head,
        })
    }
}

/// A value with the register version it was read or written at.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Versioned<T> {
    pub value: T,
    pub version: HeadVersion,
}

/// What a seal installs.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Next {
    /// A new segment with `base = E + 1`. `writer` must be the sealer's own
    /// key: the writer of a successor is the process that saw the CAS
    /// succeed (the writer rule). A planned move has the old writer fence
    /// its segment, after which the new writer seals at once (a fence of a
    /// fenced segment is admitted for anyone in scope).
    Hot { writer: KeyDigest },
    /// Park, or re-root a cold database (S6, split):
    /// - from `Hot`: `through` must equal the recovered end `E` exactly
    ///   (otherwise `TailBeyondRoot{end}` or `RootBeyondTail{end}`);
    /// - from `Cold{R}`: `through > R.through` (otherwise
    ///   `StaleRoot{through: R.through}`). A catalog-only root folds `n ≥ 1`
    ///   records that no segment holds (`n = 1` for a cold `Restored`), so
    ///   `through = R.through + n`; the exact `n` is the caller's (storage's)
    ///   invariant, because the root bytes are opaque here.
    ///
    /// `last_masking` is the history's at `through`; the register keeps the
    /// larger of it and what recovery found (Q17).
    ///
    /// `chain` is the history's chain digest at `through`. From `Hot` it
    /// must equal the recovered chain at `E` (`ChainMismatch{chain}`
    /// otherwise, carrying the recovered one); from `Cold` the root bytes
    /// are opaque, so it is the caller's to state.
    Cold {
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        last_masking: Lsn,
    },
    /// Terminal, with `end = E`. `root`, when given, must be the image
    /// exact at `E` (a pool move flushes first, as a park does); from
    /// `Cold{R}` an absent root records `R`.
    ///
    /// `lost: true` is a declared loss and needs `evidence`; `lost: false`
    /// takes none. The seal still tries the quorum fence first; only when
    /// that reaches a minority, and the evidence names at least
    /// `MEMBERS − QUORUM + 1` distinct members of the segment, does it
    /// record `end = base − 1` and CAS without one (the one exception to
    /// S2). Every other seal from Hot fences a quorum or refuses.
    End {
        root: Option<Bytes>,
        successor: Option<(PoolId, DbId)>,
        lost: bool,
        evidence: Option<LossEvidence>,
    },
}

/// Termination evidence for a declared loss: the keepers the operator
/// declares destroyed, and its own record of why (a ticket, an
/// attestation: opaque here). Its precondition, outside Logkeeper, is that
/// the named keepers are terminated and will never answer again.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LossEvidence {
    pub keepers: Vec<KeeperId>,
    pub statement: Bytes,
}

impl LossEvidence {
    /// Whether the evidence covers enough of `members` that no quorum of
    /// them can still answer.
    pub fn covers(&self, members: &[Member]) -> bool {
        let named: std::collections::BTreeSet<KeeperId> = self
            .keepers
            .iter()
            .copied()
            .filter(|k| members.iter().any(|m| m.keeper == *k))
            .collect();
        named.len() > MEMBERS - QUORUM
    }
}

/// One fresh-read query of a segment (SPEC r4 §2.5), combined over one
/// quorum of responders that all answered after the query was sent.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Query {
    /// True if any responder of the quorum used is fenced. A quorum whose
    /// members are all unfenced is preferred when one answered (Q1(b)).
    pub fenced: bool,
    /// Max `accepted` over the quorum: an upper bound of what was
    /// acknowledged before the query. Never the commit.
    pub target: Lsn,
    /// A lower bound of what is durable: the min `accepted` over the
    /// quorum, or the max piggybacked commit index, whichever is higher.
    pub commit: Lsn,
    /// Max over the quorum of the last masking position at or below
    /// `target` (or the genesis's `masking_base`).
    pub last_masking: Lsn,
}

/// What a fresh reader does with one [`Query`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Answer {
    /// Answer at this cut, applying only records at or below it.
    Serve { cut: Lsn },
    /// Apply records up to `target` first, then answer at `target`.
    Apply { target: Lsn },
    /// `target` is not known committed: query again (a beacon or the next
    /// append will move `commit`).
    Requery,
    /// A fenced responder: re-read the head (no cache) and start again.
    Reread,
}

impl Query {
    /// `target` is committed and the quorum was unfenced: the one query
    /// a reader may answer on (Q1(b), tightened).
    pub fn committed(&self) -> bool {
        !self.fenced && self.commit >= self.target
    }

    /// The fresh-read decision for a reader whose local state has applied
    /// every record up to `applied` (SPEC r4 §4.1).
    pub fn answerable(&self, applied: Lsn) -> Answer {
        if self.fenced {
            Answer::Reread
        } else if self.commit < self.target {
            Answer::Requery
        } else if applied < self.target {
            Answer::Apply {
                target: self.target,
            }
        } else {
            Answer::Serve { cut: self.target }
        }
    }
}

/// A page of committed records of one segment.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    /// Records in position order, starting at the requested `from`.
    pub records: Vec<(Lsn, Record)>,
    /// The highest position known committed in the segment when the page
    /// was read: the recorded end for a sealed segment. The page never
    /// holds a record above it.
    pub committed: Lsn,
    /// The segment is sealed and `committed` is its recorded end: nothing
    /// will follow in this segment.
    pub sealed: bool,
}

/// Keeper-witnessed wall time of one append: each acking keeper's local
/// clock (µs since the Unix epoch) when it acknowledged. Witness only: no
/// keeper refuses, reorders or delays an append on it, and it plays no
/// part in safety. A writer that wants it in its history records the
/// interval in a later batch's bytes.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct TimeWitness {
    /// Min and max of `acks`' times.
    pub lo: i64,
    pub hi: i64,
    /// The quorum that acknowledged, with each keeper's time.
    pub acks: Vec<(KeeperId, i64)>,
}

impl TimeWitness {
    /// The witness of `acks` (`lo = hi = 0` when there are none).
    pub fn of(acks: Vec<(KeeperId, i64)>) -> Self {
        let lo = acks.iter().map(|(_, t)| *t).min().unwrap_or(0);
        let hi = acks.iter().map(|(_, t)| *t).max().unwrap_or(0);
        Self { lo, hi, acks }
    }
}

/// A committed append: its last position and the keeper-witnessed time.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Appended {
    pub end: Lsn,
    pub witnessed: TimeWitness,
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LogError {
    /// The segment is fenced (at some member, for an append: the writer
    /// self-seals). Definite for the refused batch only if no member
    /// accepted it; an append may report `Unavailable` instead.
    Fenced,
    /// The caller's key is not the segment's writer, or `Next::Hot` names
    /// another key, or this process never saw its own CAS for the segment.
    NotWriter,
    /// A non-writer fence before the writer was silent for `q` at a keeper.
    NotSilent {
        remaining_ms: u64,
    },
    /// Definite: the caller is outside the database's `{cell, pool}`.
    NotInScope,
    /// `at` is not the next position.
    Gap {
        accepted: Lsn,
    },
    /// A keeper is past its quota.
    Full,
    NotFound,
    /// `create` on a database whose head exists.
    Exists,
    FormatUnsupported,
    /// The head is not at the expected version; `current` is what it holds.
    Moved {
        current: Box<Versioned<Head>>,
    },
    /// The head is `End`: no seal follows.
    Ended,
    /// Park: the recovered end is above the root's `through`. Fold
    /// `(through, end]` into a new root and retry (Q3).
    TailBeyondRoot {
        end: Lsn,
    },
    /// Park: the root claims positions the history does not hold.
    RootBeyondTail {
        end: Lsn,
    },
    /// `End{lost}` without evidence (or evidence without `lost`), or
    /// evidence that does not cover a lost quorum of the segment.
    UnprovenLoss,
    /// Cold re-root: the new root must move past `through` (S6, split).
    StaleRoot {
        through: Lsn,
    },
    /// Park from `Hot`: `Next::Cold.chain` is not the recovered chain digest
    /// at `E`, which is `chain`.
    ChainMismatch {
        chain: Digest32,
    },
    /// A fence certificate does not hold: a signature that does not verify
    /// under the member's key, a reply from a non-member or a repeated one,
    /// fewer than a quorum (outside a declared loss), or an `E` or chain
    /// other than the certificate's max `accepted` and its chain.
    InvalidFence,
    /// Below the segment's trim floor. `floor` is the highest trimmed
    /// position: the first readable one is `floor + 1`.
    Trimmed {
        floor: Lsn,
    },
    /// `drop_segment` of a segment that is not fenced.
    NotFenced,
    /// `drop_segment` of a segment the database still needs: the head names
    /// it, the head's predecessor chain reaches it before a root, or the
    /// newest root's `through` is below the segment's end (`through`).
    Needed {
        through: Lsn,
    },
    /// The segment is gone at the members that answered an append or a
    /// beacon: a keeper expired it (zero records, idle for the expiry
    /// period, SPEC r4 §5.5) or never held it. For the writer it is a fence
    /// (`needs_reseal` turns true): self-seal onto a fresh segment. Nothing
    /// was accepted, so nothing is at risk (`E = base − 1`).
    Expired,
    TooLarge {
        max: usize,
    },
    /// The records asked for were sealed at rest under an epoch key that
    /// was forgotten (SPEC r4 §2.9) at every member that answered: their
    /// bytes are gone from the keepers. Read them from the roots.
    Punctured,
    /// Retryable throttling (S3 `SlowDown`/503): queue and retry.
    Busy,
    /// No quorum answered, or an outcome is unknown: a mutation may have
    /// taken effect.
    Unavailable,
    Corrupted,
}

impl fmt::Display for LogError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, formatter)
    }
}

impl std::error::Error for LogError {}

pub type LogResult<T> = std::result::Result<T, LogError>;

/// What a fresh read may answer from (SPEC r4 §4.1).
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fresh {
    /// Awake: answer at `query.target` once local state has applied it.
    /// `query` came from an all-unfenced quorum after the read began and
    /// shows `commit ≥ target`.
    Hot {
        head: Versioned<Head>,
        segment: SegmentRef,
        query: Query,
    },
    /// Parked (answer at `through` from the root) or ended.
    Settled(Versioned<Head>),
}

/// The log interface (`Log` in Logkeeper, `MemoryLog` as the reference).
pub trait LogApi: Send + Sync {
    /// The head, by a strongly consistent read. `None` if never created.
    fn head<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, LogResult<Option<Versioned<Head>>>>;

    /// Creates the head as `Cold{root, through: 0, chain: EMPTY_CHAIN,
    /// last_masking: 0}`,
    /// create-only (`If-None-Match: *`). `Exists` if any head exists.
    fn create<'a>(
        &'a self,
        db: &'a DbRef,
        root: Bytes,
    ) -> BoxFuture<'a, LogResult<Versioned<Head>>>;

    /// Creates the head as `Cold{root, through, chain, sealed,
    /// last_masking}`, create-only (`chain` is the history's chain digest at
    /// `through`, as the old `End.chain` or the fork's parent cut records it;
    /// `sealed` is the old `End.sealed`, checked by [`SealedEnd::admits`]:
    /// `InvalidFence` otherwise):
    /// a pool move's successor rebuilt from the old pool's `End{root, end}`
    /// (`through = end`), or a fork (`root` is a `ForkRoot` covering its
    /// cut). `Exists` if a head is there, which a repair forward treats as
    /// done.
    fn adopt<'a>(
        &'a self,
        db: &'a DbRef,
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        sealed: Option<SealedEnd>,
        last_masking: Lsn,
    ) -> BoxFuture<'a, LogResult<Versioned<Head>>>;

    /// The only authority act: if the head is `Hot`, fence its segment and
    /// recover `E`; prepare `next`; CAS from `expected`.
    fn seal<'a>(
        &'a self,
        db: &'a DbRef,
        expected: HeadVersion,
        next: Next,
    ) -> BoxFuture<'a, LogResult<Versioned<Head>>>;

    /// Writer only, after its own CAS. Returns the last position, committed
    /// at a quorum, with the acking keepers' witnessed times. An empty batch
    /// returns `at − 1` with no witness.
    fn append<'a>(
        &'a self,
        segment: &'a SegmentRef,
        at: Lsn,
        records: Vec<Record>,
    ) -> BoxFuture<'a, LogResult<Appended>>;

    /// One fresh-read query.
    fn query<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, LogResult<Query>>;

    /// The segment `segment` continues, its genesis read from its members
    /// (for walking older predecessors; the head's own genesis is in
    /// `Head::Hot.segment`). `None` when the predecessor is a root.
    fn predecessor<'a>(
        &'a self,
        segment: &'a SegmentRef,
    ) -> BoxFuture<'a, LogResult<Option<SegmentRef>>>;

    /// Committed records from `from`, at most `max`.
    fn read<'a>(
        &'a self,
        segment: &'a SegmentRef,
        from: Lsn,
        max: usize,
    ) -> BoxFuture<'a, LogResult<Page>>;

    /// Fence at a quorum, recover the end and re-replicate it to a quorum.
    /// Returns the quorum's signed fence replies: the recovered end is their
    /// [`FenceCertificate::end`]. A minority refuses (`Unavailable`).
    fn fence<'a>(&'a self, segment: &'a SegmentRef)
    -> BoxFuture<'a, LogResult<FenceCertificate>>;

    /// Writer only: keepers may forget records at or below `through` (a
    /// root's `through`). `last_masking` survives.
    fn trim<'a>(&'a self, segment: &'a SegmentRef, through: Lsn) -> BoxFuture<'a, LogResult<()>>;

    /// The fresh-read loop (SPEC r4 §4.1): re-read the head (never a cached
    /// `Cold`), query its segment, re-read on `fenced`, re-query until one
    /// query from an all-unfenced quorum shows `commit ≥ target`. The
    /// caller then applies records up to `target` and answers there.
    /// `NotFound` if the database was never created.
    fn fresh<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, LogResult<Fresh>>;

    /// A segment's genesis as its members hold it, checked against `segment`
    /// (for walking predecessors by id; the head's own genesis is in
    /// `Head::Hot`). `NotFound` if no member holds it.
    fn genesis<'a>(
        &'a self,
        segment: SegmentId,
        members: &'a [Member],
    ) -> BoxFuture<'a, LogResult<SegmentRef>>;

    /// The writer's self-seal (SPEC r4 §3.4): if the head is `Hot` under
    /// this handle's key, seal it onto a fresh segment with the same
    /// writer. `NotWriter` otherwise.
    fn reseal<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, LogResult<Versioned<Head>>>;

    /// Whether this handle, as `segment`'s writer, must self-seal it: a
    /// member fenced or expired it, or (in Logkeeper) lost it.
    fn needs_reseal(&self, segment: SegmentId) -> bool;

    /// Hygiene: members drop a sealed segment to a tombstone. Refused
    /// (nothing dropped) unless [`drop_admitted`] holds: the segment is
    /// fenced (`NotFenced`), and the database no longer needs it
    /// (`Needed`): the head does not name it, no predecessor chain from the
    /// head reaches it before a root, and the newest root's `through` is at
    /// or above the segment's end.
    fn drop_segment<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, LogResult<()>>;

    /// A change feed's next step from `from`, at most `max` records
    /// ([`feed_via`]): committed records from the segment chain, or
    /// [`Feed::History`] for positions no keeper holds.
    fn feed<'a>(&'a self, db: &'a DbRef, from: Lsn, max: usize) -> BoxFuture<'a, LogResult<Feed>> {
        Box::pin(feed_via(self, db, from, max))
    }
}

/// One step of a change feed: the write-batch history (roots, outside
/// Logkeeper) plus the segment chain on keepers.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Feed {
    /// Committed records from the requested position, in order, with the
    /// highest position known committed when they were read.
    Records {
        records: Vec<(Lsn, Record)>,
        committed: Lsn,
    },
    /// The requested position is at or below `floor`, which no keeper
    /// holds: read `(from, floor]` from the write-batch history (the roots
    /// RTDB writes), then resume the feed at `floor + 1`.
    History { floor: Lsn },
}

/// [`LogApi::feed`] over the API alone (SPEC r4 §8.1: change feeds read the
/// write-batch history plus the segment). Walks the head's segment chain
/// back to the segment that holds `from`; a position below the chain,
/// behind a root, or trimmed is answered [`Feed::History`]. A parked or
/// ended database is all history up to its `through` or `end`.
pub async fn feed_via<L: LogApi + ?Sized>(
    log: &L,
    db: &DbRef,
    from: Lsn,
    max: usize,
) -> LogResult<Feed> {
    let head = log.head(db).await?.ok_or(LogError::NotFound)?;
    let mut segment = match head.value {
        Head::Hot { genesis, .. } => SegmentRef::new(genesis),
        Head::Cold { through, .. } | Head::End { end: through, .. } => {
            return Ok(if from <= through {
                Feed::History { floor: through }
            } else {
                Feed::Records {
                    records: Vec::new(),
                    committed: through,
                }
            });
        }
    };
    while from < segment.genesis.base {
        match log.predecessor(&segment).await? {
            Some(older) => segment = older,
            None => {
                return Ok(Feed::History {
                    floor: segment.genesis.floor(),
                });
            }
        }
    }
    match log.read(&segment, from, max).await {
        Ok(page) => Ok(Feed::Records {
            records: page.records,
            committed: page.committed,
        }),
        Err(LogError::Trimmed { floor }) => Ok(Feed::History { floor }),
        Err(error) => Err(error),
    }
}

/// The guard of [`LogApi::drop_segment`], over the API alone. `Ok` when
/// `segment` is fenced and nothing from the current head needs it.
pub async fn drop_admitted<L: LogApi + ?Sized>(log: &L, segment: &SegmentRef) -> LogResult<()> {
    let db = segment.db();
    let head = log.head(db).await?.ok_or(LogError::NotFound)?;
    // The newest root's `through`, walking the chain from the head.
    let through = match &head.value {
        Head::Cold { through, .. } => *through,
        Head::End {
            root: Some(_), end, ..
        } => *end,
        // An end without a root: the segments are the only record.
        Head::End { root: None, .. } => {
            return Err(LogError::Needed { through: Lsn(0) });
        }
        Head::Hot { genesis, .. } => {
            let mut current = SegmentRef::new(genesis.clone());
            loop {
                if current.id == segment.id {
                    return Err(LogError::Needed {
                        through: current.genesis.floor(),
                    });
                }
                match &current.genesis.predecessor {
                    Predecessor::Empty => break Lsn(0),
                    Predecessor::Root { through, .. } => break *through,
                    Predecessor::Segment { id, .. } if *id == segment.id => {
                        return Err(LogError::Needed {
                            through: current.genesis.floor(),
                        });
                    }
                    Predecessor::Segment { .. } => {
                        current = log.predecessor(&current).await?.ok_or(LogError::Corrupted)?;
                    }
                }
            }
        }
    };
    let query = log.query(segment).await?;
    if !query.fenced {
        return Err(LogError::NotFenced);
    }
    if query.target > through {
        return Err(LogError::Needed { through });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(keeper: u128, zone: &str) -> Member {
        Member {
            keeper: KeeperId(keeper),
            zone: zone.to_owned(),
            key: test_fence_signer(KeeperId(keeper)).public_key(),
        }
    }

    fn certificate(segment: SegmentId, replies: &[(u128, u64, Digest32)]) -> FenceCertificate {
        FenceCertificate {
            replies: replies
                .iter()
                .map(|&(k, accepted, chain)| {
                    SignedFenced::sign(
                        &test_fence_signer(KeeperId(k)),
                        segment,
                        KeeperId(k),
                        Lsn(accepted),
                        chain,
                    )
                })
                .collect(),
        }
    }

    fn genesis() -> SegmentGenesis {
        SegmentGenesis {
            format: LOG_FORMAT,
            db: DbRef {
                cell: CellId::new("c").unwrap(),
                pool: PoolId::new("p").unwrap(),
                db: DbId(7),
            },
            writer: [1; 32],
            writer_node: NodeId(2),
            segment_key: [5; 32],
            base: Lsn(11),
            predecessor: Predecessor::Segment {
                id: SegmentId(9),
                end: Lsn(10),
                members: vec![member(1, "a"), member(2, "b"), member(3, "c")],
                chain: [6; 32],
                seal: Some(BatchSeal {
                    last: Lsn(10),
                    chain: [6; 32],
                    commit: Lsn(9),
                    signature: Signature([7; 64]),
                }),
                fence: certificate(SegmentId(9), &[(1, 10, [6; 32]), (2, 9, [8; 32])]),
            },
            members: vec![member(4, "a"), member(5, "b"), member(6, "c")],
            masking_base: Lsn(3),
            nonce: 42,
        }
    }

    #[test]
    fn genesis_round_trips_and_names_itself() {
        let g = genesis();
        assert!(g.well_formed());
        assert_eq!(SegmentGenesis::decode(&g.bytes()), Some(g.clone()));
        let mut other = g.clone();
        other.nonce = 43;
        assert_ne!(g.id(), other.id());
        assert!(SegmentRef::new(g).consistent());
    }

    #[test]
    fn genesis_shape_is_checked() {
        let mut g = genesis();
        g.members[1].zone = "a".to_owned();
        assert!(!g.well_formed(), "two members in one zone");
        let mut g = genesis();
        g.base = Lsn(12);
        assert!(!g.well_formed(), "base must continue the predecessor");
        let mut g = genesis();
        g.members.pop();
        assert!(!g.well_formed(), "three members");
        let mut g = genesis();
        g.format = LOG_FORMAT + 1;
        assert!(!g.well_formed(), "unknown format");
    }

    #[test]
    fn head_records_round_trip() {
        let g = genesis();
        for head in [
            Head::hot(g.clone()),
            Head::Cold {
                root: Bytes::from_static(b"root"),
                through: Lsn(9),
                chain: [3; 32],
                sealed: None,
                last_masking: Lsn(4),
            },
            Head::End {
                end: Lsn(9),
                root: Some(Bytes::from_static(b"r")),
                chain: [4; 32],
                sealed: Some(SealedEnd {
                    genesis: g.clone(),
                    certificate: certificate(g.id(), &[(4, 9, [4; 32])]),
                }),
                successor: Some((PoolId::new("q").unwrap(), DbId(3))),
                lost: true,
                last_masking: Lsn(7),
            },
            Head::End {
                end: Lsn(0),
                root: None,
                chain: EMPTY_CHAIN,
                sealed: None,
                successor: None,
                lost: false,
                last_masking: Lsn(0),
            },
        ] {
            let record = HeadRecord {
                db: g.db.clone(),
                version: HeadVersion(5),
                nonce: 77,
                head,
            };
            assert_eq!(HeadRecord::decode(&record.bytes()), Some(record.clone()));
        }
    }

    #[test]
    fn a_fence_certificate_binds_e_to_its_max_accepted() {
        let segment = SegmentRef::new(genesis());
        let id = segment.id;
        let base = chain_base(id);
        let at = [9; 32];
        let quorum = certificate(id, &[(4, 12, at), (5, 11, [1; 32])]);
        assert_eq!(quorum.check(&segment), Ok((Lsn(12), at, true)));
        assert_eq!(quorum.admits(&segment, Lsn(12), &at, false), Ok(()));
        // A seal whose E is below the certificate's max is refused.
        assert_eq!(
            quorum.admits(&segment, Lsn(11), &at, false),
            Err(LogError::InvalidFence)
        );
        assert_eq!(
            quorum.admits(&segment, Lsn(12), &[1; 32], false),
            Err(LogError::InvalidFence)
        );
        // A forged signature, a non-member, a repeated keeper.
        let mut forged = quorum.clone();
        forged.replies[1].signature.0[3] ^= 1;
        assert_eq!(forged.check(&segment), Err(LogError::InvalidFence));
        let mut tampered = quorum.clone();
        tampered.replies[0].accepted = Lsn(13);
        assert_eq!(tampered.check(&segment), Err(LogError::InvalidFence));
        let outsider = certificate(id, &[(4, 12, at), (1, 12, at)]);
        assert_eq!(outsider.check(&segment), Err(LogError::InvalidFence));
        let twice = certificate(id, &[(4, 12, at), (4, 12, at)]);
        assert_eq!(twice.check(&segment), Err(LogError::InvalidFence));
        // Another segment's replies.
        let elsewhere = certificate(SegmentId(1), &[(4, 12, at), (5, 12, at)]);
        assert_eq!(elsewhere.check(&segment), Err(LogError::InvalidFence));
        // Two replies at the max must agree on the chain.
        let split = certificate(id, &[(4, 12, at), (5, 12, [2; 32])]);
        assert_eq!(split.check(&segment), Err(LogError::InvalidFence));
        // Fewer than a quorum: refused, except for a declared loss.
        let minority = certificate(id, &[(6, 12, at)]);
        assert_eq!(
            minority.admits(&segment, Lsn(12), &at, false),
            Err(LogError::InvalidFence)
        );
        assert_eq!(minority.admits(&segment, Lsn(10), &base, true), Ok(()));
        assert_eq!(FenceCertificate::default().admits(&segment, Lsn(10), &base, true), Ok(()));
        assert_eq!(
            quorum.admits(&segment, Lsn(10), &base, true),
            Err(LogError::InvalidFence),
            "a quorum answered: no loss"
        );
    }

    #[test]
    fn a_reader_answers_only_a_committed_unfenced_target() {
        let q = |fenced, target, commit| Query {
            fenced,
            target: Lsn(target),
            commit: Lsn(commit),
            last_masking: Lsn(0),
        };
        assert_eq!(q(true, 5, 5).answerable(Lsn(9)), Answer::Reread);
        assert_eq!(q(false, 5, 4).answerable(Lsn(9)), Answer::Requery);
        assert_eq!(
            q(false, 5, 5).answerable(Lsn(4)),
            Answer::Apply { target: Lsn(5) }
        );
        assert_eq!(
            q(false, 5, 6).answerable(Lsn(5)),
            Answer::Serve { cut: Lsn(5) }
        );
    }
}
